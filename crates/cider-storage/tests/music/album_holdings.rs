use cider_core::{AlbumEdition, QualityTier, ReleaseType};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{
    AlbumCounts, AlbumFileCounts, AlbumTrackFacets, AlbumUpdate, NewAlbum, ShelfTotals, Storage,
    StudioMonitoring,
};
use jiff::Timestamp;
use std::collections::{BTreeSet, HashMap};

use crate::common::{
    ALBUM_MB, ALBUM_MB_2, ALBUM_MB_3, ALBUM_MB_4, ARTIST_MB, SECOND_ALBUM_MB, TRACK_MB, add_artist,
    album_with_tracks, artist_fixtures, edition_at, listed_album, mbid, monitored_album,
    new_artist, new_track, new_track_file, new_track_file_at, seed_album, seed_artist,
    seed_edition_album,
};

#[tokio::test]
async fn album_list_counts_for_artists_totals_and_monitored_per_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let artists = storage.artists();
    let with_albums = artists
        .create(&new_artist(
            ARTIST_MB,
            "With albums",
            root,
            quality,
            metadata,
        ))
        .await
        .expect("with albums")
        .id;
    let none_monitored = artists
        .create(&new_artist(
            ALBUM_MB,
            "None monitored",
            root,
            quality,
            metadata,
        ))
        .await
        .expect("none monitored")
        .id;
    let no_albums = artists
        .create(&new_artist(TRACK_MB, "No albums", root, quality, metadata))
        .await
        .expect("no albums")
        .id;
    let albums = storage.albums();
    for (title, monitored) in [("a", true), ("b", true), ("c", false)] {
        albums
            .create(&monitored_album(with_albums, title, monitored))
            .await
            .expect("album");
    }
    albums
        .create(&monitored_album(none_monitored, "d", false))
        .await
        .expect("album");

    let counts = albums
        .list_counts_for_artists(&[with_albums, none_monitored, no_albums, 9_999])
        .await
        .expect("list_counts_for_artists");

    assert_eq!(
        Some(&AlbumCounts {
            total: 3,
            monitored: 2,
            held: 0,
            complete: 0,
        }),
        counts.get(&with_albums)
    );
    assert_eq!(
        Some(&AlbumCounts {
            total: 1,
            monitored: 0,
            held: 0,
            complete: 0,
        }),
        counts.get(&none_monitored)
    );
    assert!(
        !counts.contains_key(&no_albums),
        "an artist with no albums has no count row"
    );
    assert!(
        !counts.contains_key(&9_999),
        "an unknown artist has no count row"
    );
    assert_eq!(2, counts.len());
}

#[tokio::test]
async fn album_list_counts_for_artists_empty_input_returns_empty_map() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let counts = storage
        .albums()
        .list_counts_for_artists(&[])
        .await
        .expect("list_counts_for_artists");
    assert!(counts.is_empty());
}

#[tokio::test]
async fn album_counts_for_artists_count_the_held_and_the_complete_albums() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Held").await;
    for (mb, title, monitored, tracks, filed) in [
        (ALBUM_MB, "Complete", false, 2, 2),
        (ALBUM_MB_2, "Partial", true, 2, 1),
        (ALBUM_MB_3, "Empty", true, 2, 0),
    ] {
        seed_album_shaped(
            &storage,
            artist,
            mb,
            title,
            Some(at(1_000)),
            monitored,
            tracks,
            filed,
        )
        .await;
    }

    assert_eq!(
        HashMap::from([(
            artist,
            AlbumCounts {
                total: 3,
                monitored: 2,
                held: 2,
                complete: 1,
            },
        )]),
        storage
            .albums()
            .list_counts_for_artists(&[artist])
            .await
            .expect("counts"),
        "an album with a file is held whether it is monitored or not, and complete with every one",
    );
}

