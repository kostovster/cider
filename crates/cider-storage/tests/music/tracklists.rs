use cider_core::{Album, AlbumEdition, EditionExtra, GrabStatus, GrabTargetKind};
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{
    AlbumFill, EditionTrack, FileAdoption, GrabRecord, NewAlbum, NewGrab, PlannedTrack,
    SourceTrack, Storage,
};
use std::collections::HashMap;

use crate::common::{
    ALBUM_MB, ALBUM_MB_2, ALBUM_MB_3, ARTIST_MB, MATCHER, RECORDING_2, REWRITE_RELEASE,
    SECOND_ALBUM_MB, TRACK_MB, album_target, judged_grab, link_to_a_landed_grab, listed_album,
    matcher_entry, mbid, new_album, new_track, new_track_file, refresh_candidate_ids, seed_album,
    seed_artist, seed_edition_album, seed_two_albums, store_file, swap_rewrite,
};

#[tokio::test]
async fn album_edition_judged_at_answers_for_the_albums_the_track_refresh_compared() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Edition").await;
    let judged = seed_album(&storage, artist, ALBUM_MB, "Judged").await;
    let unjudged = seed_album(&storage, artist, ALBUM_MB_2, "Unjudged").await;
    storage
        .tracks()
        .mark_edition_extras(judged, &[], at(700))
        .await
        .expect("compare the album with its standard edition");

    let stamps = (
        storage
            .albums()
            .edition_judged_at(&[judged, unjudged, 9_999])
            .await
            .expect("edition stamps"),
        storage
            .albums()
            .edition_judged_at(&[])
            .await
            .expect("no ids"),
    );

    assert_eq!(
        (HashMap::from([(judged, at(700))]), HashMap::new()),
        stamps,
        "only a compared album has a stamp; an unjudged or unknown album has no entry",
    );
}

fn edition_track(disc_number: u16, track_number: u16, optional: bool) -> EditionTrack {
    EditionTrack {
        mb_id: None,
        disc_number,
        track_number,
        title: format!("Track {disc_number}-{track_number}"),
        duration_ms: None,
        artist_credit: None,
        optional,
    }
}

#[tokio::test]
async fn populate_edition_fills_a_track_less_album_and_records_its_release() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Edition").await;
    let deluxe = seed_album(&storage, artist, ALBUM_MB, "Deluxe").await;
    let standard = seed_album(&storage, artist, ALBUM_MB_2, "Standard").await;
    let release = mbid("24036e7c-ef22-40db-a688-d30f2b9f4b44");

    let populated = (
        storage
            .tracks()
            .populate_edition(
                deluxe,
                &AlbumEdition::Release(release.clone()),
                &[edition_track(1, 1, false), edition_track(2, 1, true)],
                at(800),
            )
            .await
            .expect("populate the deluxe album"),
        storage
            .tracks()
            .populate_edition(
                standard,
                &AlbumEdition::Standard,
                &[edition_track(1, 1, false)],
                at(800),
            )
            .await
            .expect("populate the standard album"),
    );
    let tracks = storage.tracks().by_album(deluxe).await.expect("tracks");
    let marks = storage
        .tracks()
        .edition_extras(deluxe)
        .await
        .expect("marks");

    assert_eq!(
        (
            (true, true),
            vec![(1, 1, None), (2, 1, Some(EditionExtra::Optional))],
            (
                Some(AlbumEdition::Release(release)),
                Some(AlbumEdition::Standard),
                None,
            ),
            HashMap::from([(deluxe, at(800)), (standard, at(800))]),
            Vec::<Album>::new(),
        ),
        (
            populated,
            tracks
                .iter()
                .map(|track| {
                    (
                        track.disc_number,
                        track.track_number,
                        marks.get(&track.id).copied(),
                    )
                })
                .collect::<Vec<_>>(),
            (
                storage.albums().edition(deluxe).await.expect("edition"),
                storage.albums().edition(standard).await.expect("edition"),
                storage.albums().edition(9_999).await.expect("edition"),
            ),
            storage
                .albums()
                .edition_judged_at(&[deluxe, standard])
                .await
                .expect("edition stamps"),
            storage
                .albums()
                .track_refresh_candidates(artist)
                .await
                .expect("refresh candidates"),
        ),
        "the deluxe album holds both tracks, its bonus disc optional, and records its \
         release; the standard one records none; both are stamped refreshed and judged",
    );
}

