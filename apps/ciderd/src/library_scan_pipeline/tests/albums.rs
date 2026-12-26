use super::*;

// Real time: a paused clock would run the window out while the second adoption still waits on real I/O.
const SECOND_ADOPTION_WINDOW: Duration = Duration::from_millis(500);

// A remix single MusicBrainz credits to its remixer, its one track titled
// with a dashed qualifier, as the wiremock MusicBrainz of
// [`remix_single_musicbrainz`] serves it.
const REMIXER_MB: &str = "816b7b52-7271-4e42-9efa-094746eb17dd";
const REMIX_RELEASE_GROUP_MB: &str = "85b0b917-b725-47ed-a0ba-4a91b588f668";
const REMIX_RELEASE_MB: &str = "6a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
const REMIX_SINGLE: &str = "Choo Choo (Alligatorz Remix)";

fn counting_music() -> FakeMusicMetadataProvider {
    FakeMusicMetadataProvider::new().with_release_group_hits(Vec::new())
}

// MusicBrainz single-instance rate limiting: N album units, N
// provider calls, ALL through the one shared provider instance.
#[tokio::test]
async fn music_matching_funnels_through_one_shared_provider_instance() {
    const ALBUMS: usize = 3;

    let fake = counting_music();
    let (pipeline, _storage, dir) =
        music_harness_telling(Box::new(fake.clone()), Arc::new(NoopLibraryPublisher)).await;
    let root = dir.path().join("music");

    let mut verdicts = Vec::with_capacity(ALBUMS);
    for n in 0..ALBUMS {
        let album_dir = root.join(format!("Artist {n}")).join("Album (2020)");
        fs::create_dir_all(&album_dir).expect("mkdir album");
        let flac = album_dir.join("01 - Track.flac");
        fs::write(&flac, b"x").expect("write track file");
        let unit = ScanUnit {
            media_type: MediaType::Music,
            key: utf8(&album_dir),
            files: vec![utf8(&flac)],
        };
        verdicts.push(
            pipeline
                .process(&unit, 1_000)
                .await
                .expect("process music unit"),
        );
    }

    assert!(
        verdicts
            .iter()
            .all(|verdict| *verdict == UnitVerdict::NoMatch),
        "an empty candidate list routes each album to a no-match review row",
    );
    assert_eq!(
        ALBUMS,
        fake.calls(MusicCall::SearchReleaseGroup),
        "every music match went through the ONE shared provider instance — the \
             single funnel for MusicBrainz's PerHostBucket",
    );
}

const OTHER_ARTIST_MB: &str = "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d";

#[tokio::test]
async fn a_music_unit_searches_with_its_files_release_group_tag() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .and(query_param(
            "query",
            format!(
                "rgid:{RELEASE_GROUP_MB} OR (releasegroup:({MUSIC_ALBUM}) AND \
                     artistname:({MUSIC_ARTIST}))^4 OR releasegroup:({MUSIC_ALBUM})"
            ),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "count": 0,
            "offset": 0,
            "release-groups": []
        })))
        .expect(1)
        .named("the folder artist's album and the files' release group")
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .and(query_param("query", format!("rgid:{RELEASE_GROUP_MB}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "count": 0,
            "offset": 0,
            "release-groups": []
        })))
        .expect(1)
        .named("the files' release group the first search left out")
        .mount(&server)
        .await;
    let (pipeline, _storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);

    pipeline.process(&unit, 1_000).await.expect("music pass");

    server.verify().await;
}

// Confident music end-to-end on a SINGLE pass: the artist is added
// without its discography (the fake's browse asserts it is never reached), the matched
// album is added to it, the on-demand track refresh populates its tracks,
// then in-place adoption lands the track file and monitors that album — no
// second pass and no hand-seeded track row.
#[tokio::test]
async fn music_confident_adopts_a_materialised_album_and_flips_monitored() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    let flac = unit.files.first().cloned().expect("the staged track file");

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");
    assert_eq!(
        UnitVerdict::Confident,
        verdict,
        "a single confident pass adds the artist, populates the materialised album, and adopts the file",
    );

    assert!(
        storage
            .artists()
            .by_mb_id(&mbid(ARTIST_MB))
            .await
            .expect("by_mb_id")
            .is_some(),
        "the confident artist was added by provider id",
    );
    let album = storage
        .albums()
        .by_mb_id(&mbid(RELEASE_GROUP_MB))
        .await
        .expect("by_mb_id")
        .expect("the album persists by release-group id");
    assert!(
        storage
            .track_files()
            .by_path(&flac)
            .await
            .expect("by_path")
            .is_some(),
        "the confident unit's track file was adopted in place",
    );
    assert_eq!(
        flag_map(&[(MUSIC_ALBUM, true)]),
        monitored_albums(&storage, album.artist_id).await,
        "the added artist holds only the album the scan adopted, monitored with its file",
    );
}

