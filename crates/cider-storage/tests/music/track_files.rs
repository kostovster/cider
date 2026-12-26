use cider_core::{GrabStatus, QualityTier, TrackFile, TrackHistoryKind};
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{
    CopySettled, FolderOwnFile, LeftBy, LeftName, NewBlocklistEntry, NewGrab, NewTrackFile,
    NewTrackHistory, OnDelete, Reassignment, RecordedUnder, RecordingFile, Rejection, Replacement,
    SettledUnit, Storage,
};
use std::collections::HashSet;

use crate::common::{
    ALBUM_MB, Listing, RECORDING_2, RECORDING_A, RECORDING_B, SECOND_ALBUM_MB, TRACK_MB, TwoAlbums,
    album_listing, link_to_a_landed_grab, mbid, new_track, new_track_file, new_track_file_at,
    seed_album_for_tracks, seed_track, seed_two_albums, store_file, two_artists,
};

#[tokio::test]
async fn record_landed_rolls_back_every_write_when_one_fails() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let first = seed_track(&storage).await;
    let album_id = storage
        .tracks()
        .by_id(first)
        .await
        .expect("by_id")
        .expect("the track")
        .album_id;
    let second = storage
        .tracks()
        .create(&new_track(album_id, None, 1, 6, "Fitter Happier"))
        .await
        .expect("create track")
        .id;
    storage
        .albums()
        .set_monitored(album_id, false)
        .await
        .expect("unmonitor");
    sqlx::query(
        "CREATE TRIGGER refuse_monitor BEFORE UPDATE OF monitored ON albums
         BEGIN SELECT RAISE(ABORT, 'monitor refused'); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("fail the landing's last write");

    let recorded = storage
        .track_files()
        .record_landed(
            &[
                new_track_file(first, "/data/music/05 Karma Police.flac"),
                new_track_file(second, "/data/music/06 Fitter Happier.flac"),
            ],
            Some(album_id),
        )
        .await;
    let mut left = Vec::new();
    for track_id in [first, second] {
        left.push((
            storage
                .track_files()
                .by_track(track_id)
                .await
                .expect("files"),
            storage
                .track_history()
                .by_track(track_id)
                .await
                .expect("history"),
        ));
    }
    let monitored = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("by_id")
        .expect("the album")
        .monitored;

    assert!(recorded.is_err(), "the refused monitor fails the landing");
    assert_eq!(
        (
            vec![(Vec::new(), Vec::new()), (Vec::new(), Vec::new())],
            false
        ),
        (left, monitored),
        "no file, history row or flag of the landing was kept",
    );
}

async fn copy_settled_events(storage: &Storage, album_id: i64) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT reason, detail FROM activity_event
          WHERE kind = 'copy_settled' AND subject_kind = 'album' AND subject_id = ?1 ORDER BY id",
    )
    .bind(album_id)
    .fetch_all(storage.pool().read())
    .await
    .expect("the events read")
}

#[tokio::test]
async fn a_settled_unit_replaces_a_file_and_records_what_it_did_on_disk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let album_id = storage
        .tracks()
        .by_id(track_id)
        .await
        .expect("by_id")
        .expect("the track")
        .album_id;
    let mp3 = new_track_file_at(track_id, "/data/music/05 Karma Police.mp3", None, 9, 1_000);
    let replaced = storage.track_files().insert(&mp3).await.expect("insert");
    let flac = new_track_file(track_id, "/data/music/05 Karma Police.flac");

    let recorded = storage
        .track_files()
        .record_settled(&SettledUnit {
            album_id,
            landed: &[],
            replacements: &[Replacement {
                replaced,
                by: flac.clone(),
            }],
            relocations: &[],
            reassignments: &[],
            removals: &[],
            settled: &[
                CopySettled::Moved {
                    from: "/data/music/copy/05.flac".to_owned(),
                    to: flac.path.clone(),
                },
                CopySettled::Replaced {
                    replaced: mp3.path.clone(),
                    kept: flac.path.clone(),
                },
            ],
            monitors_album: false,
            at: at(5_000),
        })
        .await
        .expect("the unit records");
    let kinds: Vec<TrackHistoryKind> = storage
        .track_history()
        .by_track(track_id)
        .await
        .expect("history")
        .into_iter()
        .map(|row| row.kind)
        .collect();

    assert_eq!(
        (
            true,
            vec![flac.path.clone()],
            vec![TrackHistoryKind::Upgraded],
            vec![
                (
                    "moved".to_owned(),
                    "{\"from\":\"/data/music/copy/05.flac\",\"to\":\"/data/music/05 Karma Police.flac\"}"
                        .to_owned()
                ),
                (
                    "replaced".to_owned(),
                    "{\"from\":\"/data/music/05 Karma Police.mp3\",\"kept\":\"/data/music/05 Karma Police.flac\"}"
                        .to_owned()
                ),
            ],
        ),
        (
            recorded,
            storage
                .track_files()
                .by_track(track_id)
                .await
                .expect("files")
                .into_iter()
                .map(|file| file.path)
                .collect::<Vec<_>>(),
            kinds,
            copy_settled_events(&storage, album_id).await,
        ),
        "the better copy takes the track with an upgrade, and the move and the replace \
         are each kept as an event of the album",
    );
}

