use axum::extract::{Path, State};
use cider_api::acquisition_routes::album::album_acquisition;
use cider_api::acquisition_routes::view::AcquisitionVerdict;
use cider_api::ws::EventHub;
use cider_core::{GrabStatus, GrabTargetKind, QualityTier};
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{GrabTarget, NewGrab, Storage};
use cider_test_support::FakeDownloadClient;
use cider_test_support::mocks::tv_newznab_mock;
use jiff::Timestamp;

use crate::acquire::strategy::TickMetrics;
use crate::acquire::test_support::no_throttle;

use super::super::{album_is_wanted, music_search_once};
use super::{
    RELEASE_MAGNET, RELEASE_TITLE, qbit_router, quiet_collaborators, seed_artist_album_tracks,
    seed_artist_album_tracks_released, seed_download_client, seed_indexer,
};

// 2100-01-01, after any clock these tests run on.
const FUTURE: i64 = 4_102_444_800;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    AllFiled,
    OneMissing,
    OnlyOptionalMissing,
    FutureDated,
    Unmonitored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GateReads {
    loop_wants: bool,
    verdict: AcquisitionVerdict,
}

#[tokio::test]
async fn the_loops_album_gate_agrees_with_the_acquisition_read() {
    let mut seen = Vec::new();
    for shape in [
        Shape::AllFiled,
        Shape::OneMissing,
        Shape::OnlyOptionalMissing,
        Shape::FutureDated,
        Shape::Unmonitored,
    ] {
        seen.push((shape, gate_reads(shape).await));
    }

    let reads = |loop_wants, verdict| GateReads {
        loop_wants,
        verdict,
    };
    assert_eq!(
        vec![
            (Shape::AllFiled, reads(false, AcquisitionVerdict::Complete)),
            (
                Shape::OneMissing,
                reads(true, AcquisitionVerdict::Searching)
            ),
            (
                Shape::OnlyOptionalMissing,
                reads(false, AcquisitionVerdict::Complete)
            ),
            (
                Shape::FutureDated,
                reads(false, AcquisitionVerdict::Waiting)
            ),
            (
                Shape::Unmonitored,
                reads(false, AcquisitionVerdict::NotMonitored)
            ),
        ],
        seen,
        "the loop wants only the album the acquisition read shows searching",
    );
}

async fn gate_reads(shape: Shape) -> GateReads {
    let TestStorage { storage, dir: _dir } = storage().await;
    let released = if shape == Shape::FutureDated {
        at(FUTURE)
    } else {
        at(100)
    };
    let (_artist_id, album_id, tracks) =
        seed_artist_album_tracks_released(&storage, 2, Some(released)).await;
    file_track(&storage, tracks[0], "01 Track 1.flac").await;
    match shape {
        Shape::AllFiled => file_track(&storage, tracks[1], "02 Track 2.flac").await,
        Shape::OnlyOptionalMissing => {
            storage
                .tracks()
                .mark_edition_extras(album_id, &[tracks[1]], at(6_000))
                .await
                .expect("mark optional");
        }
        Shape::Unmonitored => {
            storage
                .albums()
                .set_monitored(album_id, false)
                .await
                .expect("unmonitor");
        }
        Shape::OneMissing | Shape::FutureDated => {}
    }
    let loop_wants = album_is_wanted(&storage, album_id, Timestamp::now())
        .await
        .expect("wanted check");
    let view = album_acquisition(
        State(storage.clone()),
        State(EventHub::new()),
        Path(album_id),
    )
    .await
    .expect("acquisition read")
    .0;
    storage.close().await;
    GateReads {
        loop_wants,
        verdict: view.verdict,
    }
}

async fn file_track(storage: &Storage, track_id: i64, name: &str) {
    storage
        .track_files()
        .insert(&test_util::track_file(
            track_id,
            format!("/music/Pink Floyd/Animals/{name}"),
            30_000_000,
            Some(QualityTier::Flac),
            None,
            at(5_000),
        ))
        .await
        .expect("track file");
}