#[tokio::test]
async fn shelf_totals_count_the_artists_and_albums_with_a_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let create = async |mb, name| {
        storage
            .artists()
            .create(&new_artist(mb, name, root, quality, metadata))
            .await
            .expect("artist")
            .id
    };
    let holding = create(ARTIST_MB, "Holding").await;
    let listed = create(TRACK_MB, "Listed").await;
    for (artist, mb, title, filed) in [
        (holding, ALBUM_MB, "Whole", 2),
        (holding, ALBUM_MB_2, "Part", 1),
        (listed, ALBUM_MB_3, "Nothing", 0),
    ] {
        seed_album_shaped(&storage, artist, mb, title, Some(at(1_000)), true, 2, filed).await;
    }

    assert_eq!(
        ShelfTotals {
            artists: 1,
            albums: 2,
        },
        storage.albums().shelf_totals().await.expect("totals"),
    );
}

struct StudioCase {
    title: &'static str,
    release_type: ReleaseType,
    tracks: u16,
    filed: u16,
    // The numbers of the tracks off the standard edition.
    optional: &'static [usize],
    monitored: bool,
}

impl StudioCase {
    const fn album(title: &'static str, tracks: u16, filed: u16) -> Self {
        Self {
            title,
            release_type: ReleaseType::Album,
            tracks,
            filed,
            optional: &[],
            monitored: false,
        }
    }

    async fn store(&self, storage: &Storage, artist: i64, mb: &str) {
        let (album, tracks) = album_with_tracks(storage, artist, mb, self.tracks).await;
        storage
            .albums()
            .update(
                album,
                &AlbumUpdate {
                    title: Some(self.title.to_owned()),
                    release_type: Some(self.release_type),
                    monitored: Some(self.monitored),
                },
            )
            .await
            .expect("shape the album");
        let marks: Vec<i64> = self
            .optional
            .iter()
            .map(|number| tracks[number - 1])
            .collect();
        storage
            .tracks()
            .mark_edition_extras(album, &marks, at(5))
            .await
            .expect("mark the optional tracks");
        for track in tracks.iter().take(usize::from(self.filed)) {
            storage
                .track_files()
                .insert(&new_track_file(*track, &format!("/music/{track}.flac")))
                .await
                .expect("a file");
        }
    }
}

#[tokio::test]
async fn studio_albums_lacking_counts_what_monitoring_them_changes() {
    const LEFT_OUT: &str = "Left out of the artist page";
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, ARTIST_MB, "Brian Eno").await;
    let other = add_artist(&storage, fixtures, TRACK_MB, "Another").await;
    let cases = [
        StudioCase::album("No track list", 0, 0),
        StudioCase::album("Nothing held", 2, 0),
        StudioCase::album("Partly held", 2, 1),
        StudioCase::album("Complete", 2, 2),
        StudioCase {
            optional: &[2],
            ..StudioCase::album("Lacking a bonus track alone", 2, 1)
        },
        StudioCase {
            optional: &[1, 2, 3],
            ..StudioCase::album("Every track optional", 3, 1)
        },
        StudioCase::album(LEFT_OUT, 2, 0),
        StudioCase {
            monitored: true,
            ..StudioCase::album("Monitored", 2, 0)
        },
        StudioCase {
            release_type: ReleaseType::Ep,
            ..StudioCase::album("An EP", 2, 0)
        },
        StudioCase {
            release_type: ReleaseType::Live,
            ..StudioCase::album("A live record", 2, 0)
        },
    ];
    let mut listed = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let mb = format!("a1b2c3d4-0000-4000-8000-{index:012}");
        case.store(&storage, artist, &mb).await;
        if case.title != LEFT_OUT {
            listed.push(mbid(&mb));
        }
    }
    storage
        .albums()
        .note_discography(artist, &listed)
        .await
        .expect("note the discography");
    let (others, _) = album_with_tracks(&storage, other, ALBUM_MB_2, 1).await;
    storage
        .albums()
        .set_monitored(others, false)
        .await
        .expect("the other artist's album, not monitored");

    let lacking = storage.albums().studio_albums_lacking(artist).await;
    let monitored = storage.albums().monitor_studio_albums(artist, 3).await;
    let left = storage.albums().studio_albums_lacking(artist).await;

    assert_eq!(
        (
            3,
            StudioMonitoring::Monitored,
            0,
            BTreeSet::from(
                ["Monitored", "No track list", "Nothing held", "Partly held"].map(str::to_owned)
            ),
        ),
        (
            lacking.expect("the count"),
            monitored.expect("the albums monitored"),
            left.expect("the count again"),
            monitored_titles(&storage).await,
        ),
        "the write monitors exactly the counted albums: never one held in full but for optional \
         tracks, an EP, a live record, one the artist page leaves out or another artist's",
    );
}