#[tokio::test]
async fn a_settled_unit_whose_replaced_row_changed_writes_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let album_id = storage
        .tracks()
        .by_id(track_id)
        .await
        .expect("by_id")
        .expect("the track")
        .album_id;
    let mp3 = new_track_file_at(track_id, "/data/music/05 Karma Police.mp3", None, 9, 1_000);
    let read = storage.track_files().insert(&mp3).await.expect("insert");
    storage
        .track_files()
        .relocate(&read, "/data/music/elsewhere.mp3", 9, None)
        .await
        .expect("the row moves meanwhile");
    let other = storage
        .tracks()
        .create(&new_track(album_id, None, 1, 6, "Fitter Happier"))
        .await
        .expect("create track")
        .id;

    let recorded = storage
        .track_files()
        .record_settled(&SettledUnit {
            album_id,
            landed: &[new_track_file(other, "/data/music/06 Fitter Happier.flac")],
            replacements: &[Replacement {
                replaced: read,
                by: new_track_file(track_id, "/data/music/05 Karma Police.flac"),
            }],
            relocations: &[],
            reassignments: &[],
            removals: &[],
            settled: &[CopySettled::RemovedCopy {
                copy: "/data/music/copy/06.flac".to_owned(),
                kept: "/data/music/06 Fitter Happier.flac".to_owned(),
            }],
            monitors_album: true,
            at: at(5_000),
        })
        .await
        .expect("the unit is refused, not failed");

    assert_eq!(
        (
            false,
            vec!["/data/music/elsewhere.mp3".to_owned()],
            0,
            Vec::new(),
        ),
        (
            recorded,
            storage
                .track_files()
                .by_track(track_id)
                .await
                .expect("files")
                .into_iter()
                .map(|file| file.path)
                .collect::<Vec<_>>(),
            storage
                .track_files()
                .by_track(other)
                .await
                .expect("files")
                .len(),
            copy_settled_events(&storage, album_id).await,
        ),
        "a replaced row that moved since it was read refuses the whole unit",
    );
}

#[tokio::test]
async fn a_settled_files_event_keeps_the_end_of_a_path_too_long_for_its_detail() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let album_id = storage
        .tracks()
        .by_id(track_id)
        .await
        .expect("by_id")
        .expect("the track")
        .album_id;
    let long = format!("/data/music/{}/05 Karma Police.flac", "deep/".repeat(400));

    storage
        .track_files()
        .record_settled(&SettledUnit {
            album_id,
            landed: &[],
            replacements: &[],
            relocations: &[],
            reassignments: &[],
            removals: &[],
            settled: &[CopySettled::RemovedCopy {
                copy: long.clone(),
                kept: long,
            }],
            monitors_album: false,
            at: at(5_000),
        })
        .await
        .expect("the unit records");
    let events = copy_settled_events(&storage, album_id).await;
    let detail: serde_json::Value = serde_json::from_str(&events[0].1).expect("the detail is JSON");

    assert_eq!(
        (true, true, true),
        (
            events[0].1.len() <= 2048,
            detail["from"].as_str().is_some_and(
                |from| from.starts_with('…') && from.ends_with("/05 Karma Police.flac")
            ),
            detail["kept"]
                .as_str()
                .is_some_and(|kept| kept.ends_with("/05 Karma Police.flac")),
        ),
        "the event fits its bound and still names the file",
    );
}

#[derive(Debug, PartialEq, Eq)]
struct FileRow {
    id: i64,
    path: String,
    size_bytes: u64,
}

async fn file_rows(storage: &Storage, track_id: i64) -> Vec<FileRow> {
    storage
        .track_files()
        .by_track(track_id)
        .await
        .expect("files")
        .into_iter()
        .map(|file| FileRow {
            id: file.id,
            path: file.path,
            size_bytes: file.size_bytes,
        })
        .collect()
}

async fn history_kinds(storage: &Storage, track_id: i64) -> Vec<TrackHistoryKind> {
    storage
        .track_history()
        .by_track(track_id)
        .await
        .expect("history")
        .into_iter()
        .map(|row| row.kind)
        .collect()
}

