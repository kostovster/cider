#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_core::{
    GrabStatus, GrabTargetKind, MediaType, QualityTier, ReleaseType, Track, TrackFile,
    TrackHistoryKind,
};
use cider_storage::repo::{NewAlbum, NewTrack, NewTrackFile};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{
    ActivitySubject, AlbumEvent, AutoUnmonitorReason, CopySettled, GrabTarget, NewGrabTrack,
    Refile, RejudgedSet, Replacement, SetAsideFile, Storage, StorageError,
};

const MIGRATION: i64 = 128;
const APPLIED_AT: i64 = 3_000;

struct Album {
    id: i64,
    tracks: Vec<Track>,
}

async fn album(storage: &Storage, title: &str, lengths: &[Option<i64>]) -> Album {
    let placement = Placement::seed(
        storage,
        &format!("/music/{title}"),
        test_util::quality_profile(
            title,
            MediaType::Music,
            &[QualityTier::Flac],
            QualityTier::Flac,
        ),
    )
    .await;
    let metadata = storage.metadata_profiles().list().await.expect("profiles")[0].id;
    let artist = storage
        .artists()
        .create(&test_util::new_artist(title, placement, metadata))
        .await
        .expect("artist");
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist.id,
            mb_id: None,
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album");
    let mut tracks = Vec::new();
    for (number, length) in (1..).zip(lengths) {
        tracks.push(
            storage
                .tracks()
                .create(&NewTrack {
                    album_id: album.id,
                    mb_id: None,
                    disc_number: 1,
                    track_number: number,
                    title: format!("Track {number}"),
                    duration_ms: *length,
                })
                .await
                .expect("track"),
        );
    }
    Album {
        id: album.id,
        tracks,
    }
}

async fn grab(storage: &Storage, album_id: i64, matcher_version: Option<i64>) -> i64 {
    let grab = storage
        .grab_history()
        .insert(&cider_storage::NewGrab {
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            status: GrabStatus::Imported,
            ..test_util::new_grab(
                &format!("release-{album_id}-{matcher_version:?}"),
                "Release",
                1_000,
            )
        })
        .await
        .expect("grab");
    sqlx::query("UPDATE grab_history SET matcher_version = ?1 WHERE id = ?2")
        .bind(matcher_version)
        .bind(grab.id)
        .execute(storage.pool().write())
        .await
        .expect("the matcher version is set");
    grab.id
}

async fn file(storage: &Storage, track: &Track, path: &str, grab_id: Option<i64>) -> TrackFile {
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: track.id,
            path: path.to_owned(),
            size_bytes: 10,
            quality: Some(QualityTier::Flac),
            parsed: None,
            imported_at: at(2_000),
            grab_id,
        })
        .await
        .expect("file")
}

fn set<'set>(
    refiles: &'set [Refile],
    removals: &'set [TrackFile],
    tracks: &'set [Track],
    settled: &'set [AlbumEvent],
) -> RejudgedSet<'set> {
    RejudgedSet {
        refiles,
        replacements: &[],
        removals,
        tracks,
        settled,
        at: at(5_000),
    }
}

fn refile(file: &TrackFile, track: &Track, path: &str) -> Refile {
    Refile {
        file: file.clone(),
        track_id: track.id,
        path: path.to_owned(),
        size_bytes: 12,
    }
}

async fn on_track(storage: &Storage, track: &Track) -> Vec<(i64, String)> {
    storage
        .track_files()
        .by_track(track.id)
        .await
        .expect("files")
        .into_iter()
        .map(|file| (file.id, file.path))
        .collect()
}

async fn kinds(storage: &Storage, track: &Track) -> Vec<TrackHistoryKind> {
    storage
        .track_history()
        .by_track(track.id)
        .await
        .expect("history")
        .into_iter()
        .map(|row| row.kind)
        .collect()
}

