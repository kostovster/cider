use cider_core::{GrabTargetKind, TrackHistoryKind};
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{
    AlbumEntry, AlbumTracks, DayOffset, EntryGrab, FileNote, GrabTarget, HistoryLine, NewGrab,
    NewTrackHistory, OperatorDeletes, Storage,
};
use jiff::tz;
use std::collections::BTreeSet;

use crate::common::{
    ALBUM_MB, ALBUM_MB_2, ARTIST_MB, DAY, SECOND_ALBUM_MB, SECOND_ARTIST_MB, UTC_DAYS,
    album_with_tracks, artist_fixtures, new_artist, new_track, new_track_file, seed_album,
    seed_artist, seed_track,
};

// An album delete detaches the grab, and the next album added takes the freed id.
#[tokio::test]
async fn a_track_failure_is_written_only_while_the_grab_still_names_its_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Pink Floyd").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "Animals").await;
    storage
        .tracks()
        .create(&new_track(album, None, 1, 1, "Dogs"))
        .await
        .expect("track");
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-animals".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album,
            }),
            ..test_util::new_grab("rid-animals", "Pink.Floyd.Animals.1977.FLAC", 1)
        })
        .await
        .expect("grab");
    let failure = AlbumEntry {
        release_title: "Pink.Floyd.Animals.1977.FLAC",
        grab: EntryGrab::Linked(grab.id),
        created_at: at(2),
    };
    assert_eq!(
        1,
        storage
            .track_history()
            .record_album(album, AlbumTracks::All, &failure)
            .await
            .expect("insert"),
        "the failure is written while the grab names the album",
    );

    let _ = storage.albums().delete(album).await.expect("delete album");
    let newcomer = seed_album(&storage, artist, SECOND_ALBUM_MB, "Meddle").await;
    assert_eq!(album, newcomer, "the freed id is reused");
    let newcomer_track = storage
        .tracks()
        .create(&new_track(newcomer, None, 1, 1, "Echoes"))
        .await
        .expect("track");

    assert_eq!(
        0,
        storage
            .track_history()
            .record_album(newcomer, AlbumTracks::All, &failure)
            .await
            .expect("insert"),
        "the detached grab writes nothing against the newcomer's track",
    );
    assert!(
        storage
            .track_history()
            .by_track(newcomer_track.id)
            .await
            .expect("history")
            .is_empty(),
        "the newcomer's track has no history",
    );
}

#[tokio::test]
async fn track_history_insert_round_trips_each_kind() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_history();
    for kind in TrackHistoryKind::ALL {
        let created = repo
            .insert(&NewTrackHistory {
                track_id,
                kind,
                release_title: Some(format!("release {kind}")),
                created_at: at(100),
            })
            .await
            .expect("insert");
        assert_eq!(kind, created.kind);
    }
    let listed = repo.by_track(track_id).await.expect("by_track");
    assert_eq!(TrackHistoryKind::ALL.len(), listed.len());
}

#[tokio::test]
async fn track_history_by_track_orders_newest_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_history();
    let older = repo
        .insert(&NewTrackHistory {
            track_id,
            kind: TrackHistoryKind::Grabbed,
            release_title: None,
            created_at: at(100),
        })
        .await
        .expect("older");
    let newer = repo
        .insert(&NewTrackHistory {
            track_id,
            kind: TrackHistoryKind::Imported,
            release_title: None,
            created_at: at(200),
        })
        .await
        .expect("newer");
    let listed = repo.by_track(track_id).await.expect("by_track");
    assert_eq!(vec![newer.id, older.id], vec![listed[0].id, listed[1].id]);
}

async fn history_row(
    storage: &Storage,
    track_id: i64,
    kind: TrackHistoryKind,
    release: Option<&str>,
    secs: i64,
) {
    storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id,
            kind,
            release_title: release.map(str::to_owned),
            created_at: at(secs),
        })
        .await
        .expect("history row");
}

fn line(
    album_id: i64,
    kind: TrackHistoryKind,
    release: Option<&str>,
    track_count: u32,
    secs: i64,
) -> HistoryLine {
    HistoryLine {
        album_id,
        kind,
        release_title: release.map(str::to_owned),
        note: None,
        track_count,
        at: at(secs),
    }
}