#[tokio::test]
async fn a_scan_unit_tagged_with_a_merged_group_adopts_into_the_survivor() {
    use cider_storage::{AlbumMerge, NewAlbum};

    let (pipeline, storage, dir) = music_harness().await;
    let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    pipeline
        .process(&first_scan, 1_000)
        .await
        .expect("first scan");
    let survivor = storage
        .albums()
        .by_mb_id(&mbid(RELEASE_GROUP_MB))
        .await
        .expect("by_mb_id")
        .expect("the first scan added the album");
    let track = storage
        .tracks()
        .by_album(survivor.id)
        .await
        .expect("tracks")
        .remove(0);
    let first_file = first_scan.files[0].clone();
    let first_row = storage
        .track_files()
        .by_path(&first_file)
        .await
        .expect("by_path")
        .expect("the first scan's file");
    fs::remove_file(&first_scan.files[0]).expect("the first file goes");
    storage
        .track_files()
        .delete_vanished(first_row.id, &first_file, track.id, Timestamp::now())
        .await
        .expect("the gone file is retired");
    let merged = storage
        .albums()
        .create(&NewAlbum {
            artist_id: survivor.artist_id,
            mb_id: Some(mbid(OTHER_RELEASE_GROUP_MB)),
            title: OTHER_MUSIC_ALBUM.to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: false,
        })
        .await
        .expect("the album listed twice");
    assert!(
        storage
            .albums()
            .merge_into(AlbumMerge {
                kept: survivor.id,
                removed: merged.id,
            })
            .await
            .expect("merge")
            .is_some(),
        "the album listed twice is merged into the survivor",
    );
    let unit = stage_unit_tagged_for(
        &dir,
        OTHER_MUSIC_ALBUM,
        2021,
        OTHER_MUSIC_ALBUM,
        OTHER_RELEASE_GROUP_MB,
    );

    let verdict = pipeline.process(&unit, 2_000).await.expect("music pass");

    assert_eq!(
        (UnitVerdict::Confident, vec![unit.files[0].clone()], None),
        (
            verdict,
            storage
                .track_files()
                .by_track(track.id)
                .await
                .expect("files")
                .into_iter()
                .map(|file| file.path)
                .collect::<Vec<_>>(),
            storage
                .albums()
                .by_mb_id(&mbid(OTHER_RELEASE_GROUP_MB))
                .await
                .expect("by_mb_id"),
        ),
        "a unit tagged with the merged release group adopts onto the album kept in its \
             place, and the merged album is not added again",
    );
}

// A rescan that adopts another album of an artist the first scan added
// monitors that album alone: the album the operator unmonitored after the
// first scan stays unmonitored, so the music loop never grabs the rest of the
// discography.
#[tokio::test]
async fn a_rescan_adopting_another_album_keeps_the_operators_album_flags() {
    let (pipeline, storage, dir) = music_harness().await;
    let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    pipeline
        .process(&first_scan, 1_000)
        .await
        .expect("first scan");
    let first = storage
        .albums()
        .by_mb_id(&mbid(RELEASE_GROUP_MB))
        .await
        .expect("by_mb_id")
        .expect("the first scan added the album");
    storage
        .albums()
        .set_monitored(first.id, false)
        .await
        .expect("the operator unmonitors the first album");

    let rescan = stage_album_unit(&dir, OTHER_MUSIC_ALBUM, 2021, OTHER_RELEASE_GROUP_MB);
    let verdict = pipeline.process(&rescan, 2_000).await.expect("rescan");
    assert_eq!(
        UnitVerdict::Confident,
        verdict,
        "the rescan adopts the artist's other album",
    );

    assert_eq!(
        flag_map(&[(MUSIC_ALBUM, false), (OTHER_MUSIC_ALBUM, true)]),
        monitored_albums(&storage, first.artist_id).await,
        "only the album the rescan adopted turned on; the first kept the operator's flag",
    );
}

// A confident release group the discography of an artist already in the
// library lacks is added to that artist and adopted into, never sent to
// review; the added album turns monitored with its file.
#[tokio::test]
async fn a_confident_release_group_missing_from_the_discography_is_added_and_adopted() {
    let (pipeline, storage, dir) = music_harness().await;
    let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    pipeline
        .process(&first_scan, 1_000)
        .await
        .expect("first scan");
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
    let flac = unit.files.first().cloned().expect("the staged track file");

    let verdict = pipeline.process(&unit, 2_000).await.expect("rescan");

    assert_eq!(
        UnitVerdict::Confident,
        verdict,
        "the missing album is added and adopted, not sent to review",
    );
    assert!(
        storage
            .track_files()
            .by_path(&flac)
            .await
            .expect("by_path")
            .is_some(),
        "the unit's track file was adopted into the added album",
    );
    let artist = storage
        .artists()
        .by_mb_id(&mbid(ARTIST_MB))
        .await
        .expect("by_mb_id")
        .expect("the first scan added the artist");
    assert_eq!(
        flag_map(&[(MUSIC_ALBUM, true), (GAP_MUSIC_ALBUM, true)]),
        monitored_albums(&storage, artist.id).await,
        "the added album turned monitored with its file; the first album kept its flag",
    );
}