#[tokio::test]
async fn a_rejudged_set_trades_two_files_between_their_tracks() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = album(&storage, "Part 2", &[Some(359_000), Some(272_000)]).await;
    let grab_id = grab(&storage, album.id, Some(11)).await;
    let first = file(
        &storage,
        &album.tracks[0],
        "/music/Part 2/01 - Track 1.flac",
        Some(grab_id),
    )
    .await;
    let second = file(
        &storage,
        &album.tracks[1],
        "/music/Part 2/02 - Track 2.flac",
        Some(grab_id),
    )
    .await;
    let (first_at, second_at) = (
        "/music/Part 2/02 - Track 2 (1).flac",
        "/music/Part 2/01 - Track 1 (1).flac",
    );

    let recorded = storage
        .track_files()
        .record_rejudged(&set(
            &[
                refile(&first, &album.tracks[1], first_at),
                refile(&second, &album.tracks[0], second_at),
            ],
            &[],
            &album.tracks,
            &[],
        ))
        .await
        .expect("the set records");

    assert_eq!(
        (
            true,
            vec![(second.id, second_at.to_owned())],
            vec![(first.id, first_at.to_owned())],
            vec![TrackHistoryKind::Imported],
            vec![TrackHistoryKind::Imported],
        ),
        (
            recorded,
            on_track(&storage, &album.tracks[0]).await,
            on_track(&storage, &album.tracks[1]).await,
            kinds(&storage, &album.tracks[0]).await,
            kinds(&storage, &album.tracks[1]).await,
        ),
        "each row keeps its id and takes the other track under its new name, with one Imported \
         row on each track it lands on and no Deleted row",
    );
    let kept: Vec<Option<i64>> = storage
        .track_files()
        .by_track(album.tracks[0].id)
        .await
        .expect("files")
        .into_iter()
        .map(|file| file.grab_id)
        .collect();
    assert_eq!(vec![Some(grab_id)], kept, "the row keeps its grab link");
}

#[tokio::test]
async fn a_rejudged_set_refuses_a_track_that_holds_a_file_it_does_not_take_away() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = album(&storage, "Gypsy Breaks", &[Some(300_000), Some(279_000)]).await;
    let moving = file(
        &storage,
        &album.tracks[0],
        "/music/Gypsy Breaks/01.flac",
        None,
    )
    .await;
    let landed = file(
        &storage,
        &album.tracks[1],
        "/music/Gypsy Breaks/02.flac",
        None,
    )
    .await;

    let recorded = storage
        .track_files()
        .record_rejudged(&set(
            &[refile(
                &moving,
                &album.tracks[1],
                "/music/Gypsy Breaks/02 - Track 2.flac",
            )],
            &[],
            &album.tracks,
            &[],
        ))
        .await
        .expect("the set reads");

    assert_eq!(
        (
            false,
            vec![(moving.id, moving.path.clone())],
            vec![(landed.id, landed.path.clone())],
        ),
        (
            recorded,
            on_track(&storage, &album.tracks[0]).await,
            on_track(&storage, &album.tracks[1]).await,
        ),
        "a file landed on the destination since the plan refuses the whole set",
    );
}

#[tokio::test]
async fn a_rejudged_set_refuses_a_path_a_row_it_takes_away_still_holds() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = album(&storage, "Volume 6", &[Some(300_000), Some(400_000)]).await;
    let leaving = file(&storage, &album.tracks[0], "/music/Volume 6/01.flac", None).await;
    let moving = file(&storage, &album.tracks[1], "/music/Volume 6/02.flac", None).await;

    let refused = storage
        .track_files()
        .record_rejudged(&set(
            &[refile(&moving, &album.tracks[0], &leaving.path)],
            std::slice::from_ref(&leaving),
            &album.tracks,
            &[],
        ))
        .await;

    assert!(
        matches!(refused, Err(StorageError::AlreadyExists(_))),
        "a file never takes a path while the row of another file names it: {refused:?}",
    );
    assert_eq!(
        (
            vec![(leaving.id, leaving.path.clone())],
            vec![(moving.id, moving.path.clone())],
        ),
        (
            on_track(&storage, &album.tracks[0]).await,
            on_track(&storage, &album.tracks[1]).await,
        ),
        "the refused set writes nothing",
    );
}

