//! Cross-loop acquisition helpers shared by the movie / TV / music search and
//! import loops.

use std::borrow::Cow;
use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jiff::Timestamp;

use cider_core::MediaType;
use cider_download::{
    DownloadClient, DownloadClientKind, DownloadError, DownloadHandle, QueueItem, QueueState,
    ReleaseUrlKind,
};
use cider_import::ImportError;
use cider_search::{
    AdapterCache, PushError, ReleaseView, SearchServiceError, StoredClients, UnmatchedRelease,
};
use cider_storage::{GrabRecord, GrabTarget, NewGrabRefusal, Refusal, Storage};
use tracing::Instrument as _;

/// Max "seen but unmatched" release samples logged at `info` per search tick.
pub const UNMATCHED_SAMPLE_PER_TICK: usize = 5;

/// A tick-scoped, bounded sampler for "release seen but unmatched" diagnostics.
pub struct UnmatchedSampler {
    remaining: AtomicUsize,
}

impl UnmatchedSampler {
    /// A fresh per-tick sampler with a full [`UNMATCHED_SAMPLE_PER_TICK`] budget.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            remaining: AtomicUsize::new(UNMATCHED_SAMPLE_PER_TICK),
        }
    }

    // Split out so the bounding is unit-testable without capturing log output.
    fn take_sample_slot(&self) -> bool {
        self.remaining
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
            .is_ok()
    }

    /// Fold one search's unmatched releases into the tick count and log a
    /// bounded sample. `loop_kind` names the loop
    /// (`movie` / `tv` / `music`); `library_target` renders the entity the
    /// releases were considered for, lazily so an all-matched search formats
    /// nothing.
    pub fn observe(
        &self,
        count: &mut usize,
        loop_kind: &str,
        library_target: impl FnOnce() -> String,
        unmatched: &[UnmatchedRelease],
    ) {
        *count += unmatched.len();
        if unmatched.is_empty() {
            return;
        }
        let target = library_target();
        for release in unmatched {
            self.record(loop_kind, &target, release);
        }
    }

    // The release title is indexer-supplied (untrusted), so it is sanitized before logging.
    fn record(&self, loop_kind: &str, library_target: &str, release: &UnmatchedRelease) {
        if self.take_sample_slot() {
            tracing::info!(
                loop_kind,
                library_target,
                release_title = %sanitize_release_title(&release.title),
                reason = release.reason.as_str(),
                "search tick saw a release it could not match to a grab candidate",
            );
        }
    }
}

impl Default for UnmatchedSampler {
    fn default() -> Self {
        Self::new()
    }
}

/// `title` with every character that can break or reorder a log line replaced by a space.
///
/// Those are the control characters, the line and paragraph separators and the
/// bidirectional formatting characters (U+061C, U+200E, U+200F, U+202A–U+202E,
/// U+2066–U+2069). Other invisible format characters are kept; a title with
/// nothing to replace comes back borrowed.
pub fn sanitize_release_title(title: &str) -> Cow<'_, str> {
    if title.contains(breaks_or_reorders_log_text) {
        Cow::Owned(
            title
                .chars()
                .map(|c| {
                    if breaks_or_reorders_log_text(c) {
                        ' '
                    } else {
                        c
                    }
                })
                .collect(),
        )
    } else {
        Cow::Borrowed(title)
    }
}

fn breaks_or_reorders_log_text(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}'
                | '\u{2029}'
                | '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

const COMPLETE_PROGRESS: f32 = 1.0;

// Max sanitized item-name samples carried on one parked-complete diagnostic line.
const PARKED_COMPLETE_SAMPLE: usize = 3;

/// The byte-complete (`progress >= COMPLETE_PROGRESS`) queue items whose mapped
/// state is not [`QueueState::Completed`].
///
/// [`QueueState::Relocating`] is exempt.
pub fn parked_complete(items: &[QueueItem]) -> Vec<&QueueItem> {
    items
        .iter()
        .filter(|item| {
            COMPLETE_PROGRESS <= item.progress
                && item.state != QueueState::Completed
                // A `moving` torrent is byte-complete but outside `Completed` by design — an expected healthy transient that imports on the next tick once the move settles.
                && item.state != QueueState::Relocating
        })
        .collect()
}