// A review Adopt of a release group the library lacks, for an artist it
// lacks too, adds the artist and that album and records the unit's files.
#[tokio::test]
async fn review_adopt_of_a_release_group_missing_from_the_discography_records_the_files() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
    let flac = unit.files.first().cloned().expect("the staged track file");
    adopt_listed(&pipeline, &storage, &unit, GAP_RELEASE_GROUP_MB)
        .await
        .expect("review adopt");

    assert!(
        storage
            .track_files()
            .by_path(&flac)
            .await
            .expect("by_path")
            .is_some(),
        "the review-adopted unit's track file was recorded",
    );
    let artist = storage
        .artists()
        .by_mb_id(&mbid(ARTIST_MB))
        .await
        .expect("by_mb_id")
        .expect("the review adopt added the artist");
    assert_eq!(
        flag_map(&[(GAP_MUSIC_ALBUM, true)]),
        monitored_albums(&storage, artist.id).await,
        "the added artist holds only the added album, monitored with its file",
    );
}

// A review Adopt of a remix single MusicBrainz credits to its remixer records
// the folder's file tagged for the original artist: the unit's album vouches
// for it, and its bracketed qualifier reads as the track's dashed one.
#[tokio::test]
async fn review_adopt_of_a_remix_credited_to_its_remixer_records_the_file() {
    use cider_api::ScanReviewExecutor as _;

    let server = remix_single_musicbrainz().await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let album_dir = dir
        .path()
        .join("music")
        .join("AllttA")
        .join("Alltta - Choo Choo (Alligatorz Remix)");
    fs::create_dir_all(&album_dir).expect("the album folder is created");
    let flac = album_dir.join("01 - Choo Choo (Alligatorz Remix).flac");
    write_flac_by(&flac, REMIX_SINGLE, "AllttA", REMIX_SINGLE);
    let candidate = format!("mbid:{REMIXER_MB}:{REMIX_RELEASE_GROUP_MB}");
    let item = review_row(
        &storage,
        ReviewMedia::Music,
        album_dir.to_string_lossy(),
        stored_listing(&[&candidate]),
        1_000,
    )
    .await;

    pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect("the review Adopt of the remix single succeeds");

    let album = storage
        .albums()
        .by_mb_id(&mbid(REMIX_RELEASE_GROUP_MB))
        .await
        .expect("the album lookup succeeds")
        .expect("the adopt added the remix single");
    let tracks = storage
        .tracks()
        .by_album(album.id)
        .await
        .expect("the album's tracks read back");
    let recorded = storage
        .track_files()
        .by_path(flac.to_str().expect("the staged path is UTF-8"))
        .await
        .expect("the track file lookup succeeds")
        .expect("the AllttA-tagged file is recorded");
    assert_eq!(
        (REMIX_SINGLE, vec![(1, 1, recorded.track_id)]),
        (
            album.title.as_str(),
            tracks
                .iter()
                .map(|track| (track.disc_number, track.track_number, track.id))
                .collect::<Vec<_>>(),
        ),
        "the file is recorded on track 1 of the Alligatorz single, its only track",
    );
}

#[derive(Default)]
struct ArtistLookupGate {
    lookups: AtomicUsize,
    first_entered: Notify,
    release: Notify,
}

impl ArtistLookupGate {
    async fn run_while_held<F>(&self, mut second: F) -> F::Output
    where
        F: Future + Send + Unpin,
        F::Output: Send,
    {
        tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, self.first_entered.notified())
            .await
            .expect("the first adoption reaches its artist lookup");
        // Taking turns, the second adoption cannot finish inside the
        // window, so the window elapsing is the success case; one running
        // beside the held adoption passes its own artist check in
        // milliseconds.
        let early = tokio::time::timeout(SECOND_ADOPTION_WINDOW, &mut second).await;
        self.release.notify_one();
        match early {
            Ok(output) => output,
            Err(_elapsed) => tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, second)
                .await
                .expect("the second adoption ends once the held one ends"),
        }
    }
}

