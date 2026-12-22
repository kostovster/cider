//! `/ws` live-event WebSocket channel.
//!
//! qBittorrent has no push API, so the queue surface is poll-backed.
//!
//! ## Auth
//!
//! Browsers cannot set an `Authorization` header on a `WebSocket`, and a query
//! parameter would leak the key into access logs, browser history, and the
//! `Referer` header. A browser rides its `cider_session` cookie; an api key is
//! instead carried in the `Sec-WebSocket-Protocol` request header: a client
//! connects as `new WebSocket(url, ["cider.v1", "<api-key>"])`, which sends
//! `Sec-WebSocket-Protocol: cider.v1, <api-key>`. On success the server
//! negotiates ONLY the `cider.v1` marker back (the key is never echoed). A
//! handshake whose cookie and key both name no live account fails closed with
//! `401`. The key never appears in a URL.
//!
//! An open socket re-checks its credential every `CREDENTIAL_RECHECK_INTERVAL`
//! through the same lookups, and closes with `1008` (policy) once it no longer
//! admits an admin, or `1011` (internal error) when the recheck itself fails.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade, close_code};
use axum::http::HeaderMap;
use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
use axum::response::{IntoResponse, Response};
use cider_core::{MediaType, RootFolder, RootFolderKey};
use cider_search::{QueueItemView, QueueSnapshot};
use cider_storage::{GrabMark, Storage};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use utoipa::ToSchema;

use cider_common::error::CiderError;

use crate::auth::{self, Credential, Resolved};
use crate::folder::FolderJudge;
use crate::search_missing::MissingSearchProgress;
use crate::state::ApiKeyVerifier;

// The server negotiates this back so the handshake completes; the key, the other offered subprotocol value, is never echoed.
const WS_SUBPROTOCOL: &str = "cider.v1";

// A slow client that falls this many messages behind is lagged and resynced from the next snapshot (queue state is fully self-describing, so a dropped intermediate frame is harmless).
const QUEUE_BROADCAST_CAPACITY: usize = 32;

// `cider-api` cannot depend on the binary crate that owns the poll loop, so the interval is restated here as the basis for [`QUEUE_CACHE_MAX_STALENESS`]. If the poll cadence changes, this must change with it.
const QUEUE_POLL_INTERVAL: Duration = Duration::from_secs(2);

// Two poll intervals: a snapshot written one interval ago is still fresh, while
// one the poll stopped refreshing falls back to a live read.
const QUEUE_CACHE_MAX_STALENESS: Duration = Duration::from_secs(2 * QUEUE_POLL_INTERVAL.as_secs());

// The queue poll pushes a frame every two seconds; rechecking per frame would cost each socket two indexed reads that often, while 30 s bounds the exposure at a fifteenth of the load.
const CREDENTIAL_RECHECK_INTERVAL: Duration = Duration::from_secs(30);

// A client sends only control frames (close, ping, pong — at most 125 payload bytes each), so anything larger ends the socket instead of being buffered.
const MAX_CLIENT_MESSAGE_BYTES: usize = 1024;

// Every client ping is answered, so without a cap a client that pings and never reads grows this buffer without bound.
// A whole event must fit, so the cap sits far above the largest queue snapshot.
const MAX_WRITE_BUFFER_BYTES: usize = 16 * 1024 * 1024;

/// A server-pushed live event, tagged on `type` for forward compatibility.
///
/// Future event kinds (history, indexer health, …) add variants without
/// changing the envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum ServerEvent {
    /// The current download-client queue snapshot. Serializes as
    /// `{"type":"queue.update","payload":[…]}` (the variant is renamed to the
    /// dotted event name the SPA expects).
    #[serde(rename = "queue.update")]
    QueueUpdate(Vec<QueueItemView>),
    /// A library row was added, removed or gained a file. The SPA refreshes
    /// any open view of the named library so the change appears without a
    /// manual reload. Serializes as `{"type":"library.update","payload":…}`.
    #[serde(rename = "library.update")]
    LibraryUpdate(LibraryChange),
    /// Live first-run library-scan progress. Serializes as
    /// `{"type":"scan.progress","payload":{…}}`.
    #[serde(rename = "scan.progress")]
    ScanProgress(ScanProgressPayload),
    /// How far the search of every missing album has got. Serializes as
    /// `{"type":"missing_search.progress","payload":{…}}`.
    #[serde(rename = "missing_search.progress")]
    MissingSearchProgress(MissingSearchProgress),
}