#[tokio::test]
async fn populate_edition_writes_nothing_on_an_album_that_holds_a_track() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Edition").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "Held").await;
    storage
        .tracks()
        .create(&new_track(album, None, 1, 1, "Track 1-1"))
        .await
        .expect("the album holds a track");

    let populated = storage
        .tracks()
        .populate_edition(
            album,
            &AlbumEdition::Release(mbid("24036e7c-ef22-40db-a688-d30f2b9f4b44")),
            &[edition_track(1, 2, true)],
            at(800),
        )
        .await
        .expect("the populate runs");

    assert_eq!(
        (false, 1, Some(AlbumEdition::Standard), HashMap::new()),
        (
            populated,
            storage
                .tracks()
                .by_album(album)
                .await
                .expect("tracks")
                .len(),
            storage.albums().edition(album).await.expect("edition"),
            storage
                .albums()
                .edition_judged_at(&[album])
                .await
                .expect("edition stamps"),
        ),
        "an album that already holds a track keeps it alone, on its standard edition, unstamped",
    );
}

fn adoption(file_id: i64, from_track_id: i64, folder: &str, source: SourceTrack) -> FileAdoption {
    FileAdoption {
        file_id,
        from_track_id,
        folder: folder.to_owned(),
        source,
    }
}

fn planned(album_id: i64, number: u16, title: &str, adopt: Option<FileAdoption>) -> PlannedTrack {
    PlannedTrack {
        track: new_track(album_id, Some(RECORDING_2), 1, number, title),
        artist_credit: None,
        adopt,
    }
}

// `(disc, number, title)` of every track on `album_id`, in slot order.
async fn slots(storage: &Storage, album_id: i64) -> Vec<(u16, u16, String)> {
    storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("album tracks")
        .into_iter()
        .map(|track| (track.disc_number, track.track_number, track.title))
        .collect()
}

async fn owner_of(storage: &Storage, file_id: i64) -> i64 {
    storage
        .track_files()
        .by_id(file_id)
        .await
        .expect("file lookup")
        .expect("the file exists")
        .track_id
}

// `(id, track_id, grab_id, imported_at)` of every track file, by id, read from the table itself.
async fn track_file_grab_links(storage: &Storage) -> Vec<(i64, i64, Option<i64>, i64)> {
    sqlx::query_as("SELECT id, track_id, grab_id, imported_at FROM track_files ORDER BY id")
        .fetch_all(storage.pool().read())
        .await
        .expect("track file grab links")
}

#[tokio::test]
async fn track_fill_album_inserts_only_into_free_slots_and_stamps_the_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let album_id = seed_album(&storage, artist_id, ALBUM_MB, "OK Computer").await;
    storage
        .tracks()
        .create(&new_track(album_id, Some(TRACK_MB), 1, 1, "Airbag"))
        .await
        .expect("the taken slot");

    let fill = storage
        .tracks()
        .fill_album(
            album_id,
            &[
                planned(album_id, 1, "Not Airbag", None),
                planned(album_id, 2, "Paranoid Android", None),
            ],
            at(5_000),
        )
        .await
        .expect("fill");

    assert_eq!(
        (
            AlbumFill {
                inserted: 1,
                relinked: 0,
            },
            vec![
                (1, 1, "Airbag".to_owned()),
                (1, 2, "Paranoid Android".to_owned()),
            ],
            Vec::<i64>::new(),
        ),
        (
            fill,
            slots(&storage, album_id).await,
            refresh_candidate_ids(&storage, artist_id).await,
        ),
        "only the free slot is filled, the taken one keeps its track, and the album is \
         stamped out of the refresh candidates",
    );
}