// Acceptance: a fully-downloaded album (every track has a file) is not a grab
// candidate.
#[tokio::test]
async fn fully_downloaded_album_is_not_grabbed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 1).await;
    // Attach a file to the single track so the album is complete.
    let file = storage
        .track_files()
        .insert(&cider_storage::test_util::track_file(
            track_ids[0],
            "/music/Pink Floyd/Animals/01 Track 1.flac".to_owned(),
            30_000_000,
            Some(QualityTier::Flac),
            None,
            at(5_000),
        ))
        .await
        .expect("track file");
    assert!(file.id > 0);
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();

    let routed = qbit_router(&client);
    let metrics = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

    assert_eq!(
        0, metrics.considered,
        "a fully-downloaded album is not a candidate",
    );
    assert_eq!(0, metrics.grabbed, "nothing grabbed");
    assert_eq!(0, client.enqueued_count(), "no enqueue");
    storage.close().await;
}

// Acceptance (release-date gate): an album whose release date is still in the
// future is not a search candidate — there is no release to find yet.
#[tokio::test]
async fn future_dated_album_is_not_searched() {
    let TestStorage { storage, dir: _dir } = storage().await;
    // Released at 20_000, well after the 10_000 tick.
    let _seeded = seed_artist_album_tracks_released(&storage, 2, Some(at(20_000))).await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();

    let routed = qbit_router(&client);
    let metrics = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

    assert_eq!(
        0, metrics.considered,
        "a future-dated album is not a search candidate",
    );
    assert_eq!(0, metrics.grabbed, "nothing grabbed");
    assert_eq!(0, client.enqueued_count(), "no enqueue");
    storage.close().await;
}

// Acceptance (partial-album freeze fix): after a partial import the album stays
// frozen while its grab is open, and re-opens once the import loop flips the
// grab to `imported`, so a still-file-less track is re-acquired on a later
// cycle rather than being frozen forever by the first grab.
#[tokio::test]
async fn partial_album_re_opens_after_the_grab_is_imported() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();

    // Tick 1: the wanted album is grabbed and an open grab is recorded.
    let routed = qbit_router(&client);
    let first = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;
    assert_eq!(1, first.grabbed, "first tick grabs the album");

    // A PARTIAL import lands: track 1 gets a file, track 2 stays file-less.
    storage
        .track_files()
        .insert(&cider_storage::test_util::track_file(
            track_ids[0],
            "/music/Pink Floyd/Animals/01 Track 1.flac".to_owned(),
            30_000_000,
            Some(QualityTier::Flac),
            None,
            at(11_000),
        ))
        .await
        .expect("track file");

    // Tick 2 while the grab is still open: the album is frozen (a release is in
    // flight) — no re-grab, no duplicate download.
    let routed = qbit_router(&client);
    let within = music_search_once(&collaborators, &routed, no_throttle(), || at(12_000)).await;
    assert_eq!(0, within.grabbed, "an open grab freezes the album");
    assert_eq!(0, within.considered, "and it is not yet a candidate again");
    assert_eq!(1, client.enqueued_count(), "still exactly one enqueue");

    // The import loop flips the grab terminal on success.
    let open = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs");
    assert_eq!(1, open.len(), "the first grab is still open");
    storage
        .grab_history()
        .mark_status(open[0].id, GrabStatus::Imported, 1_000)
        .await
        .expect("flip imported");

    // Tick 3: track 2 is still missing and no grab is open, so the album
    // re-opens and is re-grabbed.
    let routed = qbit_router(&client);
    let after = music_search_once(&collaborators, &routed, no_throttle(), || at(30_000)).await;
    assert_eq!(1, after.grabbed, "a re-opened partial album is re-grabbed");
    assert_eq!(
        2,
        client.enqueued_count(),
        "the album was grabbed again after the grab was imported",
    );
    storage.close().await;
}

