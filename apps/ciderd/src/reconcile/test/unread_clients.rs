use std::collections::HashMap;

use cider_common::settings_validation::EgressPolicy;
use cider_core::GrabStatus;
use cider_search::{
    AdapterCache, QueueItemView, QueueStateView, SearchService, SearchServiceError,
};
use cider_storage::test_util::{self, TestStorage, storage};
use cider_storage::{DownloadClientUpdate, NewDownloadClient, Storage};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::acquire::SearchWakes;
use crate::acquire::shared::test::ALWAYS_BLOCKED_CLIENT_URL;

use super::super::{
    DownloadClientKind, MissingSince, client_index, reconcile_open_grabs, reconcile_tick,
};
use super::{
    BATCH, BATCH_FILE, NOW, REMOVAL_GRACE_SECS, STALL_TTL_SECS, STARTED_LONG_AGO, at, config,
    grab_state, item_for, left_open, long_running, pass_at, retired_unblocklisted,
    seed_download_client, seed_grab, seed_open_grab, tick, tick_long_missing,
};

#[tokio::test]
async fn a_disabled_busy_clients_grab_stays_open_while_other_clients_are_read() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = TempDir::new().expect("downloads dir");
    let busy_slskd = MockServer::start().await;
    let other_slskd = MockServer::start().await;
    mount_queue(&busy_slskd, queued_batch()).await;
    mount_queue(&other_slskd, serde_json::json!([])).await;
    let busy = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &busy_slskd,
        Some(downloads.path()),
    )
    .await;
    seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &other_slskd,
        Some(downloads.path()),
    )
    .await;
    seed_grab(&storage, busy, BATCH, GrabStatus::Grabbed).await;

    storage
        .download_clients()
        .update(
            busy,
            &DownloadClientUpdate {
                enabled: Some(false),
                ..DownloadClientUpdate::default()
            },
            NOW,
        )
        .await
        .expect("the operator disables the busy client")
        .expect("client row");
    tick(&storage, STARTED_LONG_AGO).await;

    let open: Vec<(i64, Option<String>)> = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs")
        .into_iter()
        .map(|grab| (grab.download_client, grab.external_id))
        .collect();
    assert_eq!(
        vec![(busy, Some(BATCH.to_owned()))],
        open,
        "the tick left the disabled client's grab open rather than retiring it as removed"
    );
}

#[tokio::test]
async fn a_disabled_busy_client_cannot_be_deleted_past_its_open_grab() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = TempDir::new().expect("downloads dir");
    let busy_slskd = MockServer::start().await;
    let other_slskd = MockServer::start().await;
    mount_queue(&busy_slskd, queued_batch()).await;
    mount_queue(&other_slskd, serde_json::json!([])).await;
    let busy = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &busy_slskd,
        Some(downloads.path()),
    )
    .await;
    seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &other_slskd,
        Some(downloads.path()),
    )
    .await;
    seed_grab(&storage, busy, BATCH, GrabStatus::Grabbed).await;
    let grab_id = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs")[0]
        .id;

    storage
        .download_clients()
        .update(
            busy,
            &DownloadClientUpdate {
                enabled: Some(false),
                ..DownloadClientUpdate::default()
            },
            NOW,
        )
        .await
        .expect("the operator disables the busy client")
        .expect("client row");
    let deleted = storage.download_clients().delete(busy).await;
    // The grab has been missing from every read queue for longer than the
    // removal grace, as it is a few hours after the delete.
    let mut missing = MissingSince(HashMap::from([(grab_id, 0)]));
    reconcile_tick(
        &storage,
        &AdapterCache::with_policy(EgressPolicy::new(true)),
        &config(),
        STARTED_LONG_AGO,
        &mut missing,
        &SearchWakes::default(),
    )
    .await;

    let open: Vec<i64> = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs")
        .into_iter()
        .map(|grab| grab.id)
        .collect();
    assert_eq!(
        vec![grab_id],
        open,
        "delete of the disabled busy client returned {deleted:?}; its open grab must not \
             retire as removed (delete keeps its open-grabs refusal)"
    );
}