#[tokio::test]
async fn track_fill_album_moves_a_file_only_while_its_source_keeps_another() {
    const FOLDER: &str = "/data/music/Airbag EP";

    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let doubled = storage
        .tracks()
        .create(&new_track(albums.second, Some(RECORDING_2), 1, 1, "Lucky"))
        .await
        .expect("a track with two files")
        .id;
    let first_file = store_file(&storage, doubled, &format!("{FOLDER}/1-01 Lucky.flac")).await;
    let second_file = store_file(&storage, doubled, &format!("{FOLDER}/2-01 Lucky.flac")).await;

    let fill = storage
        .tracks()
        .fill_album(
            albums.second,
            &[
                planned(
                    albums.second,
                    2,
                    "Lucky (Unmixed)",
                    Some(adoption(
                        first_file,
                        doubled,
                        FOLDER,
                        SourceTrack::KeepsAFile,
                    )),
                ),
                planned(
                    albums.second,
                    3,
                    "Lucky (Again)",
                    Some(adoption(
                        second_file,
                        doubled,
                        FOLDER,
                        SourceTrack::KeepsAFile,
                    )),
                ),
            ],
            at(5_000),
        )
        .await
        .expect("fill");
    let new_slot = storage
        .tracks()
        .by_album(albums.second)
        .await
        .expect("slot lookup")
        .into_iter()
        .find(|track| (track.disc_number, track.track_number) == (1, 2))
        .expect("the filled slot")
        .id;

    assert_eq!(
        (
            AlbumFill {
                inserted: 2,
                relinked: 1,
            },
            new_slot,
            doubled,
        ),
        (
            fill,
            owner_of(&storage, first_file).await,
            owner_of(&storage, second_file).await,
        ),
        "a move that must keep a file on its source takes one of two files and refuses \
         the last",
    );
}

#[tokio::test]
async fn track_fill_album_may_empty_another_albums_track() {
    const FOLDER: &str = "/data/music/Airbag EP";

    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let lodger = storage
        .tracks()
        .create(&new_track(albums.first, Some(RECORDING_2), 1, 1, "Lucky"))
        .await
        .expect("the other album's track")
        .id;
    let only_file = store_file(&storage, lodger, &format!("{FOLDER}/02 Lucky.flac")).await;

    let fill = storage
        .tracks()
        .fill_album(
            albums.second,
            &[planned(
                albums.second,
                2,
                "Lucky",
                Some(adoption(only_file, lodger, FOLDER, SourceTrack::MayEmpty)),
            )],
            at(5_000),
        )
        .await
        .expect("fill");
    let new_slot = storage
        .tracks()
        .by_album(albums.second)
        .await
        .expect("slot lookup")
        .into_iter()
        .find(|track| (track.disc_number, track.track_number) == (1, 2))
        .expect("the filled slot")
        .id;
    let left_on_lodger = storage
        .track_files()
        .by_track(lodger)
        .await
        .expect("lodger files")
        .len();

    assert_eq!(
        (1, new_slot, 0),
        (
            fill.relinked,
            owner_of(&storage, only_file).await,
            left_on_lodger
        ),
        "a move allowed to empty its source takes the other album's only file",
    );
}

#[tokio::test]
async fn track_fill_album_moves_a_file_with_its_grab_link() {
    // The refill re-points a file row onto the slot it belongs to. The file
    // still came from the release that landed it, so the link moves with it.
    const FOLDER: &str = "/data/music/Airbag EP";

    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let lodger = storage
        .tracks()
        .create(&new_track(albums.first, Some(RECORDING_2), 1, 1, "Lucky"))
        .await
        .expect("the other album's track")
        .id;
    let only_file = store_file(&storage, lodger, &format!("{FOLDER}/02 Lucky.flac")).await;
    let grab_id = link_to_a_landed_grab(&storage, only_file).await;

    storage
        .tracks()
        .fill_album(
            albums.second,
            &[planned(
                albums.second,
                2,
                "Lucky",
                Some(adoption(only_file, lodger, FOLDER, SourceTrack::MayEmpty)),
            )],
            at(5_000),
        )
        .await
        .expect("fill");
    let new_slot = storage
        .tracks()
        .by_album(albums.second)
        .await
        .expect("slot lookup")
        .into_iter()
        .find(|track| (track.disc_number, track.track_number) == (1, 2))
        .expect("the filled slot")
        .id;

    assert_eq!(
        vec![(only_file, new_slot, Some(grab_id), 3_000)],
        track_file_grab_links(&storage).await,
        "a refill move re-points the row to its new track and keeps its grab link and \
         landing time",
    );
}

#[tokio::test]
async fn track_fill_album_leaves_a_file_outside_the_adoption_folder() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let lodger = storage
        .tracks()
        .create(&new_track(albums.first, Some(RECORDING_2), 1, 1, "Lucky"))
        .await
        .expect("the other album's track")
        .id;
    let moved_away = store_file(&storage, lodger, "/data/music/Airbag EP (1)/02 Lucky.flac").await;

    let fill = storage
        .tracks()
        .fill_album(
            albums.second,
            &[planned(
                albums.second,
                2,
                "Lucky",
                Some(adoption(
                    moved_away,
                    lodger,
                    "/data/music/Airbag EP",
                    SourceTrack::MayEmpty,
                )),
            )],
            at(5_000),
        )
        .await
        .expect("fill");

    assert_eq!(
        (
            AlbumFill {
                inserted: 1,
                relinked: 0,
            },
            lodger,
        ),
        (fill, owner_of(&storage, moved_away).await),
        "a file no longer under the planned folder stays where it is, though its slot \
         is filled",
    );
}