// Acceptance: a track-less album (refresh loop has not populated it yet) is
// not a grab candidate — there are no tracks to acquire.
#[tokio::test]
async fn track_less_album_is_not_grabbed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let _seeded = seed_artist_album_tracks(&storage, 0).await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();

    let routed = qbit_router(&client);
    let metrics = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

    assert_eq!(
        TickMetrics::default(),
        metrics,
        "a track-less album is not a candidate",
    );
    assert_eq!(0, client.enqueued_count(), "no enqueue");
    storage.close().await;
}

async fn insert_open_album_grab(storage: &Storage, id: i64, external_id: &str) {
    storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(external_id.to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id,
            }),
            ..test_util::new_grab("rid-open", RELEASE_TITLE, at(3_000).as_second())
        })
        .await
        .expect("insert open grab");
}

#[tokio::test]
async fn album_with_an_open_grab_is_not_wanted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _tracks) = seed_artist_album_tracks(&storage, 2).await;
    insert_open_album_grab(&storage, album_id, "hash-open").await;
    assert!(
        !album_is_wanted(&storage, album_id, at(10_000))
            .await
            .expect("wanted check"),
        "an album with a release in flight must not be re-grabbed",
    );
}

#[tokio::test]
async fn album_re_opens_after_its_grab_is_imported() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _tracks) = seed_artist_album_tracks(&storage, 2).await;
    insert_open_album_grab(&storage, album_id, "hash-open").await;
    storage
        .grab_history()
        .mark_imported_by_client_handle(1, "hash-open", None, 1_000)
        .await
        .expect("flip imported");
    assert!(
        album_is_wanted(&storage, album_id, at(10_000))
            .await
            .expect("wanted check"),
        "an imported grab with a still-missing track re-opens the album",
    );
}

#[tokio::test]
async fn album_re_opens_after_its_grab_fails() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _tracks) = seed_artist_album_tracks(&storage, 2).await;
    insert_open_album_grab(&storage, album_id, "hash-open").await;
    storage
        .grab_history()
        .fail_by_client_handle(1, "hash-open", "stalled", 1_000)
        .await
        .expect("flip failed");
    assert!(
        album_is_wanted(&storage, album_id, at(10_000))
            .await
            .expect("wanted check"),
        "a failed grab re-opens the album for another attempt",
    );
}

#[tokio::test]
async fn an_album_deleted_after_planning_is_not_wanted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _tracks) = seed_artist_album_tracks(&storage, 2).await;
    let _ = storage
        .albums()
        .delete(album_id)
        .await
        .expect("delete album");
    assert!(
        !album_is_wanted(&storage, album_id, at(10_000))
            .await
            .expect("wanted check"),
        "an album whose row is gone is not searched",
    );
}

// A file-less track made optional (not on the standard edition) no longer
// makes its album wanted; wanting it again does.
#[tokio::test]
async fn an_album_missing_only_optional_tracks_is_not_wanted_until_one_is_wanted_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, tracks) = seed_artist_album_tracks(&storage, 2).await;
    storage
        .track_files()
        .insert(&cider_storage::test_util::track_file(
            tracks[0],
            "/music/Pink Floyd/Animals/01 Track 1.flac".to_owned(),
            30_000_000,
            Some(QualityTier::Flac),
            None,
            at(5_000),
        ))
        .await
        .expect("track file");
    let before = album_is_wanted(&storage, album_id, at(10_000))
        .await
        .expect("wanted check");
    storage
        .tracks()
        .mark_edition_extras(album_id, &[tracks[1]], at(6_000))
        .await
        .expect("mark optional");
    let optional = album_is_wanted(&storage, album_id, at(10_000))
        .await
        .expect("wanted check");
    storage
        .tracks()
        .set_edition_extra(album_id, tracks[1], cider_core::EditionExtra::Wanted)
        .await
        .expect("want again");
    let wanted_again = album_is_wanted(&storage, album_id, at(10_000))
        .await
        .expect("wanted check");

    assert_eq!(
        (true, false, true),
        (before, optional, wanted_again),
        "the album is wanted for its missing track, not once that track is optional, \
             and again once the operator wants it",
    );
}