#[tokio::test]
async fn a_client_whose_queue_cannot_be_read_skips_the_whole_tick() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = TempDir::new().expect("downloads dir");
    let answering = MockServer::start().await;
    let dead = MockServer::start().await;
    mount_queue(&answering, serde_json::json!([])).await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&dead)
        .await;
    let live = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &answering,
        Some(downloads.path()),
    )
    .await;
    let unreadable = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &dead,
        Some(downloads.path()),
    )
    .await;
    seed_grab(&storage, live, BATCH, GrabStatus::Grabbed).await;

    tick_long_missing(&storage).await;
    let while_unreadable = grab_state(&storage, BATCH).await.status;
    storage
        .download_clients()
        .update(
            unreadable,
            &DownloadClientUpdate {
                enabled: Some(false),
                ..DownloadClientUpdate::default()
            },
            NOW,
        )
        .await
        .expect("the dead client holds no grab, so it disables");
    tick_long_missing(&storage).await;

    assert_eq!(
        (GrabStatus::Grabbed, GrabStatus::Failed),
        (while_unreadable, grab_state(&storage, BATCH).await.status),
        "the vanished grab is retired only once every enabled client's queue reads",
    );
}

// Grabs pass over a blocked client to the next one; the queue read does
// not, so a blocked client left enabled keeps the reconciler idle.
#[tokio::test]
async fn a_blocked_client_beside_a_permitted_one_fails_the_queue_read_and_retires_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = TempDir::new().expect("downloads dir");
    storage
        .download_clients()
        .create(&NewDownloadClient {
            downloads_dir: Some(downloads.path().to_str().expect("utf-8 tempdir").to_owned()),
            ..test_util::new_download_client(
                "blocked",
                DownloadClientKind::Soulseek,
                ALWAYS_BLOCKED_CLIENT_URL,
            )
        })
        .await
        .expect("store the blocked client");
    let answering = MockServer::start().await;
    mount_queue(&answering, serde_json::json!([])).await;
    let permitted = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &answering,
        Some(downloads.path()),
    )
    .await;
    seed_grab(&storage, permitted, BATCH, GrabStatus::Grabbed).await;

    let queue = SearchService::new(&storage, AdapterCache::with_policy(EgressPolicy::new(true)))
        .queue()
        .await;
    tick_long_missing(&storage).await;

    assert!(
        matches!(queue, Err(SearchServiceError::EgressBlocked(_))),
        "the aggregated queue read fails on the blocked client, got {queue:?}",
    );
    assert_eq!(
        GrabStatus::Grabbed,
        grab_state(&storage, BATCH).await.status,
        "the permitted client's vanished grab is not retired while the read fails",
    );
}

async fn mount_queue(server: &MockServer, listing: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(listing))
        .mount(server)
        .await;
}

fn queued_batch() -> serde_json::Value {
    serde_json::json!([
        {"username": "peer", "directories": [{"directory": "Album", "files": [
            {"id": "f1", "filename": "Album\\01.flac", "state": "Queued, Remotely",
             "size": BATCH_FILE.len(), "bytesTransferred": 0}
        ]}]}
    ])
}

#[tokio::test]
async fn a_grab_on_a_disabled_client_is_left_open_while_its_client_is_out_of_the_queue() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = TempDir::new().expect("downloads dir");
    let live_slskd = MockServer::start().await;
    let dead_qbit = MockServer::start().await;
    mount_queue(&live_slskd, serde_json::json!([])).await;
    seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &live_slskd,
        Some(downloads.path()),
    )
    .await;
    let dead =
        seed_download_client(&storage, DownloadClientKind::Qbittorrent, &dead_qbit, None).await;
    seed_grab(
        &storage,
        dead,
        "hash-on-the-dead-client",
        GrabStatus::Grabbed,
    )
    .await;
    storage
        .download_clients()
        .update(
            dead,
            &DownloadClientUpdate {
                enabled: Some(false),
                ..DownloadClientUpdate::default()
            },
            NOW,
        )
        .await
        .expect("the operator disables the unreachable client")
        .expect("client row");

    tick(&storage, STARTED_LONG_AGO).await;

    assert_eq!(
        left_open(),
        grab_state(&storage, "hash-on-the-dead-client").await,
        "a disabled client's queue is not read, so its grab is not judged vanished"
    );
}

#[tokio::test]
async fn a_grab_on_a_deleted_client_is_retired_as_vanished_past_its_grace() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = TempDir::new().expect("downloads dir");
    let live_slskd = MockServer::start().await;
    let dead_qbit = MockServer::start().await;
    mount_queue(&live_slskd, serde_json::json!([])).await;
    seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &live_slskd,
        Some(downloads.path()),
    )
    .await;
    let dead =
        seed_download_client(&storage, DownloadClientKind::Qbittorrent, &dead_qbit, None).await;
    seed_grab(
        &storage,
        dead,
        "hash-on-the-deleted-client",
        GrabStatus::Grabbed,
    )
    .await;
    storage
        .download_clients()
        .delete_ignoring_open_grabs(dead)
        .await
        .expect("the operator deletes the unreachable client");

    tick_long_missing(&storage).await;

    assert_eq!(
        retired_unblocklisted(),
        grab_state(&storage, "hash-on-the-deleted-client").await,
        "no client row holds the grab's download any more, so it is missing like any \
             other and retires once missing past its grace"
    );
}