fn noted(
    album_id: i64,
    kind: TrackHistoryKind,
    note: FileNote,
    track_count: u32,
    secs: i64,
) -> HistoryLine {
    HistoryLine {
        note: Some(note),
        ..line(album_id, kind, None, track_count, secs)
    }
}

#[tokio::test]
async fn an_artists_history_lines_group_one_album_kind_release_and_day() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Lines").await;
    let (first, a) = album_with_tracks(&storage, artist, ALBUM_MB, 3).await;
    let (second, b) = album_with_tracks(&storage, artist, ALBUM_MB_2, 2).await;
    let grabbed = TrackHistoryKind::Grabbed;
    let day = 10 * DAY;
    for (track, secs) in [(a[0], 100), (a[1], 101), (a[2], 102), (a[0], 103)] {
        history_row(&storage, track, grabbed, Some("Rel X"), day + secs).await;
    }
    history_row(&storage, a[0], grabbed, Some("Rel Y"), day + 200).await;
    for track in [a[0], a[1]] {
        history_row(
            &storage,
            track,
            TrackHistoryKind::Failed,
            Some("Rel X"),
            day + 300,
        )
        .await;
    }
    for track in [b[0], b[1]] {
        history_row(&storage, track, grabbed, Some("Rel X"), day + 400).await;
    }
    history_row(&storage, a[2], grabbed, Some("Rel X"), day + DAY + 50).await;

    assert_eq!(
        vec![
            line(first, grabbed, Some("Rel X"), 1, day + DAY + 50),
            line(second, grabbed, Some("Rel X"), 2, day + 400),
            line(first, TrackHistoryKind::Failed, Some("Rel X"), 2, day + 300),
            line(first, grabbed, Some("Rel Y"), 1, day + 200),
            line(first, grabbed, Some("Rel X"), 3, day + 103),
        ],
        storage
            .track_history()
            .lines_by_artist(artist, 20, UTC_DAYS)
            .await
            .expect("lines"),
        "one line per album, kind, release and day, counting each track once, newest first",
    );
}

#[tokio::test]
async fn a_history_line_s_day_is_cut_at_the_offset_never_at_utc_midnight() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Late").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 3).await;
    let midnight = 10 * DAY;
    for (track, secs) in [
        (tracks[0], midnight - 9_000),
        (tracks[1], midnight - 5_400),
        (tracks[2], midnight + 1_800),
    ] {
        history_row(
            &storage,
            track,
            TrackHistoryKind::Grabbed,
            Some("Rel"),
            secs,
        )
        .await;
    }

    let two_hours_east = DayOffset::of(tz::offset(2));
    let expected = vec![
        line(
            album,
            TrackHistoryKind::Grabbed,
            Some("Rel"),
            2,
            midnight + 1_800,
        ),
        line(
            album,
            TrackHistoryKind::Grabbed,
            Some("Rel"),
            1,
            midnight - 9_000,
        ),
    ];
    let history = storage.track_history();
    assert_eq!(
        (expected.clone(), expected),
        (
            history
                .lines_by_album(album, 20, two_hours_east)
                .await
                .expect("the album's lines"),
            history
                .lines_by_artist(artist, 20, two_hours_east)
                .await
                .expect("the artist's lines"),
        ),
    );
}

#[tokio::test]
async fn an_import_line_counts_every_track_imported_that_day_whatever_its_path() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Imports").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 4).await;
    let day = 20 * DAY;
    for (i, track) in tracks.iter().enumerate() {
        let path = format!("/music/Imports/Album (2012)/0{} - t{}.flac", i + 1, i + 1);
        let secs = day + 60 * i64::try_from(i).expect("small index");
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Imported,
            Some(&path),
            secs,
        )
        .await;
    }
    history_row(
        &storage,
        tracks[0],
        TrackHistoryKind::Imported,
        Some("/music/Imports/Album (2012)/01 - t1.mp3"),
        day + DAY,
    )
    .await;

    assert_eq!(
        vec![
            line(album, TrackHistoryKind::Imported, None, 1, day + DAY),
            line(album, TrackHistoryKind::Imported, None, 4, day + 180),
        ],
        storage
            .track_history()
            .lines_by_artist(artist, 20, UTC_DAYS)
            .await
            .expect("lines"),
        "an import line names no release (its rows store file paths) and counts the day's tracks",
    );
}

