use std::time::Duration;

use jiff::Timestamp;
use tempfile::TempDir;

use cider_core::GrabStatus;
use cider_download::DownloadClient;
use cider_events::NoopLibraryPublisher;
use cider_storage::test_util::{TestStorage, at, storage};
use cider_test_support::FakeDownloadClient;

use crate::music::import;
use crate::music::import::settle::ZERO_PROGRESS_RETIRE_TICKS;
use crate::music::import::test::{
    ITEM_FILE, cover_track_with, far_edition, removed_handles, write_item_flac_lasting,
};
use crate::music::refresh::refresh_once;
use crate::music::test::{
    collaborators, grab_status, insert_album_grab, instrumental_edition, provider_with_tracks,
    seed_artist_and_album, seed_populated_album, track_meta, write_plain_flac,
};

#[tokio::test]
async fn an_item_download_waits_while_musicbrainz_does_not_answer() {
    const HANDLE: &str = "slsk://peer/Late Night Tales (unanswered)";
    const WAITING: &str = "MusicBrainz did not answer for its tracks' lengths";
    const PIGS: &str = "5b2f6c4e-7d8a-4e1b-9c3d-2a1f0e9d8c7b";
    let capture = crate::acquire::shared::test::capture();
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let album_id = seed_artist_and_album(&storage, &lib.path().to_string_lossy()).await;
    let provider = provider_with_tracks(vec![
        cider_core::TrackMetadata {
            mb_id: Some(cider_core::MbId::try_from(PIGS).expect("mbid")),
            ..track_meta(1, 1, "Pigs on the Wing 1")
        },
        track_meta(1, 2, "Dogs"),
    ]);
    let _ = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    let tracks = storage.tracks().by_album(album_id).await.expect("tracks");
    insert_album_grab(&storage, album_id, HANDLE, GrabStatus::Grabbed).await;
    cover_track_with(&storage, HANDLE, tracks[0].id, ITEM_FILE).await;
    let dl = TempDir::new().expect("download dir");
    let folder = dl.path().join("Late Night Tales");
    std::fs::create_dir_all(&folder).expect("mkdir the folder");
    write_item_flac_lasting(
        &folder.join(ITEM_FILE),
        "Pigs on the Wing 1",
        Duration::from_millis(202_414),
    );
    let client = FakeDownloadClient::new();
    client.add_completed(HANDLE, "Late Night Tales", folder);
    let collaborators = collaborators(
        &storage,
        provider.failing(
            cider_test_support::fake_music_metadata::MusicCall::RecordingListedLengths,
            cider_test_support::FakeFailure::RateLimited,
        ),
    );
    let mut tracker = super::ZeroProgressTracker::default();
    let waiting = || {
        capture
            .text()
            .lines()
            .filter(|line| line.contains(HANDLE) && line.contains(WAITING))
            .count()
    };

    import::import_completed_with_client(&collaborators, &client, &mut tracker)
        .await
        .expect("the unanswered tick");
    let waited = (
        grab_status(&storage, HANDLE).await,
        removed_handles(&client),
        waiting(),
    );
    for unanswered in tracker.unanswered_since.values_mut() {
        unanswered.since =
            Timestamp::from_second(unanswered.since.as_second() - super::LISTINGS_WAIT_SECS)
                .expect("a day earlier");
    }
    import::import_completed_with_client(&collaborators, &client, &mut tracker)
        .await
        .expect("the tick past the wait");

    assert_eq!(
        (
            (GrabStatus::Grabbed, Vec::new(), 1),
            (GrabStatus::Failed, vec![(HANDLE.to_owned(), true)]),
        ),
        (
            waited,
            (
                grab_status(&storage, HANDLE).await,
                removed_handles(&client)
            ),
        ),
        "a copy 2.4 s off waits while MusicBrainz does not answer for its recording, with \
             one WARN, and past the wait the stored length alone refuses it and retires the grab",
    );
    storage.close().await;
}

fn busy(
    provider: &cider_test_support::FakeMusicMetadataProvider,
) -> cider_test_support::FakeMusicMetadataProvider {
    provider.clone().failing(
        cider_test_support::fake_music_metadata::MusicCall::ReleaseGroupListings,
        cider_test_support::FakeFailure::RateLimited,
    )
}