// One bounded line per tick, so a new parked state (the way `queuedUP` was) is
// diagnosed from the logs instead of a silent stuck import.
fn log_parked_complete(loop_kind: &str, items: &[QueueItem]) {
    let parked = parked_complete(items);
    if parked.is_empty() {
        return;
    }
    let sample = parked
        .iter()
        .take(PARKED_COMPLETE_SAMPLE)
        .map(|item| format!("{} [{:?}]", sanitize_release_title(&item.name), item.state))
        .collect::<Vec<_>>()
        .join(", ");
    tracing::info!(
        loop_kind,
        count = parked.len(),
        sample = %sample,
        "import tick saw byte-complete downloads parked outside Completed; they will not import until their state changes",
    );
}

/// `client`'s queue for one `loop_kind` import tick, read while no grab was
/// registering; `None` when the tick must defer to the next.
pub async fn settled_queue(
    loop_kind: &str,
    storage: &Storage,
    client: &dyn DownloadClient,
) -> Result<Option<Vec<QueueItem>>, DownloadError> {
    let read = match storage.try_settled_grabs() {
        Some(settled) => Some(settled.confirm(client.queue().await?)),
        None => None,
    };
    match read {
        None => {
            tracing::debug!(
                loop_kind,
                "import: a grab is registering; deferring this tick"
            );
            Ok(None)
        }
        Some(None) => {
            tracing::debug!(
                loop_kind,
                "import: a grab registered during the queue read; deferring this tick",
            );
            Ok(None)
        }
        Some(Some(items)) => {
            log_parked_complete(loop_kind, &items);
            Ok(Some(items))
        }
    }
}

/// Whether a completed download belongs to a given media type's import loop,
/// resolved from its recorded grab target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopClaim {
    /// This loop owns the download through its open typed grab.
    Claim(Box<ClaimedGrab>),
    /// No typed grab names the download: it has no grab row (an external add),
    /// or its newest row, carried here, is open with no target.
    Untargeted(Option<Box<GrabRecord>>),
    /// This loop's typed grab for the download already went terminal: it was
    /// imported, or retired as failed.
    Terminal(Box<ClaimedGrab>),
    /// A different media type grabbed this download — its owning loop handles
    /// it — or its grab has no typed target and already went terminal, so no
    /// loop owns it: a grab a title delete or migration 0078 detached, or a
    /// finished raw `/api/grab` download.
    Skip,
}

impl LoopClaim {
    /// The grab row the claim was decided on; `None` for a download with no
    /// grab row and for a skip.
    #[must_use]
    pub fn record(&self) -> Option<&GrabRecord> {
        match self {
            Self::Claim(claimed) | Self::Terminal(claimed) => Some(&claimed.record),
            Self::Untargeted(record) => record.as_deref(),
            Self::Skip => None,
        }
    }
}

/// The typed grab a [`LoopClaim::Claim`] or [`LoopClaim::Terminal`] was
/// decided on: the recorded library target and the grab row the claim read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedGrab {
    /// The recorded target row id (the movie / series / album).
    pub target_id: i64,
    /// The grab row the claim was decided on.
    pub record: GrabRecord,
}

/// Decide whether the `media_type` import loop should process the completed
/// download `external_id` on download client `download_client`. An OPEN typed
/// grab for `media_type` is claimed with its target and the row it was read
/// from ([`ClaimedGrab`]); a typed grab for another
/// media type is skipped; an untargeted download (a successful read with no row,
/// or an open row with no typed target) is claimed by every loop. A
/// grab-history read *failure* is fail-closed: the download is skipped this tick
/// (logged) and retried on the next.
///
/// A typed grab that already went terminal reads [`LoopClaim::Terminal`].
/// A terminal grab with no typed target reads [`LoopClaim::Skip`] for every
/// loop.
pub async fn loop_claim(
    storage: &Storage,
    download_client: i64,
    external_id: &str,
    media_type: MediaType,
) -> LoopClaim {
    match storage
        .grab_history()
        .by_client_handle(download_client, external_id)
        .await
    {
        Ok(Some(record)) => match record.media_target {
            Some(target) if target.kind.media_type() == media_type => {
                let claimed = Box::new(ClaimedGrab {
                    target_id: target.id,
                    record,
                });
                if claimed.record.is_terminal() {
                    LoopClaim::Terminal(claimed)
                } else {
                    LoopClaim::Claim(claimed)
                }
            }
            Some(_) => LoopClaim::Skip,
            // A detached grab is always terminal; its torrent can still sit `Completed` on the client, and claimed as untargeted it would be title-matched each tick into whichever library title now fits it.
            None if record.is_terminal() => LoopClaim::Skip,
            None => LoopClaim::Untargeted(Some(Box::new(record))),
        },
        Ok(None) => LoopClaim::Untargeted(None),
        Err(err) => {
            tracing::warn!(
                external_id = %external_id,
                error = %err,
                "import loop could not read grab history; skipping this tick",
            );
            LoopClaim::Skip
        }
    }
}

