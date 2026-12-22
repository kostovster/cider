//! Background queue-poll loop feeding the `/ws` live channel, the per-grab
//! last-progress timestamp and each download client's stored verdict.
//!
//! qBittorrent has no push API, so live queue updates are poll-backed.

use std::collections::HashMap;
use std::time::Duration;

use cider_api::EventHub;
use cider_search::{AdapterCache, ClientRead, SearchService, SearchServiceError};
use cider_storage::{Storage, UnreadRun};
use jiff::{SignedDuration, Timestamp};

use crate::music::DownloadKey;

// qBittorrent's web UI refreshes on a similar cadence; 2s keeps the queue page responsive without hammering the client.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
// A client that restarts, or answers slowly once, is back well within it.
const NOT_ANSWERING_AFTER: SignedDuration = SignedDuration::from_mins(1);

/// Poll the enabled download clients' queues every two seconds, forever,
/// whether or not a `/ws` client listens: stamp the progress of each moving
/// download, publish the snapshot, and store which clients do not answer. A
/// client whose queue cannot be read is left out of the snapshot; with no
/// enabled client nothing is published.
pub async fn run(storage: Storage, adapter_cache: AdapterCache, events: EventHub) {
    let mut ticker = tokio::time::interval(POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut seen = Seen::default();
    loop {
        ticker.tick().await;
        poll_once(
            &storage,
            &adapter_cache,
            &events,
            &mut seen,
            Timestamp::now(),
        )
        .await;
    }
}

// What one tick hands the next.
#[derive(Debug, Default)]
struct Seen {
    // Per-(client, handle) downloaded-bytes, so a tick can tell an actual byte
    // increase (record progress) from a flat poll (do not). Keyed by the client
    // too: two clients of the same kind can report the same info-hash for two
    // separate downloads, so a shared handle key would conflate their byte
    // counts and misjudge progress.
    downloaded: HashMap<DownloadKey, u64>,
    unread: UnreadRuns,
}

// When each client's unbroken run of failed queue reads started.
#[derive(Debug, Default)]
struct UnreadRuns(HashMap<i64, Timestamp>);

impl UnreadRuns {
    // Only the clients `reads` could not read stay on the clock, so one that
    // answers, is switched off or is deleted leaves it.
    fn after(&self, reads: &[ClientRead], now: Timestamp) -> Self {
        Self(
            reads
                .iter()
                .filter(|read| read.outcome.is_err())
                .map(|read| (read.id, self.0.get(&read.id).copied().unwrap_or(now)))
                .collect(),
        )
    }

    fn overdue(&self, read: &ClientRead, now: Timestamp) -> Option<Timestamp> {
        self.0
            .get(&read.id)
            .copied()
            .filter(|since| NOT_ANSWERING_AFTER <= now.duration_since(*since))
    }
}

async fn poll_once(
    storage: &Storage,
    adapter_cache: &AdapterCache,
    events: &EventHub,
    seen: &mut Seen,
    now: Timestamp,
) {
    let mark = storage.grab_mark();
    match SearchService::new(storage, adapter_cache.clone())
        .queue_by_client()
        .await
    {
        Ok(queues) => {
            seen.unread = seen.unread.after(queues.reads(), now);
            for read in queues.reads() {
                note_read(storage, read, seen.unread.overdue(read, now), now).await;
            }
            match queues.snapshot() {
                Ok(snapshot) => {
                    record_progress(
                        storage,
                        snapshot.items(),
                        &mut seen.downloaded,
                        now.as_second(),
                    )
                    .await;
                    events.publish_queue(snapshot, mark);
                }
                Err(refusal) => {
                    tracing::debug!(error = %refusal, "queue poll publishes nothing");
                }
            }
        }
        Err(SearchServiceError::NoDownloadClient) => {
            seen.unread = UnreadRuns::default();
            tracing::trace!("queue poll: no enabled download client; skipping broadcast");
        }
        Err(err) => {
            tracing::warn!(error = %err, "queue poll failed; retrying next tick");
        }
    }
}

// Stores what this read changes about the client, which for a healthy one and
// for an outage already stored is nothing. A failed write is retried by the
// next tick, which finds the same row.
async fn note_read(
    storage: &Storage,
    read: &ClientRead,
    overdue: Option<Timestamp>,
    now: Timestamp,
) {
    let clients = storage.download_clients();
    let noted = match (read.failure(), overdue) {
        (None, _) if read.unread_since.is_some() || read.health.is_none() => clients
            .note_answered(read.id, now.as_second())
            .await
            .map(|written| {
                if written && read.unread_since.is_some() {
                    tracing::info!(download_client = %read.name, "a download client answers again");
                }
            }),
        (Some(reason), Some(since)) if read.unread_since.is_none() => {
            let run = UnreadRun {
                since: since.as_second(),
                checked_at: now.as_second(),
                reason,
            };
            clients.note_unread(read.id, &run).await.map(|written| {
                if written {
                    tracing::warn!(
                        download_client = %read.name,
                        %since,
                        error = %run.reason,
                        "a download client does not answer; its downloads wait until it does"
                    );
                }
            })
        }
        (Some(reason), _) => {
            tracing::debug!(
                download_client = %read.name,
                error = %reason,
                "a download client's queue could not be read"
            );
            Ok(())
        }
        (None, _) => Ok(()),
    };
    if let Err(err) = noted {
        tracing::warn!(
            download_client = %read.name,
            error = %err,
            "could not store whether a download client answers; retrying next tick"
        );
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
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use cider_api::EventHub;
    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{DownloadClientAuthKind, DownloadClientKind, GrabStatus, Health};
    use cider_search::{AdapterCache, QueueItemView, QueueStateView};
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{ClientVerdict, DownloadClientRecord, GrabbedBy, Storage};
    use jiff::Timestamp;

    use crate::music::DownloadKey;

    use super::{Seen, made_progress, poll_once, record_progress};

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
        let mut seen = Seen::default();

        for _tick in 0..2 {
            poll_once(&storage, &cache, &events, &mut seen, Timestamp::UNIX_EPOCH).await;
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
        poll_once(
            &storage,
            &cache,
            &events,
            &mut Seen::default(),
            Timestamp::UNIX_EPOCH,
        )
        .await;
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

    // One qBittorrent that answers while `answers` is on and refuses its login
    // while it is off, polled by a clock the test sets.
    struct Polled {
        storage: Storage,
        client: i64,
        answers: Arc<AtomicBool>,
        policy: EgressPolicy,
        cache: AdapterCache,
        seen: Seen,
        _dir: tempfile::TempDir,
        _server: wiremock::MockServer,
    }

    impl Polled {
        async fn new(answers: bool, allow_private: bool) -> Self {
            let TestStorage { storage, dir } = storage().await;
            let answers = Arc::new(AtomicBool::new(answers));
            let server = wiremock::MockServer::start().await;
            let answering = Arc::clone(&answers);
            wiremock::Mock::given(wiremock::matchers::path("/api/v2/torrents/info"))
                .respond_with(move |_request: &wiremock::Request| {
                    if answering.load(Ordering::SeqCst) {
                        wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([]))
                    } else {
                        wiremock::ResponseTemplate::new(401)
                    }
                })
                .mount(&server)
                .await;
            let client = store_qbittorrent(&storage, &server.uri()).await;
            let policy = EgressPolicy::new(allow_private);
            Self {
                storage,
                client,
                answers,
                cache: AdapterCache::with_policy(policy.clone()),
                policy,
                seen: Seen::default(),
                _dir: dir,
                _server: server,
            }
        }

        async fn tick(&mut self, at: i64) -> DownloadClientRecord {
            poll_once(
                &self.storage,
                &self.cache,
                &EventHub::new(),
                &mut self.seen,
                second(at),
            )
            .await;
            self.stored().await
        }

        async fn stored(&self) -> DownloadClientRecord {
            self.storage
                .download_clients()
                .by_id(self.client)
                .await
                .expect("the client reads")
                .expect("the client is stored")
        }

        fn answer(&self, answers: bool) {
            self.answers.store(answers, Ordering::SeqCst);
        }

        // What a restart of cider forgets.
        fn restart(&mut self) {
            self.seen = Seen::default();
        }
    }

    fn second(at: i64) -> Timestamp {
        Timestamp::from_second(at).expect("a time in range")
    }

    type Verdict = (Option<Health>, Option<i64>);

    fn verdict(client: &DownloadClientRecord) -> Verdict {
        (client.health, client.unread_since)
    }

    const HEALTHY: Verdict = (Some(Health::Healthy), None);

    #[tokio::test]
    async fn a_client_silent_for_a_minute_is_stored_not_answering_since_its_first_failed_read() {
        let mut polled = Polled::new(true, true).await;
        let answering = polled.tick(1_000).await;
        polled.answer(false);

        let first = polled.tick(1_002).await;
        let nearly = polled.tick(1_061).await;
        let silent = polled.tick(1_062).await;
        let later = polled.tick(1_200).await;

        assert_eq!(
            [
                HEALTHY,
                HEALTHY,
                HEALTHY,
                (Some(Health::Unhealthy), Some(1_002)),
            ],
            [&answering, &first, &nearly, &silent].map(verdict),
            "the minute runs from the first failed read, which is also the outage's start"
        );
        assert!(
            silent
                .last_error
                .as_deref()
                .is_some_and(|reason| reason.starts_with("download client rejected request")),
            "the reason is the client's own refusal, in a Test's words: {:?}",
            silent.last_error
        );
        assert_eq!(silent, later, "an outage is written once");
    }

    #[tokio::test]
    async fn one_good_read_restarts_the_minute() {
        let mut polled = Polled::new(false, true).await;
        polled.tick(1_000).await;
        polled.tick(1_058).await;
        polled.answer(true);
        let answered = polled.tick(1_060).await;
        polled.answer(false);

        polled.tick(1_062).await;
        let restarted = polled.tick(1_121).await;
        let silent = polled.tick(1_122).await;

        assert_eq!(
            [HEALTHY, HEALTHY, (Some(Health::Unhealthy), Some(1_062))],
            [&answered, &restarted, &silent].map(verdict),
            "only an unbroken minute counts"
        );
    }

    #[tokio::test]
    async fn a_client_never_read_turns_healthy_at_its_first_read() {
        let mut polled = Polled::new(true, true).await;
        let added = polled.stored().await;

        let read = polled.tick(1_000).await;

        assert_eq!([(None, None), HEALTHY], [&added, &read].map(verdict));
    }

    #[tokio::test]
    async fn a_client_that_answers_again_is_healthy_at_once() {
        let mut polled = Polled::new(false, true).await;
        polled.tick(1_000).await;
        polled.tick(1_060).await;
        polled.answer(true);

        let back = polled.tick(1_062).await;

        assert_eq!((HEALTHY, None), (verdict(&back), back.last_error));
    }

    #[tokio::test]
    async fn an_outage_keeps_its_start_across_a_restart() {
        let mut polled = Polled::new(false, true).await;
        polled.tick(1_000).await;
        let silent = polled.tick(1_060).await;
        polled.restart();

        let first = polled.tick(5_000).await;
        let minute = polled.tick(5_060).await;

        assert_eq!(
            (Some(1_000), &silent, &silent),
            (silent.unread_since, &first, &minute),
            "the stored start stands, whatever the new process counts"
        );
    }

    #[tokio::test]
    async fn a_refused_address_is_marked_and_clears_once_allowed() {
        let mut polled = Polled::new(true, false).await;
        polled.tick(1_000).await;
        let refused = polled.tick(1_060).await;

        polled.policy.set_allow_private(true);
        let allowed = polled.tick(1_062).await;

        assert_eq!(
            [(Some(Health::Unhealthy), Some(1_000)), HEALTHY],
            [&refused, &allowed].map(verdict),
        );
        assert_eq!(
            Some(
                "download-client url host must not be a loopback or private address unless Allow \
                 local-network addresses is turned on in Settings → Network"
            ),
            refused.last_error.as_deref(),
            "the reason names the setting that allows it"
        );
    }

    #[tokio::test]
    async fn a_healthy_poll_writes_nothing() {
        let mut polled = Polled::new(true, true).await;
        let first = polled.tick(1_000).await;

        let later = polled.tick(2_000).await;

        assert_eq!(first, later, "the row keeps even its time");
    }

    #[tokio::test]
    async fn a_poll_leaves_a_fault_a_test_found() {
        let mut polled = Polled::new(true, true).await;
        polled
            .storage
            .download_clients()
            .update_health(
                polled.client,
                &ClientVerdict::Faulty {
                    reason: "off the network".to_owned(),
                },
                900,
            )
            .await
            .expect("the Test is stored");
        let tested = polled.stored().await;

        let read = polled.tick(1_000).await;

        assert_eq!(tested, read, "a readable queue does not disprove it");
    }

    #[tokio::test]
    async fn a_client_switched_off_leaves_the_clock() {
        let mut polled = Polled::new(false, true).await;
        polled.tick(1_000).await;
        for enabled in [false, true] {
            let update = cider_storage::DownloadClientUpdate {
                enabled: Some(enabled),
                ..cider_storage::DownloadClientUpdate::default()
            };
            polled
                .storage
                .download_clients()
                .update(polled.client, &update, 1_001)
                .await
                .expect("the operator flips the switch");
            polled.tick(1_030).await;
        }

        let minute_after_the_first = polled.tick(1_060).await;

        assert_eq!(
            (None, None),
            verdict(&minute_after_the_first),
            "the minute runs from when it was switched on again"
        );
    }

    #[tokio::test]
    async fn a_dead_client_is_logged_once_and_once_when_it_answers() {
        const NAME: &str = "MARK_queue_poll_dead_client";
        let capture = crate::acquire::shared::test::capture();
        let mut polled = Polled::new(false, true).await;
        let named = cider_storage::DownloadClientUpdate {
            name: Some(NAME.to_owned()),
            ..cider_storage::DownloadClientUpdate::default()
        };
        polled
            .storage
            .download_clients()
            .update(polled.client, &named, 900)
            .await
            .expect("the client is named");

        for at in [1_000, 1_030, 1_060, 1_062, 1_120] {
            polled.tick(at).await;
        }
        polled.answer(true);
        for at in [1_122, 1_124] {
            polled.tick(at).await;
        }

        let log = capture.text();
        let lines: Vec<&str> = log.lines().filter(|line| line.contains(NAME)).collect();
        assert!(
            matches!(
                lines.as_slice(),
                [silent, back]
                    if silent.contains("WARN") && silent.contains("does not answer")
                        && back.contains("INFO") && back.contains("answers again")
            ),
            "one line when it goes silent, one when it is back: {lines:?}"
        );
    }
}