/// The `scan.progress` frame payload.
///
/// The scan status counters plus a display hint for the currently-walked
/// root/unit. Mirrors the REST `ScanStatusView` counters so the review screen
/// drives one progress bar from either transport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanProgressPayload {
    /// Lifecycle state (`idle` / `running` / `completed` / `cancelled` /
    /// `failed`).
    pub state: String,
    /// Match units enumerated so far this run.
    pub total_seen: i64,
    /// Units auto-adopted this run.
    pub confident: i64,
    /// Units this run could not match confidently (`NeedsReview` verdicts);
    /// no-match units are counted in `no_match`.
    pub needs_review: i64,
    /// Units that matched nothing this run.
    pub no_match: i64,
    /// The root folder currently being walked, or `None` between roots.
    pub current_root: Option<String>,
    /// The match unit currently processed, or `None`.
    pub current_unit: Option<String>,
    /// Consecutive scan ticks the run has spent waiting — on a configured
    /// metadata provider that stopped answering, or on a setting the operator
    /// has not supplied; `0` when it is not waiting. Live engine state, not a
    /// stored counter — it tells a stalled provider (counters frozen, this
    /// rising) from a hung scan (everything frozen).
    pub deferred: i64,
    /// What the run is waiting on: the provider that went silent, or every
    /// missing setting plus what the other root folders are doing. `None` when
    /// it is not waiting.
    pub waiting_on: Option<String>,
    /// Each root folder's progress this run, in root-folder order.
    pub roots: Vec<ScanRootView>,
}

/// A setting the operator has not supplied, named as its settings field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MissingSetting {
    /// The TMDB API key the movie and TV libraries need.
    TmdbApiKey,
    /// The MusicBrainz contact the music library needs.
    MusicbrainzUserAgent,
}

impl MissingSetting {
    /// The setting the metadata provider of `media` needs.
    #[must_use]
    pub const fn for_media(media: MediaType) -> Self {
        match media {
            MediaType::Movies | MediaType::Tv => Self::TmdbApiKey,
            MediaType::Music => Self::MusicbrainzUserAgent,
        }
    }
}

/// The library a root folder or a quality profile holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LibraryMediaView {
    /// Movies.
    Movies,
    /// TV series.
    Tv,
    /// Music.
    Music,
}

impl From<MediaType> for LibraryMediaView {
    fn from(media: MediaType) -> Self {
        match media {
            MediaType::Movies => Self::Movies,
            MediaType::Tv => Self::Tv,
            MediaType::Music => Self::Music,
        }
    }
}

impl From<LibraryMediaView> for MediaType {
    fn from(media: LibraryMediaView) -> Self {
        match media {
            LibraryMediaView::Movies => Self::Movies,
            LibraryMediaView::Tv => Self::Tv,
            LibraryMediaView::Music => Self::Music,
        }
    }
}

/// Where one root folder's walk stands this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum RootWalk {
    /// The walk has not reached it yet.
    Queued,
    /// It still has units the walk owes.
    Scanning,
    /// It waits before the walk can go on.
    Waiting {
        /// The missing setting it waits for; `None` while it waits on a
        /// provider that stopped answering.
        #[schema(required = true)]
        waiting_for: Option<MissingSetting>,
    },
    /// The walk has been through every unit.
    Finished,
    /// It was not there when the walk came to it, or came back to it.
    NotFound,
    /// It was there, but cider might not list or enter it.
    NoAccess,
}

/// One root folder's scan progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ScanRootView {
    /// The root folder's path.
    pub path: String,
    /// Its library.
    pub media_type: LibraryMediaView,
    /// Where its walk stands.
    pub walk: RootWalk,
    /// Match units the walk is past, those it saw before the folder went away
    /// included.
    pub done: usize,
    /// Match units under it when the walk last read it, or `None` when it never
    /// could.
    #[schema(required = true)]
    pub total: Option<usize>,
}

/// Whether imports from one download client into one root folder hard-link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardlinkVerdict {
    /// A real hard link from the client's downloads folder succeeded.
    Linked,
    /// The link was refused across devices: imports into the root copy.
    Copies,
    /// The pair could not be tested, and why.
    Untested {
        /// What kept the pair from being tested.
        reason: String,
    },
}

/// One (download client, root folder) hard-link check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardlinkCheck {
    /// The download client's name.
    pub client: String,
    /// The root folder's row id.
    pub root_folder_id: i64,
    /// The root folder's path.
    pub root: String,
    /// The client's downloads folder as cider reads it, or `None` when the
    /// client could not say.
    pub downloads: Option<String>,
    /// Whether imports from the client into the root hard-link.
    pub verdict: HardlinkVerdict,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HardlinkRound {
    pub(crate) checked_at: Option<i64>,
    pub(crate) checks: Vec<HardlinkCheck>,
}

