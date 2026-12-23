//! Background queue-poll loop feeding the `/ws` live channel, the per-grab
//! last-progress timestamp and each download client's stored verdict.
//!
//! qBittorrent has no push API, so live queue updates are poll-backed.

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use cider_api::{ClientQueue, EventHub};
use cider_core::{GrabTargetKind, MediaType};
use cider_search::{AdapterCache, QueueItemView, SearchService, SearchServiceError};
use cider_storage::{DownloadClientRecord, OpenDownload, Storage, StorageError, UnreadRun};
use jiff::{SignedDuration, Timestamp};
use tokio::task::{AbortHandle, Id as TaskId, JoinError, JoinSet};

use crate::library_publisher::{self, HubLibraryPublisher};
use crate::music::DownloadKey;

// qBittorrent's web UI refreshes on a similar cadence; 2s keeps the queue page responsive without hammering the client.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
// A client that restarts, or answers slowly once, is back well within it.
const NOT_ANSWERING_AFTER: SignedDuration = SignedDuration::from_mins(1);

/// Read each enabled download client's queue every two seconds, forever,
/// whether or not a `/ws` client listens: stamp the progress of each moving
/// download, publish the client's downloads, tell open pages of each title
/// whose download began, ended or left its client, and store whether the client
/// answers. The clients are read side by side, so one that takes long holds up
/// only its own next read.
pub async fn run(storage: Storage, adapter_cache: AdapterCache, events: EventHub) {
    let mut ticker = tokio::time::interval(POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut poll = Poll::new(storage, adapter_cache, events);
    loop {
        tokio::select! {
            _instant = ticker.tick() => poll.ask(Timestamp::now()).await,
            Some(ended) = poll.reads.join_next_with_id() => {
                poll.settle(ended, Timestamp::now()).await;
            }
        }
    }
}

type Queue = Result<Vec<QueueItemView>, SearchServiceError>;

struct Poll {
    storage: Storage,
    clients: AdapterCache,
    events: EventHub,
    watched: HashMap<i64, Watched>,
    reads: JoinSet<Queue>,
    // As they stood at the last tick; `None` before the first.
    open: Option<BTreeSet<Download>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Download {
    grab: i64,
    kind: GrabTargetKind,
    title: i64,
    on_client: bool,
}

// What the poll knows of one enabled client.
struct Watched {
    record: DownloadClientRecord,
    reading: Option<Reading>,
    // When its unbroken run of failed reads began.
    silent_since: Option<Timestamp>,
    // The bytes each of its downloads held at the last answer, which tell a
    // byte increase from a flat read.
    downloaded: HashMap<DownloadKey, u64>,
}

// A read under way, given up when dropped.
struct Reading {
    task: AbortHandle,
    started: Timestamp,
    newest_grab: i64,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Poll {
    fn new(storage: Storage, clients: AdapterCache, events: EventHub) -> Self {
        Self {
            storage,
            clients,
            events,
            watched: HashMap::new(),
            reads: JoinSet::new(),
            open: None,
        }
    }

    async fn ask(&mut self, now: Timestamp) {
        match self.due().await {
            Ok((enabled, newest_grab)) => self.read_each(enabled, newest_grab, now).await,
            Err(err) => tracing::warn!(error = %err, "queue poll failed; retrying next tick"),
        }
    }

    // Starts a read of every enabled client but those whose last one is still
    // under way. A client edited since starts over, one switched off is dropped.
    async fn read_each(
        &mut self,
        enabled: Vec<DownloadClientRecord>,
        newest_grab: i64,
        now: Timestamp,
    ) {
        self.watched.retain(|id, watched| {
            enabled
                .iter()
                .any(|record| record.id == *id && configured_alike(record, &watched.record))
        });
        self.events
            .keep_clients(&enabled.iter().map(|record| record.id).collect());
        if let Err(err) = self.tell_of_downloads(&enabled).await {
            tracing::warn!(error = %err, "open downloads could not be read; retrying next tick");
        }
        for record in enabled {
            let watched = self.watched.entry(record.id).or_insert_with(|| Watched {
                record: record.clone(),
                reading: None,
                silent_since: None,
                downloaded: HashMap::new(),
            });
            if watched.reading.is_none() {
                let (storage, clients) = (self.storage.clone(), self.clients.clone());
                watched.record = record.clone();
                watched.reading = Some(Reading {
                    task: self.reads.spawn(async move {
                        SearchService::new(&storage, clients)
                            .client_queue(&record)
                            .await
                    }),
                    started: now,
                    newest_grab,
                });
            }
        }
    }

    async fn tell_of_downloads(
        &mut self,
        enabled: &[DownloadClientRecord],
    ) -> Result<(), StorageError> {
        let open = self.open_downloads(enabled).await?;
        if let Some(before) = &self.open {
            self.tell_of_moves(before, &open).await?;
        }
        self.open = Some(open);
        Ok(())
    }

    // Tells open pages of each title a grab began or ended for since the last
    // tick, whoever did it, and of one whose download its client stopped or
    // began listing.
    async fn tell_of_moves(
        &self,
        before: &BTreeSet<Download>,
        open: &BTreeSet<Download>,
    ) -> Result<(), StorageError> {
        let moved = |kind| {
            before
                .symmetric_difference(open)
                .filter(move |download| download.kind == kind)
                .map(|download| download.title)
        };
        let albums: Vec<i64> = moved(GrabTargetKind::Album).collect();
        let artists = self.storage.albums().artists_for(&albums).await?;
        let library = HubLibraryPublisher::new(self.events.clone());
        for (media, ids) in [
            (MediaType::Movies, moved(GrabTargetKind::Movie).collect()),
            (MediaType::Tv, moved(GrabTargetKind::Series).collect()),
            (MediaType::Music, artists.into_values().collect()),
        ] {
            library_publisher::publish_changed(&library, media, &ids);
        }
        Ok(())
    }

    async fn open_downloads(
        &self,
        enabled: &[DownloadClientRecord],
    ) -> Result<BTreeSet<Download>, StorageError> {
        let queues = self.events.client_queues();
        let listed: BTreeSet<(i64, String)> = queues
            .items()
            .unwrap_or_default()
            .into_iter()
            .map(|item| (item.client_id, item.id))
            .collect();
        let grabs = self.storage.grab_history().open_grabs().await?;
        Ok(grabs
            .into_iter()
            .filter_map(|grab| {
                let title = grab.media_target?;
                let on_client = grab.external_id.is_some_and(|handle| {
                    let download = OpenDownload {
                        grab_id: grab.id,
                        download_client: grab.download_client,
                        external_id: handle,
                    };
                    enabled
                        .iter()
                        .any(|client| client.id == grab.download_client)
                        && (queues.awaits(&download)
                            || listed.contains(&(grab.download_client, download.external_id)))
                });
                Some(Download {
                    grab: grab.id,
                    kind: title.kind,
                    title: title.id,
                    on_client,
                })
            })
            .collect())
    }

    async fn due(&self) -> Result<(Vec<DownloadClientRecord>, i64), StorageError> {
        Ok((
            self.storage.download_clients().enabled().await?,
            self.storage.grab_history().newest_id().await?,
        ))
    }

    async fn settle(&mut self, ended: Result<(TaskId, Queue), JoinError>, now: Timestamp) {
        let (task, queue) = match ended {
            Ok((task, queue)) => (task, Some(queue)),
            Err(err) => {
                if err.is_panic() {
                    tracing::error!(error = %err, "reading a download client's queue panicked");
                }
                (err.id(), None)
            }
        };
        let asked = self.watched.values_mut().find(|watched| {
            watched
                .reading
                .as_ref()
                .is_some_and(|reading| reading.task.id() == task)
        });
        if let Some(watched) = asked
            && let Some(reading) = watched.reading.take()
            && let Some(queue) = queue
        {
            watched
                .settle(&self.storage, &self.events, &reading, queue, now)
                .await;
        }
    }
}

impl Watched {
    async fn settle(
        &mut self,
        storage: &Storage,
        events: &EventHub,
        reading: &Reading,
        queue: Queue,
        now: Timestamp,
    ) {
        let client = &self.record;
        match queue {
            Ok(items) => {
                self.silent_since = None;
                record_progress(storage, &items, &mut self.downloaded, now.as_second()).await;
                events.publish_client_queue(
                    client.id,
                    ClientQueue::Answered {
                        items,
                        newest_grab: reading.newest_grab,
                    },
                );
                note_answered(storage, client, now).await;
            }
            // The client answered; what its downloads are for did not read.
            Err(SearchServiceError::Storage(err)) => {
                tracing::warn!(error = %err, "queue poll failed; retrying next tick");
            }
            Err(failure) => {
                let since = *self.silent_since.get_or_insert(reading.started);
                events.publish_client_queue(client.id, ClientQueue::Unread);
                note_silent(storage, client, &failure, since, now).await;
            }
        }
    }
}

// Whether both rows make the same client, whatever is stored of its health.
fn configured_alike(a: &DownloadClientRecord, b: &DownloadClientRecord) -> bool {
    let configuration = |record: &DownloadClientRecord| DownloadClientRecord {
        last_health_check_at: None,
        health: None,
        last_error: None,
        unread_since: None,
        ..record.clone()
    };
    configuration(a) == configuration(b)
}

// A failed write is retried by the next read, which finds the same row.
async fn note_answered(storage: &Storage, client: &DownloadClientRecord, now: Timestamp) {
    if client.unread_since.is_none() && client.health.is_some() {
        return;
    }
    match storage
        .download_clients()
        .note_answered(client.id, now.as_second())
        .await
    {
        Ok(written) => {
            if written && client.unread_since.is_some() {
                tracing::info!(download_client = %client.name, "a download client answers again");
            }
        }
        Err(err) => warn_not_stored(client, &err),
    }
}

// Writes an outage once, when it has lasted a minute.
async fn note_silent(
    storage: &Storage,
    client: &DownloadClientRecord,
    failure: &SearchServiceError,
    since: Timestamp,
    now: Timestamp,
) {
    if client.unread_since.is_some() || now.duration_since(since) < NOT_ANSWERING_AFTER {
        tracing::debug!(
            download_client = %client.name,
            error = %failure,
            "a download client's queue could not be read"
        );
        return;
    }
    let run = UnreadRun {
        since: since.as_second(),
        checked_at: now.as_second(),
        reason: failure.client_failure(client),
    };
    match storage
        .download_clients()
        .note_unread(client.id, &run)
        .await
    {
        Ok(true) => tracing::warn!(
            download_client = %client.name,
            %since,
            error = %run.reason,
            "a download client does not answer; its downloads wait until it does"
        ),
        Ok(false) => {}
        Err(err) => warn_not_stored(client, &err),
    }
}

fn warn_not_stored(client: &DownloadClientRecord, err: &StorageError) {
    tracing::warn!(
        download_client = %client.name,
        error = %err,
        "could not store whether a download client answers; retrying at its next read"
    );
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
    items: &[QueueItemView],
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
    use std::collections::{BTreeSet, HashMap};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Duration;

    use cider_api::ws::LibraryAction;
    use cider_api::{EventHub, ServerEvent};
    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{
        DownloadClientAuthKind, DownloadClientKind, GrabStatus, GrabTargetKind, Health,
    };
    use cider_search::{AdapterCache, QueueItemView, QueueStateView};
    use cider_storage::test_util::{self, TestStorage, seed_title, storage};
    use cider_storage::{
        ClientVerdict, DownloadClientRecord, DownloadClientUpdate, GrabTarget, GrabbedBy,
        NewDownloadClient, NewGrab, Storage,
    };
    use jiff::Timestamp;
    use tempfile::TempDir;
    use tokio::sync::broadcast::Receiver;
    use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers};

    use crate::music::DownloadKey;

    use super::{Poll, made_progress, record_progress};

    // One tick whose every read ends at once.
    async fn tick(poll: &mut Poll, now: Timestamp) {
        poll.ask(now).await;
        settle_all(poll, now).await;
    }

    async fn settle_all(poll: &mut Poll, now: Timestamp) {
        while let Some(ended) = poll.reads.join_next_with_id().await {
            poll.settle(ended, now).await;
        }
    }

    fn poll_of(storage: &Storage) -> Poll {
        polling(storage, &EgressPolicy::new(true))
    }

    fn polling(storage: &Storage, policy: &EgressPolicy) -> Poll {
        Poll::new(
            storage.clone(),
            AdapterCache::with_policy(policy.clone()),
            EventHub::new(),
        )
    }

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

    async fn qbittorrent_downloading(hash: &str) -> MockServer {
        let server = MockServer::start().await;
        let reads = Arc::new(AtomicU64::new(0));
        let hash = hash.to_owned();
        Mock::given(matchers::path("/api/v2/torrents/info"))
            .respond_with(move |_request: &Request| {
                let read = reads.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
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
    async fn a_grab_recorded_while_its_client_is_read_is_awaited_until_the_next_answer() {
        let mut polled = Polled::new(true, true).await;
        polled.poll.ask(second(1_000)).await;
        open_grab_on(&polled.storage, polled.client, "just-grabbed").await;
        settle_all(&mut polled.poll, second(1_000)).await;
        let grab = polled
            .storage
            .grab_history()
            .open_downloads()
            .await
            .expect("the open downloads")
            .remove(0);

        let first = polled.poll.events.client_queues().awaits(&grab);
        polled.tick(1_002).await;
        let next = polled.poll.events.client_queues().awaits(&grab);

        assert_eq!(
            (true, false),
            (first, next),
            "the first read may have missed the download; the next one would hold it",
        );
    }

    async fn store_qbittorrent(storage: &Storage, url: &str) -> i64 {
        storage
            .download_clients()
            .create(&NewDownloadClient {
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

    async fn qbittorrent_down() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(matchers::path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        server
    }

    // Takes each connection and never answers.
    async fn qbittorrent_hanging() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(matchers::any())
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_hours(1)))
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
        let grab = open_grab_on(&storage, live_id, HASH).await;
        let mut poll = poll_of(&storage);

        for _tick in 0..2 {
            tick(&mut poll, Timestamp::UNIX_EPOCH).await;
        }

        assert!(
            storage
                .grab_history()
                .by_id(grab)
                .await
                .expect("by_id")
                .expect("the grab")
                .last_progress_at
                .is_some(),
            "the answering client's moving download is stamped",
        );
    }

    #[tokio::test]
    async fn a_client_that_never_answers_holds_up_no_other() {
        const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
        let TestStorage { storage, dir: _dir } = storage().await;
        let hanging = qbittorrent_hanging().await;
        store_qbittorrent(&storage, &hanging.uri()).await;
        let live = qbittorrent_downloading(HASH).await;
        let live_id = store_qbittorrent(&storage, &live.uri()).await;
        let grab = open_grab_on(&storage, live_id, HASH).await;
        let events = EventHub::new();
        let mut frames = events.subscribe();
        let poll = tokio::spawn(super::run(
            storage.clone(),
            AdapterCache::with_policy(EgressPolicy::new(true)),
            events,
        ));

        let moved = tokio::time::timeout(Duration::from_secs(10), async {
            let mut sizes = BTreeSet::new();
            while sizes.len() < 3 {
                if let Ok(ServerEvent::QueueUpdate(items)) = frames.recv().await {
                    sizes.extend(items.iter().map(|item| item.downloaded_bytes));
                }
            }
            sizes
        })
        .await;
        poll.abort();

        assert_eq!(
            (Ok(BTreeSet::from([100, 200, 300])), true),
            (
                moved,
                storage
                    .grab_history()
                    .by_id(grab)
                    .await
                    .expect("the grab reads")
                    .is_some_and(|grab| grab.last_progress_at.is_some()),
            ),
            "the answering client's download moves on `/ws` and is stamped while the other hangs",
        );
    }

    async fn open_grab_on(storage: &Storage, client: i64, handle: &str) -> i64 {
        storage
            .grab_history()
            .insert(&NewGrab {
                release_id: "rid".to_owned(),
                title: "Moving".to_owned(),
                indexer: None,
                download_client: client,
                external_id: Some(handle.to_owned()),
                target: None,
                media_target: None,
                by: GrabbedBy::Cider,
                status: GrabStatus::Grabbed,
                grabbed_at: 10,
            })
            .await
            .expect("the grab is recorded")
            .id
    }

    async fn qbittorrent_listing(hash: &'static str, lists: &Arc<AtomicBool>) -> MockServer {
        let server = MockServer::start().await;
        let lists = Arc::clone(lists);
        Mock::given(matchers::path("/api/v2/torrents/info"))
            .respond_with(move |_request: &Request| {
                let item = serde_json::json!({
                    "hash": hash, "name": "Moving", "category": "cider", "progress": 0.1,
                    "state": "downloading", "size": 1000, "downloaded": 100, "dlspeed": 1,
                    "eta": 60, "save_path": "/downloads", "content_path": "/downloads/Moving"
                });
                let listed = lists.load(Ordering::SeqCst).then_some(item);
                ResponseTemplate::new(200).set_body_json(listed.into_iter().collect::<Vec<_>>())
            })
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_queue_is_sent_at_its_first_read_and_again_only_once_it_changed() {
        const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
        let TestStorage { storage, dir: _dir } = storage().await;
        let lists = Arc::new(AtomicBool::new(false));
        let server = qbittorrent_listing(HASH, &lists).await;
        store_qbittorrent(&storage, &server.uri()).await;
        let mut poll = poll_of(&storage);
        let mut frames = poll.events.subscribe();

        let mut sent = Vec::new();
        for (at, listed) in [
            (1_000, false),
            (1_002, false),
            (1_004, true),
            (1_006, true),
            (1_008, false),
        ] {
            lists.store(listed, Ordering::SeqCst);
            tick(&mut poll, second(at)).await;
            let shown: Vec<usize> = std::iter::from_fn(|| frames.try_recv().ok())
                .filter_map(|event| match event {
                    ServerEvent::QueueUpdate(items) => Some(items.len()),
                    _ => None,
                })
                .collect();
            sent.push(shown);
        }

        assert_eq!(
            vec![vec![0], vec![], vec![1], vec![], vec![0]],
            sent,
            "an empty first read is sent too, since a page waits for its first frame",
        );
    }

    fn told(frames: &mut Receiver<ServerEvent>) -> Vec<(String, i64)> {
        std::iter::from_fn(|| frames.try_recv().ok())
            .filter_map(|event| match event {
                ServerEvent::LibraryUpdate(change) => {
                    assert_eq!(LibraryAction::Changed, change.action);
                    Some((change.media_type, change.id))
                }
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn open_pages_are_told_of_a_title_when_its_download_begins_leaves_its_client_and_ends() {
        const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
        for (kind, media) in [
            (GrabTargetKind::Movie, "movies"),
            (GrabTargetKind::Series, "tv"),
            (GrabTargetKind::Album, "music"),
        ] {
            let TestStorage { storage, dir: _dir } = storage().await;
            let target = GrabTarget { kind, id: 7 };
            seed_title(&storage, target).await;
            let page = match kind {
                GrabTargetKind::Movie | GrabTargetKind::Series => 7,
                GrabTargetKind::Album => storage
                    .albums()
                    .artists_for(&[7])
                    .await
                    .expect("the album's artist")[&7],
            };
            let lists = Arc::new(AtomicBool::new(true));
            let server = qbittorrent_listing(HASH, &lists).await;
            let client = store_qbittorrent(&storage, &server.uri()).await;
            let mut poll = poll_of(&storage);
            let mut frames = poll.events.subscribe();
            tick(&mut poll, second(1_000)).await;

            let before = told(&mut frames);
            let grab = storage
                .grab_history()
                .insert(&NewGrab {
                    download_client: client,
                    external_id: Some(HASH.to_owned()),
                    media_target: Some(target),
                    ..test_util::new_grab("rid", "Moving", 10)
                })
                .await
                .expect("the grab is recorded")
                .id;
            tick(&mut poll, second(1_002)).await;
            let begun = told(&mut frames);
            tick(&mut poll, second(1_004)).await;
            let running = told(&mut frames);
            lists.store(false, Ordering::SeqCst);
            tick(&mut poll, second(1_006)).await;
            tick(&mut poll, second(1_008)).await;
            let left = told(&mut frames);
            storage
                .grab_history()
                .mark_status(grab, GrabStatus::Failed, 1_009)
                .await
                .expect("the grab is retired");
            tick(&mut poll, second(1_010)).await;
            let ended = told(&mut frames);

            let title = vec![(media.to_owned(), page)];
            assert_eq!(
                [Vec::new(), title.clone(), Vec::new(), title.clone(), title],
                [before, begun, running, left, ended],
                "once at each step, and never while it runs"
            );
        }
    }

    #[tokio::test]
    async fn a_download_already_running_at_the_start_is_told_to_no_one() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let target = GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        };
        seed_title(&storage, target).await;
        storage
            .grab_history()
            .insert(&NewGrab {
                media_target: Some(target),
                ..test_util::new_grab("rid", "Moving", 10)
            })
            .await
            .expect("the grab is recorded");
        let mut poll = poll_of(&storage);
        let mut frames = poll.events.subscribe();

        for at in [1_000, 1_002] {
            tick(&mut poll, second(at)).await;
        }

        assert_eq!(Vec::<(String, i64)>::new(), told(&mut frames));
    }

    #[tokio::test]
    async fn an_edited_client_is_read_anew_while_its_old_address_hangs() {
        const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
        let TestStorage { storage, dir: _dir } = storage().await;
        let hanging = qbittorrent_hanging().await;
        let live = qbittorrent_downloading(HASH).await;
        let client = store_qbittorrent(&storage, &hanging.uri()).await;
        let mut poll = poll_of(&storage);
        poll.ask(second(1_000)).await;
        let update = DownloadClientUpdate {
            url: Some(live.uri()),
            ..DownloadClientUpdate::default()
        };
        storage
            .download_clients()
            .update(client, &update, 1_001)
            .await
            .expect("the address is corrected");

        tick(&mut poll, second(1_002)).await;

        assert_eq!(
            Some(vec![HASH.to_owned()]),
            poll.events
                .client_queues()
                .items()
                .map(|items| items.into_iter().map(|item| item.id).collect()),
            "the read of the old address is given up, not waited out",
        );
    }

    #[tokio::test]
    async fn a_client_s_last_answer_stands_while_its_next_read_is_under_way() {
        const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
        let TestStorage { storage, dir: _dir } = storage().await;
        let live = qbittorrent_downloading(HASH).await;
        store_qbittorrent(&storage, &live.uri()).await;
        let mut poll = poll_of(&storage);
        tick(&mut poll, second(1_000)).await;

        poll.ask(second(1_002)).await;

        assert_eq!(
            Some(1),
            poll.events.client_queues().items().map(|items| items.len()),
            "a client slower than the poll never loses its downloads between two answers",
        );
    }

    struct Polled {
        storage: Storage,
        client: i64,
        answers: Arc<AtomicBool>,
        policy: EgressPolicy,
        poll: Poll,
        _dir: TempDir,
        _server: MockServer,
    }

    impl Polled {
        async fn new(answers: bool, allow_private: bool) -> Self {
            let TestStorage { storage, dir } = storage().await;
            let answers = Arc::new(AtomicBool::new(answers));
            let server = MockServer::start().await;
            let answering = Arc::clone(&answers);
            Mock::given(matchers::path("/api/v2/torrents/info"))
                .respond_with(move |_request: &Request| {
                    if answering.load(Ordering::SeqCst) {
                        ResponseTemplate::new(200).set_body_json(serde_json::json!([]))
                    } else {
                        ResponseTemplate::new(401)
                    }
                })
                .mount(&server)
                .await;
            let client = store_qbittorrent(&storage, &server.uri()).await;
            let policy = EgressPolicy::new(allow_private);
            Self {
                poll: polling(&storage, &policy),
                storage,
                client,
                answers,
                policy,
                _dir: dir,
                _server: server,
            }
        }

        async fn tick(&mut self, at: i64) -> DownloadClientRecord {
            tick(&mut self.poll, second(at)).await;
            self.stored().await
        }

        // One read that starts at `from` and ends at `to`.
        async fn read(&mut self, from: i64, to: i64) -> DownloadClientRecord {
            self.poll.ask(second(from)).await;
            settle_all(&mut self.poll, second(to)).await;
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
            self.poll = polling(&self.storage, &self.policy);
        }
    }

    #[tokio::test]
    async fn only_a_read_that_fails_after_a_minute_calls_a_slow_client_silent() {
        let mut polled = Polled::new(true, true).await;

        let slow = polled.read(1_000, 1_090).await;
        polled.answer(false);
        let failed = polled.read(1_092, 1_182).await;

        assert_eq!(
            [HEALTHY, (Some(Health::Unhealthy), Some(1_092))],
            [&slow, &failed].map(verdict),
        );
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

    // Refuses the login with `status`, which is a wrong password's or, with
    // 403, the ban of cider's address.
    async fn qbittorrent_refusing_the_login(status: u16) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(matchers::path("/api/v2/auth/login"))
            .and(matchers::body_string_contains("username=admin"))
            .and(matchers::body_string_contains("password="))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        Mock::given(matchers::path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        server
    }

    async fn logins(server: &MockServer) -> usize {
        server
            .received_requests()
            .await
            .expect("requests are recorded")
            .iter()
            .filter(|request| request.url.path() == "/api/v2/auth/login")
            .count()
    }

    async fn store_with_a_password(storage: &Storage, url: &str) -> i64 {
        storage
            .download_clients()
            .create(&NewDownloadClient {
                auth_kind: DownloadClientAuthKind::Password,
                username: Some("admin".to_owned()),
                password: Some("mistyped".to_owned()),
                ..test_util::new_download_client("qbit", DownloadClientKind::Qbittorrent, url)
            })
            .await
            .expect("the client is stored")
            .id
    }

    const MINUTE: Duration = Duration::from_mins(1);
    const HOUR: Duration = Duration::from_hours(1);

    // The logins `server` met once 40 polls ran after each of `steps`.
    async fn logins_after(poll: &mut Poll, server: &MockServer, steps: &[Duration]) -> Vec<usize> {
        let mut met = Vec::new();
        for step in steps {
            tokio::time::advance(*step).await;
            for _poll in 0..40 {
                tick(poll, second(1_000)).await;
            }
            met.push(logins(server).await);
        }
        met
    }

    #[tokio::test]
    async fn a_refused_login_is_asked_again_after_an_hour_and_never_up_to_a_ban() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = qbittorrent_refusing_the_login(401).await;
        store_with_a_password(&storage, &server.uri()).await;
        let mut poll = poll_of(&storage);
        let _frozen = crate::search_budget::test::freeze_clock();

        let met = logins_after(
            &mut poll,
            &server,
            &[MINUTE, 58 * MINUTE, 2 * MINUTE, HOUR, HOUR, 100 * HOUR],
        )
        .await;

        assert_eq!(
            vec![1, 1, 2, 3, 3, 3],
            met,
            "qBittorrent bans at the fifth refusal, however far apart they came"
        );
    }

    #[tokio::test]
    async fn a_banned_address_is_asked_again_every_hour() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = qbittorrent_refusing_the_login(403).await;
        store_with_a_password(&storage, &server.uri()).await;
        let mut poll = poll_of(&storage);
        let _frozen = crate::search_budget::test::freeze_clock();

        let met = logins_after(&mut poll, &server, &[MINUTE, HOUR, HOUR, HOUR, HOUR]).await;

        assert_eq!(
            vec![1, 2, 3, 4, 5],
            met,
            "the ban ends by itself and qBittorrent counts no refusal while it lasts"
        );
    }

    #[tokio::test]
    async fn a_refused_login_that_is_not_repeated_reads_as_the_refusal() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = qbittorrent_refusing_the_login(401).await;
        let client = store_with_a_password(&storage, &server.uri()).await;
        let mut poll = poll_of(&storage);

        for at in [1_000, 1_030, 1_060] {
            tick(&mut poll, second(at)).await;
        }

        let stored = storage
            .download_clients()
            .by_id(client)
            .await
            .expect("the client reads")
            .expect("the client is stored");
        assert_eq!(
            (
                (Some(Health::Unhealthy), Some(1_000)),
                Some("qBittorrent rejected the login (HTTP 401 Unauthorized)")
            ),
            (verdict(&stored), stored.last_error.as_deref()),
            "a refusal cider remembers is worded as the one it met"
        );
    }

    #[tokio::test]
    async fn new_credentials_are_asked_at_once() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = qbittorrent_refusing_the_login(401).await;
        let client = store_with_a_password(&storage, &server.uri()).await;
        let mut poll = poll_of(&storage);
        tick(&mut poll, second(1_000)).await;
        let update = DownloadClientUpdate {
            password: Some("another".to_owned()),
            ..DownloadClientUpdate::default()
        };
        storage
            .download_clients()
            .update(client, &update, 1_001)
            .await
            .expect("the password is edited");

        tick(&mut poll, second(1_002)).await;

        assert_eq!(2, logins(&server).await, "one login with each password");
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
            let update = DownloadClientUpdate {
                enabled: Some(enabled),
                ..DownloadClientUpdate::default()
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
        let named = DownloadClientUpdate {
            name: Some(NAME.to_owned()),
            ..DownloadClientUpdate::default()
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