async fn monitored_titles(storage: &Storage) -> BTreeSet<String> {
    storage
        .albums()
        .monitored()
        .await
        .expect("monitored albums")
        .into_iter()
        .map(|album| album.title)
        .collect()
}

async fn artist_lacking_three_studio_albums(storage: &Storage) -> i64 {
    let artist = seed_artist(storage, ARTIST_MB, "Brian Eno").await;
    for (index, title) in ["Another Green World", "Discreet Music", "Nerve Net"]
        .into_iter()
        .enumerate()
    {
        StudioCase::album(title, 2, 0)
            .store(
                storage,
                artist,
                &format!("a1b2c3d4-0000-4000-8000-{index:012}"),
            )
            .await;
    }
    artist
}

#[tokio::test]
async fn an_album_stored_as_left_out_is_no_studio_album_until_the_discography_lists_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Brian Eno").await;
    let albums = storage.albums();
    albums
        .create_left_out(&NewAlbum {
            mb_id: Some(mbid(ALBUM_MB)),
            ..monitored_album(artist, "Live in Praha", false)
        })
        .await
        .expect("the album");

    let stored = albums.studio_albums_lacking(artist).await;
    albums
        .note_discography(artist, &[mbid(ALBUM_MB)])
        .await
        .expect("a re-check finding the album listed");
    let listed = albums.studio_albums_lacking(artist).await;

    assert_eq!(
        (0, 1),
        (
            stored.expect("the count"),
            listed.expect("the count once listed")
        ),
        "the mark holds from the insert until a re-check lists the album",
    );
}

#[tokio::test]
async fn studio_albums_are_monitored_only_under_the_number_the_artist_lacks() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = artist_lacking_three_studio_albums(&storage).await;

    for named in [0, 2, 4, u64::MAX] {
        assert_eq!(
            (
                StudioMonitoring::CountChanged { lacking: 3 },
                BTreeSet::new()
            ),
            (
                storage
                    .albums()
                    .monitor_studio_albums(artist, named)
                    .await
                    .expect("a wrong number is no error"),
                monitored_titles(&storage).await,
            ),
            "asked for {named} of 3, nothing is monitored and the answer says how many there are",
        );
    }
}

#[tokio::test]
async fn of_two_requests_for_the_same_studio_albums_only_one_monitors_them() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = artist_lacking_three_studio_albums(&storage).await;
    let albums = storage.albums();

    let (first, second) = tokio::join!(
        albums.monitor_studio_albums(artist, 3),
        albums.monitor_studio_albums(artist, 3),
    );

    let mut answers = [
        first.expect("the first write"),
        second.expect("the second write"),
    ];
    answers.sort_by_key(|answer| *answer != StudioMonitoring::Monitored);
    assert_eq!(
        [
            StudioMonitoring::Monitored,
            StudioMonitoring::CountChanged { lacking: 0 },
        ],
        answers,
        "the second finds none of its three left",
    );
}