/// What action a [`ServerEvent::LibraryUpdate`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryAction {
    /// A row was created (movie/series/artist add).
    Added,
    /// A row was deleted.
    Removed,
    /// What the row's page shows changed: its files, its tracklists or a search of it that ended.
    Changed,
}

/// A library add, remove or change notification: which library, what
/// happened, and the affected row id. Wire-shape data only — the SPA uses
/// `media_type` to pick which list caches to refresh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryChange {
    /// The changed library's contract string (`movies` / `tv` / `music`).
    pub media_type: String,
    /// What happened to the row.
    pub action: LibraryAction,
    /// The affected library row id.
    pub id: i64,
}

impl LibraryChange {
    #[must_use]
    pub fn new(media_type: MediaType, action: LibraryAction, id: i64) -> Self {
        Self {
            media_type: media_type.as_str().to_owned(),
            action,
            id,
        }
    }
}

// A cached queue snapshot stamped with the [`Instant`] it was written, so REST consumers can reject one that has gone stale.
#[derive(Clone)]
struct StampedQueue {
    written_at: Instant,
    mark: Option<GrabMark>,
    snapshot: QueueSnapshot,
}

/// In-process fan-out hub for [`ServerEvent`]s.
///
/// Cheap to clone (the inner channel + a shared lock).
#[derive(Clone)]
pub struct EventHub {
    sender: broadcast::Sender<ServerEvent>,
    latest_queue: Arc<std::sync::Mutex<Option<StampedQueue>>>,
    scan_deferral: Arc<std::sync::Mutex<ScanDeferral>>,
    scan_roots: Arc<std::sync::Mutex<RunRoots>>,
    hardlinks: Arc<std::sync::Mutex<HardlinkRound>>,
    hardlink_probe: Arc<tokio::sync::Notify>,
    missing_search: Arc<std::sync::Mutex<Option<MissingSearchProgress>>>,
    folders: FolderJudge,
}

/// Live wait state of the running scan: how long it has been waiting, and on
/// what.
///
/// In-memory by design: it describes the CURRENT process's retry loop, and a
/// restart legitimately starts that count over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanDeferral {
    /// Consecutive scan ticks the run has spent on this wait; `0` when it is not
    /// waiting.
    pub deferred: i64,
    /// What the run is waiting on — the provider that went silent, or every
    /// missing setting plus whether the other roots are still scanning, have
    /// nothing left to scan, or are waiting too. `None` when it is not waiting.
    pub waiting_on: Option<String>,
}

impl Default for EventHub {
    fn default() -> Self {
        Self::new()
    }
}

impl EventHub {
    /// Create a hub with an empty snapshot cache.
    #[must_use]
    pub fn new() -> Self {
        let (sender, _receiver) = broadcast::channel(QUEUE_BROADCAST_CAPACITY);
        Self {
            sender,
            latest_queue: Arc::new(std::sync::Mutex::new(None)),
            scan_deferral: Arc::new(std::sync::Mutex::new(ScanDeferral::default())),
            scan_roots: Arc::new(std::sync::Mutex::new(RunRoots::default())),
            hardlinks: Arc::new(std::sync::Mutex::new(HardlinkRound::default())),
            hardlink_probe: Arc::new(tokio::sync::Notify::new()),
            missing_search: Arc::new(std::sync::Mutex::new(None)),
            folders: FolderJudge::default(),
        }
    }

    /// Publish a queue snapshot: cache it for late joiners and broadcast its
    /// items to every current subscriber. A send with no live receivers is not
    /// an error — the snapshot is still cached for the next connection.
    ///
    /// `mark` is the storage's grab mark from before the clients were read;
    /// a snapshot without one answers no later read.
    pub fn publish_queue(&self, snapshot: QueueSnapshot, mark: Option<GrabMark>) {
        let items = snapshot.items().to_vec();
        let stamped = StampedQueue {
            written_at: Instant::now(),
            mark,
            snapshot,
        };
        match self.latest_queue.lock() {
            Ok(mut guard) => *guard = Some(stamped),
            Err(poisoned) => *poisoned.into_inner() = Some(stamped),
        }
        let _ = self.sender.send(ServerEvent::QueueUpdate(items));
    }

    /// Broadcast a library add/remove to every current subscriber.
    ///
    /// Not cached: a late joiner loads lists over REST, so only live sockets
    /// need the nudge. A send with no receivers is a no-op, not an error.
    pub fn publish_library(&self, change: LibraryChange) {
        let _ = self.sender.send(ServerEvent::LibraryUpdate(change));
    }

