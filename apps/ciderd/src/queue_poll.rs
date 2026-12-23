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
mod test;