#[tokio::test]
async fn an_albums_upgrade_line_counts_every_track_upgraded_that_day_whatever_its_path() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Upgrades").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 3).await;
    for (secs, track) in (20 * DAY..).zip(&tracks) {
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Upgraded,
            Some(&format!("/music/Upgrades/Album (2012)/{track}.flac")),
            secs,
        )
        .await;
    }

    assert_eq!(
        vec![line(
            album,
            TrackHistoryKind::Upgraded,
            None,
            3,
            20 * DAY + 2,
        )],
        storage
            .track_history()
            .lines_by_album(album, 20, UTC_DAYS)
            .await
            .expect("lines"),
    );
}

#[tokio::test]
async fn history_lines_are_newest_first_and_capped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Capped").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 1).await;
    for n in 1..=5 {
        history_row(
            &storage,
            tracks[0],
            TrackHistoryKind::Grabbed,
            Some("Rel"),
            n * DAY,
        )
        .await;
    }

    assert_eq!(
        vec![
            line(album, TrackHistoryKind::Grabbed, Some("Rel"), 1, 5 * DAY),
            line(album, TrackHistoryKind::Grabbed, Some("Rel"), 1, 4 * DAY),
            line(album, TrackHistoryKind::Grabbed, Some("Rel"), 1, 3 * DAY),
        ],
        storage
            .track_history()
            .lines_by_artist(artist, 3, UTC_DAYS)
            .await
            .expect("lines"),
        "the newest lines, up to the cap",
    );
}

#[tokio::test]
async fn another_artists_rows_never_reach_the_lines() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let mut artists = Vec::new();
    for (mb, name) in [(ARTIST_MB, "Mine"), (SECOND_ARTIST_MB, "Theirs")] {
        let artist = storage
            .artists()
            .create(&new_artist(mb, name, root, quality, metadata))
            .await
            .expect("artist");
        artists.push(artist.id);
    }
    let (mine, my_tracks) = album_with_tracks(&storage, artists[0], ALBUM_MB, 1).await;
    let (_theirs, their_tracks) = album_with_tracks(&storage, artists[1], ALBUM_MB_2, 1).await;
    history_row(
        &storage,
        my_tracks[0],
        TrackHistoryKind::Grabbed,
        Some("Mine"),
        DAY,
    )
    .await;
    history_row(
        &storage,
        their_tracks[0],
        TrackHistoryKind::Grabbed,
        Some("Theirs"),
        2 * DAY,
    )
    .await;

    let history = storage.track_history();
    assert_eq!(
        (
            vec![line(mine, TrackHistoryKind::Grabbed, Some("Mine"), 1, DAY)],
            Vec::new(),
        ),
        (
            history
                .lines_by_artist(artists[0], 20, UTC_DAYS)
                .await
                .expect("mine"),
            history
                .lines_by_artist(9_999, 20, UTC_DAYS)
                .await
                .expect("unknown"),
        ),
        "an artist's lines hold only its own albums' rows; an unknown artist has none",
    );
}

#[tokio::test]
async fn an_albums_import_line_counts_every_track_imported_that_day_whatever_its_path() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Long").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 25).await;
    let day = 30 * DAY;
    for (i, track) in tracks.iter().enumerate() {
        let offset = i64::try_from(i).expect("small index");
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Grabbed,
            Some("Long - Album [FLAC]"),
            day + offset,
        )
        .await;
        let path = format!("/music/Long/Album (2012)/{:02} - t{}.flac", i + 1, i + 1);
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Imported,
            Some(&path),
            day + 1_000 + offset,
        )
        .await;
    }

    assert_eq!(
        vec![
            line(album, TrackHistoryKind::Imported, None, 25, day + 1_024),
            line(
                album,
                TrackHistoryKind::Grabbed,
                Some("Long - Album [FLAC]"),
                25,
                day + 24
            ),
        ],
        storage
            .track_history()
            .lines_by_album(album, 20, UTC_DAYS)
            .await
            .expect("lines"),
        "50 rows read as two lines: the imports name no release and every track counts",
    );
}