#[tokio::test]
async fn album_list_track_facets_totals_have_per_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Facets").await;
    let full = seed_album(&storage, artist, ALBUM_MB, "Full").await;
    let partial = seed_album(&storage, artist, TRACK_MB, "Partial").await;
    let zero_files = seed_album(&storage, artist, ALBUM_MB_2, "ZeroFiles").await;
    let track_less = seed_album(&storage, artist, ALBUM_MB_3, "TrackLess").await;

    let tracks = storage.tracks();
    let files = storage.track_files();

    // Full: two tracks, both backed by a file. One track carries a second file,
    // which must NOT inflate the counts (have counts tracks, not files).
    let f1 = tracks
        .create(&new_track(full, None, 1, 1, "f1"))
        .await
        .expect("track")
        .id;
    let f2 = tracks
        .create(&new_track(full, None, 1, 2, "f2"))
        .await
        .expect("track")
        .id;
    files
        .insert(&new_track_file(f1, "/data/music/full-1.flac"))
        .await
        .expect("file");
    files
        .insert(&new_track_file(f1, "/data/music/full-1-upgrade.flac"))
        .await
        .expect("file");
    files
        .insert(&new_track_file(f2, "/data/music/full-2.flac"))
        .await
        .expect("file");

    // Partial: two tracks, only one backed by a file.
    let p1 = tracks
        .create(&new_track(partial, None, 1, 1, "p1"))
        .await
        .expect("track")
        .id;
    tracks
        .create(&new_track(partial, None, 1, 2, "p2"))
        .await
        .expect("track");
    files
        .insert(&new_track_file(p1, "/data/music/partial-1.flac"))
        .await
        .expect("file");

    // Zero files: one track, no file.
    tracks
        .create(&new_track(zero_files, None, 1, 1, "z1"))
        .await
        .expect("track");

    let facets = storage
        .albums()
        .list_track_facets_for_albums(&[full, partial, zero_files, track_less, 9_999])
        .await
        .expect("list_track_facets_for_albums");

    assert_eq!(
        Some(&AlbumTrackFacets {
            total: 2,
            have: 2,
            missing: 0,
        }),
        facets.get(&full),
        "both tracks have a file; a track's second file does not inflate have/total",
    );
    assert_eq!(
        Some(&AlbumTrackFacets {
            total: 2,
            have: 1,
            missing: 1,
        }),
        facets.get(&partial),
    );
    assert_eq!(
        Some(&AlbumTrackFacets {
            total: 1,
            have: 0,
            missing: 1,
        }),
        facets.get(&zero_files),
    );
    assert!(
        !facets.contains_key(&track_less),
        "an album with no tracks has no facet row",
    );
    assert!(
        !facets.contains_key(&9_999),
        "an unknown album has no facet row",
    );
    assert_eq!(3, facets.len());
}

#[tokio::test]
async fn album_list_track_facets_empty_input_returns_empty_map() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let facets = storage
        .albums()
        .list_track_facets_for_albums(&[])
        .await
        .expect("list_track_facets_for_albums");
    assert!(facets.is_empty());
}