fn gated_artist_music(gate: Arc<ArtistLookupGate>) -> FakeMusicMetadataProvider {
    music_records(true).before_each_call(Arc::new(move |call| {
        let gate = Arc::clone(&gate);
        Box::pin(async move {
            assert_never_searched_or_browsed(call);
            if call == MusicCall::Artist && gate.lookups.fetch_add(1, Ordering::SeqCst) == 0 {
                gate.first_entered.notify_one();
                gate.release.notified().await;
            }
        })
    }))
}

async fn records_its_file(storage: &Storage, unit: &ScanUnit) -> bool {
    let file = unit.files.first().expect("the unit's track file");
    storage
        .track_files()
        .by_path(file)
        .await
        .expect("by_path")
        .is_some()
}

// Two review Adopts naming albums of one artist the library lacks, decided
// at once: the second waits for the first, finds the artist it added and
// adopts into it, instead of both finding the artist missing and the second
// add failing on the stored one.
#[tokio::test]
async fn concurrent_review_adopts_naming_one_new_artist_both_record_their_files() {
    use cider_api::ScanReviewExecutor as _;

    let gate = Arc::new(ArtistLookupGate::default());
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(gated_artist_music(Arc::clone(&gate)))).await;
    let album = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    let zenith = stage_album_unit(&dir, OTHER_MUSIC_ALBUM, 2021, OTHER_RELEASE_GROUP_MB);
    let album_pick = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
    let zenith_pick = format!("mbid:{ARTIST_MB}:{OTHER_RELEASE_GROUP_MB}");
    let album_item = review_row(
        &storage,
        ReviewMedia::Music,
        &album.key,
        stored_listing(&[&album_pick]),
        1_000,
    )
    .await;
    let zenith_item = review_row(
        &storage,
        ReviewMedia::Music,
        &zenith.key,
        stored_listing(&[&zenith_pick]),
        1_000,
    )
    .await;
    let now = Timestamp::now();

    let album_pick = candidate_ref(&album_pick);
    let zenith_pick = candidate_ref(&zenith_pick);
    let (first, second) = tokio::join!(
        pipeline.adopt(&album_item, &album_pick, now),
        gate.run_while_held(pipeline.adopt(&zenith_item, &zenith_pick, now)),
    );

    assert!(
        matches!((&first, &second), (Ok(_), Ok(_))),
        "both adoptions succeed: {first:?}, {second:?}",
    );
    assert_eq!(
        (1, true, true),
        (
            storage.artists().list().await.expect("artists").len(),
            records_its_file(&storage, &album).await,
            records_its_file(&storage, &zenith).await,
        ),
        "one artist holds both adopted albums, and both units' track files are recorded",
    );
}

// A review Adopt sent while the scan adopts an album of the same new artist
// waits for that adoption, finds the artist it added and adopts into it.
#[tokio::test]
async fn a_review_adopt_during_a_scan_adoption_waits_for_it_and_both_record_their_files() {
    use cider_api::ScanReviewExecutor as _;

    let gate = Arc::new(ArtistLookupGate::default());
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(gated_artist_music(Arc::clone(&gate)))).await;
    let album = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    let zenith = stage_album_unit(&dir, OTHER_MUSIC_ALBUM, 2021, OTHER_RELEASE_GROUP_MB);
    let zenith_pick = format!("mbid:{ARTIST_MB}:{OTHER_RELEASE_GROUP_MB}");
    let zenith_item = review_row(
        &storage,
        ReviewMedia::Music,
        &zenith.key,
        stored_listing(&[&zenith_pick]),
        1_000,
    )
    .await;

    let zenith_pick = candidate_ref(&zenith_pick);
    let (scanned, reviewed) = tokio::join!(
        pipeline.process(&album, 1_000),
        gate.run_while_held(pipeline.adopt(&zenith_item, &zenith_pick, Timestamp::now())),
    );

    assert!(
        matches!((&scanned, &reviewed), (Ok(UnitVerdict::Confident), Ok(_))),
        "the scan adopts its unit and the review Adopt succeeds: {scanned:?}, {reviewed:?}",
    );
    assert_eq!(
        (1, true, true),
        (
            storage.artists().list().await.expect("artists").len(),
            records_its_file(&storage, &album).await,
            records_its_file(&storage, &zenith).await,
        ),
        "one artist holds both adopted albums, and both units' track files are recorded",
    );
}

#[tokio::test]
async fn a_confident_adopt_leaving_its_album_incomplete_keeps_the_album_unmonitored() {
    let (pipeline, storage, dir) = music_harness().await;
    let album = seed_album_with_tracks(&storage, &["Track", "Second"]).await;
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (
            UnitVerdict::Confident,
            true,
            flag_map(&[(MUSIC_ALBUM, false)])
        ),
        (
            verdict,
            records_every_file(&storage, &unit).await,
            monitored_albums(&storage, album.artist_id).await,
        ),
        "the folder's one file is recorded, and the second track, still without a file, \
             keeps the album unmonitored",
    );
}