#[tokio::test]
async fn track_fill_album_writes_nothing_when_a_write_fails_and_the_retry_completes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let first_album = seed_album(&storage, artist_id, ALBUM_MB, "OK Computer").await;
    let second_album = seed_album(&storage, artist_id, ALBUM_MB_2, "Airbag EP").await;
    let shared = storage
        .tracks()
        .create(&new_track(first_album, Some(RECORDING_2), 1, 1, "Lucky"))
        .await
        .expect("the multi-file track")
        .id;
    storage
        .track_files()
        .insert(&new_track_file(
            shared,
            "/data/music/OK Computer/01 Lucky.flac",
        ))
        .await
        .expect("own file");
    let surplus = storage
        .track_files()
        .insert(&new_track_file(
            shared,
            "/data/music/Airbag EP/02 Lucky.flac",
        ))
        .await
        .expect("surplus file")
        .id;
    let plan = [
        planned(
            second_album,
            2,
            "Lucky",
            Some(adoption(
                surplus,
                shared,
                "/data/music/Airbag EP",
                SourceTrack::KeepsAFile,
            )),
        ),
        planned(second_album, 3, "Subterranean Homesick Alien", None),
    ];
    // The pool enforces nothing that would fail a valid fill, so a trigger
    // aborts the second planned insert (the same fault cider-test-support arms
    // for the crates above storage).
    sqlx::query(
        "CREATE TRIGGER inject_fault_tracks BEFORE INSERT ON tracks \
         WHEN NEW.track_number = 3 BEGIN SELECT RAISE(ABORT, 'injected fault'); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("arm the insert fault");

    let failed = storage
        .tracks()
        .fill_album(second_album, &plan, at(5_000))
        .await;
    let after_failure = (
        slots(&storage, second_album).await,
        owner_of(&storage, surplus).await,
        refresh_candidate_ids(&storage, artist_id).await,
    );
    sqlx::query("DROP TRIGGER inject_fault_tracks")
        .execute(storage.pool().write())
        .await
        .expect("disarm the insert fault");
    let retried = storage
        .tracks()
        .fill_album(second_album, &plan, at(6_000))
        .await
        .expect("the retry fills");

    assert_eq!(
        (
            true,
            (Vec::new(), shared, vec![second_album, first_album]),
            AlbumFill {
                inserted: 2,
                relinked: 1,
            },
            vec![
                (1, 2, "Lucky".to_owned()),
                (1, 3, "Subterranean Homesick Alien".to_owned()),
            ],
        ),
        (
            failed.is_err(),
            after_failure,
            retried,
            slots(&storage, second_album).await,
        ),
        "a failed fill writes no track, moves no file and leaves the album unstamped; \
         the retry then lands all of it",
    );
}

async fn edition_candidate_ids(storage: &Storage, artist_id: i64) -> Vec<i64> {
    storage
        .albums()
        .edition_judge_candidates(artist_id)
        .await
        .expect("edition candidates")
        .into_iter()
        .map(|album| album.id)
        .collect()
}

#[tokio::test]
async fn mark_edition_extras_marks_only_unmarked_file_less_tracks_of_the_album_and_stamps_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    let other_album = seed_album(
        &storage,
        storage
            .albums()
            .by_id(album.album_id)
            .await
            .expect("album")
            .expect("album exists")
            .artist_id,
        ALBUM_MB_2,
        "Kid A",
    )
    .await;
    let other_track = storage
        .tracks()
        .create(&new_track(other_album, None, 1, 1, "Everything"))
        .await
        .expect("track")
        .id;
    let tracks = storage.tracks();
    tracks
        .mark_edition_extras(album.album_id, &[album.rewanted], at(10))
        .await
        .expect("first mark");
    assert!(
        tracks
            .set_edition_extra(
                album.album_id,
                album.rewanted,
                cider_core::EditionExtra::Wanted
            )
            .await
            .expect("re-want"),
        "a marked track takes the operator's choice",
    );

    let marked = tracks
        .mark_edition_extras(
            album.album_id,
            &[album.filed, album.extra, album.rewanted, other_track],
            at(20),
        )
        .await
        .expect("mark");

    assert_eq!(
        (
            vec![album.extra],
            std::collections::HashMap::from([
                (album.extra, cider_core::EditionExtra::Optional),
                (album.rewanted, cider_core::EditionExtra::Wanted),
            ]),
            std::collections::HashMap::new(),
        ),
        (
            marked,
            tracks.edition_extras(album.album_id).await.expect("marks"),
            tracks
                .edition_extras(other_album)
                .await
                .expect("other marks"),
        ),
        "only the unmarked file-less track of the album is marked: never a filed track, \
         never a track the operator wanted again, never another album's track",
    );
}