#[tokio::test]
async fn album_list_file_aggregates_rolls_count_size_latest_and_dominant() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Aggregates").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "Mixed").await;
    let empty = seed_album(&storage, artist, ALBUM_MB_2, "Empty").await;

    let tracks = storage.tracks();
    let files = storage.track_files();
    let t1 = tracks
        .create(&new_track(album, None, 1, 1, "t1"))
        .await
        .expect("track")
        .id;
    let t2 = tracks
        .create(&new_track(album, None, 1, 2, "t2"))
        .await
        .expect("track")
        .id;
    let t3 = tracks
        .create(&new_track(album, None, 1, 3, "t3"))
        .await
        .expect("track")
        .id;
    // Two Flac files, one Mp3_320, and one unclassified (NULL quality). Flac is
    // the dominant tier (2 files); the NULL file counts toward size/count but
    // casts no dominance vote.
    files
        .insert(&new_track_file_at(
            t1,
            "/m/1.flac",
            Some(QualityTier::Flac),
            100,
            3_000,
        ))
        .await
        .expect("f1");
    files
        .insert(&new_track_file_at(
            t1,
            "/m/1b.flac",
            Some(QualityTier::Flac),
            200,
            3_100,
        ))
        .await
        .expect("f2");
    files
        .insert(&new_track_file_at(
            t2,
            "/m/2.mp3",
            Some(QualityTier::Mp3_320),
            50,
            3_050,
        ))
        .await
        .expect("f3");
    files
        .insert(&new_track_file_at(t3, "/m/3.bin", None, 25, 3_200))
        .await
        .expect("f4");

    let aggregates = storage
        .albums()
        .list_file_aggregates_for_albums(&[album, empty, 9_999])
        .await
        .expect("list_file_aggregates_for_albums");

    let agg = aggregates.get(&album).expect("album has an aggregate");
    assert_eq!(4, agg.track_file_count, "every file counts");
    assert_eq!(375, agg.total_size_bytes, "100 + 200 + 50 + 25");
    assert_eq!(Some(at(3_200)), agg.latest_imported_at, "the newest import");
    assert_eq!(
        Some(QualityTier::Flac),
        agg.dominant_quality,
        "Flac carries two files; the others one each",
    );
    assert!(
        !aggregates.contains_key(&empty),
        "an album with no files has no aggregate row",
    );
    assert!(
        !aggregates.contains_key(&9_999),
        "an unknown album has no aggregate row",
    );
    assert_eq!(1, aggregates.len());
}

#[tokio::test]
async fn album_list_file_aggregates_breaks_a_dominance_tie_by_higher_ord() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Tie").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "Tied").await;
    let tracks = storage.tracks();
    let files = storage.track_files();
    let t1 = tracks
        .create(&new_track(album, None, 1, 1, "t1"))
        .await
        .expect("track")
        .id;
    let t2 = tracks
        .create(&new_track(album, None, 1, 2, "t2"))
        .await
        .expect("track")
        .id;
    // One Flac, one Mp3_320 — a 1-1 frequency tie. The rule breaks it toward the
    // higher-ranked tier by `QualityTier`'s derived `Ord`; the audio tiers are
    // declared `Flac` before `Mp3_320`, so `Mp3_320` outranks `Flac` and wins.
    files
        .insert(&new_track_file_at(
            t1,
            "/t/1.flac",
            Some(QualityTier::Flac),
            10,
            3_000,
        ))
        .await
        .expect("f1");
    files
        .insert(&new_track_file_at(
            t2,
            "/t/2.mp3",
            Some(QualityTier::Mp3_320),
            10,
            3_000,
        ))
        .await
        .expect("f2");
    let aggregates = storage
        .albums()
        .list_file_aggregates_for_albums(&[album])
        .await
        .expect("list_file_aggregates_for_albums");
    assert_eq!(
        Some(QualityTier::Mp3_320),
        aggregates.get(&album).expect("aggregate").dominant_quality,
        "a frequency tie resolves to the higher-Ord tier deterministically",
    );
}

#[tokio::test]
async fn album_list_file_aggregates_all_unclassified_reports_no_dominant() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Unclassified").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "Raw").await;
    let track = storage
        .tracks()
        .create(&new_track(album, None, 1, 1, "t1"))
        .await
        .expect("track")
        .id;
    storage
        .track_files()
        .insert(&new_track_file_at(track, "/u/1.bin", None, 5, 3_000))
        .await
        .expect("file");
    let aggregates = storage
        .albums()
        .list_file_aggregates_for_albums(&[album])
        .await
        .expect("list_file_aggregates_for_albums");
    let agg = aggregates.get(&album).expect("aggregate");
    assert_eq!(1, agg.track_file_count);
    assert_eq!(None, agg.dominant_quality, "no file is classified");
}