#[tokio::test]
async fn a_rejudged_set_refuses_a_track_changed_since_the_plan() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = album(&storage, "Session One", &[Some(261_000), Some(311_000)]).await;
    let doomed = file(
        &storage,
        &album.tracks[0],
        "/music/Session One/01.flac",
        None,
    )
    .await;
    let mut planned = album.tracks.clone();
    planned[0].duration_ms = Some(250_000);

    let recorded = storage
        .track_files()
        .record_rejudged(&set(&[], std::slice::from_ref(&doomed), &planned, &[]))
        .await
        .expect("the set reads");

    assert_eq!(
        (false, vec![(doomed.id, doomed.path.clone())]),
        (recorded, on_track(&storage, &album.tracks[0]).await),
        "a track whose length changed since the plan refuses the set",
    );
}

#[tokio::test]
async fn a_set_aside_monitors_again_an_album_cider_unmonitored_and_not_one_the_operator_did() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let by_cider = album(&storage, "Remixed", &[Some(347_000)]).await;
    let by_hand = album(&storage, "Sign", &[Some(282_000)]).await;
    storage
        .activity_events()
        .auto_unmonitor(
            ActivitySubject::Album(by_cider.id),
            AutoUnmonitorReason::CutoffReached,
            at(3_000),
        )
        .await
        .expect("cider unmonitors");
    storage
        .albums()
        .set_monitored(by_hand.id, false)
        .await
        .expect("the operator unmonitors");
    let mut doomed = Vec::new();
    for album in [&by_cider, &by_hand] {
        doomed.push(
            file(
                &storage,
                &album.tracks[0],
                &format!("/music/{}/01.flac", album.id),
                None,
            )
            .await,
        );
    }
    let tracks: Vec<Track> = [&by_cider, &by_hand]
        .iter()
        .flat_map(|album| album.tracks.clone())
        .collect();
    let settled = vec![AlbumEvent {
        album_id: by_cider.id,
        settled: CopySettled::SetAside {
            from: doomed[0].path.clone(),
            to: format!("{}.set-aside", doomed[0].path),
        },
    }];

    let recorded = storage
        .track_files()
        .record_rejudged(&set(&[], &doomed, &tracks, &settled))
        .await
        .expect("the set records");
    let monitored = |album_id| {
        let storage = &storage;
        async move {
            storage
                .albums()
                .by_id(album_id)
                .await
                .expect("by_id")
                .expect("the album")
                .monitored
        }
    };

    assert_eq!(
        (true, true, false, Vec::<TrackHistoryKind>::new()),
        (
            recorded,
            monitored(by_cider.id).await,
            monitored(by_hand.id).await,
            kinds(&storage, &by_cider.tracks[0]).await,
        ),
        "the lost-file rule monitors again only what cider unmonitored, and the removal \
         writes no Deleted row",
    );
    assert_eq!(
        vec![SetAsideFile {
            album_id: by_cider.id,
            from: doomed[0].path.clone(),
            to: format!("{}.set-aside", doomed[0].path),
        }],
        storage
            .activity_events()
            .set_aside_files()
            .await
            .expect("events"),
        "the set-aside event reads back with both names",
    );
}