/// The transports a movie or an episode is grabbed over: a torrent's magnet
/// or `.torrent`, or a Usenet `.nzb`.
pub const VIDEO_TRANSPORTS: [ReleaseUrlKind; 3] = [
    ReleaseUrlKind::Magnet,
    ReleaseUrlKind::TorrentFile,
    ReleaseUrlKind::NzbFile,
];

/// The transports an album or a track is grabbed over: a torrent's magnet or
/// `.torrent`, a Usenet `.nzb`, or a Soulseek peer folder.
pub const MUSIC_TRANSPORTS: [ReleaseUrlKind; 4] = [
    ReleaseUrlKind::Magnet,
    ReleaseUrlKind::TorrentFile,
    ReleaseUrlKind::NzbFile,
    ReleaseUrlKind::PeerFolder,
];

/// One enabled download client resolved for capability routing:
/// its persisted id and kind alongside a live handle.
#[derive(Clone)]
pub struct EnabledClient {
    /// Persisted client id (the grab-history FK target).
    pub id: i64,
    pub kind: DownloadClientKind,
    /// A live handle to enqueue against.
    pub client: Arc<dyn DownloadClient>,
}

/// The client `clients` holds for every enabled download-client row, lowest id
/// first; a row it cannot build, an egress-blocked one included, is logged and
/// left out.
///
/// # Errors
/// Returns [`ImportError::Storage`] when the client list cannot be read.
pub async fn enabled_download_clients(
    storage: &Storage,
    clients: &AdapterCache,
) -> Result<Vec<EnabledClient>, ImportError> {
    let records = storage.download_clients().enabled().await?;
    let mut enabled = Vec::new();
    for record in &records {
        match cider_search::cached_download_client(clients, record) {
            Ok(client) => enabled.push(EnabledClient {
                id: record.id,
                kind: record.kind,
                client,
            }),
            Err(err) => tracing::warn!(
                client = %record.name,
                error = %err,
                "download routing: skipping an unbuildable client row"
            ),
        }
    }
    Ok(enabled)
}

/// The client `clients` holds for every enabled download-client row whose kind
/// takes one of [`VIDEO_TRANSPORTS`], lowest id first; an unbuildable row is
/// skipped.
///
/// # Errors
/// Returns [`ImportError::Storage`] when the client list cannot be read.
pub async fn enabled_video_clients(
    storage: &Storage,
    clients: &AdapterCache,
) -> Result<Vec<EnabledClient>, ImportError> {
    enabled_download_clients(storage, clients)
        .await
        .map(|enabled| {
            enabled
                .into_iter()
                .filter(|client| client.kind.accepts_any(&VIDEO_TRANSPORTS))
                .collect()
        })
}

/// Run `grab` to its end whatever happens to the caller, and return its outcome.
///
/// Dropping the returned future stops only the wait, never `grab`. A process
/// shutdown mid-grab can still leave an unrecorded download or a paused pack.
/// A grab that fails once its caller is gone has nobody left to log the error
/// or record the failure, so its error is logged here, at `warn`. A panic in
/// `grab` resumes in the caller.
pub async fn run_detached<F, E>(grab: F) -> Result<(), E>
where
    F: Future<Output = Result<(), E>> + Send + 'static,
    E: Display + Send + 'static,
{
    let caller = WaitingCaller(Handoff(Arc::default()));
    let handoff = Handoff(Arc::clone(&caller.0.0));
    let grab = async move {
        if let Err(err) = grab.await {
            handoff.fail(err);
        }
    };
    // Only a panic in `grab` fails the join: the handle is never aborted, and
    // once the runtime shuts down it cancels the task but no longer polls this
    // caller, so a cancelled join never reaches `into_panic`.
    tokio::spawn(grab.in_current_span())
        .await
        .unwrap_or_else(|joined| std::panic::resume_unwind(joined.into_panic()));
    caller.0.take()
}