#[tokio::test]
async fn album_list_file_aggregates_empty_input_returns_empty_map() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let aggregates = storage
        .albums()
        .list_file_aggregates_for_albums(&[])
        .await
        .expect("list_file_aggregates_for_albums");
    assert!(aggregates.is_empty());
}

#[tokio::test]
async fn an_album_holds_files_and_misses_a_wanted_track_whichever_tracks_hold_them() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Partly").await;
    let mut albums = Vec::new();
    for (case, (mb, held, optional)) in (0..).zip([
        (
            "a1b2c3d4-0000-4000-8000-000000000001",
            &[1_usize][..],
            &[][..],
        ),
        ("a1b2c3d4-0000-4000-8000-000000000002", &[2], &[2]),
        ("a1b2c3d4-0000-4000-8000-000000000003", &[1], &[2]),
        ("a1b2c3d4-0000-4000-8000-000000000004", &[1, 2], &[]),
        ("a1b2c3d4-0000-4000-8000-000000000005", &[], &[]),
    ]) {
        let (album, tracks) = album_with_tracks(&storage, artist, mb, 2).await;
        let marks: Vec<i64> = optional
            .iter()
            .map(|number: &usize| tracks[number - 1])
            .collect();
        storage
            .tracks()
            .mark_edition_extras(album, &marks, at(5))
            .await
            .expect("mark the optional tracks");
        for number in held {
            let path = format!("/music/{case}/{number}.flac");
            storage
                .track_files()
                .insert(&new_track_file(tracks[number - 1], &path))
                .await
                .expect("a file");
        }
        albums.push(album);
    }

    assert_eq!(
        vec![albums[0], albums[1]],
        storage
            .albums()
            .holding_files_missing_wanted()
            .await
            .expect("albums"),
        "a file on an optional track counts and an optional track without one does not; a full \
         album and one holding nothing are left out",
    );
    assert_eq!(
        albums[..4],
        storage.albums().holding_files().await.expect("albums"),
        "every album holding a file, on any track",
    );
}

#[tokio::test]
async fn the_albums_holding_files_are_listed_by_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let earlier = add_artist(&storage, fixtures, ARTIST_MB, "Earlier").await;
    let later = add_artist(&storage, fixtures, ALBUM_MB, "Later").await;
    let mut listed = Vec::new();
    for (artist, mb) in [(later, ALBUM_MB_2), (earlier, ALBUM_MB_3)] {
        let (album, tracks) = album_with_tracks(&storage, artist, mb, 1).await;
        storage
            .track_files()
            .insert(&new_track_file(tracks[0], &format!("/music/{album}.flac")))
            .await
            .expect("a file");
        listed.push(album);
    }
    listed.reverse();

    assert_eq!(
        listed,
        storage.albums().holding_files().await.expect("albums"),
    );
}

// allow-reason: a test-fixture builder taking one album's shape inline; grouping the four shape fields into a struct only relocates the arity to the single call site.
#[allow(clippy::too_many_arguments)]
async fn seed_album_shaped(
    storage: &Storage,
    artist_id: i64,
    mb: &str,
    title: &str,
    released_at: Option<Timestamp>,
    monitored: bool,
    track_count: u16,
    filed_track_count: u16,
) -> i64 {
    let album_id = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: Some(mbid(mb)),
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at,
            monitored,
        })
        .await
        .expect("create shaped album")
        .id;
    for n in 0..track_count {
        let track = storage
            .tracks()
            .create(&new_track(
                album_id,
                None,
                1,
                n + 1,
                &format!("{title} {n}"),
            ))
            .await
            .expect("create track");
        if n < filed_track_count {
            storage
                .track_files()
                .insert(&new_track_file(
                    track.id,
                    &format!("/data/music/{title}-{n}.flac"),
                ))
                .await
                .expect("insert track file");
        }
    }
    album_id
}