#[tokio::test]
async fn a_confident_adopt_missing_only_an_optional_track_monitors_the_album() {
    let (pipeline, storage, dir) = music_harness().await;
    let album = seed_album_with_tracks(&storage, &["Track", "Bonus"]).await;
    let bonus = storage
        .tracks()
        .by_album(album.id)
        .await
        .expect("tracks")
        .into_iter()
        .find(|track| track.title == "Bonus")
        .expect("the bonus track");
    storage
        .tracks()
        .mark_edition_extras(album.id, &[bonus.id], Timestamp::now())
        .await
        .expect("mark the bonus track optional");
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (UnitVerdict::Confident, flag_map(&[(MUSIC_ALBUM, true)])),
        (verdict, monitored_albums(&storage, album.artist_id).await),
        "an optional track without a file never withholds the album's monitoring",
    );
}

#[tokio::test]
async fn a_confident_adopt_recording_every_track_monitors_the_album() {
    let (pipeline, storage, dir) = music_harness().await;
    let album = seed_album_with_tracks(&storage, &["Track", "Second"]).await;
    let mut unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    let second = unit.key_path().join("02 - Second.flac");
    write_flac_numbered(&second, 2, "Second", MUSIC_ALBUM, RELEASE_GROUP_MB);
    unit.files.push(utf8(&second));

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (
            UnitVerdict::Confident,
            true,
            flag_map(&[(MUSIC_ALBUM, true)])
        ),
        (
            verdict,
            records_every_file(&storage, &unit).await,
            monitored_albums(&storage, album.artist_id).await,
        ),
        "both tracks hold a file from the folder, so the album turns monitored",
    );
}

// A second copy of an adopted album, in a folder of its own, is deleted
// with that folder: the unit counts confident, its track keeps its one
// file, and the album keeps the flag the operator gave it.
#[tokio::test]
async fn a_second_copy_of_an_adopted_album_is_removed_with_its_folder_and_keeps_its_flag() {
    let (pipeline, storage, dir) = music_harness().await;
    let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    write_flac_lasting(Path::new(&first_scan.files[0]), 200_000, 1, "Track");
    pipeline
        .process(&first_scan, 1_000)
        .await
        .expect("first scan");
    let album = storage
        .albums()
        .by_mb_id(&mbid(RELEASE_GROUP_MB))
        .await
        .expect("by_mb_id")
        .expect("the first scan added the album");
    storage
        .albums()
        .set_monitored(album.id, false)
        .await
        .expect("the operator unmonitors the album");
    let copy_dir = dir
        .path()
        .join("music")
        .join(MUSIC_ARTIST)
        .join(MUSIC_ALBUM);
    fs::create_dir_all(&copy_dir).expect("mkdir the copy's folder");
    let copy = copy_dir.join("01 Track.flac");
    write_flac_lasting(&copy, 200_000, 1, "Track");
    let unit = ScanUnit {
        media_type: MediaType::Music,
        key: utf8(&copy_dir),
        files: vec![utf8(&copy)],
    };

    let verdict = pipeline.process(&unit, 2_000).await.expect("rescan");

    let track = storage
        .tracks()
        .by_album(album.id)
        .await
        .expect("tracks")
        .remove(0);
    assert_eq!(
        (UnitVerdict::Confident, false, 1, Some(false), false),
        (
            verdict,
            copy_dir.exists(),
            storage
                .track_files()
                .by_track(track.id)
                .await
                .expect("files")
                .len(),
            storage
                .albums()
                .by_id(album.id)
                .await
                .expect("by_id")
                .map(|album| album.monitored),
            storage
                .scan_review_items()
                .by_path(&unit.key)
                .await
                .expect("by_path")
                .is_some(),
        ),
        "the copy and its folder go, no review row is written; its track keeps one file \
             and the album its flag",
    );
}

// The artist and the album an adoption added for a unit it then records no
// file of are removed again: the scan leaves no row without files behind.
#[tokio::test]
async fn an_artist_and_album_added_for_an_adoption_that_records_no_file_are_removed_again() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_gap_unit_holding_another_albums_file(&dir);

    pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (0, None),
        (
            storage.artists().list().await.expect("artists").len(),
            storage
                .albums()
                .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                .await
                .expect("by_mb_id"),
        ),
        "the artist and the album added for the adoption are both gone again",
    );
}