#[tokio::test]
async fn an_albums_lines_leave_out_the_artists_other_albums_and_are_capped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Two").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 1).await;
    let (_other, other_tracks) = album_with_tracks(&storage, artist, ALBUM_MB_2, 1).await;
    for n in 1..=3 {
        history_row(
            &storage,
            tracks[0],
            TrackHistoryKind::Failed,
            Some("Rel"),
            n * DAY,
        )
        .await;
    }
    history_row(
        &storage,
        other_tracks[0],
        TrackHistoryKind::Grabbed,
        Some("Other"),
        4 * DAY,
    )
    .await;

    let history = storage.track_history();
    assert_eq!(
        (
            vec![
                line(album, TrackHistoryKind::Failed, Some("Rel"), 1, 3 * DAY),
                line(album, TrackHistoryKind::Failed, Some("Rel"), 1, 2 * DAY),
            ],
            Vec::new(),
        ),
        (
            history
                .lines_by_album(album, 2, UTC_DAYS)
                .await
                .expect("lines"),
            history
                .lines_by_album(9_999, 20, UTC_DAYS)
                .await
                .expect("unknown"),
        ),
        "the album's newest lines up to the cap, none of its artist's other albums",
    );
}

#[tokio::test]
async fn an_albums_conflict_and_vanished_rows_read_as_one_line_each_per_day() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Paths").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 3).await;
    let day = 40 * DAY;
    for (i, track) in tracks.iter().enumerate() {
        let offset = i64::try_from(i).expect("small index");
        let file = format!("/music/Paths/Album (2012)/0{} - t{}.flac", i + 1, i + 1);
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Failed,
            Some(&format!("import conflict: {file} already exists")),
            day + offset,
        )
        .await;
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Deleted,
            Some(&format!("file disappeared outside cider: {file}")),
            day + 100 + offset,
        )
        .await;
    }

    assert_eq!(
        vec![
            noted(
                album,
                TrackHistoryKind::Deleted,
                FileNote::Vanished,
                3,
                day + 102
            ),
            noted(
                album,
                TrackHistoryKind::Failed,
                FileNote::ImportConflict,
                3,
                day + 2
            ),
        ],
        storage
            .track_history()
            .lines_by_artist(artist, 20, UTC_DAYS)
            .await
            .expect("lines"),
        "a day's import conflicts and vanished files on one album read as one line each, \
         like its imports, not one line per track's path",
    );
}

#[tokio::test]
async fn only_the_operators_file_delete_marks_its_track_and_the_files_it_held() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Deletes").await;
    let (_album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 5).await;
    let rows = [
        (tracks[0], TrackHistoryKind::Deleted, None, 10),
        (
            tracks[0],
            TrackHistoryKind::Imported,
            Some("/music/01.flac"),
            20,
        ),
        (
            tracks[0],
            TrackHistoryKind::Deleted,
            Some("file disappeared outside cider: /music/01.flac"),
            30,
        ),
        (
            tracks[1],
            TrackHistoryKind::Deleted,
            Some("file disappeared outside cider: /music/02.flac"),
            10,
        ),
        (
            tracks[1],
            TrackHistoryKind::Imported,
            Some("/music/02.flac"),
            5,
        ),
        (
            tracks[2],
            TrackHistoryKind::Failed,
            Some("import conflict: /music/03.flac already exists"),
            10,
        ),
        (
            tracks[3],
            TrackHistoryKind::Upgraded,
            Some("/music/04.flac"),
            10,
        ),
        (
            tracks[3],
            TrackHistoryKind::Failed,
            Some("a release that failed"),
            15,
        ),
        (tracks[3], TrackHistoryKind::Deleted, None, 20),
        (tracks[4], TrackHistoryKind::Deleted, None, 20),
    ];
    for (track, kind, note, at) in rows {
        history_row(&storage, track, kind, note, at).await;
    }

    assert_eq!(
        OperatorDeletes {
            tracks: BTreeSet::from([tracks[0], tracks[3], tracks[4]]),
            paths: BTreeSet::from(["/music/01.flac".to_owned(), "/music/04.flac".to_owned()]),
        },
        storage
            .track_history()
            .operator_deletes()
            .await
            .expect("deletes"),
        "an operator's delete counts whatever came after it, with each path an import or an \
         upgrade recorded on its track; a vanished file and a conflict count nothing",
    );
}

