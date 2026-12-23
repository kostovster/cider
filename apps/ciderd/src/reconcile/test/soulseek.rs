use cider_core::{GrabStatus, GrabTargetKind};
use cider_download::TransferOutcome;
use cider_search::QueueStateView;
use cider_storage::test_util::{self, TestStorage, storage};
use cider_storage::{ConsecutiveFailures, GrabTarget, NewGrab};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::{DownloadClientKind, ReconcileConfig};
use super::{
    BATCH, BATCH_FILE, NOW, config, downloads_with_the_batch_file, errored, grab_status, item_on,
    mount_batch, reconcile_items, seed_album_with_a_track, seed_download_client, seed_grab,
    undelivered,
};

#[tokio::test]
async fn an_errored_soulseek_batch_of_a_retired_grab_is_removed_with_its_files() {
    // The vanished-then-reappeared batch: its grab retired as `Removed` (no
    // client removal), then the peer came back and the batch errored. Nothing
    // else ever looks at an errored batch whose grab is no longer open.
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = downloads_with_the_batch_file();
    let slskd = MockServer::builder().start().await;
    mount_batch(&slskd, 1).await;
    let client = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &slskd,
        Some(downloads.path()),
    )
    .await;
    seed_grab(&storage, client, BATCH, GrabStatus::Failed).await;

    reconcile_items(&storage, &[item_on(client, BATCH, errored())], &config()).await;

    slskd.verify().await;
    assert!(
        !downloads.path().join("Album").exists(),
        "remove_failed_from_client on: the batch's completed file goes with it",
    );
}

#[tokio::test]
async fn an_errored_soulseek_batch_of_a_retired_grab_is_left_when_failed_removal_is_off() {
    // With remove_failed_from_client off, a retirement deliberately leaves an
    // errored download in its client; the sweep must not undo that a tick
    // later.
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = downloads_with_the_batch_file();
    let slskd = MockServer::builder().start().await;
    mount_batch(&slskd, 0).await;
    let client = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &slskd,
        Some(downloads.path()),
    )
    .await;
    seed_grab(&storage, client, BATCH, GrabStatus::Failed).await;
    let keep = ReconcileConfig {
        remove_failed_from_client: false,
        ..config()
    };

    reconcile_items(&storage, &[item_on(client, BATCH, errored())], &keep).await;

    slskd.verify().await;
    assert!(
        downloads.path().join("Album/01.flac").exists(),
        "remove_failed_from_client off: neither the records nor the file are touched",
    );
}

#[tokio::test]
async fn an_errored_soulseek_batch_of_an_open_grab_is_left_to_the_retirement_path() {
    // The open grab, its batch holding no timed-out file, is retired this
    // tick and its removal is the retirement's; the sweep, judging against
    // the same tick's open-grab snapshot, must not remove the batch a second
    // time.
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = downloads_with_the_batch_file();
    let slskd = MockServer::builder().start().await;
    mount_batch(&slskd, 1).await;
    let client = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &slskd,
        Some(downloads.path()),
    )
    .await;
    seed_grab(&storage, client, BATCH, GrabStatus::Grabbed).await;

    reconcile_items(&storage, &[item_on(client, BATCH, errored())], &config()).await;

    slskd.verify().await;
    assert_eq!(
        GrabStatus::Failed,
        storage
            .grab_history()
            .by_client_handle(client, BATCH)
            .await
            .expect("grab lookup")
            .expect("grab row")
            .status,
        "the open grab is retired by the normal path",
    );
}

#[tokio::test]
async fn a_soulseek_batch_that_waited_out_its_day_retires_without_a_retry() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let slskd = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&slskd)
        .await;
    let client = seed_download_client(&storage, DownloadClientKind::Soulseek, &slskd, None).await;
    seed_grab(&storage, client, BATCH, GrabStatus::Grabbed).await;
    let keep = ReconcileConfig {
        remove_failed_from_client: false,
        ..config()
    };

    reconcile_items(
        &storage,
        &[item_on(
            client,
            BATCH,
            undelivered(&[TransferOutcome::TimedOut, TransferOutcome::LeftWaiting]),
        )],
        &keep,
    )
    .await;

    slskd.verify().await;
    assert_eq!(
        GrabStatus::Failed,
        grab_status(&storage, client).await,
        "a batch that waited out its day asks for nothing again and retires at once",
    );
}