#[tokio::test]
async fn an_album_added_under_a_stored_artist_and_removed_again_records_no_release_group() {
    let (pipeline, storage, dir) = music_harness().await;
    let artist = seed_artist(&storage, ARTIST_MB, MUSIC_ARTIST).await;

    pipeline
        .process(&stage_gap_unit_holding_another_albums_file(&dir), 1_000)
        .await
        .expect("music pass");

    assert_eq!(
        (vec![artist.id], None, Vec::<MbId>::new()),
        (
            storage
                .artists()
                .list()
                .await
                .expect("artists")
                .into_iter()
                .map(|stored| stored.id)
                .collect::<Vec<_>>(),
            storage
                .albums()
                .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                .await
                .expect("by_mb_id"),
            storage
                .albums()
                .deleted_release_groups(artist.id)
                .await
                .expect("the artist's deleted groups"),
        ),
        "the stored artist stays, the album the adoption added is gone again, and no \
             release group is recorded as deleted",
    );
}

#[tokio::test]
async fn an_artist_the_scan_adds_for_an_adopted_album_is_told_to_open_lists() {
    let library = Arc::new(RecordingLibrary::default());
    let (pipeline, storage, dir) =
        music_harness_telling(Box::new(fake_music()), library.clone()).await;

    pipeline
        .process(
            &stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB),
            1_000,
        )
        .await
        .expect("music pass");

    let artist = storage
        .artists()
        .by_mb_id(&mbid(ARTIST_MB))
        .await
        .expect("by_mb_id")
        .expect("the scan added the artist");
    assert_eq!(
        vec![added(MediaType::Music, artist.id)],
        library.told(),
        "the artist the scan added is told to open lists once",
    );
}

#[tokio::test]
async fn an_artist_the_scan_adds_takes_the_default_profile_not_the_first_listed() {
    let (pipeline, storage, dir) = music_harness().await;

    pipeline
        .process(
            &stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB),
            1_000,
        )
        .await
        .expect("music pass");

    let artist = storage
        .artists()
        .by_mb_id(&mbid(ARTIST_MB))
        .await
        .expect("by_mb_id")
        .expect("the scan added the artist");
    let profiles = storage.metadata_profiles();
    let default = profiles.default_profile().await.expect("the default");
    let first = profiles.list().await.expect("profiles")[0].id;
    assert_eq!(
        (default.id, false),
        (artist.metadata_profile_id, default.id == first),
        "the scan adds the artist on the default profile, which is not the first listed",
    );
}

#[tokio::test]
async fn an_album_the_scan_adds_under_a_stored_artist_names_that_artist_to_open_lists() {
    let library = Arc::new(RecordingLibrary::default());
    let (pipeline, storage, dir) =
        music_harness_telling(Box::new(fake_music()), library.clone()).await;
    let artist = seed_artist(&storage, ARTIST_MB, MUSIC_ARTIST).await;

    pipeline
        .process(
            &stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB),
            1_000,
        )
        .await
        .expect("music pass");

    assert_eq!(
        (vec![added(MediaType::Music, artist.id)], 1),
        (
            library.told(),
            storage.artists().list().await.expect("artists").len(),
        ),
        "the album added under the stored artist names it once, and no artist is added",
    );
}

#[tokio::test]
async fn rows_an_adoption_added_and_removed_again_are_told_to_no_one() {
    let library = Arc::new(RecordingLibrary::default());
    let (pipeline, _storage, dir) =
        music_harness_telling(Box::new(fake_music()), library.clone()).await;

    pipeline
        .process(&stage_gap_unit_holding_another_albums_file(&dir), 1_000)
        .await
        .expect("music pass");

    assert_eq!(
        Vec::<LibraryChange>::new(),
        library.told(),
        "rows the adoption removed again are told to no one",
    );
}

// A release group merged into an album another artist holds resolves to no
// album of the picked artist: the review Adopt is refused with a 400 and the
// other artist's album takes no file.
#[tokio::test]
async fn review_adopt_of_a_release_group_merged_into_another_artists_album_is_400() {
    use axum::response::IntoResponse as _;
    use cider_api::ScanReviewExecutor as _;
    use cider_storage::NewArtist;

    let (pipeline, storage, dir) = music_harness().await;
    let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    pipeline
        .process(&first_scan, 1_000)
        .await
        .expect("first scan");
    let owner = storage
        .artists()
        .by_mb_id(&mbid(ARTIST_MB))
        .await
        .expect("by_mb_id")
        .expect("the first scan added the artist");
    storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(mbid(OTHER_ARTIST_MB)),
            name: "Other".to_owned(),
            sort_name: "Other".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id: owner.metadata_profile_id,
            quality_profile_id: owner.quality_profile_id,
            root_folder_id: owner.root_folder_id,
            path: None,
            added_at: Timestamp::now(),
        })
        .await
        .expect("another artist");
    let unit = stage_unit_tagged_for(&dir, "Merged", 2020, MUSIC_ALBUM, MERGED_RELEASE_GROUP_MB);
    let flac = unit.files.first().cloned().expect("the staged track file");
    let candidate = format!("mbid:{OTHER_ARTIST_MB}:{MERGED_RELEASE_GROUP_MB}");
    let item = review_row(
        &storage,
        ReviewMedia::Music,
        &unit.key,
        stored_listing(&[&candidate]),
        2_000,
    )
    .await;

    let err = pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect_err("another artist's album is not this candidate's");
    let response = cider_common::error::CiderError::from(err).into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
    assert_eq!(
        (
            axum::http::StatusCode::BAD_REQUEST,
            serde_json::json!({
                "code": "bad_request",
                "message": "the picked release group could not be resolved to an album of this artist",
            }),
        ),
        (status, body),
        "the refused adopt answers 400 with the sentence saying why",
    );
    assert!(
        storage
            .track_files()
            .by_path(&flac)
            .await
            .expect("by_path")
            .is_none(),
        "the other artist's album takes no file",
    );
}