#[tokio::test]
async fn wanted_without_file_lists_only_wanted_tracks_holding_no_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    let tracks = storage.tracks();
    tracks
        .mark_edition_extras(album.album_id, &[album.extra, album.rewanted], at(10))
        .await
        .expect("mark");
    tracks
        .set_edition_extra(
            album.album_id,
            album.rewanted,
            cider_core::EditionExtra::Wanted,
        )
        .await
        .expect("re-want");

    let without_file: Vec<i64> = tracks
        .wanted_without_file(album.album_id)
        .await
        .expect("wanted tracks without a file")
        .into_iter()
        .map(|track| track.id)
        .collect();

    assert_eq!(
        vec![album.wanted, album.rewanted],
        without_file,
        "the filed track and the optional one are left out, the rest keep track order",
    );
}

#[tokio::test]
async fn album_file_counts_count_the_wanted_and_optional_tracks_holding_no_file() {
    #[derive(Debug, PartialEq, Eq)]
    struct CountReads {
        total: usize,
        has_wanted_tracks: bool,
        all_wanted_filed: bool,
        optional_missing: u32,
    }

    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    let artist_id = storage
        .albums()
        .by_id(album.album_id)
        .await
        .expect("album")
        .expect("album exists")
        .artist_id;
    let empty = seed_album(
        &storage,
        artist_id,
        "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
        "Track-less",
    )
    .await;
    let tracks = storage.tracks();
    tracks
        .mark_edition_extras(album.album_id, &[album.extra], at(10))
        .await
        .expect("mark");

    let reads = |counts: AlbumFileCounts| CountReads {
        total: counts.total,
        has_wanted_tracks: counts.has_wanted_tracks(),
        all_wanted_filed: counts.all_wanted_filed(),
        optional_missing: counts.optional_missing,
    };
    let counts = (
        reads(
            tracks
                .album_file_counts(album.album_id)
                .await
                .expect("counts"),
        ),
        reads(tracks.album_file_counts(empty).await.expect("empty counts")),
    );

    assert_eq!(
        (
            CountReads {
                total: 4,
                has_wanted_tracks: true,
                all_wanted_filed: false,
                optional_missing: 1,
            },
            CountReads {
                total: 0,
                has_wanted_tracks: false,
                all_wanted_filed: true,
                optional_missing: 0,
            },
        ),
        counts,
        "the filed track counts toward the wanted tracks only, the optional one toward \
         the optional missing only, and an album with no tracks counts nothing",
    );
}

#[tokio::test]
async fn an_optional_track_counts_neither_toward_the_wanted_tracks_nor_the_album_facets() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    let tracks = storage.tracks();
    tracks
        .mark_edition_extras(album.album_id, &[album.extra, album.rewanted], at(10))
        .await
        .expect("mark");
    tracks
        .set_edition_extra(
            album.album_id,
            album.rewanted,
            cider_core::EditionExtra::Wanted,
        )
        .await
        .expect("re-want");

    let wanted: Vec<i64> = tracks
        .wanted_by_album(album.album_id)
        .await
        .expect("wanted tracks")
        .into_iter()
        .map(|track| track.id)
        .collect();
    let facets = storage
        .albums()
        .list_track_facets_for_albums(&[album.album_id])
        .await
        .expect("facets");

    assert_eq!(
        (
            vec![album.filed, album.wanted, album.rewanted],
            Some(&AlbumTrackFacets {
                total: 3,
                have: 1,
                missing: 2,
            }),
        ),
        (wanted, facets.get(&album.album_id)),
        "the optional track drops out of the wanted tracks and the facets; the one the \
         operator wanted again counts",
    );
}

async fn facets_of(storage: &Storage, album_id: i64) -> Option<AlbumTrackFacets> {
    storage
        .albums()
        .list_track_facets_for_albums(&[album_id])
        .await
        .expect("facets")
        .get(&album_id)
        .copied()
}