#[tokio::test]
async fn edition_candidates_are_the_refreshed_monitored_albums_with_tracks_until_judged() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    let artist_id = storage
        .albums()
        .by_id(album.album_id)
        .await
        .expect("album")
        .expect("album exists")
        .artist_id;
    let albums = storage.albums();
    let unrefreshed = seed_album(&storage, artist_id, ALBUM_MB_2, "Unrefreshed").await;
    storage
        .tracks()
        .create(&new_track(unrefreshed, None, 1, 1, "Track"))
        .await
        .expect("track");
    let unmonitored = albums
        .create(&NewAlbum {
            monitored: false,
            ..new_album(artist_id, ALBUM_MB_3, "Unmonitored")
        })
        .await
        .expect("album")
        .id;
    storage
        .tracks()
        .create(&new_track(unmonitored, None, 1, 1, "Track"))
        .await
        .expect("track");
    let track_less = seed_album(
        &storage,
        artist_id,
        "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
        "Track-less",
    )
    .await;
    for id in [album.album_id, unmonitored, track_less] {
        albums
            .mark_tracks_refreshed(id, at(5))
            .await
            .expect("stamp");
    }

    let before = edition_candidate_ids(&storage, artist_id).await;
    storage
        .tracks()
        .mark_edition_extras(album.album_id, &[], at(30))
        .await
        .expect("stamp judged");

    assert_eq!(
        (vec![album.album_id], Vec::<i64>::new()),
        (before, edition_candidate_ids(&storage, artist_id).await),
        "a refreshed, monitored album holding tracks is a candidate until judged; an \
         unrefreshed, unmonitored or track-less one never is",
    );
}

#[tokio::test]
async fn set_edition_extra_never_marks_a_track_on_the_standard_edition() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    let tracks = storage.tracks();
    tracks
        .mark_edition_extras(album.album_id, &[album.extra], at(10))
        .await
        .expect("mark");

    let outcomes = (
        tracks
            .set_edition_extra(
                album.album_id,
                album.wanted,
                cider_core::EditionExtra::Optional,
            )
            .await
            .expect("unmarked track"),
        tracks
            .set_edition_extra(9_999, album.extra, cider_core::EditionExtra::Wanted)
            .await
            .expect("wrong album"),
        tracks
            .set_edition_extra(
                album.album_id,
                album.extra,
                cider_core::EditionExtra::Wanted,
            )
            .await
            .expect("marked track"),
    );

    assert_eq!(
        (
            (false, false, true),
            std::collections::HashMap::from([(album.extra, cider_core::EditionExtra::Wanted)]),
        ),
        (
            outcomes,
            tracks.edition_extras(album.album_id).await.expect("marks")
        ),
        "only a marked track of the named album changes; an unmarked one stays unmarked",
    );
}

async fn blocklist_grab(storage: &Storage, grab: &GrabRecord, kind: cider_storage::BlocklistKind) {
    let written = storage
        .blocklist()
        .insert_for_grab(
            grab,
            "completed download matched no track of its album",
            2_100,
            kind,
        )
        .await
        .expect("the entry is written");
    assert!(written, "the entry names a stored album");
}

async fn judged_release_ids(storage: &Storage, album_id: i64) -> Vec<String> {
    storage
        .grab_history()
        .judged_releases(album_id, MATCHER)
        .await
        .expect("the judged releases read")
        .into_iter()
        .map(|judged| judged.release_id)
        .collect()
}