// A release group MusicBrainz merged into another answers its lookup with the
// surviving id; the adopt lands in the album already stored under that id.
#[tokio::test]
async fn review_adopt_of_a_merged_release_group_adopts_into_the_surviving_album() {
    let (pipeline, storage, dir) = music_harness().await;
    let surviving =
        seed_artist_with_album(&storage, ARTIST_MB, RELEASE_GROUP_MB, MUSIC_ALBUM).await;
    let unit = stage_unit_tagged_for(
        &dir,
        MUSIC_ALBUM,
        2020,
        MUSIC_ALBUM,
        MERGED_RELEASE_GROUP_MB,
    );
    let flac = unit.files.first().cloned().expect("the staged track file");
    adopt_listed(&pipeline, &storage, &unit, MERGED_RELEASE_GROUP_MB)
        .await
        .expect("review adopt");

    assert!(
        storage
            .track_files()
            .by_path(&flac)
            .await
            .expect("by_path")
            .is_some(),
        "the unit's track file was recorded",
    );
    assert_eq!(
        flag_map(&[(MUSIC_ALBUM, true)]),
        monitored_albums(&storage, surviving.artist_id).await,
        "the file landed in the surviving album; no second album was added",
    );
}

// A candidate whose release group is already an album of another artist is
// adopted into that album, and the candidate's own artist is never added.
#[tokio::test]
async fn a_candidate_whose_release_group_another_artist_holds_is_adopted_without_its_artist() {
    let (pipeline, storage, dir) = music_harness().await;
    let held = seed_artist_with_album(
        &storage,
        OTHER_ARTIST_MB,
        GAP_RELEASE_GROUP_MB,
        GAP_MUSIC_ALBUM,
    )
    .await;
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
    adopt_listed(&pipeline, &storage, &unit, GAP_RELEASE_GROUP_MB)
        .await
        .expect("review adopt");

    assert_eq!(
        (vec![held.artist_id], true),
        (
            storage
                .artists()
                .list()
                .await
                .expect("artists")
                .into_iter()
                .map(|artist| artist.id)
                .collect::<Vec<i64>>(),
            records_its_file(&storage, &unit).await,
        ),
        "the file landed in the other artist's album and no artist was added",
    );
}

#[derive(Debug, Clone, Copy)]
enum ManualAdd {
    Artist,
    Album,
}

fn manual_add_music(storage: Arc<OnceLock<Storage>>, adds: ManualAdd) -> FakeMusicMetadataProvider {
    music_records(true).before_each_call(Arc::new(move |call| {
        let storage = Arc::clone(&storage);
        Box::pin(async move {
            assert_never_searched_or_browsed(call);
            let storage = storage
                .get()
                .expect("the test hands the double its storage");
            match (adds, call) {
                (ManualAdd::Artist, MusicCall::Artist) => {
                    seed_artist(storage, ARTIST_MB, "Stored").await;
                }
                (ManualAdd::Album, MusicCall::ReleaseGroup) => {
                    let artist = storage
                        .artists()
                        .by_mb_id(&mbid(ARTIST_MB))
                        .await
                        .expect("by_mb_id")
                        .expect("the adoption added the artist");
                    seed_album(storage, artist.id, RELEASE_GROUP_MB, MUSIC_ALBUM).await;
                }
                _ => {}
            }
        })
    }))
}

// An adoption whose artist a manual add stores while the adoption looks it
// up takes that artist and adopts into it: the collision is not a failure,
// and the manual add's artist is not removed.
#[tokio::test]
async fn an_adoption_takes_the_artist_a_manual_add_stored_meanwhile() {
    let handed = Arc::new(OnceLock::new());
    let (pipeline, storage, dir) = music_harness_with(Box::new(manual_add_music(
        Arc::clone(&handed),
        ManualAdd::Artist,
    )))
    .await;
    assert!(
        handed.set(storage.clone()).is_ok(),
        "the double's storage is handed once",
    );
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    adopt_listed(&pipeline, &storage, &unit, RELEASE_GROUP_MB)
        .await
        .expect("an adoption racing a manual add of its artist succeeds");

    let artists = storage.artists().list().await.expect("artists");
    assert_eq!(
        (vec!["Stored".to_owned()], true),
        (
            artists
                .iter()
                .map(|artist| artist.name.clone())
                .collect::<Vec<String>>(),
            records_its_file(&storage, &unit).await,
        ),
        "the adoption took the artist the manual add stored and recorded the unit's file",
    );
}