#[tokio::test]
async fn a_settled_unit_takes_another_albums_files_onto_its_tracks_with_their_history() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = two_artists(&storage).await.merging;
    let both = [Some(RECORDING_A), Some(RECORDING_B)];
    let Listing {
        album: survivor,
        tracks: kept,
    } = album_listing(&storage, artist, ALBUM_MB, "Find Your Rhythm", &both).await;
    let merged = album_listing(&storage, artist, SECOND_ALBUM_MB, "Find Your Rhythm", &both)
        .await
        .tracks;
    storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id: merged[0],
            kind: TrackHistoryKind::Imported,
            release_title: Some("/data/music/B/01.flac".to_owned()),
            created_at: at(100),
        })
        .await
        .expect("the moving file's import");
    let files = storage.track_files();
    files
        .insert(&new_track_file(kept[1], "/data/music/A/02.flac"))
        .await
        .expect("the survivor's file");
    let moving = files
        .insert(&new_track_file(merged[0], "/data/music/B/01.flac"))
        .await
        .expect("a file to move");
    let copy = files
        .insert(&new_track_file(merged[1], "/data/music/B/02.flac"))
        .await
        .expect("a copy");
    let moved = Reassignment {
        file: moving.clone(),
        track_id: kept[0],
        path: "/data/music/A/01.flac".to_owned(),
        size_bytes: 7,
    };
    let moved_event = [CopySettled::Moved {
        from: moving.path.clone(),
        to: moved.path.clone(),
    }];
    let unit = |removals| SettledUnit {
        album_id: survivor,
        landed: &[],
        replacements: &[],
        relocations: &[],
        reassignments: std::slice::from_ref(&moved),
        removals,
        settled: &moved_event,
        monitors_album: false,
        at: at(5_000),
    };

    let recorded = files
        .record_settled(&unit(std::slice::from_ref(&copy)))
        .await
        .expect("the unit runs");
    let stale = files
        .record_settled(&unit(&[]))
        .await
        .expect("the unit runs");

    assert_eq!(
        (
            (true, false),
            vec![FileRow {
                id: moving.id,
                path: moved.path.clone(),
                size_bytes: 7,
            }],
            vec![TrackHistoryKind::Imported],
            Vec::new(),
            Vec::new(),
            1,
        ),
        (
            (recorded, stale),
            file_rows(&storage, kept[0]).await,
            history_kinds(&storage, kept[0]).await,
            file_rows(&storage, merged[0]).await,
            file_rows(&storage, merged[1]).await,
            copy_settled_events(&storage, survivor).await.len(),
        ),
        "the moved file's row takes the survivor's track at its new path with its track's \
         history, the copy's row goes, and a reassignment of a row that changed since it \
         was read writes nothing",
    );
}

#[tokio::test]
async fn track_file_insert_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let created = repo
        .insert(&new_track_file(
            track_id,
            "/data/music/05 Karma Police.flac",
        ))
        .await
        .expect("insert");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!(41_000_000, loaded.size_bytes);
    assert_eq!(Some(QualityTier::Flac), loaded.quality);
}

#[tokio::test]
async fn track_file_a_stored_grab_link_reads_back_through_every_read() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let grab_id = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-ok-computer".to_owned()),
            status: GrabStatus::Imported,
            ..test_util::new_grab("rid-ok-computer", "Radiohead - OK Computer", 2_000)
        })
        .await
        .expect("grab")
        .id;
    let repo = storage.track_files();
    let created = repo
        .insert(&NewTrackFile {
            grab_id: Some(grab_id),
            ..new_track_file(track_id, "/data/music/05 Karma Police.flac")
        })
        .await
        .expect("insert");
    let stored: (Option<i64>, i64) =
        sqlx::query_as("SELECT grab_id, imported_at FROM track_files WHERE id = ?1")
            .bind(created.id)
            .fetch_one(storage.pool().read())
            .await
            .expect("raw read");
    let album_id = storage
        .tracks()
        .by_id(track_id)
        .await
        .expect("by_id")
        .expect("the track")
        .album_id;

    let reads = vec![
        repo.by_id(created.id).await.expect("by_id"),
        repo.by_path(&created.path).await.expect("by_path"),
        repo.by_track(track_id).await.expect("by_track").pop(),
        repo.by_album(album_id).await.expect("by_album").pop(),
    ];
    assert_eq!(
        (
            (Some(grab_id), 3_000),
            Some(grab_id),
            vec![Some(created.clone()); 4]
        ),
        (stored, created.grab_id, reads),
        "the insert stores the grab link beside its landing time, returns it, and every \
         read decodes it",
    );
}

#[tokio::test]
async fn track_file_insert_writes_bareword_quality_not_json() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let created = storage
        .track_files()
        .insert(&new_track_file(track_id, "/data/music/hq.flac"))
        .await
        .expect("insert");
    // The scalar column holds the bareword `as_str` discriminant, not the
    // JSON-quoted serde form (`Flac`, never `"Flac"`) — the contract this fix
    // aligns with release_type / track_history.kind.
    let stored: String = sqlx::query_scalar("SELECT quality FROM track_files WHERE id = ?1")
        .bind(created.id)
        .fetch_one(storage.pool().read())
        .await
        .expect("read raw quality");
    assert_eq!("Flac", stored, "stored as the bareword as_str form");
    let loaded = storage
        .track_files()
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("some");
    assert_eq!(Some(QualityTier::Flac), loaded.quality, "and round-trips");
}