async fn blocklisted_release_ids(storage: &Storage) -> Vec<String> {
    let mut ids: Vec<String> = storage
        .blocklist()
        .list()
        .await
        .expect("the blocklist reads")
        .into_iter()
        .map(|entry| entry.release_id)
        .collect();
    ids.sort_unstable();
    ids
}

// An album holding Airbag at 1-1, whose copy `rid-refused` the matcher refused
// track by track.
async fn album_with_a_refused_copy(storage: &Storage) -> i64 {
    let artist_id = seed_artist(storage, ARTIST_MB, "Radiohead").await;
    let album_id = seed_album(storage, artist_id, ALBUM_MB, "OK Computer").await;
    storage
        .tracks()
        .create(&new_track(album_id, Some(TRACK_MB), 1, 1, "Airbag"))
        .await
        .expect("the stored track");
    let refused = judged_grab(storage, album_id, "rid-refused", GrabStatus::Failed).await;
    blocklist_grab(storage, &refused, matcher_entry()).await;
    album_id
}

#[tokio::test]
async fn filling_an_albums_tracklist_forgets_the_copies_refused_for_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = album_with_a_refused_copy(&storage).await;

    storage
        .tracks()
        .fill_album(
            album_id,
            &[planned(album_id, 2, "Paranoid Android", None)],
            at(5_000),
        )
        .await
        .expect("the tracklist is filled");

    assert_eq!(
        (Vec::<String>::new(), Vec::<String>::new()),
        (
            judged_release_ids(&storage, album_id).await,
            blocklisted_release_ids(&storage).await,
        ),
        "the album's tracklist changed, so the copy refused for it is neither judged nor \
         blocklisted any more and the search may grab it again",
    );
}

#[tokio::test]
async fn a_fill_that_inserts_no_track_keeps_the_verdicts() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = album_with_a_refused_copy(&storage).await;

    storage
        .tracks()
        .fill_album(album_id, &[planned(album_id, 1, "Airbag", None)], at(5_000))
        .await
        .expect("the fill runs");

    assert_eq!(
        (
            vec!["rid-refused".to_owned()],
            vec!["rid-refused".to_owned()]
        ),
        (
            judged_release_ids(&storage, album_id).await,
            blocklisted_release_ids(&storage).await,
        ),
        "the planned slot was taken, so the tracklist did not change and the refusal stands",
    );
}

#[tokio::test]
async fn populating_an_album_keeps_imported_verdicts_refusals_and_other_entries() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let album_id = seed_album(&storage, artist_id, ALBUM_MB, "OK Computer").await;
    let other_id = seed_album(&storage, artist_id, SECOND_ALBUM_MB, "Kid A").await;
    let refused = judged_grab(&storage, album_id, "rid-refused", GrabStatus::Failed).await;
    blocklist_grab(&storage, &refused, matcher_entry()).await;
    judged_grab(&storage, album_id, "rid-taken", GrabStatus::Imported).await;
    for (release, kind) in [
        ("rid-temporary", cider_storage::BlocklistKind::Temporary),
        ("rid-permanent", cider_storage::BlocklistKind::Permanent),
    ] {
        let failed = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(format!("hash-{release}")),
                media_target: Some(album_target(album_id)),
                status: GrabStatus::Failed,
                ..test_util::new_grab(release, "Radiohead - OK Computer", 2_000)
            })
            .await
            .expect("the failed grab");
        blocklist_grab(&storage, &failed, kind).await;
    }
    let elsewhere = judged_grab(&storage, other_id, "rid-other", GrabStatus::Failed).await;
    blocklist_grab(&storage, &elsewhere, matcher_entry()).await;
    storage
        .grab_refusals()
        .record(&cider_storage::NewGrabRefusal {
            release_id: "rid-declined".to_owned(),
            title: "Radiohead - OK Computer".to_owned(),
            target: Some(album_target(album_id)),
            indexer: None,
            reason: "the soulseek peer did not answer the folder listing".to_owned(),
            refused_at: 2_200,
        })
        .await
        .expect("the copy refused at its grab");

    let populated = storage
        .tracks()
        .populate_edition(
            album_id,
            &AlbumEdition::Standard,
            &[edition_track(1, 1, false)],
            at(5_000),
        )
        .await
        .expect("the album is populated");

    assert_eq!(
        (
            true,
            vec!["rid-taken".to_owned()],
            vec!["rid-other".to_owned()],
            vec![
                "rid-other".to_owned(),
                "rid-permanent".to_owned(),
                "rid-temporary".to_owned(),
            ],
            vec![album_id],
        ),
        (
            populated,
            judged_release_ids(&storage, album_id).await,
            judged_release_ids(&storage, other_id).await,
            blocklisted_release_ids(&storage).await,
            storage
                .grab_refusals()
                .newest_by_target(GrabTargetKind::Album)
                .await
                .expect("the refusals read")
                .iter()
                .map(|refusal| refusal.target.id)
                .collect::<Vec<_>>(),
        ),
        "only the matcher's refusal for this album goes: the copy it imported stays judged, \
         another album keeps its own verdict and entry, the temporary and permanent entries \
         and the copy refused at its grab stay",
    );
}