#[tokio::test]
async fn a_delete_keeps_the_path_its_file_had_and_the_history_shows_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Moved").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 3).await;
    let day = 60 * DAY;
    let files = storage.track_files();
    for (i, track) in tracks[..2].iter().enumerate() {
        let file = files
            .insert(&new_track_file(*track, &format!("/music/old/0{i}.flac")))
            .await
            .expect("insert");
        let path = format!("/music/new/0{i}.flac");
        files
            .relocate(&file, &path, file.size_bytes, file.quality)
            .await
            .expect("relocate");
        let at = at(day + i64::try_from(i).expect("small index"));
        let deleted = files
            .delete_recorded(file.id, &path, *track, None, at, None)
            .await
            .expect("delete_recorded");
        assert!(deleted, "the moved file's row goes");
    }
    // As a delete was recorded before it named its path.
    history_row(
        &storage,
        tracks[2],
        TrackHistoryKind::Deleted,
        None,
        day + 2,
    )
    .await;

    let history = storage.track_history();
    let mut shown = Vec::new();
    for track in &tracks {
        for row in history.by_track(*track).await.expect("by_track") {
            shown.push((row.kind, row.release_title));
        }
    }
    let one_line = vec![line(album, TrackHistoryKind::Deleted, None, 3, day + 2)];

    assert_eq!(
        (
            OperatorDeletes {
                tracks: BTreeSet::from_iter(tracks),
                paths: BTreeSet::from([
                    "/music/new/00.flac".to_owned(),
                    "/music/new/01.flac".to_owned(),
                ]),
            },
            vec![(TrackHistoryKind::Deleted, None); 3],
            one_line.clone(),
            one_line,
        ),
        (
            history.operator_deletes().await.expect("deletes"),
            shown,
            history
                .lines_by_album(album, 20, UTC_DAYS)
                .await
                .expect("the album's lines"),
            history
                .lines_by_artist(artist, 20, UTC_DAYS)
                .await
                .expect("the artist's lines"),
        ),
        "the paths the files were moved to are known, while a day's deletes stay one line and \
         no row shows a path",
    );
}

#[tokio::test]
async fn an_albums_own_conflict_and_vanished_rows_read_as_one_line_each_per_day() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Notes").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 3).await;
    let day = 50 * DAY;
    for (i, track) in tracks.iter().enumerate() {
        let offset = i64::try_from(i).expect("small index");
        let file = format!("/music/Notes/Album (2012)/0{} - t{}.flac", i + 1, i + 1);
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Failed,
            Some(&format!("import conflict: {file} already exists")),
            day + offset,
        )
        .await;
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Deleted,
            Some(&format!("file disappeared outside cider: {file}")),
            day + 100 + offset,
        )
        .await;
    }
    history_row(
        &storage,
        tracks[0],
        TrackHistoryKind::Failed,
        Some("Notes - Album [FLAC]"),
        day + 200,
    )
    .await;

    assert_eq!(
        vec![
            line(
                album,
                TrackHistoryKind::Failed,
                Some("Notes - Album [FLAC]"),
                1,
                day + 200
            ),
            noted(
                album,
                TrackHistoryKind::Deleted,
                FileNote::Vanished,
                3,
                day + 102
            ),
            noted(
                album,
                TrackHistoryKind::Failed,
                FileNote::ImportConflict,
                3,
                day + 2
            ),
        ],
        storage
            .track_history()
            .lines_by_album(album, 20, UTC_DAYS)
            .await
            .expect("lines"),
        "the album's conflicts and vanished files read as one line each that names no release, \
         apart from a failed grab of a release on the same day",
    );
}

#[tokio::test]
async fn a_grabbed_release_named_like_a_file_note_keeps_its_release() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Named").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 1).await;
    for (release, secs) in [
        ("import conflict: x already exists", DAY),
        ("file disappeared outside cider: y", 2 * DAY),
    ] {
        history_row(
            &storage,
            tracks[0],
            TrackHistoryKind::Grabbed,
            Some(release),
            secs,
        )
        .await;
    }

    assert_eq!(
        vec![
            line(
                album,
                TrackHistoryKind::Grabbed,
                Some("file disappeared outside cider: y"),
                1,
                2 * DAY
            ),
            line(
                album,
                TrackHistoryKind::Grabbed,
                Some("import conflict: x already exists"),
                1,
                DAY
            ),
        ],
        storage
            .track_history()
            .lines_by_album(album, 20, UTC_DAYS)
            .await
            .expect("lines"),
        "a note's lead marks a file note only on its own kind of row; a grab keeps its release",
    );
}

#[tokio::test]
async fn track_history_insert_with_unknown_track_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let err = storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id: 9_999,
            kind: TrackHistoryKind::Imported,
            release_title: None,
            created_at: at(100),
        })
        .await;
    assert!(err.is_err(), "unknown track_id must violate the FK");
}