#[tokio::test]
async fn track_file_by_track_decodes_bareword_quality() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let created = storage
        .track_files()
        .insert(&new_track_file(track_id, "/data/music/bareword.mp3"))
        .await
        .expect("insert");
    // Force the stored quality to a bareword value the way the real (soak) data
    // holds it. The pre-fix serde_json decode rejected this with a Json error;
    // the parse-based decode accepts it.
    sqlx::query("UPDATE track_files SET quality = 'Mp3_320' WHERE id = ?1")
        .bind(created.id)
        .execute(storage.pool().write())
        .await
        .expect("rewrite bareword quality");
    let loaded = storage
        .track_files()
        .by_track(track_id)
        .await
        .expect("by_track");
    assert_eq!(
        Some(QualityTier::Mp3_320),
        loaded[0].quality,
        "a bareword scalar quality decodes back to its tier",
    );
}

#[tokio::test]
async fn track_file_by_path_finds_the_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let created = repo
        .insert(&new_track_file(track_id, "/data/music/x.flac"))
        .await
        .expect("insert");
    let loaded = repo
        .by_path("/data/music/x.flac")
        .await
        .expect("by_path")
        .expect("some");
    assert_eq!(created.id, loaded.id);
    assert_eq!(None, repo.by_path("/nope.flac").await.expect("absent"));
}

#[tokio::test]
async fn track_file_duplicate_path_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    repo.insert(&new_track_file(track_id, "/dup.flac"))
        .await
        .expect("first");
    let err = repo.insert(&new_track_file(track_id, "/dup.flac")).await;
    assert!(
        err.is_err(),
        "UNIQUE path must reject a duplicate track file"
    );
}

#[tokio::test]
async fn track_file_by_track_lists_the_tracks_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    repo.insert(&new_track_file(track_id, "/a.flac"))
        .await
        .expect("a");
    repo.insert(&new_track_file(track_id, "/b.flac"))
        .await
        .expect("b");
    let listed = repo.by_track(track_id).await.expect("by_track");
    assert_eq!(2, listed.len());
}

#[tokio::test]
async fn track_file_by_album_lists_each_tracks_files_in_slot_order() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let mut tracks = Vec::new();
    for (album_id, disc, number) in [
        (albums.first, 2, 1),
        (albums.first, 1, 2),
        (albums.first, 1, 1),
        (albums.first, 1, 3),
        (albums.second, 1, 1),
    ] {
        tracks.push(
            storage
                .tracks()
                .create(&new_track(album_id, None, disc, number, "Airbag"))
                .await
                .expect("create track")
                .id,
        );
    }
    let repo = storage.track_files();
    for (track, path, imported_secs) in [
        (0, "/w/2-01.flac", 1),
        (1, "/w/1-02 late.flac", 9),
        (1, "/w/1-02 early.flac", 5),
        (1, "/w/1-02 early too.flac", 5),
        (3, "/w/1-03.flac", 2),
        (4, "/o/1-01.flac", 3),
    ] {
        repo.insert(&new_track_file_at(
            tracks[track],
            path,
            Some(QualityTier::Flac),
            41_000_000,
            imported_secs,
        ))
        .await
        .expect("insert");
    }
    let mut track_by_track = Vec::new();
    for track in storage
        .tracks()
        .by_album(albums.first)
        .await
        .expect("tracks")
    {
        track_by_track.extend(repo.by_track(track.id).await.expect("by_track"));
    }

    let listed = repo.by_album(albums.first).await.expect("by_album");

    assert_eq!(
        track_by_track, listed,
        "the album's files are its tracks' files, track by track",
    );
    assert_eq!(
        vec![
            "/w/1-02 early.flac",
            "/w/1-02 early too.flac",
            "/w/1-02 late.flac",
            "/w/1-03.flac",
            "/w/2-01.flac",
        ],
        listed
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        "disc by disc and track by track, the oldest first, then by id",
    );
}

#[tokio::test]
async fn track_file_ids_with_files_returns_only_backed_tracks() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let tracks = storage.tracks();
    let with_file = tracks
        .create(&new_track(album_id, None, 1, 1, "backed"))
        .await
        .expect("track")
        .id;
    let without_file = tracks
        .create(&new_track(album_id, None, 1, 2, "bare"))
        .await
        .expect("track")
        .id;
    // Two files on the one track must not duplicate it in the set.
    storage
        .track_files()
        .insert(&new_track_file(with_file, "/w/1.flac"))
        .await
        .expect("f1");
    storage
        .track_files()
        .insert(&new_track_file(with_file, "/w/2.flac"))
        .await
        .expect("f2");
    let backed = storage
        .track_files()
        .track_ids_with_files(&[with_file, without_file, 9_999])
        .await
        .expect("track_ids_with_files");
    assert!(backed.contains(&with_file));
    assert!(
        !backed.contains(&without_file),
        "a track with no file is absent"
    );
    assert!(!backed.contains(&9_999), "an unknown track is absent");
    assert_eq!(1, backed.len());
}

