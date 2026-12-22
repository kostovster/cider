//! Background queue-poll loop feeding the `/ws` live channel and the
//! per-grab last-progress timestamp.
//!
//! qBittorrent has no push API, so live queue updates are poll-backed.

use jiff::Timestamp;
use std::collections::HashMap;
use std::time::Duration;

use cider_api::EventHub;
use cider_search::{AdapterCache, SearchService};
use cider_storage::Storage;

use crate::music::DownloadKey;

// qBittorrent's web UI refreshes on a similar cadence; 2s keeps the queue page responsive without hammering the client.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Poll the enabled download clients' queues every two seconds, forever,
/// stamping the progress of each moving download and publishing the snapshot,
/// whether or not a `/ws` client listens. A client whose queue cannot be read is
/// left out with a warning; with no enabled client nothing is published.
pub async fn run(storage: Storage, adapter_cache: AdapterCache, events: EventHub) {
    let mut ticker = tokio::time::interval(POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Per-(client, handle) downloaded-bytes observed on the previous tick, so a
    // tick can tell an actual byte increase (record progress) from a flat poll
    // (do not). Keyed by the client too: two clients of the same kind can
    // report the same info-hash for two separate downloads, so a shared handle
    // key would conflate their byte counts and misjudge progress.
    let mut last_downloaded: HashMap<DownloadKey, u64> = HashMap::new();
    loop {
        ticker.tick().await;
        poll_once(&storage, &adapter_cache, &events, &mut last_downloaded).await;
    }
}

async fn poll_once(
    storage: &Storage,
    adapter_cache: &AdapterCache,
    events: &EventHub,
    last_downloaded: &mut HashMap<DownloadKey, u64>,
) {
    let mark = storage.grab_mark();
    match SearchService::new(storage, adapter_cache.clone())
        .queue_by_client()
        .await
    {
        Ok(queues) => {
            let snapshot = queues.snapshot("queue poll");
            let now = Timestamp::now().as_second();
            record_progress(storage, snapshot.items(), last_downloaded, now).await;
            events.publish_queue(snapshot, mark);
        }
        Err(cider_search::SearchServiceError::NoDownloadClient) => {
            tracing::trace!("queue poll: no enabled download client; skipping broadcast");
        }
        Err(err) => {
            tracing::warn!(error = %err, "queue poll failed; retrying next tick");
        }
    }
}

// A first observation is only the baseline: the bytes a download held when the
// loop started say nothing about when they moved, and the reconciler's stall
// clock already grants a full TTL after a restart.
fn made_progress(prev: Option<u64>, downloaded_bytes: u64) -> bool {
    prev.is_some_and(|seen| seen < downloaded_bytes)
}

// A per-item DB failure is logged and skipped — one bad stamp must not wedge the poll loop or block the broadcast.
async fn record_progress(
    storage: &Storage,
    items: &[cider_search::QueueItemView],
    last: &mut HashMap<DownloadKey, u64>,
    now: i64,
) {
    let mut listed = HashMap::new();
    for item in items {
        let key = DownloadKey::of_view(item);
        let prev = listed.get(&key).or_else(|| last.get(&key)).copied();
        if made_progress(prev, item.downloaded_bytes)
            && let Err(err) = storage
                .grab_history()
                .touch_progress(item.client_id, &item.id, now)
                .await
        {
            tracing::warn!(error = %err, "failed to stamp grab progress timestamp");
        }
        listed.insert(key, item.downloaded_bytes);
    }
    *last = listed;
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_core::{DownloadClientAuthKind, DownloadClientKind, GrabStatus};
    use cider_search::{QueueItemView, QueueStateView};
    use cider_storage::GrabbedBy;
    use cider_storage::test_util::{TestStorage, storage};
    use std::collections::HashMap;

    use crate::music::DownloadKey;

    use super::{made_progress, poll_once, record_progress};

    fn item(id: &str, downloaded_bytes: u64) -> QueueItemView {
        QueueItemView {
            id: id.to_owned(),
            client_id: 1,
            name: id.to_owned(),
            client: "qbittorrent".to_owned(),
            category: "movies".to_owned(),
            progress: 0.5,
            state: QueueStateView::Downloading,
            size_bytes: 100,
            downloaded_bytes,
            speed_bytes_per_sec: 0,
            eta_secs: None,
            save_path: "/data".to_owned(),
            movie_id: None,
            series_id: None,
            poster_url: None,
            album_id: None,
            artist_id: None,
            title: None,
            artist: None,
        }
    }

    #[test]
    fn a_first_observation_is_never_progress() {
        // After a restart the loop first sees every download with no prior
        // value; stamping it then would date a download stuck for days as moving.
        assert_eq!(
            (false, false),
            (made_progress(None, 1024), made_progress(None, 0)),
            "a first observation is the baseline, whatever bytes it holds",
        );
    }

    #[test]
    fn a_byte_increase_is_progress() {
        assert!(made_progress(Some(1024), 2048));
    }

    #[test]
    fn a_flat_poll_is_not_progress() {
        // The stall-detection-critical case: a stuck torrent reports the same
        // downloaded-bytes tick after tick, so its timestamp must not refresh.
        assert!(!made_progress(Some(2048), 2048));
    }

    #[test]
    fn a_decrease_is_not_progress() {
        assert!(!made_progress(Some(4096), 2048));
    }

    #[tokio::test]
    async fn record_progress_prunes_handles_no_longer_in_the_snapshot() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut last: HashMap<DownloadKey, u64> = HashMap::new();

        record_progress(&storage, &[item("a", 100), item("b", 200)], &mut last, 1).await;
        assert_eq!(2, last.len());

        // Tick 2: handle `b` is gone from the snapshot — its entry must be pruned
        // so the map tracks only the live queue rather than every handle ever seen.
        record_progress(&storage, &[item("a", 150)], &mut last, 2).await;
        assert_eq!(1, last.len(), "stale handle pruned");
        assert!(last.contains_key(&DownloadKey::of_view(&item("a", 0))));
        assert!(!last.contains_key(&DownloadKey::of_view(&item("b", 0))));

        // Tick 3: empty snapshot clears the map entirely.
        record_progress(&storage, &[], &mut last, 3).await;
        assert!(last.is_empty(), "an empty queue prunes every entry");
    }

    fn item_on(client_id: i64, id: &str, downloaded_bytes: u64) -> QueueItemView {
        QueueItemView {
            client_id,
            ..item(id, downloaded_bytes)
        }
    }

    #[tokio::test]
    async fn progress_is_stamped_per_client_for_a_shared_handle() {
        // Two enabled clients each report the same info-hash for a separate
        // download. A progress observation on each must stamp that client's own
        // grab — neither snapshot may shadow the other's progress by keying on the
        // handle alone.
        use cider_storage::NewGrab;
        let TestStorage { storage, dir: _dir } = storage().await;
        let grab = |client: i64, release: &str| NewGrab {
            release_id: release.to_owned(),
            title: "Shared.Hash.Release".to_owned(),
            indexer: None,
            download_client: client,
            external_id: Some("shared-hash".to_owned()),
            target: None,
            media_target: None,
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 10,
        };
        let on_one = storage
            .grab_history()
            .insert(&grab(1, "rid-1"))
            .await
            .expect("client-1 grab");
        let on_two = storage
            .grab_history()
            .insert(&grab(2, "rid-2"))
            .await
            .expect("client-2 grab");

        let mut last: HashMap<DownloadKey, u64> = HashMap::new();
        for (bytes, at) in [(100, 41), (200, 42)] {
            record_progress(
                &storage,
                &[
                    item_on(1, "shared-hash", bytes),
                    item_on(2, "shared-hash", bytes),
                ],
                &mut last,
                at,
            )
            .await;
        }

        assert_eq!(
            Some(42),
            storage
                .grab_history()
                .by_id(on_one.id)
                .await
                .expect("by_id")
                .expect("some")
                .last_progress_at,
            "client 1's grab is stamped from client 1's snapshot",
        );
        assert_eq!(
            Some(42),
            storage
                .grab_history()
                .by_id(on_two.id)
                .await
                .expect("by_id")
                .expect("some")
                .last_progress_at,
            "client 2's grab is stamped independently, not shadowed by the shared handle",
        );
    }

    async fn qbittorrent_downloading(hash: &str) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let hash = hash.to_owned();
        wiremock::Mock::given(wiremock::matchers::path("/api/v2/torrents/info"))
            .respond_with(move |_request: &wiremock::Request| {
                let read = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "hash": hash, "name": "Moving", "category": "cider", "progress": 0.1,
                    "state": "downloading", "size": 1000, "downloaded": 100 * (read + 1),
                    "dlspeed": 1, "eta": 60, "save_path": "/downloads",
                    "content_path": "/downloads/Moving"
                }]))
            })
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_grab_that_starts_while_the_poll_reads_the_client_makes_its_snapshot_stale() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = wiremock::MockServer::start().await;
        let grabbing = storage.clone();
        let grab_during = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let grabs = std::sync::Arc::clone(&grab_during);
        wiremock::Mock::given(wiremock::matchers::path("/api/v2/torrents/info"))
            .respond_with(move |_request: &wiremock::Request| {
                if grabs.load(std::sync::atomic::Ordering::SeqCst) {
                    drop(grabbing.grab_registration());
                }
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([]))
            })
            .mount(&server)
            .await;
        store_qbittorrent(&storage, &server.uri()).await;
        let events = cider_api::EventHub::new();
        let cache = cider_search::AdapterCache::with_policy(
            cider_common::settings_validation::EgressPolicy::new(true),
        );

        poll_once(&storage, &cache, &events, &mut HashMap::new()).await;
        let during = events.latest_queue_fresh(&storage).is_some();
        grab_during.store(false, std::sync::atomic::Ordering::SeqCst);
        poll_once(&storage, &cache, &events, &mut HashMap::new()).await;
        let next = events.latest_queue_fresh(&storage).is_some();

        assert_eq!(
            (false, true),
            (during, next),
            "the poll's read may have missed the download; the next poll's holds it",
        );
    }

    async fn store_qbittorrent(storage: &cider_storage::Storage, url: &str) -> i64 {
        storage
            .download_clients()
            .create(&cider_storage::NewDownloadClient {
                name: url.to_owned(),
                kind: DownloadClientKind::Qbittorrent,
                url: url.to_owned(),
                auth_kind: DownloadClientAuthKind::Subnet,
                username: None,
                password: None,
                path_mappings: Vec::new(),
                downloads_dir: None,
                enabled: true,
                created_at: 1,
            })
            .await
            .expect("the client is stored")
            .id
    }

    async fn qbittorrent_down() -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path("/api/v2/torrents/info"))
            .respond_with(wiremock::ResponseTemplate::new(500))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_dead_client_leaves_the_others_progress_stamped() {
        const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
        let TestStorage { storage, dir: _dir } = storage().await;
        let dead = qbittorrent_down().await;
        let live = qbittorrent_downloading(HASH).await;
        store_qbittorrent(&storage, &dead.uri()).await;
        let live_id = store_qbittorrent(&storage, &live.uri()).await;
        let grab = storage
            .grab_history()
            .insert(&cider_storage::NewGrab {
                release_id: "rid".to_owned(),
                title: "Moving".to_owned(),
                indexer: None,
                download_client: live_id,
                external_id: Some(HASH.to_owned()),
                target: None,
                media_target: None,
                by: GrabbedBy::Cider,
                status: GrabStatus::Grabbed,
                grabbed_at: 10,
            })
            .await
            .expect("the grab is recorded");
        let cache = cider_search::AdapterCache::with_policy(
            cider_common::settings_validation::EgressPolicy::new(true),
        );
        let events = cider_api::EventHub::new();
        let mut last = HashMap::new();

        for _tick in 0..2 {
            poll_once(&storage, &cache, &events, &mut last).await;
        }

        assert!(
            storage
                .grab_history()
                .by_id(grab.id)
                .await
                .expect("by_id")
                .expect("the grab")
                .last_progress_at
                .is_some(),
            "the answering client's moving download is stamped",
        );
    }

    #[tokio::test]
    async fn a_queue_item_read_stays_strict_after_the_poll_ran() {
        use axum::extract::{Path, State};
        const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
        let TestStorage { storage, dir: _dir } = storage().await;
        let dead = qbittorrent_down().await;
        let live = qbittorrent_downloading(HASH).await;
        store_qbittorrent(&storage, &dead.uri()).await;
        store_qbittorrent(&storage, &live.uri()).await;
        let cache = cider_search::AdapterCache::with_policy(
            cider_common::settings_validation::EgressPolicy::new(true),
        );
        let events = cider_api::EventHub::new();

        let before = cider_api::search_routes::get_queue_item(
            State(storage.clone()),
            State(cache.clone()),
            State(events.clone()),
            Path(HASH.to_owned()),
        )
        .await;
        poll_once(&storage, &cache, &events, &mut HashMap::new()).await;
        let after = cider_api::search_routes::get_queue_item(
            State(storage.clone()),
            State(cache.clone()),
            State(events.clone()),
            Path(HASH.to_owned()),
        )
        .await;

        assert!(
            before.is_err(),
            "the live read is strict: {:?}",
            before.map(|json| json.0.id)
        );
        assert!(
            after.is_err(),
            "a queue-item read stays strict after the poll published a partial snapshot: {:?}",
            after.map(|json| json.0.id),
        );
        storage.close().await;
    }
}