    /// Broadcast a scan-progress frame. Not cached: a late joiner reads
    /// scan status over REST, so only live sockets need the push. A send with no
    /// receivers is a no-op, not an error.
    pub fn publish_scan_progress(&self, progress: ScanProgressPayload) {
        let _ = self.sender.send(ServerEvent::ScanProgress(progress));
    }

    /// Record the scan's live deferral state, replacing whatever was there.
    pub fn set_scan_deferral(&self, deferral: ScanDeferral) {
        match self.scan_deferral.lock() {
            Ok(mut guard) => *guard = deferral,
            Err(poisoned) => *poisoned.into_inner() = deferral,
        }
    }

    /// The scan's live deferral state — default (`0`, `None`) when the scan is
    /// not waiting on a provider.
    #[must_use]
    pub fn scan_deferral(&self) -> ScanDeferral {
        match self.scan_deferral.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Record each root folder's progress in the scan run that started at
    /// `run_started_at`, replacing what was there.
    pub fn set_scan_roots(
        &self,
        run_started_at: Option<i64>,
        roots: Vec<(RootFolderKey, ScanRootView)>,
    ) {
        let kept = RunRoots {
            run_started_at,
            roots,
        };
        match self.scan_roots.lock() {
            Ok(mut guard) => *guard = kept,
            Err(poisoned) => *poisoned.into_inner() = kept,
        }
    }

    /// The progress the scan run that started at `run_started_at` recorded for
    /// those of `folders` it knew, in their order; empty when the last record
    /// belongs to another run.
    #[must_use]
    pub fn scan_roots(
        &self,
        run_started_at: Option<i64>,
        folders: &[RootFolder],
    ) -> Vec<ScanRootView> {
        let kept = match self.scan_roots.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        if kept.run_started_at == run_started_at {
            folders
                .iter()
                .filter_map(|folder| {
                    let named = folder.key();
                    kept.roots
                        .iter()
                        .find(|(key, _progress)| *key == named)
                        .map(|(_key, progress)| progress.clone())
                })
                .collect()
        } else {
            Vec::new()
        }
    }

    /// The judge of the library folders every surface shares.
    #[must_use]
    pub const fn folders(&self) -> &FolderJudge {
        &self.folders
    }

    /// Record a round of hard-link checks, run now, replacing what was there.
    pub fn set_hardlinks(&self, checks: Vec<HardlinkCheck>) {
        let round = HardlinkRound {
            checked_at: Some(Timestamp::now().as_second()),
            checks,
        };
        match self.hardlinks.lock() {
            Ok(mut guard) => *guard = round,
            Err(poisoned) => *poisoned.into_inner() = round,
        }
    }

    /// The hard-link checks as last recorded; empty until the first check.
    #[must_use]
    pub fn hardlinks(&self) -> Vec<HardlinkCheck> {
        self.hardlink_round().checks
    }

    #[must_use]
    pub(crate) fn hardlink_round(&self) -> HardlinkRound {
        match self.hardlinks.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Ask for the hard-link checks to run again: a download client or root
    /// folder changed. Requests made before the checker waits again collapse
    /// into one.
    pub fn request_hardlink_probe(&self) {
        self.hardlink_probe.notify_one();
    }

    /// Wait until the hard-link checks are asked to run again.
    pub async fn hardlink_probe_requested(&self) {
        self.hardlink_probe.notified().await;
    }

    /// Start a search of every missing album at `progress` and broadcast it,
    /// unless one is already running; returns whether it started.
    pub(crate) fn try_start_missing_search(&self, progress: MissingSearchProgress) -> bool {
        let mut running = match self.missing_search.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let started = running.is_none();
        if started {
            *running = (!progress.is_finished()).then_some(progress);
            drop(running);
            let _ = self
                .sender
                .send(ServerEvent::MissingSearchProgress(progress));
        }
        started
    }

    /// Record the running search of every missing album at `progress` and
    /// broadcast it; a finished run frees the slot for the next.
    pub(crate) fn publish_missing_search(&self, progress: MissingSearchProgress) {
        let kept = (!progress.is_finished()).then_some(progress);
        match self.missing_search.lock() {
            Ok(mut guard) => *guard = kept,
            Err(poisoned) => *poisoned.into_inner() = kept,
        }
        let _ = self
            .sender
            .send(ServerEvent::MissingSearchProgress(progress));
    }

    fn missing_search(&self) -> Option<MissingSearchProgress> {
        match self.missing_search.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// Subscribe a new receiver to future events.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.sender.subscribe()
    }

    /// The most recent cached queue snapshot, if any poll has completed.
    ///
    /// Returns the snapshot regardless of age.
    #[must_use]
    pub fn latest_queue(&self) -> Option<Vec<QueueItemView>> {
        let stamped = match self.latest_queue.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        stamped.map(|stamped| stamped.snapshot.into_items())
    }

    /// The cached queue snapshot while it is at most two poll intervals old and
    /// no grab of `storage` started since its clients were read, else `None`.
    #[must_use]
    pub fn latest_queue_fresh(&self, storage: &Storage) -> Option<QueueSnapshot> {
        let stamped = match self.latest_queue.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        stamped
            .filter(|stamped| stamped.written_at.elapsed() <= QUEUE_CACHE_MAX_STALENESS)
            .filter(|stamped| stamped.mark.is_some_and(|mark| storage.no_grab_since(mark)))
            .map(|stamped| stamped.snapshot)
    }
}

fn extract_subprotocol_key(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(SEC_WEBSOCKET_PROTOCOL)?.to_str().ok()?;
    raw.split(',')
        .map(str::trim)
        .filter(|token| !token.is_empty() && *token != WS_SUBPROTOCOL)
        .map(str::to_owned)
        .next()
}

/// `GET /ws` — authenticate, then upgrade to a WebSocket that streams
/// [`ServerEvent`]s.
///
/// Auth runs before the upgrade on a `cider_session` cookie (browser), read
/// first, or an api key in the `Sec-WebSocket-Protocol` header (automation); a
/// cookie naming no account falls through to the key. The feed is admin data:
/// a credential naming a non-admin is `403`, none naming an account `401`, and
/// neither upgrades.
pub async fn ws_handler(
    upgrade: WebSocketUpgrade,
    State(verifier): State<ApiKeyVerifier>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    headers: HeaderMap,
) -> Response {
    let credentials = Credential::session(&headers)
        .into_iter()
        .chain(extract_subprotocol_key(&headers).map(Credential::ApiKey));
    match auth::resolve_first(&storage, &verifier, credentials).await {
        Ok(Some(Resolved {
            credential,
            principal,
        })) if principal.is_admin() => {
            let recheck = Recheck {
                credential,
                storage,
                verifier,
            };
            upgrade
                .max_frame_size(MAX_CLIENT_MESSAGE_BYTES)
                .max_message_size(MAX_CLIENT_MESSAGE_BYTES)
                .max_write_buffer_size(MAX_WRITE_BUFFER_BYTES)
                .protocols([WS_SUBPROTOCOL])
                .on_upgrade(move |socket| serve_socket(socket, hub, recheck))
        }
        Ok(Some(_)) => CiderError::Forbidden.into_response(),
        Ok(None) => CiderError::Unauthorized.into_response(),
        Err(err) => err.into_response(),
    }
}

struct Recheck {
    credential: Credential,
    storage: Storage,
    verifier: ApiKeyVerifier,
}

impl Recheck {
    // A failed lookup closes the socket too: a credential that cannot be
    // checked is not trusted to keep streaming.
    async fn close_frame(&self) -> Option<CloseFrame> {
        match auth::resolve(&self.storage, &self.verifier, &self.credential).await {
            Ok(Some(principal)) if principal.is_admin() => None,
            Ok(_) => Some(CloseFrame {
                code: close_code::POLICY,
                reason: Utf8Bytes::from_static("credential no longer valid"),
            }),
            Err(err) => {
                tracing::warn!(error = %err, "ws credential recheck failed; closing socket");
                Some(CloseFrame {
                    code: close_code::ERROR,
                    reason: Utf8Bytes::from_static("credential recheck failed"),
                })
            }
        }
    }
}

// What a socket is sent on connecting: the latest queue snapshot, then a
// running search of every missing album's latest progress.
fn joining_frames(hub: &EventHub) -> Vec<ServerEvent> {
    hub.latest_queue()
        .map(ServerEvent::QueueUpdate)
        .into_iter()
        .chain(hub.missing_search().map(ServerEvent::MissingSearchProgress))
        .collect()
}

async fn serve_socket(mut socket: WebSocket, hub: EventHub, recheck: Recheck) {
    let mut receiver = hub.subscribe();
    let mut recheck_due = tokio::time::interval_at(
        tokio::time::Instant::now() + CREDENTIAL_RECHECK_INTERVAL,
        CREDENTIAL_RECHECK_INTERVAL,
    );
    recheck_due.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    for frame in joining_frames(&hub) {
        if send_event(&mut socket, &frame).await.is_err() {
            return;
        }
    }
    loop {
        // Biased so a due recheck runs before any further frame goes out.
        let next_event = tokio::select! {
            biased;
            _ = recheck_due.tick() => {
                if let Some(frame) = recheck.close_frame().await {
                    let _ = socket.send(Message::Close(Some(frame))).await;
                    return;
                }
                continue;
            }
            // A close is read like any other frame: the next read sends the
            // reply, then reports the socket ended.
            frame = socket.recv() => match frame {
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return,
            },
            next_event = receiver.recv() => next_event,
        };
        match next_event {
            Ok(event) => {
                if send_event(&mut socket, &event).await.is_err() {
                    return;
                }
            }
            // Lagged: the client fell behind the channel capacity. The next
            // recv yields the freshest event; queue snapshots are
            // self-describing, so a skipped intermediate frame is harmless.
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                tracing::debug!(skipped, "ws client lagged; resyncing from next event");
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

async fn send_event(socket: &mut WebSocket, event: &ServerEvent) -> Result<(), ()> {
    let payload = match serde_json::to_string(event) {
        Ok(json) => json,
        Err(err) => {
            tracing::error!(error = %err, "failed to serialize ws event");
            return Err(());
        }
    };
    socket
        .send(Message::Text(payload.into()))
        .await
        .map_err(|_| ())
}

#[derive(Debug, Clone, Default)]
struct RunRoots {
    run_started_at: Option<i64>,
    roots: Vec<(RootFolderKey, ScanRootView)>,
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::time::{Duration, Instant};

    use super::{
        EventHub, LibraryAction, LibraryChange, LibraryMediaView, MissingSearchProgress,
        QUEUE_CACHE_MAX_STALENESS, ScanProgressPayload, ServerEvent, extract_subprotocol_key,
        joining_frames,
    };
    use axum::http::HeaderMap;
    use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
    use cider_core::MediaType;
    use cider_search::{QueueItemView, QueueSnapshot, QueueStateView};
    use cider_storage::test_util::{TestStorage, storage};
    use jiff::Timestamp;
    use serde_json::Value;

    use crate::search_missing::SearchMissingSummary;

    #[test]
    fn every_media_type_round_trips_through_its_library_view_and_serves_its_storage_string() {
        let round_trips: Vec<(MediaType, Value)> = MediaType::ALL
            .into_iter()
            .map(|media| {
                let view = LibraryMediaView::from(media);
                (
                    MediaType::from(view),
                    serde_json::to_value(view).expect("serialises"),
                )
            })
            .collect();
        assert_eq!(
            MediaType::ALL
                .into_iter()
                .map(|media| (media, Value::from(media.as_str())))
                .collect::<Vec<_>>(),
            round_trips,
            "each library comes back as itself and is served as the string storage keeps",
        );
    }

    fn backdate(hub: &EventHub, age: Duration) {
        let written_at = Instant::now().checked_sub(age).expect("backdated instant");
        let mut guard = hub.latest_queue.lock().expect("lock");
        if let Some(stamped) = guard.as_mut() {
            stamped.written_at = written_at;
        }
    }

    fn headers_with_protocol(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            SEC_WEBSOCKET_PROTOCOL,
            value.parse().expect("valid header value"),
        );
        headers
    }

    fn sample_item() -> QueueItemView {
        QueueItemView {
            id: "abc".to_owned(),
            client_id: 1,
            name: "Show.S01E01".to_owned(),
            client: "qbittorrent".to_owned(),
            category: "tv".to_owned(),
            progress: 0.5,
            state: QueueStateView::Downloading,
            size_bytes: 1000,
            downloaded_bytes: 500,
            speed_bytes_per_sec: 250,
            eta_secs: Some(120),
            save_path: "/dl".to_owned(),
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
    fn extracts_api_key_from_subprotocol_after_marker() {
        let headers = headers_with_protocol("cider.v1, ck_the-key");
        assert_eq!(
            Some("ck_the-key".to_owned()),
            extract_subprotocol_key(&headers)
        );
    }

    #[test]
    fn extracts_api_key_when_marker_follows_key() {
        let headers = headers_with_protocol("ck_the-key, cider.v1");
        assert_eq!(
            Some("ck_the-key".to_owned()),
            extract_subprotocol_key(&headers)
        );
    }

    #[test]
    fn marker_only_yields_no_key() {
        let headers = headers_with_protocol("cider.v1");
        assert_eq!(None, extract_subprotocol_key(&headers));
    }

    #[test]
    fn missing_header_yields_no_key() {
        assert_eq!(None, extract_subprotocol_key(&HeaderMap::new()));
    }

    #[test]
    fn queue_update_serializes_with_dotted_type_tag() {
        let event = ServerEvent::QueueUpdate(vec![sample_item()]);
        let json = serde_json::to_value(&event).expect("serialize");
        assert_eq!("queue.update", json["type"]);
        assert_eq!("abc", json["payload"][0]["id"]);
        assert_eq!("Show.S01E01", json["payload"][0]["name"]);
    }

    #[test]
    fn publish_caches_latest_for_late_joiners() {
        let hub = EventHub::new();
        assert!(hub.latest_queue().is_none());
        hub.publish_queue(QueueSnapshot::Complete(vec![sample_item()]), None);
        let cached = hub.latest_queue().expect("snapshot cached");
        assert_eq!(1, cached.len());
        assert_eq!("abc", cached[0].id);
    }

    #[tokio::test]
    async fn latest_queue_fresh_is_none_on_cold_cache() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let hub = EventHub::new();
        assert!(hub.latest_queue_fresh(&storage).is_none());
    }

    #[tokio::test]
    async fn latest_queue_fresh_serves_a_just_written_snapshot() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let hub = EventHub::new();
        hub.publish_queue(
            QueueSnapshot::Complete(vec![sample_item()]),
            storage.grab_mark(),
        );
        let cached = hub
            .latest_queue_fresh(&storage)
            .expect("fresh snapshot")
            .into_items();
        assert_eq!("abc", cached[0].id);
    }

    #[tokio::test]
    async fn latest_queue_fresh_serves_within_the_staleness_bound() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let hub = EventHub::new();
        hub.publish_queue(
            QueueSnapshot::Complete(vec![sample_item()]),
            storage.grab_mark(),
        );
        backdate(&hub, QUEUE_CACHE_MAX_STALENESS / 2);
        assert!(hub.latest_queue_fresh(&storage).is_some());
    }

    #[tokio::test]
    async fn latest_queue_fresh_is_none_past_the_staleness_bound() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let hub = EventHub::new();
        hub.publish_queue(
            QueueSnapshot::Complete(vec![sample_item()]),
            storage.grab_mark(),
        );
        backdate(&hub, QUEUE_CACHE_MAX_STALENESS + Duration::from_secs(1));
        assert!(hub.latest_queue_fresh(&storage).is_none());
        assert!(
            hub.latest_queue().is_some(),
            "the ws push path still sees the stale snapshot"
        );
    }

    #[tokio::test]
    async fn latest_queue_fresh_is_none_once_a_grab_started_or_when_one_was_registering() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let snapshot = || QueueSnapshot::Complete(vec![sample_item()]);
        let after = EventHub::new();
        after.publish_queue(snapshot(), storage.grab_mark());
        let registering = storage.grab_registration();
        let during = EventHub::new();
        during.publish_queue(snapshot(), storage.grab_mark());
        drop(registering);

        assert_eq!(
            [(true, false), (true, false)],
            [&after, &during].map(|hub| (
                hub.latest_queue().is_some(),
                hub.latest_queue_fresh(&storage).is_some()
            )),
            "a snapshot from before a grab, and one read while a grab was registering, may lack \
             its download, so neither answers a read; a late joiner still gets both",
        );
    }

    #[tokio::test]
    async fn subscriber_receives_published_event() {
        let hub = EventHub::new();
        let mut rx = hub.subscribe();
        hub.publish_queue(QueueSnapshot::Complete(vec![sample_item()]), None);
        let event = rx.recv().await.expect("event");
        assert_eq!(ServerEvent::QueueUpdate(vec![sample_item()]), event);
    }

    #[test]
    fn a_hardlink_round_records_when_it_ran() {
        let hub = EventHub::new();
        let before = hub.hardlink_round().checked_at;
        let start = Timestamp::now().as_second();

        hub.set_hardlinks(Vec::new());

        let at = hub.hardlink_round().checked_at.expect("the round's time");
        assert_eq!(None, before, "no round has run yet");
        assert!(
            (start..=Timestamp::now().as_second()).contains(&at),
            "{at} is when the round was recorded"
        );
    }

    #[tokio::test]
    async fn a_hardlink_probe_request_made_before_the_wait_still_wakes_it() {
        let hub = EventHub::new();
        hub.request_hardlink_probe();
        hub.request_hardlink_probe();

        let woke = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            hub.hardlink_probe_requested(),
        )
        .await
        .is_ok();
        let woke_again = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            hub.hardlink_probe_requested(),
        )
        .await
        .is_ok();