#[tokio::test]
async fn album_track_ids_with_files_lists_only_its_own_tracks_holding_a_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let tracks = storage.tracks();
    let backed = tracks
        .create(&new_track(albums.first, None, 1, 1, "backed"))
        .await
        .expect("track")
        .id;
    let bare = tracks
        .create(&new_track(albums.first, None, 1, 2, "bare"))
        .await
        .expect("track")
        .id;
    let other = tracks
        .create(&new_track(albums.second, None, 1, 1, "other"))
        .await
        .expect("track")
        .id;
    store_file(&storage, backed, "/w/1.flac").await;
    store_file(&storage, backed, "/w/2.flac").await;
    store_file(&storage, other, "/o/1.flac").await;
    let first = storage
        .track_files()
        .album_track_ids_with_files(albums.first)
        .await
        .expect("first album");
    assert_eq!(
        HashSet::from([backed]),
        first,
        "only the album's own track holding a file is listed"
    );
    assert!(!first.contains(&bare), "a track with no file is absent");
}

#[tokio::test]
async fn album_track_ids_with_files_of_an_album_holding_no_file_is_empty() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    storage
        .tracks()
        .create(&new_track(album_id, None, 1, 1, "bare"))
        .await
        .expect("track");
    let backed = storage
        .track_files()
        .album_track_ids_with_files(album_id)
        .await
        .expect("album_track_ids_with_files");
    assert!(backed.is_empty(), "an album holding no file lists no track");
}

#[tokio::test]
async fn track_file_ids_with_files_empty_input_returns_empty_set() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let backed = storage
        .track_files()
        .track_ids_with_files(&[])
        .await
        .expect("track_ids_with_files");
    assert!(backed.is_empty());
}

#[tokio::test]
async fn track_file_files_for_recording_lists_its_tracks_files_with_their_counts() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let tracks = storage.tracks();
    let doubled = tracks
        .create(&new_track(albums.first, Some(TRACK_MB), 1, 1, "Airbag"))
        .await
        .expect("a two-file track")
        .id;
    let single = tracks
        .create(&new_track(albums.second, Some(TRACK_MB), 1, 1, "Airbag"))
        .await
        .expect("a one-file track on the same recording")
        .id;
    let other = tracks
        .create(&new_track(albums.first, Some(RECORDING_2), 1, 2, "Lucky"))
        .await
        .expect("a track on another recording")
        .id;
    let own = store_file(&storage, doubled, "/data/music/OK Computer/01 Airbag.flac").await;
    let second = store_file(&storage, doubled, "/data/music/Airbag EP/01 Airbag.flac").await;
    let only = store_file(&storage, single, "/data/music/Airbag EP/1-01 Airbag.flac").await;
    store_file(&storage, other, "/data/music/OK Computer/02 Lucky.flac").await;

    let listed = storage
        .track_files()
        .files_for_recording(&mbid(TRACK_MB))
        .await
        .expect("files of the recording");

    let file = |file_id, track_id, album_id, path: &str, track_file_count| RecordingFile {
        file_id,
        track_id,
        album_id,
        path: path.to_owned(),
        track_file_count,
    };
    assert_eq!(
        vec![
            file(
                own,
                doubled,
                albums.first,
                "/data/music/OK Computer/01 Airbag.flac",
                2
            ),
            file(
                second,
                doubled,
                albums.first,
                "/data/music/Airbag EP/01 Airbag.flac",
                2
            ),
            file(
                only,
                single,
                albums.second,
                "/data/music/Airbag EP/1-01 Airbag.flac",
                1
            ),
        ],
        listed,
        "every file of every track carrying the recording, each with its track's file \
         count, and no file of another recording",
    );
}

#[tokio::test]
async fn track_file_own_file_paths_lists_each_tracks_lowest_id_file_in_slot_order() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let tracks = storage.tracks();
    let second = tracks
        .create(&new_track(album_id, None, 1, 2, "Paranoid Android"))
        .await
        .expect("second slot")
        .id;
    let first = tracks
        .create(&new_track(album_id, None, 1, 1, "Airbag"))
        .await
        .expect("first slot")
        .id;
    tracks
        .create(&new_track(
            album_id,
            None,
            1,
            3,
            "Subterranean Homesick Alien",
        ))
        .await
        .expect("a slot without a file");
    let files = storage.track_files();
    for (track_id, path) in [
        (second, "/data/music/OK Computer/02 Paranoid Android.flac"),
        (second, "/data/music/Elsewhere/02 Paranoid Android.flac"),
        (first, "/data/music/OK Computer/01 Airbag.flac"),
    ] {
        files
            .insert(&new_track_file(track_id, path))
            .await
            .expect("seed file");
    }

    assert_eq!(
        vec![
            "/data/music/OK Computer/01 Airbag.flac".to_owned(),
            "/data/music/OK Computer/02 Paranoid Android.flac".to_owned(),
        ],
        files.own_file_paths(album_id).await.expect("own paths"),
        "each backed track contributes its lowest-id file, in slot order",
    );
}

async fn seed_own_sibling_and_surplus_files(storage: &Storage) -> TwoAlbums {
    let albums = seed_two_albums(storage).await;
    let tracks = storage.tracks();
    let first_track = tracks
        .create(&new_track(albums.first, Some(TRACK_MB), 1, 1, "Airbag"))
        .await
        .expect("first album track")
        .id;
    let second_track = tracks
        .create(&new_track(albums.second, None, 1, 1, "Airbag"))
        .await
        .expect("second album track")
        .id;
    for (track_id, path) in [
        (
            first_track,
            "/data/music/Radiohead/OK Computer/CD 01/01 Airbag.flac",
        ),
        (
            second_track,
            "/data/music/Radiohead/OK Computer (Deluxe)/01 Airbag.flac",
        ),
        (
            second_track,
            "/data/music/Radiohead/OK Computer/01 Airbag (copy).flac",
        ),
    ] {
        store_file(storage, track_id, path).await;
    }
    albums
}