// An adoption that records nothing keeps the artist it added once a manual
// add has put an album under it meanwhile: the artist and that album stay,
// and only the album the adoption added is removed.
#[tokio::test]
async fn an_artist_a_manual_add_used_during_the_adoption_stays() {
    let handed = Arc::new(OnceLock::new());
    let (pipeline, storage, dir) = music_harness_with(Box::new(manual_add_music(
        Arc::clone(&handed),
        ManualAdd::Album,
    )))
    .await;
    assert!(
        handed.set(storage.clone()).is_ok(),
        "the double's storage is handed once",
    );
    let unit = stage_gap_unit_holding_another_albums_file(&dir);

    pipeline.process(&unit, 1_000).await.expect("music pass");

    let artist = storage
        .artists()
        .by_mb_id(&mbid(ARTIST_MB))
        .await
        .expect("by_mb_id")
        .expect("the artist a manual add used stays");
    assert_eq!(
        flag_map(&[(MUSIC_ALBUM, false)]),
        monitored_albums(&storage, artist.id).await,
        "the manual add's album stays; the album the adoption added is removed",
    );
}

// An artist the adoption cannot store fails the adoption with that storage
// error, and no row is left behind.
#[tokio::test]
async fn an_adoption_whose_artist_cannot_be_stored_fails_and_adds_nothing() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    cider_test_support::fault::fail_inserts(&storage, "artists").await;

    let err = pipeline
        .process(&unit, 1_000)
        .await
        .expect_err("an artist that cannot be stored fails the adoption");

    assert_eq!(
        (true, 0, None),
        (
            err.to_string().contains("injected fault"),
            storage.artists().list().await.expect("artists").len(),
            storage
                .albums()
                .by_mb_id(&mbid(RELEASE_GROUP_MB))
                .await
                .expect("by_mb_id"),
        ),
        "the adoption fails with the storage error and adds no artist or album: {err}",
    );
}

// An adopt that fails part-way, before any file lands, still removes the album
// and the artist the adoption added, and its own error is the one returned.
#[tokio::test]
async fn an_artist_and_album_added_for_an_adoption_that_fails_part_way_are_removed_again() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
    cider_test_support::fault::fail_inserts(&storage, "track_files").await;

    let err = pipeline
        .process(&unit, 1_000)
        .await
        .expect_err("a failed file record fails the adopt");

    assert!(
        err.to_string().contains("injected fault"),
        "the adopt's own error is returned, got {err}",
    );
    assert_eq!(
        (0, None),
        (
            storage.artists().list().await.expect("artists").len(),
            storage
                .albums()
                .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                .await
                .expect("by_mb_id"),
        ),
        "the artist and the album the adoption added are removed again",
    );
}

async fn remix_single_musicbrainz() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/artist/{REMIXER_MB}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": REMIXER_MB,
            "name": "Alligatorz",
            "sort-name": "Alligatorz",
            "type": "Group",
            "genres": []
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/ws/2/release-group/{REMIX_RELEASE_GROUP_MB}"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": REMIX_RELEASE_GROUP_MB,
            "title": REMIX_SINGLE,
            "primary-type": "Single",
            "first-release-date": "2023-01-01",
            "releases": [{ "id": REMIX_RELEASE_MB, "status": "Official" }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release"))
        .and(query_param("release-group", REMIX_RELEASE_GROUP_MB))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "release-count": 1,
            "release-offset": 0,
            "releases": [{
                "id": REMIX_RELEASE_MB,
                "title": REMIX_SINGLE,
                "status": "Official",
                "date": "2023-01-01",
                "media": [{ "position": 1, "format": "Digital Media", "track-count": 1 }],
                "release-group": { "id": REMIX_RELEASE_GROUP_MB, "title": REMIX_SINGLE }
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/release/{REMIX_RELEASE_MB}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": REMIX_RELEASE_MB,
            "title": REMIX_SINGLE,
            "media": [{
                "position": 1,
                "tracks": [{
                    "number": "1",
                    "position": 1,
                    "title": "Choo Choo - Alligatorz Remix",
                    "length": 180_000,
                    "artist-credit": [{ "name": "Alligatorz", "joinphrase": "" }]
                }]
            }]
        })))
        .mount(&server)
        .await;
    server
}