#[tokio::test]
async fn an_errored_soulseek_batch_asks_its_peer_again_for_the_timed_out_files_once() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = downloads_with_the_batch_file();
    let slskd = MockServer::builder().start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [{"directory": "Album", "files": [
                {"id": "f1", "filename": "Album\\01.flac", "state": "Completed, Rejected",
                 "size": BATCH_FILE.len(), "bytesTransferred": 0},
                {"id": "f2", "filename": "Album\\02.flac", "state": "Completed, TimedOut",
                 "size": BATCH_FILE.len(), "bytesTransferred": 0}
            ]}]}
        ])))
        .expect(2)
        .mount(&slskd)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v0/transfers/downloads/batches"))
        .and(wiremock::matchers::body_json(serde_json::json!({
            "username": "peer",
            "files": [{"filename": "Album\\02.flac", "size": BATCH_FILE.len()}],
            "options": {"destination": "Album"}
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
            "failures": []
        })))
        .expect(1)
        .mount(&slskd)
        .await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&slskd)
        .await;
    let client = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &slskd,
        Some(downloads.path()),
    )
    .await;
    seed_grab(&storage, client, BATCH, GrabStatus::Grabbed).await;
    let items = [item_on(
        client,
        BATCH,
        undelivered(&[TransferOutcome::Rejected, TransferOutcome::TimedOut]),
    )];

    reconcile_items(&storage, &items, &config()).await;
    let after_the_retry = grab_status(&storage, client).await;
    reconcile_items(&storage, &items, &config()).await;

    slskd.verify().await;
    assert_eq!(
        (GrabStatus::Grabbed, GrabStatus::Failed),
        (after_the_retry, grab_status(&storage, client).await),
        "the grab waits one tick for its retry, then retires",
    );
}

#[tokio::test]
async fn a_soulseek_peer_fault_does_not_hold_the_album_back_from_its_next_search() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = downloads_with_the_batch_file();
    let slskd = MockServer::builder().start().await;
    mount_batch(&slskd, 1).await;
    let client = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &slskd,
        Some(downloads.path()),
    )
    .await;
    let album_id = seed_album_with_a_track(&storage).await;
    storage
        .grab_history()
        .insert(&NewGrab {
            download_client: client,
            external_id: Some(BATCH.to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            ..test_util::new_grab(&format!("rid-{BATCH}"), "Artist - Album", NOW)
        })
        .await
        .expect("album grab");

    reconcile_items(&storage, &[item_on(client, BATCH, errored())], &config()).await;

    assert_eq!(
        (
            GrabStatus::Failed,
            vec![format!("rid-{BATCH}")],
            ConsecutiveFailures::none(),
        ),
        (
            grab_status(&storage, client).await,
            storage
                .blocklist()
                .list()
                .await
                .expect("blocklist")
                .into_iter()
                .map(|entry| entry.release_id)
                .collect::<Vec<_>>(),
            storage
                .track_history()
                .album_failures(album_id)
                .await
                .expect("failure history"),
        ),
        "the peer's folder is blocklisted, and the album keeps no failure streak",
    );
}

#[tokio::test]
async fn an_errored_soulseek_batch_with_no_grab_is_never_touched() {
    // The operator's own slskd download: cider never grabbed it.
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = downloads_with_the_batch_file();
    let slskd = MockServer::builder().start().await;
    mount_batch(&slskd, 0).await;
    let client = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &slskd,
        Some(downloads.path()),
    )
    .await;

    reconcile_items(&storage, &[item_on(client, BATCH, errored())], &config()).await;

    slskd.verify().await;
    assert!(
        downloads.path().join("Album/01.flac").exists(),
        "a download with no grab row keeps its file",
    );
}

#[tokio::test]
async fn a_completed_soulseek_batch_of_a_retired_grab_is_left_to_the_music_import_loop() {
    // The music import loop claims a completed download whose grab went
    // terminal (`LoopClaim::Terminal`) and imports or drains it; removing it
    // here would race that import and could delete an album it was about to
    // land.
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = downloads_with_the_batch_file();
    let slskd = MockServer::builder().start().await;
    mount_batch(&slskd, 0).await;
    let client = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &slskd,
        Some(downloads.path()),
    )
    .await;
    seed_grab(&storage, client, BATCH, GrabStatus::Failed).await;

    reconcile_items(
        &storage,
        &[item_on(client, BATCH, QueueStateView::Completed)],
        &config(),
    )
    .await;

    slskd.verify().await;
    assert!(
        downloads.path().join("Album/01.flac").exists(),
        "a completed batch keeps its file for the music import loop",
    );
}