#[tokio::test]
async fn track_file_own_files_under_a_folder_ignore_surplus_and_sibling_folders() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_own_sibling_and_surplus_files(&storage).await;
    let files = storage.track_files();

    assert_eq!(
        (
            vec![FolderOwnFile {
                album_id: albums.first,
                recording: Some(mbid(TRACK_MB)),
            }],
            Vec::new(),
        ),
        (
            files
                .own_files_under("/data/music/Radiohead/OK Computer")
                .await
                .expect("own files under the folder"),
            files
                .own_files_under("/data/music/Radiohead/Kid A")
                .await
                .expect("own files under an empty folder"),
        ),
        "an own file in a subfolder counts, with its album and recording; a surplus \
         file and a sibling folder sharing the name prefix do not",
    );
}

#[tokio::test]
async fn every_file_recorded_under_a_folder_reads_back_with_its_album_a_surplus_one_too() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_own_sibling_and_surplus_files(&storage).await;

    assert_eq!(
        vec![
            RecordedUnder {
                album_id: albums.second,
                path: "/data/music/Radiohead/OK Computer/01 Airbag (copy).flac".to_owned(),
            },
            RecordedUnder {
                album_id: albums.first,
                path: "/data/music/Radiohead/OK Computer/CD 01/01 Airbag.flac".to_owned(),
            },
        ],
        storage
            .track_files()
            .recorded_under("/data/music/Radiohead/OK Computer")
            .await
            .expect("recorded files under the folder"),
    );
}

#[tokio::test]
async fn the_names_a_settle_left_read_back_beside_the_ones_that_stand() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let record = async |album_id: i64, settled: &[CopySettled]| {
        let recorded = storage
            .track_files()
            .record_settled(&SettledUnit {
                album_id,
                landed: &[],
                replacements: &[],
                relocations: &[],
                reassignments: &[],
                removals: &[],
                settled,
                monitors_album: false,
                at: at(9_000),
            })
            .await
            .expect("the events record");
        assert!(recorded, "a unit changing no row is never refused");
    };
    record(
        albums.first,
        &[
            CopySettled::Moved {
                from: "/music/old/01.flac".to_owned(),
                to: "/music/new/01.flac".to_owned(),
            },
            CopySettled::RemovedCopy {
                copy: "/music/old/cover.jpg".to_owned(),
                kept: "/music/new/cover.jpg".to_owned(),
            },
            CopySettled::KeptBeside {
                landed: "/music/new/02.flac".to_owned(),
                beside: "/music/new/02 (1).flac".to_owned(),
            },
            CopySettled::Moved {
                from: format!("/music/{}/03.flac", "o".repeat(2_000)),
                to: "/music/new/03.flac".to_owned(),
            },
        ],
    )
    .await;
    record(
        albums.second,
        &[CopySettled::Moved {
            from: "/music/other/01.flac".to_owned(),
            to: "/music/another/01.flac".to_owned(),
        }],
    )
    .await;

    assert_eq!(
        vec![
            LeftName {
                name: "/music/old/01.flac".to_owned(),
                stands: "/music/new/01.flac".to_owned(),
                by: LeftBy::Move,
            },
            LeftName {
                name: "/music/old/cover.jpg".to_owned(),
                stands: "/music/new/cover.jpg".to_owned(),
                by: LeftBy::Copy,
            },
        ],
        storage
            .activity_events()
            .left_names(albums.first)
            .await
            .expect("the left names read"),
        "the album's moves and deleted copies alone, never a name its event cut",
    );
}

#[tokio::test]
async fn track_file_insert_with_unknown_track_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let err = storage
        .track_files()
        .insert(&new_track_file(9_999, "/orphan.flac"))
        .await;
    assert!(err.is_err(), "unknown track_id must violate the FK");
}

async fn recorded_track_history(storage: &Storage, track_id: i64) -> Vec<NewTrackHistory> {
    storage
        .track_history()
        .by_track(track_id)
        .await
        .expect("history reads back")
        .into_iter()
        .map(|row| NewTrackHistory {
            track_id: row.track_id,
            kind: row.kind,
            release_title: row.release_title,
            created_at: row.created_at,
        })
        .collect()
}

