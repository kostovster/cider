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

use std::collections::BTreeSet;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade, close_code};
use axum::http::HeaderMap;
use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use cider_core::{MediaType, RootFolder, RootFolderKey};
use cider_search::QueueItemView;
use cider_storage::Storage;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use utoipa::ToSchema;

use cider_common::error::CiderError;

use crate::auth::{self, Credential, Resolved};
use crate::client_queues::{ClientQueue, ClientQueues};
use crate::folder::FolderJudge;
use crate::search_missing::MissingSearchProgress;
use crate::state::ApiKeyVerifier;

// The server negotiates this back so the handshake completes; the key, the other offered subprotocol value, is never echoed.
const WS_SUBPROTOCOL: &str = "cider.v1";

// A slow client that falls this many messages behind loses the oldest, and is sent what a joining one is.
const QUEUE_BROADCAST_CAPACITY: usize = 32;

// While something downloads the queue poll pushes a frame every two seconds; rechecking per frame would cost each socket two indexed reads that often, while 30 s bounds the exposure at a fifteenth of the load.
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
    /// A library row was added or removed, or what its page shows changed. The
    /// SPA refreshes any open view of the named library so the change appears
    /// without a manual reload. Serializes as `{"type":"library.update","payload":…}`.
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

/// A scan run's progress in the root folder it names, whatever id that has.
#[derive(Debug, Clone)]
pub struct ScanRootProgress {
    /// The root folder.
    pub folder: RootFolderKey,
    /// Its progress as it is served.
    pub view: ScanRootView,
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
    /// What the row's page shows changed.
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

/// In-process fan-out hub for [`ServerEvent`]s.
///
/// Cheap to clone (the inner channel + a shared lock).
#[derive(Clone)]
pub struct EventHub {
    sender: broadcast::Sender<ServerEvent>,
    client_queues: Arc<std::sync::Mutex<ClientQueues>>,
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
            client_queues: Arc::new(std::sync::Mutex::new(ClientQueues::default())),
            scan_deferral: Arc::new(std::sync::Mutex::new(ScanDeferral::default())),
            scan_roots: Arc::new(std::sync::Mutex::new(RunRoots::default())),
            hardlinks: Arc::new(std::sync::Mutex::new(HardlinkRound::default())),
            hardlink_probe: Arc::new(tokio::sync::Notify::new()),
            missing_search: Arc::new(std::sync::Mutex::new(None)),
            folders: FolderJudge::default(),
        }
    }

    /// Keep how the last read of `client`'s queue ended, and broadcast the
    /// downloads of every client that answers when they changed or this is the
    /// first read of any client.
    pub fn publish_client_queue(&self, client: i64, queue: ClientQueue) {
        self.publish_queues(|queues| queues.note(client, queue));
    }

    /// Forget every client not in `enabled`, and broadcast the downloads left
    /// when that changed them or no client is left.
    pub fn keep_clients(&self, enabled: &BTreeSet<i64>) {
        self.publish_queues(|queues| queues.keep(enabled));
    }

    // Broadcasts the downloads once `change` says they changed.
    fn publish_queues<Change>(&self, change: Change)
    where
        Change: FnOnce(&mut ClientQueues) -> bool,
    {
        let mut queues = self
            .client_queues
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let items = change(&mut queues).then(|| queues.items().unwrap_or_default());
        drop(queues);
        if let Some(items) = items {
            let _ = self.sender.send(ServerEvent::QueueUpdate(items));
        }
    }

    /// Broadcast a change of the library to every current subscriber.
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
    pub fn set_scan_roots(&self, run_started_at: Option<i64>, roots: Vec<ScanRootProgress>) {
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
                        .find(|root| root.folder == named)
                        .map(|root| root.view.clone())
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

    /// How the last read of each enabled download client ended.
    #[must_use]
    pub fn client_queues(&self) -> ClientQueues {
        self.client_queues
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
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

// What a socket is sent on connecting, and again once it lagged: the downloads
// as last read, then a running search of every missing album's latest progress.
fn joining_frames(hub: &EventHub) -> Vec<ServerEvent> {
    hub.client_queues()
        .items()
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
    if send_events(&mut socket, joining_frames(&hub))
        .await
        .is_err()
    {
        return;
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
                // Hours may pass with no event, and a proxy closes a socket nothing is sent on
                // (nginx after 60 s by default).
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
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
        let due = match next_event {
            Ok(event) => vec![event],
            // The client fell behind the channel's capacity and the oldest
            // events are gone. The newest queue may be among them, and no other
            // comes until the downloads change, so it is sent here; the events
            // still kept follow it.
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                tracing::debug!(skipped, "ws client lagged; resyncing from next event");
                joining_frames(&hub)
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        if send_events(&mut socket, due).await.is_err() {
            return;
        }
    }
}

async fn send_events(socket: &mut WebSocket, events: Vec<ServerEvent>) -> Result<(), ()> {
    for event in events {
        send_event(socket, &event).await?;
    }
    Ok(())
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
    roots: Vec<ScanRootProgress>,
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;

    use super::{
        EventHub, LibraryAction, LibraryChange, LibraryMediaView, MissingSearchProgress,
        ScanProgressPayload, ServerEvent, extract_subprotocol_key, joining_frames,
    };
    use axum::http::HeaderMap;
    use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
    use cider_core::MediaType;
    use cider_search::{QueueItemView, QueueStateView};
    use jiff::Timestamp;
    use serde_json::Value;

    use crate::client_queues::ClientQueue;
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
    fn a_socket_opened_later_is_sent_the_downloads_as_last_read() {
        let hub = EventHub::new();
        let before = joining_frames(&hub);
        hub.publish_client_queue(1, ClientQueue::answering(vec![sample_item()]));

        assert_eq!(
            (
                Vec::new(),
                vec![ServerEvent::QueueUpdate(vec![sample_item()])]
            ),
            (before, joining_frames(&hub)),
        );
    }

    #[test]
    fn each_frame_holds_every_answering_client_s_downloads_until_one_fails_or_leaves() {
        let hub = EventHub::new();
        let mut frames = hub.subscribe();
        let other = QueueItemView {
            id: "other".to_owned(),
            client_id: 2,
            ..sample_item()
        };

        hub.publish_client_queue(2, ClientQueue::answering(vec![other]));
        hub.publish_client_queue(1, ClientQueue::answering(vec![sample_item()]));
        hub.publish_client_queue(1, ClientQueue::answering(vec![sample_item()]));
        hub.publish_client_queue(2, ClientQueue::Unread);
        hub.publish_client_queue(2, ClientQueue::Unread);
        hub.keep_clients(&BTreeSet::from([1, 2]));
        hub.keep_clients(&BTreeSet::from([2]));

        let mut sent = Vec::new();
        while let Ok(ServerEvent::QueueUpdate(items)) = frames.try_recv() {
            sent.push(items.into_iter().map(|item| item.id).collect::<Vec<_>>());
        }
        assert_eq!(
            vec![vec!["other"], vec!["abc", "other"], vec!["abc"], vec![]],
            sent,
            "a client that answers the same, stays unread or stays enabled sends no frame",
        );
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
        assert_eq!(None, hub.client_queues().items());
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
        let hub = EventHub::new();
        hub.publish_library(LibraryChange::new(
            cider_core::MediaType::Music,
            LibraryAction::Added,
            1,
        ));
        assert_eq!(None, hub.client_queues().items());
    }
}