#[tokio::test]
async fn a_musicbrainz_failure_between_refusals_leaves_the_retirement_at_the_third_count() {
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, "hash-far", GrabStatus::Grabbed).await;
    let (_dl, release) = far_edition();
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed("hash-far", "Animals (Hi-Res)", release);
    let answering = collaborators(&storage, provider.clone());
    let failing = collaborators(&storage, busy(&provider));
    let mut tracker = super::ZeroProgressTracker::default();

    let mut statuses = Vec::new();
    for collaborators in [&answering, &failing, &answering, &answering] {
        import::import_completed_with_client(collaborators, &client, &mut tracker)
            .await
            .expect("tick");
        statuses.push(grab_status(&storage, "hash-far").await);
    }

    assert_eq!(
        vec![
            GrabStatus::Grabbed,
            GrabStatus::Grabbed,
            GrabStatus::Grabbed,
            GrabStatus::Failed
        ],
        statuses,
        "refused, unanswered, refused, refused: the unanswered tick neither counts nor \
             clears the count, so the fourth tick is the third count and retires",
    );
    storage.close().await;
}

#[tokio::test]
async fn past_the_wait_the_stored_lengths_alone_judge_the_download() {
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, "hash-far", GrabStatus::Grabbed).await;
    let (_dl, release) = far_edition();
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed("hash-far", "Animals (Hi-Res)", release);
    let busy = busy(&provider);
    let calls = busy.clone();
    let collaborators = collaborators(&storage, busy);
    let mut tracker = super::ZeroProgressTracker::default();

    import::import_completed_with_client(&collaborators, &client, &mut tracker)
        .await
        .expect("unanswered tick");
    let asked =
        calls.calls(cider_test_support::fake_music_metadata::MusicCall::ReleaseGroupListings);
    for unanswered in tracker.unanswered_since.values_mut() {
        unanswered.since =
            Timestamp::from_second(unanswered.since.as_second() - super::LISTINGS_WAIT_SECS)
                .expect("a day earlier");
    }
    for _ in 0..ZERO_PROGRESS_RETIRE_TICKS {
        import::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("tick");
    }

    assert_eq!(
        (1, 1, GrabStatus::Failed),
        (
            asked,
            calls.calls(cider_test_support::fake_music_metadata::MusicCall::ReleaseGroupListings),
            grab_status(&storage, "hash-far").await,
        ),
        "once a day passed since MusicBrainz stopped answering, the stored lengths alone \
             refuse the files without asking again, and the download retires",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_musicbrainz_failure_warns_once_and_says_when_the_download_is_judged() {
    const MARKER: &str = "hash-listings-warn-once";
    const WAITING: &str = "MusicBrainz did not answer for its tracks' lengths";
    const JUDGED: &str = "judged a download MusicBrainz had not answered for";
    let capture = crate::acquire::shared::test::capture();
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, MARKER, GrabStatus::Grabbed).await;
    let (_dl, release) = far_edition();
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed(MARKER, "Animals (Hi-Res)", release);
    let collaborators = collaborators(
        &storage,
        provider.failing_first(
            cider_test_support::fake_music_metadata::MusicCall::ReleaseGroupListings,
            cider_test_support::FakeFailure::RateLimited,
            2,
        ),
    );
    let mut tracker = super::ZeroProgressTracker::default();
    let lines = |needle: &str| {
        capture
            .text()
            .lines()
            .filter(|line| line.contains(MARKER) && line.contains(needle))
            .count()
    };

    let mut seen = Vec::new();
    for _ in 0..3 {
        import::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("tick");
        seen.push((lines(WAITING), lines(JUDGED)));
    }

    assert_eq!(
        vec![(1, 0), (1, 0), (1, 1)],
        seen,
        "one warning for the run of unanswered ticks, then one line once the download \
             is judged",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_unchanged_zero_import_result_is_logged_once_and_again_when_it_changes() {
    const BATCH: &str = "slsk://peer/MARK_zero_import_logged_once";
    let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed(BATCH, "Animals", arrived.1.clone());
    let collaborators = collaborators(&storage, provider);
    let mut zero_progress = super::ZeroProgressTracker::default();
    let capture = crate::acquire::shared::test::capture();
    let zero_import_lines = || {
        capture
            .text()
            .lines()
            .filter(|line| {
                line.contains(BATCH)
                    && line.contains(" INFO ")
                    && line.contains("imported no new files from a completed download")
            })
            .count()
    };
    let mut tick = async |ticks: u32| {
        for _ in 0..ticks {
            import::import_completed_with_client(&collaborators, &client, &mut zero_progress)
                .await
                .expect("import tick");
        }
    };

    tick(ZERO_PROGRESS_RETIRE_TICKS + 1).await;
    let unchanged = zero_import_lines();
    write_plain_flac(
        &arrived.1.join("02 Dogs (Instrumental).flac"),
        2,
        "Dogs (Instrumental)",
    );
    tick(2).await;
    let changed = zero_import_lines();
    let handle = DownloadClient::queue(&client)
        .await
        .expect("queue")
        .into_iter()
        .map(|item| item.handle)
        .find(|handle| handle.external_id == BATCH)
        .expect("the batch is listed");
    DownloadClient::remove(&client, &handle, false)
        .await
        .expect("remove");
    tick(1).await;
    client.add_completed(BATCH, "Animals", arrived.1.clone());
    tick(2).await;

    assert_eq!(
        (1, 2, 3),
        (unchanged, changed, zero_import_lines()),
        "one line for the unchanged result, one more once its file count changes, \
             and one more once the download is listed again after its client dropped it; \
             captured:\n{}",
        capture.text(),
    );
    storage.close().await;
}

#[test]
fn zero_import_reasons_tally_counts_every_outcome_variant() {
    use cider_import::music::{LandedTrack, MusicImportOutcome as Outcome};
    let landed = LandedTrack {
        track_id: 1,
        disc: 1,
        track: 1,
        title: "T".to_owned(),
        artist: None,
        path: "/x".to_owned(),
        source: "/x".to_owned(),
        size_bytes: 1,
        quality: None,
    };
    let outcomes = vec![
        Outcome::NoTrackMatch {
            source: "a".to_owned(),
        },
        Outcome::NoTrackMatch {
            source: "b".to_owned(),
        },
        Outcome::LengthRefused {
            album_id: 1,
            track_id: 3,
            source: "g".to_owned(),
            file_ms: 184_200,
            track_ms: 282_485,
        },
        Outcome::ContestedSlot {
            album_id: 1,
            track_id: 1,
            source: "e".to_owned(),
            duration_ms: None,
            held: false,
        },
        Outcome::ContestedSlot {
            album_id: 1,
            track_id: 2,
            source: "f".to_owned(),
            duration_ms: None,
            held: true,
        },
        Outcome::Conflict {
            album_id: 1,
            source: "c".to_owned(),
            destination: "d".to_owned(),
        },
        Outcome::SkippedIdentical {
            album_id: 1,
            landed: landed.clone(),
        },
        Outcome::Imported {
            album_id: 1,
            landed,
        },
    ];
    let reasons = super::ZeroImportReasons::tally(&outcomes);
    assert_eq!(
        super::ZeroImportReasons {
            no_track_match: 2,
            length_refused: 1,
            held_track: 1,
            competing_claim: 1,
            conflict: 1,
            skipped_identical: 1,
            imported: 1,
        },
        reasons,
    );
    assert_eq!(
        "no_track_match=2 length_refused=1 held_track=1 competing_claim=1 conflict=1 \
             skipped_identical=1 imported=1",
        reasons.to_string(),
    );
}

#[test]
fn a_zero_import_tally_counts_a_replacement_as_imported() {
    use cider_import::music::{LandedTrack, MusicImportOutcome as Outcome};
    let outcomes = vec![Outcome::Replaced {
        album_id: 1,
        landed: LandedTrack {
            track_id: 1,
            disc: 1,
            track: 1,
            title: "T".to_owned(),
            artist: None,
            path: "/album/01 - T.flac".to_owned(),
            source: "/download/01 - T.flac".to_owned(),
            size_bytes: 1,
            quality: None,
        },
        replaced: "/album/01 T.mp3".to_owned(),
    }];
    assert_eq!(
        super::ZeroImportReasons {
            imported: 1,
            ..super::ZeroImportReasons::default()
        },
        super::ZeroImportReasons::tally(&outcomes),
    );
}