async fn slots_with_marks(
    storage: &Storage,
    album_id: i64,
) -> Vec<(u16, String, Option<EditionExtra>)> {
    let marks = storage
        .tracks()
        .edition_extras(album_id)
        .await
        .expect("the marks read");
    storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("the tracks read")
        .into_iter()
        .map(|track| {
            (
                track.track_number,
                track.title,
                marks.get(&track.id).copied(),
            )
        })
        .collect()
}

#[tokio::test]
async fn rewriting_an_edition_keeps_each_kept_tracks_row_files_and_history() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let refused = judged_grab(&storage, album.id, "rid-refused", GrabStatus::Failed).await;
    blocklist_grab(&storage, &refused, matcher_entry()).await;

    let rewritten = storage
        .tracks()
        .rewrite_edition(album.id, &swap_rewrite(&album), at(5_000))
        .await
        .expect("the rewrite runs");
    let airbag = storage
        .tracks()
        .by_id(album.airbag)
        .await
        .expect("the track reads")
        .map(|track| (track.track_number, track.title));

    assert_eq!(
        (
            true,
            vec![
                (1, "Bonus".to_owned(), Some(EditionExtra::Wanted)),
                (2, "Lucky".to_owned(), Some(EditionExtra::Optional)),
                (3, "Airbag".to_owned(), None),
            ],
            Some((3, "Airbag".to_owned())),
            (1, 1),
            Some(AlbumEdition::Release(mbid(REWRITE_RELEASE))),
            HashMap::from([(album.id, at(5_000))]),
            (Vec::<String>::new(), Vec::<String>::new()),
        ),
        (
            rewritten,
            slots_with_marks(&storage, album.id).await,
            airbag,
            (
                storage
                    .track_files()
                    .by_track(album.airbag)
                    .await
                    .expect("Airbag's files read")
                    .len(),
                storage
                    .track_history()
                    .by_track(album.airbag)
                    .await
                    .expect("Airbag's history reads")
                    .len(),
            ),
            storage
                .albums()
                .edition(album.id)
                .await
                .expect("the edition reads"),
            storage
                .albums()
                .edition_judged_at(&[album.id])
                .await
                .expect("the stamps read"),
            (
                judged_release_ids(&storage, album.id).await,
                blocklisted_release_ids(&storage).await,
            ),
        ),
        "Airbag keeps its row, file and import at 1-3, the wanted Bonus stays wanted at \
         1-1, Paranoid Android goes, Lucky comes optional, the release is recorded and \
         stamped, and the copy refused for the old tracklist is forgotten",
    );
}

#[tokio::test]
async fn a_rewrite_planned_against_other_tracks_writes_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let before = slots_with_marks(&storage, album.id).await;
    let mut dropping_a_filed_track = swap_rewrite(&album);
    dropping_a_filed_track.kept.remove(0);
    dropping_a_filed_track.dropped.push(album.airbag);
    let mut missing_a_track = swap_rewrite(&album);
    missing_a_track.dropped.clear();

    let rewritten = (
        storage
            .tracks()
            .rewrite_edition(album.id, &dropping_a_filed_track, at(5_000))
            .await
            .expect("the rewrite runs"),
        storage
            .tracks()
            .rewrite_edition(album.id, &missing_a_track, at(5_000))
            .await
            .expect("the rewrite runs"),
    );

    assert_eq!(
        ((false, false), before, Some(AlbumEdition::Standard)),
        (
            rewritten,
            slots_with_marks(&storage, album.id).await,
            storage
                .albums()
                .edition(album.id)
                .await
                .expect("the edition reads"),
        ),
        "a rewrite that would delete a track holding a file, or that does not account for \
         every stored track, leaves the album as it was",
    );
}