#[tokio::test]
async fn a_grab_first_seen_missing_from_its_clients_queue_is_left_open_however_old() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = TempDir::new().expect("downloads dir");
    let slskd = MockServer::start().await;
    mount_queue(&slskd, serde_json::json!([])).await;
    let client = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &slskd,
        Some(downloads.path()),
    )
    .await;
    seed_grab(&storage, client, BATCH, GrabStatus::Grabbed).await;

    tick(&storage, STARTED_LONG_AGO).await;

    assert_eq!(
        left_open(),
        grab_state(&storage, BATCH).await,
        "the removal grace runs from when the download was first seen missing, \
             not from when it was grabbed"
    );
}

#[tokio::test]
async fn a_grab_missing_on_every_pass_retires_once_missing_past_its_grace() {
    let TestStorage { storage, dir: _db } = storage().await;
    seed_open_grab(&storage, "hash-gone", NOW - 10 * REMOVAL_GRACE_SECS).await;

    let statuses = passes(
        &storage,
        "hash-gone",
        &[
            (0, &[]),
            (REMOVAL_GRACE_SECS, &[]),
            (REMOVAL_GRACE_SECS + 1, &[]),
        ],
    )
    .await;

    assert_eq!(
        vec![GrabStatus::Grabbed, GrabStatus::Grabbed, GrabStatus::Failed],
        statuses,
        "the grace counts from the first pass that read the download missing"
    );
}

#[tokio::test]
async fn a_grab_seen_again_restarts_its_removal_grace() {
    let TestStorage { storage, dir: _db } = storage().await;
    seed_open_grab(&storage, "hash-back", NOW - 10 * REMOVAL_GRACE_SECS).await;
    let back = [item_for("hash-back", QueueStateView::Queued)];

    let statuses = passes(
        &storage,
        "hash-back",
        &[(0, &[]), (1, &back), (REMOVAL_GRACE_SECS + 2, &[])],
    )
    .await;

    assert_eq!(
        vec![
            GrabStatus::Grabbed,
            GrabStatus::Grabbed,
            GrabStatus::Grabbed
        ],
        statuses,
        "a pass that finds the download again forgets when it went missing"
    );
}

// One pass per `(seconds after NOW, queue)` of `ticks`, each carrying the
// clock the one before returned; the status of the grab on `handle` after
// each.
async fn passes(
    storage: &Storage,
    handle: &str,
    ticks: &[(i64, &[QueueItemView])],
) -> Vec<GrabStatus> {
    let search = SearchService::new(storage, AdapterCache::default());
    let mut missing_since = MissingSince::default();
    let mut statuses = Vec::new();
    for (secs, items) in ticks {
        let grabs = storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs");
        missing_since = reconcile_open_grabs(
            storage,
            &search,
            items,
            &grabs,
            &client_index(&[]),
            &config(),
            long_running(at(*secs), &missing_since),
        )
        .await
        .missing_since;
        statuses.push(grab_state(storage, handle).await.status);
    }
    statuses
}

#[tokio::test]
async fn a_re_enabled_clients_downloading_grab_is_not_retired_stalled_on_its_first_read() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = MockServer::start().await;
    let client = seed_download_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        &qbittorrent,
        None,
    )
    .await;
    assert_eq!(1, client, "seed_open_grab and item_for name client 1");
    // Grabbed and progressing until the operator disabled the client two
    // TTLs ago; the torrent kept downloading on qBittorrent meanwhile.
    seed_open_grab(&storage, "hash-re-enabled", NOW - 2 * STALL_TTL_SECS - 60).await;
    storage
        .grab_history()
        .touch_progress(client, "hash-re-enabled", NOW - 2 * STALL_TTL_SECS)
        .await
        .expect("progress before the disable");
    set_enabled(&storage, client, false, NOW - 2 * STALL_TTL_SECS).await;
    set_enabled(&storage, client, true, NOW).await;

    pass_at(
        &storage,
        &[item_for("hash-re-enabled", QueueStateView::Downloading)],
        at(0),
    )
    .await;

    assert_eq!(
        left_open(),
        grab_state(&storage, "hash-re-enabled").await,
        "the first read after the re-enable retired a downloading grab as stalled"
    );
}

async fn set_enabled(storage: &Storage, client: i64, enabled: bool, when: i64) {
    storage
        .download_clients()
        .update(
            client,
            &DownloadClientUpdate {
                enabled: Some(enabled),
                ..DownloadClientUpdate::default()
            },
            when,
        )
        .await
        .expect("the update writes")
        .expect("client row");
}