#[tokio::test]
async fn a_replacement_takes_the_held_file_s_track_and_writes_upgraded() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fan = album(&storage, "Hybrid Theory 2023", &[Some(231_605)]).await;
    let studio = album(&storage, "Hybrid Theory 2000", &[Some(216_000)]).await;
    let grab_id = grab(&storage, fan.id, Some(11)).await;
    let better = file(
        &storage,
        &fan.tracks[0],
        "/music/2023/08 - In the End.flac",
        Some(grab_id),
    )
    .await;
    let held = file(
        &storage,
        &studio.tracks[0],
        "/music/2000/08 - In the End.flac",
        None,
    )
    .await;
    let landed_at = "/music/2000/08 - In the End (1).flac";
    let by = NewTrackFile {
        track_id: studio.tracks[0].id,
        path: landed_at.to_owned(),
        size_bytes: 48,
        quality: Some(QualityTier::Flac),
        parsed: None,
        imported_at: at(5_000),
        grab_id: Some(grab_id),
    };
    let tracks: Vec<Track> = fan.tracks.iter().chain(&studio.tracks).cloned().collect();

    let recorded = storage
        .track_files()
        .record_rejudged(&RejudgedSet {
            refiles: &[],
            replacements: &[Replacement {
                replaced: held.clone(),
                by,
            }],
            removals: std::slice::from_ref(&better),
            tracks: &tracks,
            settled: &[],
            at: at(5_000),
        })
        .await
        .expect("the set records");

    assert_eq!(
        (
            true,
            Vec::<(i64, String)>::new(),
            vec![landed_at.to_owned()],
            vec![TrackHistoryKind::Upgraded],
        ),
        (
            recorded,
            on_track(&storage, &fan.tracks[0]).await,
            on_track(&storage, &studio.tracks[0])
                .await
                .into_iter()
                .map(|(_id, path)| path)
                .collect::<Vec<_>>(),
            kinds(&storage, &studio.tracks[0]).await,
        ),
        "the better copy's row replaces the held one with an Upgraded row, and its own row goes",
    );
}

#[tokio::test]
async fn only_files_an_album_grab_landed_before_the_migration_was_applied_are_listed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    sqlx::query(
        "UPDATE _sqlx_migrations SET installed_on = datetime(?1, 'unixepoch') WHERE version = ?2",
    )
    .bind(APPLIED_AT)
    .bind(MIGRATION)
    .execute(storage.pool().write())
    .await
    .expect("the migration's instant is set");
    let main = album(
        &storage,
        "Main",
        &[Some(1_000), Some(2_000), Some(3_000), None, Some(5_000)],
    )
    .await;
    let other = album(&storage, "Other", &[Some(1_000)]).await;
    let older = grab(&storage, main.id, Some(11)).await;
    let judged_again = grab(&storage, main.id, Some(12)).await;
    let item = grab(&storage, main.id, Some(11)).await;
    let _coverage = storage
        .grab_tracks()
        .insert(&NewGrabTrack {
            grab_id: item,
            track_id: main.tracks[4].id,
            file: "05.flac",
        })
        .await
        .expect("coverage");
    let foreign = grab(&storage, other.id, Some(11)).await;
    let listed = [
        file(&storage, &main.tracks[0], "/m/01.flac", Some(older)).await,
        file(&storage, &main.tracks[1], "/m/02.flac", Some(judged_again)).await,
    ];
    for (path, landed) in [
        ("/m/03.flac", APPLIED_AT),
        ("/m/03b.flac", APPLIED_AT + 1_000),
    ] {
        storage
            .track_files()
            .insert(&NewTrackFile {
                imported_at: at(landed),
                grab_id: Some(older),
                ..test_util::track_file(
                    main.tracks[2].id,
                    path.to_owned(),
                    10,
                    Some(QualityTier::Flac),
                    None,
                    at(landed),
                )
            })
            .await
            .expect("a file landed once the migration was applied");
    }
    file(&storage, &main.tracks[3], "/m/04.flac", Some(older)).await;
    file(&storage, &main.tracks[4], "/m/05.flac", Some(item)).await;
    file(&storage, &main.tracks[0], "/m/01b.flac", Some(foreign)).await;
    file(&storage, &other.tracks[0], "/o/01.flac", None).await;

    assert_eq!(
        listed.to_vec(),
        storage
            .track_files()
            .landed_by_album_grabs_before(MIGRATION)
            .await
            .expect("candidates"),
        "a file a grab of its own album landed before the instant, on a track of known length, \
         whatever its grab's matcher; never one landed at it or later, an item grab's, another \
         album's grab's or an ungrabbed one",
    );
}