#[tokio::test]
async fn track_facets_count_the_tracks_that_make_an_album_wanted_as_missing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    storage
        .tracks()
        .mark_edition_extras(album.album_id, &[album.extra], at(10))
        .await
        .expect("mark");
    storage
        .track_files()
        .insert(&new_track_file(album.extra, "/data/music/ok/03.flac"))
        .await
        .expect("file");

    assert_eq!(
        Some(AlbumTrackFacets {
            total: 3,
            have: 1,
            missing: 2,
        }),
        facets_of(&storage, album.album_id).await,
        "an optional track counts in nothing, its file included, while another track is standard",
    );
}

#[tokio::test]
async fn an_album_whose_every_track_is_optional_counts_them_all_and_misses_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Extras").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 3).await;
    storage
        .tracks()
        .mark_edition_extras(album, &tracks, at(10))
        .await
        .expect("mark");
    let nothing_held = facets_of(&storage, album).await;
    storage
        .track_files()
        .insert(&new_track_file(tracks[0], "/data/music/extras/01.flac"))
        .await
        .expect("file");

    assert_eq!(
        (
            Some(AlbumTrackFacets {
                total: 3,
                have: 0,
                missing: 0,
            }),
            Some(AlbumTrackFacets {
                total: 3,
                have: 1,
                missing: 0,
            }),
        ),
        (nothing_held, facets_of(&storage, album).await),
    );
}

#[tokio::test]
async fn item_fill_candidates_miss_a_wanted_file_and_hold_one_or_want_one_track() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let artist = storage
        .albums()
        .by_id(album.id)
        .await
        .expect("the album reads")
        .expect("the album exists")
        .artist_id;
    let one_song = seed_album(&storage, artist, SECOND_ALBUM_MB, "Kid A").await;
    storage
        .tracks()
        .create(&new_track(one_song, None, 1, 1, "Idioteque"))
        .await
        .expect("the one-song album's track");
    let two_songs = seed_album(&storage, artist, ALBUM_MB_2, "Amnesiac").await;
    for (number, title) in [(1, "Pyramid Song"), (2, "Knives Out")] {
        storage
            .tracks()
            .create(&new_track(two_songs, None, 1, number, title))
            .await
            .expect("the two-song album's track");
    }
    let one_wanted = populated(&storage, artist, ALBUM_MB_3, "In Rainbows", "Nude").await;
    let held_optional = populated(&storage, artist, ALBUM_MB_4, "Pablo Honey", "Creep").await;
    let creep = storage
        .tracks()
        .by_album(held_optional)
        .await
        .expect("the tracks read")[0]
        .id;
    storage
        .track_files()
        .insert(&new_track_file(
            creep,
            "/data/music/Radiohead/01 Creep.flac",
        ))
        .await
        .expect("Creep's file");
    let albums = [album.id, one_song, two_songs, one_wanted, held_optional];

    let monitored = storage
        .albums()
        .item_fill_candidates()
        .await
        .expect("the candidates read");
    for id in albums {
        storage
            .albums()
            .set_monitored(id, false)
            .await
            .expect("the album is unmonitored");
    }

    assert_eq!(
        (vec![album.id, one_song, one_wanted], Vec::<i64>::new()),
        (
            monitored,
            storage
                .albums()
                .item_fill_candidates()
                .await
                .expect("the candidates read again"),
        ),
        "a monitored album missing a wanted track's file that holds a file or wants that \
         track alone, never one wanting two tracks with no file, nor one missing only an \
         optional track",
    );
}

// An album of `wanted` and an optional Bonus, neither holding a file.
async fn populated(storage: &Storage, artist_id: i64, mb: &str, title: &str, wanted: &str) -> i64 {
    let id = seed_album(storage, artist_id, mb, title).await;
    storage
        .tracks()
        .populate_edition(
            id,
            &AlbumEdition::Standard,
            &[edition_at(1, wanted, false), edition_at(2, "Bonus", true)],
            at(1_000),
        )
        .await
        .expect("the album is populated");
    id
}