#[tokio::test]
async fn track_file_delete_recorded_removes_the_row_and_records_history_and_blocklist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let file = repo
        .insert(&new_track_file(track_id, "/x.flac"))
        .await
        .expect("insert");
    let entry = NewBlocklistEntry {
        release_id: "rid-album".to_owned(),
        title: Some("Radiohead - OK Computer (1997) FLAC".to_owned()),
        target: None,
        reason: "deleted by operator".to_owned(),
        indexer: None,
        blocklisted_at: 4_000,
    };

    let matched = repo
        .delete_recorded(
            file.id,
            &file.path,
            track_id,
            file.grab_id,
            at(4_000),
            Some(OnDelete::Reject(&Rejection::Release(entry.clone()))),
        )
        .await
        .expect("delete_recorded");

    assert!(matched, "the row the caller resolved matches");
    assert_eq!(
        None,
        repo.by_id(file.id).await.expect("by_id"),
        "the row is gone"
    );
    assert_eq!(
        vec![NewTrackHistory {
            track_id,
            kind: TrackHistoryKind::Deleted,
            release_title: None,
            created_at: at(4_000),
        }],
        recorded_track_history(&storage, track_id).await,
        "the delete is recorded",
    );
    let listed: Vec<NewBlocklistEntry> = storage
        .blocklist()
        .list()
        .await
        .expect("blocklist")
        .into_iter()
        .map(|stored| NewBlocklistEntry {
            release_id: stored.release_id,
            title: stored.title,
            target: stored.target,
            reason: stored.reason,
            indexer: stored.indexer,
            blocklisted_at: stored.blocklisted_at,
        })
        .collect();
    // Everything but the insert-assigned `id`.
    assert_eq!(vec![entry], listed, "the release is blocklisted");
}

#[tokio::test]
async fn only_a_track_delete_asking_for_another_copy_monitors_its_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let album_id = storage
        .tracks()
        .by_id(track_id)
        .await
        .expect("by_id")
        .expect("the track")
        .album_id;
    storage
        .albums()
        .set_monitored(album_id, false)
        .await
        .expect("unmonitor");
    let rejection = Rejection::Release(NewBlocklistEntry {
        release_id: "rid-album".to_owned(),
        title: None,
        target: None,
        reason: "deleted by operator".to_owned(),
        indexer: None,
        blocklisted_at: 4_000,
    });
    let repo = storage.track_files();

    let mut outcomes = Vec::new();
    for (path, asked) in [
        ("/x.flac", None),
        ("/x.flac", Some(OnDelete::Reject(&rejection))),
        // The row this one was read as is gone.
        ("/before.flac", Some(OnDelete::GetAnother(Some(&rejection)))),
        ("/x.flac", Some(OnDelete::GetAnother(None))),
    ] {
        let file = match repo.by_path("/x.flac").await.expect("by_path") {
            Some(kept) => kept,
            None => repo
                .insert(&new_track_file(track_id, "/x.flac"))
                .await
                .expect("insert"),
        };
        let matched = repo
            .delete_recorded(file.id, path, track_id, file.grab_id, at(4_000), asked)
            .await
            .expect("delete_recorded");
        let monitored = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("by_id")
            .expect("the album")
            .monitored;
        outcomes.push((matched, monitored));
    }

    assert_eq!(
        vec![(true, false), (true, false), (false, false), (true, true)],
        outcomes,
        "a plain delete, a blocklisting one and one whose row changed leave the album \
         unmonitored; asking for another copy monitors it",
    );
}

#[tokio::test]
async fn track_file_relocate_moves_the_row_it_was_read_as() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let file = repo
        .insert(&new_track_file(track_id, "/music/copy/05 Karma Police.mp3"))
        .await
        .expect("insert");
    let to = "/music/Radiohead/OK Computer (1997)/05 - Karma Police.flac";

    let moved = repo
        .relocate(&file, to, 40_000_000, Some(QualityTier::Flac))
        .await
        .expect("relocate");

    assert_eq!(
        (
            true,
            Some(TrackFile {
                path: to.to_owned(),
                size_bytes: 40_000_000,
                quality: Some(QualityTier::Flac),
                ..file.clone()
            })
        ),
        (moved, repo.by_id(file.id).await.expect("by_id")),
        "the row keeps its id, track, landing time and grab link at its new path",
    );
}

#[tokio::test]
async fn track_file_relocate_changes_nothing_when_the_id_was_reused_or_relinked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let read = repo
        .insert(&new_track_file(track_id, "/music/a.flac"))
        .await
        .expect("insert");
    sqlx::query("DELETE FROM track_files WHERE id = ?1")
        .bind(read.id)
        .execute(storage.pool().write())
        .await
        .expect("the read row goes");
    let reused = repo
        .insert(&new_track_file(track_id, "/music/b.flac"))
        .await
        .expect("insert");
    let relinked = TrackFile {
        grab_id: Some(9_999),
        ..reused.clone()
    };
    let other_track = TrackFile {
        track_id: track_id + 1,
        ..reused.clone()
    };

    let mut moved = Vec::new();
    for stale in [&read, &relinked, &other_track] {
        moved.push(
            repo.relocate(stale, "/music/c.flac", 1, None)
                .await
                .expect("relocate"),
        );
    }

    assert_eq!(
        (read.id, vec![false; 3], Some(reused.clone())),
        (
            reused.id,
            moved,
            repo.by_id(reused.id).await.expect("by_id")
        ),
        "a row whose id now names another file, whose grab link changed, or that \
         another track owns, stays",
    );
}