struct Handoff<E>(Arc<Mutex<HandoffState<E>>>);

#[derive(Default)]
enum HandoffState<E> {
    #[default]
    Waiting,
    Failed(E),
    CallerGone,
}

impl<E> Handoff<E>
where
    E: Display,
{
    fn state(&self) -> MutexGuard<'_, HandoffState<E>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fail(&self, err: E) {
        let mut state = self.state();
        if matches!(*state, HandoffState::CallerGone) {
            drop(state);
            log_unheard_failure(&err);
        } else {
            *state = HandoffState::Failed(err);
        }
    }

    fn take(&self) -> Result<(), E> {
        let left = std::mem::take(&mut *self.state());
        match left {
            HandoffState::Failed(err) => Err(err),
            HandoffState::Waiting | HandoffState::CallerGone => Ok(()),
        }
    }
}

// Dropping it marks the caller gone, and logs a failure the grab left that it never took.
struct WaitingCaller<E>(Handoff<E>)
where
    E: Display;

impl<E> Drop for WaitingCaller<E>
where
    E: Display,
{
    fn drop(&mut self) {
        let left = std::mem::replace(&mut *self.0.state(), HandoffState::CallerGone);
        if let HandoffState::Failed(err) = left {
            log_unheard_failure(&err);
        }
    }
}

fn log_unheard_failure<E>(err: &E)
where
    E: Display,
{
    tracing::warn!(
        error = %err,
        "a grab failed after its request was dropped; its failure is not recorded",
    );
}

/// End every open grab on `client`'s download `external_id`, imported for `title`: as
/// `imported`, one of another title as `failed`. Await `fully_landed` either way, then
/// remove the download with its files only when both hold. Answers whether the flip
/// committed; a failed flip is logged.
pub async fn finalize_imported<F>(
    storage: &Storage,
    loop_kind: &str,
    client: &dyn DownloadClient,
    external_id: &str,
    title: Option<GrabTarget>,
    now: Timestamp,
    fully_landed: F,
) -> bool
where
    F: Future<Output = bool>,
{
    let flipped = storage
        .grab_history()
        .mark_imported_by_client_handle(client.id().row(), external_id, title, now.as_second())
        .await;
    if let Err(err) = &flipped {
        tracing::warn!(
            loop_kind,
            external_id = %external_id,
            error = %err,
            "import loop could not flip grab status to imported",
        );
    }
    let fully_landed = fully_landed.await;
    // Removing before the flip committed would hand the reconciler a vanished
    // handle, and a child that did not land still needs the download's bytes.
    if flipped.is_ok() && fully_landed {
        remove_imported_from_client(storage, client, external_id).await;
    }
    flipped.is_ok()
}

/// Remove a fully-imported grab's download, with its files, from the download
/// client. A removal failure is logged and swallowed, so it never un-imports the
/// grab or breaks the import tick.
pub async fn remove_imported_from_client(
    storage: &Storage,
    client: &dyn DownloadClient,
    external_id: &str,
) {
    let handle = DownloadHandle {
        client_id: client.id(),
        external_id: external_id.to_owned(),
    };
    if let Err(err) = cider_search::remove_from_client(storage, client, &handle, true).await {
        tracing::warn!(
            external_id = %external_id,
            error = %err,
            "import loop could not remove the imported download from the client",
        );
    }
}