        assert_eq!(
            (true, false),
            (woke, woke_again),
            "requests made while nothing waits wake the next wait once",
        );
    }

    fn sample_progress() -> ScanProgressPayload {
        ScanProgressPayload {
            state: "running".to_owned(),
            total_seen: 12,
            confident: 7,
            needs_review: 4,
            no_match: 1,
            current_root: Some("/movies".to_owned()),
            current_unit: Some("/movies/The.Matrix.1999".to_owned()),
            deferred: 0,
            waiting_on: None,
            roots: Vec::new(),
        }
    }

    #[test]
    fn scan_progress_serializes_with_dotted_type_tag() {
        // The SPA keys on `scan.progress` + the payload counters; the wire
        // shape is a frozen FE/BE contract.
        let event = ServerEvent::ScanProgress(sample_progress());
        let json = serde_json::to_value(&event).expect("serialize");
        assert_eq!("scan.progress", json["type"]);
        assert_eq!(12, json["payload"]["total_seen"]);
        assert_eq!(7, json["payload"]["confident"]);
        assert_eq!("running", json["payload"]["state"]);
    }

    #[test]
    fn missing_search_progress_serializes_with_dotted_type_tag() {
        let json = serde_json::to_value(ServerEvent::MissingSearchProgress(
            MissingSearchProgress::start(3),
        ))
        .expect("serialise");
        assert_eq!(
            (
                serde_json::json!("missing_search.progress"),
                serde_json::json!(3)
            ),
            (
                json["type"].clone(),
                json["payload"]["artists_total"].clone()
            ),
            "the frame is tagged missing_search.progress and carries the run's payload",
        );
    }

    #[test]
    fn a_socket_joining_mid_run_gets_the_latest_progress_and_none_after_the_run() {
        let hub = EventHub::new();
        let started = MissingSearchProgress::start(2);
        let halfway = started.artist_done(SearchMissingSummary::default());

        let first_start = hub.try_start_missing_search(started);
        hub.publish_missing_search(halfway);
        let mid_run = joining_frames(&hub);
        let second_start = hub.try_start_missing_search(MissingSearchProgress::start(1));
        hub.publish_missing_search(halfway.artist_done(SearchMissingSummary::default()));
        let after_run = joining_frames(&hub);

        assert_eq!(
            (
                true,
                vec![ServerEvent::MissingSearchProgress(halfway)],
                false,
                Vec::new()
            ),
            (first_start, mid_run, second_start, after_run),
            "a running run is replayed and holds the slot; a finished one replays nothing",
        );
    }

    #[tokio::test]
    async fn subscriber_receives_scan_progress() {
        let hub = EventHub::new();
        let mut rx = hub.subscribe();
        hub.publish_scan_progress(sample_progress());
        let event = rx.recv().await.expect("event");
        assert_eq!(ServerEvent::ScanProgress(sample_progress()), event);
    }

    #[test]
    fn publish_scan_progress_does_not_touch_the_queue_cache() {
        let hub = EventHub::new();
        hub.publish_scan_progress(sample_progress());
        assert!(hub.latest_queue().is_none());
    }

    #[test]
    fn library_update_serializes_with_dotted_type_tag() {
        // The SPA keys on `library.update` + the payload's contract
        // strings; the wire shape is part of the FE/BE contract.
        let event = ServerEvent::LibraryUpdate(LibraryChange::new(
            cider_core::MediaType::Movies,
            LibraryAction::Added,
            42,
        ));
        let json = serde_json::to_value(&event).expect("serialize");
        assert_eq!("library.update", json["type"]);
        assert_eq!("movies", json["payload"]["media_type"]);
        assert_eq!("added", json["payload"]["action"]);
        assert_eq!(42, json["payload"]["id"]);
    }

    #[tokio::test]
    async fn subscriber_receives_library_update() {
        let hub = EventHub::new();
        let mut rx = hub.subscribe();
        let change = LibraryChange::new(cider_core::MediaType::Tv, LibraryAction::Removed, 7);
        hub.publish_library(change.clone());
        let event = rx.recv().await.expect("event");
        assert_eq!(ServerEvent::LibraryUpdate(change), event);
    }

    #[test]
    fn publish_library_does_not_touch_the_queue_cache() {
        // The queue snapshot cache serves REST freshness reads; a library
        // notice must not fabricate or clobber a queue snapshot.
        let hub = EventHub::new();
        hub.publish_library(LibraryChange::new(
            cider_core::MediaType::Music,
            LibraryAction::Added,
            1,
        ));
        assert!(hub.latest_queue().is_none());
    }
}