#[tokio::test]
async fn track_file_delete_recorded_writes_nothing_when_the_rows_grab_link_changed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let file = repo
        .insert(&new_track_file(track_id, "/x.flac"))
        .await
        .expect("insert");
    let resolved = link_to_a_landed_grab(&storage, file.id).await;
    // Since the caller resolved the release from it, the row came to name
    // another grab.
    let relinked = link_to_a_landed_grab(&storage, file.id).await;

    let matched = repo
        .delete_recorded(
            file.id,
            &file.path,
            track_id,
            Some(resolved),
            at(4_000),
            None,
        )
        .await
        .expect("delete_recorded");

    assert_eq!(
        (false, Some(Some(relinked)), Vec::<NewTrackHistory>::new()),
        (
            matched,
            repo.by_id(file.id)
                .await
                .expect("by_id")
                .map(|row| row.grab_id),
            recorded_track_history(&storage, track_id).await,
        ),
        "a row whose grab link changed matches nothing: it stays, and no history row \
         is written",
    );
}

#[tokio::test]
async fn track_file_delete_recorded_writes_nothing_when_the_resolved_row_is_stale() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let file = repo
        .insert(&new_track_file(track_id, "/x.flac"))
        .await
        .expect("insert");

    // Since it was read, the id came to name another file, or another track's
    // file.
    for (path, owner) in [("/replaced.flac", track_id), ("/x.flac", track_id + 1)] {
        let matched = repo
            .delete_recorded(file.id, path, owner, file.grab_id, at(4_000), None)
            .await
            .expect("delete_recorded");
        assert!(!matched, "{path} owned by track {owner} matches nothing");
    }

    assert_eq!(
        Some(file.clone()),
        repo.by_id(file.id).await.expect("by_id"),
        "the row stays",
    );
    assert!(
        recorded_track_history(&storage, track_id).await.is_empty(),
        "no stale delete is recorded",
    );
}

#[tokio::test]
async fn track_file_delete_vanished_removes_the_row_and_records_the_disappearance() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let file = repo
        .insert(&new_track_file(track_id, "/x.flac"))
        .await
        .expect("insert");

    let matched = repo
        .delete_vanished(file.id, &file.path, track_id, at(4_000))
        .await
        .expect("delete_vanished");

    assert!(matched, "the row the caller read matches");
    assert_eq!(
        None,
        repo.by_id(file.id).await.expect("by_id"),
        "the row is gone"
    );
    assert_eq!(
        vec![NewTrackHistory {
            track_id,
            kind: TrackHistoryKind::Deleted,
            release_title: Some("file disappeared outside cider: /x.flac".to_owned()),
            created_at: at(4_000),
        }],
        recorded_track_history(&storage, track_id).await,
        "the disappearance is recorded",
    );
    assert!(
        storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .is_empty(),
        "a disappearance blocklists nothing",
    );
}

#[tokio::test]
async fn track_file_delete_vanished_records_nothing_on_a_track_another_file_still_backs() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let gone = repo
        .insert(&new_track_file(track_id, "/x.flac"))
        .await
        .expect("insert");
    let kept = repo
        .insert(&new_track_file(track_id, "/y.flac"))
        .await
        .expect("a second file backs the track");

    let matched = repo
        .delete_vanished(gone.id, &gone.path, track_id, at(4_000))
        .await
        .expect("delete_vanished");

    assert!(matched, "the row the caller read matches");
    assert_eq!(
        vec![kept.clone()],
        repo.by_track(track_id).await.expect("by_track"),
        "only the vanished row is gone",
    );
    assert!(
        recorded_track_history(&storage, track_id).await.is_empty(),
        "a track another file still backs records no disappearance",
    );

    let matched = repo
        .delete_vanished(kept.id, &kept.path, track_id, at(5_000))
        .await
        .expect("delete_vanished");

    assert!(matched, "the last row matches");
    assert_eq!(
        vec![NewTrackHistory {
            track_id,
            kind: TrackHistoryKind::Deleted,
            release_title: Some("file disappeared outside cider: /y.flac".to_owned()),
            created_at: at(5_000),
        }],
        recorded_track_history(&storage, track_id).await,
        "the track's last file vanishing is recorded",
    );
}

#[tokio::test]
async fn track_file_delete_vanished_writes_nothing_when_the_read_row_is_stale() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let file = repo
        .insert(&new_track_file(track_id, "/x.flac"))
        .await
        .expect("insert");

    // Since it was read, the id came to name another file, or another track's
    // file.
    for (path, owner) in [("/replaced.flac", track_id), ("/x.flac", track_id + 1)] {
        let matched = repo
            .delete_vanished(file.id, path, owner, at(4_000))
            .await
            .expect("delete_vanished");
        assert!(!matched, "{path} owned by track {owner} matches nothing");
    }

    assert_eq!(
        Some(file.clone()),
        repo.by_id(file.id).await.expect("by_id"),
        "the row stays",
    );
    assert!(
        recorded_track_history(&storage, track_id).await.is_empty(),
        "no stale disappearance is recorded",
    );
}