/// Record that `release`, grabbed for `target`, was refused at its grab for
/// `reason`: the second refusal of the copy within 14 days blocklists it for
/// 14 days.
///
/// # Errors
/// [`ImportError::Storage`] when the refusal could not be recorded.
pub async fn refuse_copy(
    storage: &Storage,
    target: GrabTarget,
    release: &ReleaseView,
    reason: &str,
    now: Timestamp,
) -> Result<(), ImportError> {
    let recorded = storage
        .grab_refusals()
        .record(&NewGrabRefusal {
            release_id: release.release_id.clone(),
            title: release.title.clone(),
            target: Some(target),
            indexer: Some(release.served_by.clone()),
            reason: reason.to_owned(),
            refused_at: now.as_second(),
        })
        .await?;
    if recorded == Refusal::Blocklisted {
        tracing::info!(
            release_title = %cider_common::redact::log_excerpt(&release.title),
            target = ?target,
            reason = %cider_common::redact::log_excerpt(reason),
            "a copy refused at its grab twice is blocklisted for 14 days; the next search moves on to another copy",
        );
    }
    Ok(())
}

/// Refuse a release-list grab of `release_id` for `title` while that release
/// has an open grab naming the same title.
///
/// # Errors
/// [`ImportError::AlreadyDownloading`] while such a grab is open, or
/// [`ImportError::Storage`] when the grabs could not be read.
pub async fn refuse_a_copy_downloading(
    storage: &Storage,
    release_id: &str,
    title: GrabTarget,
) -> Result<(), ImportError> {
    let open = storage
        .grab_history()
        .has_open_grab_of_release(title, release_id)
        .await?;
    (!open).then_some(()).ok_or(ImportError::AlreadyDownloading)
}

/// Refuse a search-missing run up front when egress-blocked rows leave no
/// client that can be used taking a release sent as one of `transports`.
///
/// # Errors
/// [`ImportError::EgressBlocked`] with the blocked row's guard wording, or the
/// mapped search error when the client rows cannot be read.
pub async fn egress_gate(
    clients: &StoredClients,
    transports: &[ReleaseUrlKind],
) -> Result<(), ImportError> {
    // Instead of reporting HTTP 200 with an `errored` tally: a per-child grab
    // failure would otherwise stamp a `Failed` history row and damp the target
    // for 4h-48h on what is operator misconfiguration. While another client
    // taking such a release builds, a grab passes over a blocked one.
    clients
        .egress_block_leaving_no_client(transports)
        .await
        .map_err(map_search_error)?
        .map_or(Ok(()), |detail| Err(ImportError::EgressBlocked { detail }))
}

/// Map a [`SearchServiceError`] onto an [`ImportError`]: each cause keeps its
/// own typed variant, and a configuration error with none becomes a download
/// error with it as the source.
pub fn map_search_error(err: SearchServiceError) -> ImportError {
    match err {
        SearchServiceError::Storage(storage) => ImportError::Storage(storage),
        SearchServiceError::Download(download) => ImportError::Download(download),
        SearchServiceError::EgressBlocked(detail) => ImportError::EgressBlocked { detail },
        SearchServiceError::NoCapableClient(detail) => ImportError::NoCapableClient { detail },
        SearchServiceError::ReleaseEgressBlocked(detail) => ImportError::InvalidReference {
            kind: "release_url",
            detail,
        },
        SearchServiceError::Fetch(detail) => ImportError::ReleaseFetch { detail },
        SearchServiceError::ReleaseGone(detail) => ImportError::ReleaseGone { detail },
        SearchServiceError::NoDownloadClient => ImportError::NoDownloadClient,
        SearchServiceError::StillGrabbed => ImportError::StillGrabbed,
        configuration @ (SearchServiceError::Invalid(_)
        | SearchServiceError::IndexerBuild(_)
        | SearchServiceError::ParseIndexerUrl(_)
        | SearchServiceError::ParseDownloadClientUrl(_)
        | SearchServiceError::ParseReleaseUrl(_)) => ImportError::Download(DownloadError::Other {
            source: Box::new(configuration),
        }),
    }
}

/// Map a [`PushError`] onto an [`ImportError`]; a link cider cannot grab is a
/// bad release reference.
pub fn map_push_error(err: PushError) -> ImportError {
    match err {
        PushError::Link(err) => ImportError::InvalidReference {
            kind: "release_url",
            detail: err.to_string(),
        },
        PushError::Push(err) => map_search_error(err),
    }
}

#[cfg(test)]
pub mod test;
