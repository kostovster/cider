//! Cross-loop acquisition helpers shared by the movie / TV / music search and
//! import loops.

use std::borrow::Cow;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jiff::Timestamp;

use cider_core::{GrabStatus, GrabTargetKind, MediaType};
use cider_download::{
    DownloadClient, DownloadClientKind, DownloadError, DownloadHandle, QueueItem, QueueState,
    ReleaseUrlKind,
};
use cider_import::ImportError;
use cider_search::{
    AdapterCache, PushError, ReleaseView, SearchServiceError, StoredClients, UnmatchedRelease,
};
use cider_storage::{GrabRecord, GrabTarget, NewGrabRefusal, Refusal, Storage, StorageError};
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
    /// No typed grab waits on the download: it has no grab row (an external
    /// add), or only open ones with no target, the newest carried here.
    Untargeted(Option<Box<GrabRecord>>),
    /// Every grab on the download ended, and the last to end was this loop's
    /// typed one: imported, or retired as failed.
    Terminal(Box<ClaimedGrab>),
    /// Every grab on the download ended, and one of this loop's imported all it
    /// covers while a grab that failed since still waited: this loop removes
    /// the download.
    Overdue,
    /// A different media type's grab waits on this download, or ended last on
    /// it, so its owning loop handles it; or the last to end has no typed
    /// target, so no loop owns it: a grab a title delete or migration 0078
    /// detached, or a finished raw `/api/grab` download.
    Skip,
}

impl LoopClaim {
    /// The grab row the claim was decided on; `None` for a download with no
    /// grab row, for an overdue one and for a skip.
    #[must_use]
    pub fn record(&self) -> Option<&GrabRecord> {
        match self {
            Self::Claim(claimed) | Self::Terminal(claimed) => Some(&claimed.record),
            Self::Untargeted(record) => record.as_deref(),
            Self::Overdue | Self::Skip => None,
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

/// Decide which grab the `media_type` import loop serves the completed download
/// `external_id` on download client `download_client` to: the newest OPEN
/// typed grab of `media_type` on it that is not in `passed`, the grabs this
/// tick served and left open. While another typed grab is open the download is
/// that one's; an untargeted one (no row, or open rows with no typed target
/// alone) is claimed by every loop. Only once no grab on it is open is it
/// [`LoopClaim::Overdue`], or does the last to end decide
/// ([`LoopClaim::Terminal`]). A grab-history read *failure*
/// is fail-closed: the download is skipped this tick (logged) and retried on
/// the next.
pub async fn loop_claim(
    storage: &Storage,
    download_client: i64,
    external_id: &str,
    media_type: MediaType,
    passed: &[i64],
) -> LoopClaim {
    match read_claim(storage, download_client, external_id, media_type, passed).await {
        Ok(claim) => claim,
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

async fn read_claim(
    storage: &Storage,
    download_client: i64,
    external_id: &str,
    media_type: MediaType,
    passed: &[i64],
) -> Result<LoopClaim, StorageError> {
    let grabs = storage
        .grab_history()
        .on_client_handle(download_client, external_id)
        .await?;
    let is_overdue =
        an_import_was_held_up(&grabs, media_type) && !an_import_lacks(storage, &grabs).await?;
    Ok(if is_overdue {
        LoopClaim::Overdue
    } else {
        claim_among(grabs, media_type, passed)
    })
}

fn is_of(grab: &GrabRecord, media_type: MediaType) -> bool {
    grab.media_target
        .is_some_and(|target| target.kind.media_type() == media_type)
}

// Whether a grab of the loop was imported while one that failed since still
// waited on the same download, which kept it on its client.
fn an_import_was_held_up(grabs: &[GrabRecord], media_type: MediaType) -> bool {
    let was_held_up_until = |imported: i64| {
        grabs.iter().any(|grab| {
            grab.status == GrabStatus::Failed
                && grab.grabbed_at <= imported
                // A title's delete ends its grab without a time.
                && grab.finished_at.is_none_or(|ended| imported <= ended)
        })
    };
    grabs.iter().all(GrabRecord::is_terminal)
        && grabs.iter().any(|grab| {
            is_of(grab, media_type)
                && grab.status == GrabStatus::Imported
                && grab.finished_at.is_some_and(was_held_up_until)
        })
}

/// Whether a grab imported from the download `external_id` on download client
/// `download_client` still lacks a file for something it covers, or names no
/// title any more and so cannot say.
///
/// # Errors
/// A [`StorageError`] of the reads.
pub async fn an_import_lacks_something(
    storage: &Storage,
    download_client: i64,
    external_id: &str,
) -> Result<bool, StorageError> {
    let grabs = storage
        .grab_history()
        .on_client_handle(download_client, external_id)
        .await?;
    let names_no_title = grabs
        .iter()
        .any(|grab| grab.status == GrabStatus::Imported && grab.media_target.is_none());
    Ok(names_no_title || an_import_lacks(storage, &grabs).await?)
}

async fn an_import_lacks(storage: &Storage, grabs: &[GrabRecord]) -> Result<bool, StorageError> {
    for grab in grabs {
        let is_a_titles_import = grab.status == GrabStatus::Imported && grab.media_target.is_some();
        if is_a_titles_import && !holds_what_it_covers(storage, grab).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

// `grabs` are in the order `on_client_handle` reads them.
fn claim_among(grabs: Vec<GrabRecord>, media_type: MediaType, passed: &[i64]) -> LoopClaim {
    let is_of_the_loop = |grab: &GrabRecord| is_of(grab, media_type);
    let (open, ended): (Vec<GrabRecord>, Vec<GrabRecord>) =
        grabs.into_iter().partition(|grab| !grab.is_terminal());
    if open.is_empty() {
        return match ended.into_iter().next() {
            None => LoopClaim::Untargeted(None),
            Some(last) if is_of_the_loop(&last) => {
                claimed(last).map_or(LoopClaim::Skip, LoopClaim::Terminal)
            }
            // A detached grab's torrent can still sit `Completed` on the client; claimed as untargeted it would be title-matched each tick into whichever library title now fits it.
            Some(_) => LoopClaim::Skip,
        };
    }
    let is_untargeted = open.iter().all(|grab| grab.media_target.is_none());
    open.into_iter()
        .find(|grab| (is_untargeted || is_of_the_loop(grab)) && !passed.contains(&grab.id))
        .map_or(LoopClaim::Skip, |grab| {
            if is_untargeted {
                LoopClaim::Untargeted(Some(Box::new(grab)))
            } else {
                claimed(grab).map_or(LoopClaim::Skip, LoopClaim::Claim)
            }
        })
}

fn claimed(record: GrabRecord) -> Option<Box<ClaimedGrab>> {
    record.media_target.map(|target| {
        Box::new(ClaimedGrab {
            target_id: target.id,
            record,
        })
    })
}

/// The id of `served` when the pass that served it left it open: the next claim
/// of the tick passes over it, so a grab that waits holds back no other grab on
/// its download. A failed read is logged and leaves the others for the next tick.
pub async fn left_open(storage: &Storage, served: Option<&GrabRecord>) -> Option<i64> {
    let served = served.filter(|served| !served.is_terminal())?;
    match storage.grab_history().by_id(served.id).await {
        Ok(grab) => grab.filter(|grab| !grab.is_terminal()).map(|grab| grab.id),
        Err(err) => {
            tracing::warn!(
                grab_id = served.id,
                error = %err,
                "import loop could not read whether a grab it served still waits; the download's other grabs wait for the next tick",
            );
            None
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
pub async fn run_detached<F>(grab: F) -> Result<(), ImportError>
where
    F: Future<Output = Result<(), ImportError>> + Send + 'static,
{
    let caller = WaitingCaller(Handoff::default());
    let handoff = caller.0.clone();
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

#[derive(Clone, Default)]
struct Handoff(Arc<Mutex<HandoffState>>);

#[derive(Default)]
enum HandoffState {
    #[default]
    Waiting,
    Failed(ImportError),
    CallerGone,
}

impl Handoff {
    fn state(&self) -> MutexGuard<'_, HandoffState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fail(&self, err: ImportError) {
        let mut state = self.state();
        if matches!(*state, HandoffState::CallerGone) {
            drop(state);
            log_unheard_failure(&err);
        } else {
            *state = HandoffState::Failed(err);
        }
    }

    fn take(&self) -> Result<(), ImportError> {
        let left = std::mem::take(&mut *self.state());
        match left {
            HandoffState::Failed(err) => Err(err),
            HandoffState::Waiting | HandoffState::CallerGone => Ok(()),
        }
    }
}

// Dropping it marks the caller gone, and logs a failure the grab left that it never took.
struct WaitingCaller(Handoff);

impl Drop for WaitingCaller {
    fn drop(&mut self) {
        let left = std::mem::replace(&mut *self.0.state(), HandoffState::CallerGone);
        if let HandoffState::Failed(err) = left {
            log_unheard_failure(&err);
        }
    }
}

fn log_unheard_failure(err: &ImportError) {
    tracing::warn!(
        error = %err,
        "a grab failed after its request was dropped; its failure is not recorded",
    );
}

/// End `served`, the grab an import of `external_id` served, as `imported`,
/// with each other open grab on the download that waits for nothing more, then
/// remove the download with its files once `fully_landed` holds and no grab
/// waits on it. Answers whether the grabs' end was written; a failure is logged
/// and removes nothing.
pub async fn finalize_imported<F>(
    storage: &Storage,
    loop_kind: &str,
    client: &dyn DownloadClient,
    served: Option<&GrabRecord>,
    external_id: &str,
    now: Timestamp,
    fully_landed: F,
) -> bool
where
    F: Future<Output = bool>,
{
    let mut ended = Vec::new();
    if let Some(served) = served {
        ended.push(served.id);
        ended.extend(served_with(storage, served, external_id).await);
    }
    let flipped = storage
        .grab_history()
        .mark_imported(&ended, now.as_second())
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

// A failed read ends none of them: the next tick serves each its own.
async fn served_with(storage: &Storage, served: &GrabRecord, external_id: &str) -> Vec<i64> {
    let on_download = storage
        .grab_history()
        .on_client_handle(served.download_client, external_id)
        .await;
    let mut ended = Vec::new();
    match on_download {
        Ok(grabs) => {
            for grab in grabs
                .iter()
                .filter(|grab| !grab.is_terminal() && grab.id != served.id)
            {
                let waits_for_nothing = match grab.media_target {
                    None => Ok(true),
                    title if title == served.media_target => {
                        holds_what_it_covers(storage, grab).await
                    }
                    Some(_) => Ok(false),
                };
                match waits_for_nothing {
                    Ok(true) => ended.push(grab.id),
                    Ok(false) => {}
                    Err(err) => tracing::warn!(
                        grab_id = grab.id,
                        error = %err,
                        "import loop could not read what another grab on an imported download still waits for; the next tick serves it",
                    ),
                }
            }
        }
        Err(err) => tracing::warn!(
            external_id = %external_id,
            error = %err,
            "import loop could not read the other grabs on an imported download; the next tick serves them",
        ),
    }
    ended
}

// A series grab that recorded no episode covers nothing cider can check.
async fn holds_what_it_covers(storage: &Storage, grab: &GrabRecord) -> Result<bool, StorageError> {
    let Some(title) = grab.media_target else {
        return Ok(false);
    };
    match title.kind {
        GrabTargetKind::Movie => storage
            .movie_files()
            .by_movie(title.id)
            .await
            .map(|files| !files.is_empty()),
        GrabTargetKind::Series => {
            let covered = storage
                .episode_history()
                .episode_ids_for_grab(grab.id)
                .await?;
            for episode in &covered {
                if storage
                    .episode_files()
                    .for_episode(*episode)
                    .await?
                    .is_empty()
                {
                    return Ok(false);
                }
            }
            Ok(!covered.is_empty())
        }
        GrabTargetKind::Album => {
            let covered = storage.grab_tracks().for_grab(grab.id).await?;
            if covered.is_empty() {
                album_is_whole(storage, title.id).await
            } else {
                let tracks: Vec<i64> = covered.iter().filter_map(|row| row.track_id).collect();
                let held = storage.track_files().track_ids_with_files(&tracks).await?;
                Ok(!tracks.is_empty() && tracks.iter().all(|track| held.contains(track)))
            }
        }
    }
}

/// Whether album `album_id` counts at least one track and each it counts holds
/// a file.
///
/// # Errors
/// A [`StorageError`] of the track reads.
pub async fn album_is_whole(storage: &Storage, album_id: i64) -> Result<bool, StorageError> {
    let counted = storage.tracks().wanted_by_album(album_id).await?;
    let missing = storage.tracks().wanted_without_file(album_id).await?;
    Ok(!counted.is_empty() && missing.is_empty())
}

/// Remove a fully-imported grab's download, with its files, from the download
/// client, unless another grab waits on it. A removal failure is logged and
/// swallowed, so it never un-imports the grab or breaks the import tick.
pub async fn remove_imported_from_client(
    storage: &Storage,
    client: &dyn DownloadClient,
    external_id: &str,
) {
    let handle = DownloadHandle {
        client_id: client.id(),
        external_id: external_id.to_owned(),
    };
    match cider_search::remove_from_client(storage, client, &handle, true).await {
        Ok(()) => {}
        Err(SearchServiceError::StillGrabbed) => tracing::info!(
            external_id = %external_id,
            "import loop kept an imported download on its client: another grab waits on it",
        ),
        Err(err) => tracing::warn!(
            external_id = %external_id,
            error = %err,
            "import loop could not remove the imported download from the client",
        ),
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
        refused @ (SearchServiceError::NoDownloadClient | SearchServiceError::StillGrabbed) => {
            ImportError::Download(DownloadError::Rejected {
                reason: refused.to_string(),
            })
        }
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
pub mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::{
        ClaimedGrab, LoopClaim, MediaType, UNMATCHED_SAMPLE_PER_TICK, UnmatchedSampler,
        VIDEO_TRANSPORTS, enabled_download_clients, loop_claim, map_push_error, map_search_error,
        parked_complete, run_detached, sanitize_release_title,
    };

    use cider_common::log_capture::LogCapture;
    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{GrabStatus, GrabTargetKind};
    use cider_download::{
        DownloadClient, DownloadClientAuthKind, DownloadClientId, DownloadClientKind,
        DownloadHandle, QueueItem, QueueState, ReleaseUrl, ReleaseUrlKind,
    };
    use cider_import::ImportError;
    use cider_indexers::IndexerError;
    use cider_search::{
        ClientRouter, PushError, RoutedClient, SearchServiceError, StoredClients,
        unserviceable_release_message,
    };
    use cider_storage::test_util::{self, TestStorage, seed_title, storage};
    use cider_storage::{GrabRecord, GrabTarget, NewDownloadClient, NewGrab, Storage};
    use std::borrow::Cow;
    use std::error::Error;
    use std::sync::mpsc::{self, Receiver as ReleaseReceiver, Sender as ReleaseSender};
    use std::sync::{Arc, Mutex};
    use tokio::sync::oneshot::{self, Receiver as ArrivalReceiver, Sender as ArrivalSender};
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    // Pinned because it is what the operator reads in the 400 and on the row's health pill, and the health loop dedupes on it verbatim.
    const PRIVATE_HOST_REASON: &str = "download-client url host must not be a loopback or private \
                                       address unless Allow local-network addresses is turned \
                                       on in Settings → Network";

    // Link-local: refused whatever the operator's opt-in says.
    pub const ALWAYS_BLOCKED_CLIENT_URL: &str = "http://169.254.169.254:8080";

    pub struct ListedClient {
        pub id: i64,
        pub kind: DownloadClientKind,
        pub client: Arc<dyn DownloadClient>,
    }

    // A router over clients a test built, lowest id first.
    pub struct ClientList(pub Vec<ListedClient>);

    impl ClientList {
        pub fn qbittorrent<C>(id: i64, client: C) -> Self
        where
            C: DownloadClient + 'static,
        {
            Self::one(id, DownloadClientKind::Qbittorrent, client)
        }

        pub fn one<C>(id: i64, kind: DownloadClientKind, client: C) -> Self
        where
            C: DownloadClient + 'static,
        {
            Self(vec![ListedClient {
                id,
                kind,
                client: Arc::new(client),
            }])
        }
    }

    #[async_trait::async_trait]
    impl ClientRouter for ClientList {
        async fn route(
            &self,
            release_url: &ReleaseUrl,
        ) -> Result<RoutedClient, SearchServiceError> {
            if self.0.is_empty() {
                return Err(SearchServiceError::NoDownloadClient);
            }
            self.0
                .iter()
                .find(|client| client.kind.accepts_kind(ReleaseUrlKind::from(release_url)))
                .map(|chosen| RoutedClient {
                    id: chosen.id,
                    client: Arc::clone(&chosen.client),
                })
                .ok_or_else(|| {
                    SearchServiceError::NoCapableClient(unserviceable_release_message(release_url))
                })
        }

        async fn accepts_any(&self, kind: ReleaseUrlKind) -> Result<bool, SearchServiceError> {
            Ok(self.0.iter().any(|client| client.kind.accepts_kind(kind)))
        }
    }

    pub struct HeldResponse {
        template: ResponseTemplate,
        arrived: Mutex<Option<ArrivalSender<()>>>,
        release: Mutex<ReleaseReceiver<()>>,
    }

    // `arrived` fires when the held request comes in; it is answered once
    // `release` is sent or dropped.
    pub struct Held {
        pub response: HeldResponse,
        pub arrived: ArrivalReceiver<()>,
        pub release: ReleaseSender<()>,
    }

    impl Respond for HeldResponse {
        // Blocks the mock server's own thread, never the test's runtime.
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            let arrived = self.arrived.lock().unwrap().take();
            if let Some(arrived) = arrived {
                let _ = arrived.send(());
            }
            let _ = self.release.lock().unwrap().recv();
            self.template.clone()
        }
    }

    #[test]
    fn the_video_import_loops_take_every_client_kind_but_soulseek() {
        let kinds = [
            DownloadClientKind::Qbittorrent,
            DownloadClientKind::Soulseek,
            DownloadClientKind::Sabnzbd,
            DownloadClientKind::Nzbget,
        ];

        let taken: Vec<(DownloadClientKind, bool)> = kinds
            .into_iter()
            .map(|kind| (kind, kind.accepts_any(&VIDEO_TRANSPORTS)))
            .collect();

        assert_eq!(
            vec![
                (DownloadClientKind::Qbittorrent, true),
                (DownloadClientKind::Soulseek, false),
                (DownloadClientKind::Sabnzbd, true),
                (DownloadClientKind::Nzbget, true),
            ],
            taken,
            "a torrent or Usenet client carries movies and episodes; a Soulseek client carries neither",
        );
    }

    #[test]
    fn sanitize_release_title_neutralizes_control_characters() {
        // An indexer-supplied title is untrusted: an embedded newline could forge
        // a whole fake log record and an ESC sequence could drive an operator's
        // terminal. Every ASCII control character becomes a space.
        assert_eq!(
            "Evil.Release FORGED level=INFO msg=owned  [31mred",
            sanitize_release_title("Evil.Release\nFORGED level=INFO msg=owned\r\x1b[31mred"),
        );
    }

    #[test]
    fn sanitize_release_title_passes_a_clean_title_through() {
        assert_eq!(
            "The.Matrix.1999.1080p.WEB-DL.x264-FLUX",
            sanitize_release_title("The.Matrix.1999.1080p.WEB-DL.x264-FLUX"),
        );
    }

    #[test]
    fn sanitize_release_title_neutralizes_line_breaks_and_bidi_controls() {
        for breaker in [
            '\u{7f}', '\u{80}', '\u{85}', '\u{9b}', '\u{9f}', '\u{2028}', '\u{2029}', '\u{61c}',
            '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}',
            '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            assert_eq!(
                "Evil.Release FORGED",
                sanitize_release_title(&format!("Evil.Release{breaker}FORGED")),
                "U+{:04X} becomes a space",
                u32::from(breaker),
            );
        }
    }

    #[test]
    fn sanitize_release_title_keeps_ordinary_non_ascii_titles_borrowed() {
        for title in [
            "Am\u{e9}lie.2001.1080p.BluRay.x264-N\u{d6}RDiC",
            "\u{5343}\u{3068}\u{5343}\u{5c0b}\u{306e}\u{795e}\u{96a0}\u{3057}.2001.1080p",
            "Coco.2017.\u{1f3ac}.2160p",
            "Family.\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}.2024",
            "\u{645}\u{6cc}\u{200c}\u{62e}\u{648}\u{627}\u{647}\u{645}.2020",
        ] {
            assert!(
                matches!(
                    sanitize_release_title(title),
                    Cow::Borrowed(kept) if kept == title
                ),
                "{title:?} passes through borrowed and unchanged",
            );
        }
    }

    #[test]
    fn sanitize_release_title_keeps_the_neighbours_of_the_replaced_ranges() {
        for neighbour in [
            '\u{7e}', '\u{a0}', '\u{a1}', '\u{61b}', '\u{61d}', '\u{200b}', '\u{200c}', '\u{200d}',
            '\u{2010}', '\u{2027}', '\u{202f}', '\u{2065}', '\u{206a}', '\u{feff}',
        ] {
            let title = format!("Release{neighbour}Title");
            assert_eq!(
                title,
                sanitize_release_title(&title),
                "U+{:04X} passes through",
                u32::from(neighbour),
            );
        }
    }

    fn queue_item(name: &str, progress: f32, state: QueueState) -> QueueItem {
        QueueItem {
            handle: DownloadHandle {
                client_id: DownloadClientId::new(1),
                external_id: name.to_owned(),
            },
            name: name.to_owned(),
            client: "fake".to_owned(),
            category: "movies".to_owned(),
            progress,
            state,
            size_bytes: 0,
            downloaded_bytes: 0,
            speed_bytes_per_sec: 0,
            eta: None,
            save_path: std::path::PathBuf::new(),
            content_path: std::path::PathBuf::new(),
        }
    }

    #[test]
    fn parked_complete_flags_parked_states_but_exempts_relocating() {
        // The observability guard must surface a byte-complete torrent parked in a
        // state the import loops skip (the queuedUP defect class + future variants),
        // while ignoring a still-downloading item, a healthily-completed one, and —
        // crucially — a `moving` torrent. `Relocating` is byte-complete outside
        // `Completed` by design; it imports once the move settles, so flagging it
        // would spam the diagnostic every tick. It must be exempt.
        let items = vec![
            queue_item("done-seeding", 1.0, QueueState::Completed),
            queue_item("parked-paused", 1.0, QueueState::Paused),
            queue_item("still-downloading", 0.5, QueueState::Downloading),
            queue_item("relocating", 1.0, QueueState::Relocating),
        ];
        let flagged: Vec<&str> = parked_complete(&items)
            .iter()
            .map(|item| item.name.as_str())
            .collect();
        assert_eq!(vec!["parked-paused"], flagged);
    }

    #[test]
    fn unmatched_sampler_grants_exactly_the_per_tick_budget() {
        // The bounded sampler backs the "seen but unmatched" diagnostics: a
        // tick may observe hundreds of drops but must log at most a fixed sample,
        // while the tick-complete count stays unbounded. Assert the slot budget is
        // granted exactly `UNMATCHED_SAMPLE_PER_TICK` times, then falls silent.
        let sampler = UnmatchedSampler::new();
        let mut granted = 0_usize;
        for _ in 0..(UNMATCHED_SAMPLE_PER_TICK + 3) {
            if sampler.take_sample_slot() {
                granted += 1;
            }
        }
        assert_eq!(
            UNMATCHED_SAMPLE_PER_TICK, granted,
            "the sampler grants exactly the per-tick budget and no more",
        );
    }

    fn new_client(name: &str, url: &str) -> NewDownloadClient {
        test_util::new_download_client(name, DownloadClientKind::Qbittorrent, url)
    }

    #[tokio::test]
    async fn the_multi_client_set_skips_a_blocked_row_and_still_routes_the_permitted_one() {
        // Load-bearing asymmetry: the routing set keeps the fan-out's
        // one-bad-row-never-aborts posture, so a second healthy client still
        // serves grabs while the blocked one is dropped.
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .download_clients()
            .create(&new_client("local qbit", "http://192.168.1.10:8080"))
            .await
            .expect("create blocked client");
        storage
            .download_clients()
            .create(&new_client("hosted qbit", "https://qbit.example"))
            .await
            .expect("create permitted client");

        let built = enabled_download_clients(
            &storage,
            &cider_search::AdapterCache::with_policy(EgressPolicy::new(false)),
        )
        .await
        .expect("the set builds despite one blocked row");

        let names: Vec<i64> = built.iter().map(|enabled| enabled.id).collect();
        assert_eq!(
            vec![2],
            names,
            "only the permitted row routes; the blocked one is skipped, not fatal",
        );
        storage.close().await;
    }

    fn client_row(
        name: &str,
        kind: DownloadClientKind,
        url: &str,
        enabled: bool,
    ) -> NewDownloadClient {
        let soulseek = matches!(kind, DownloadClientKind::Soulseek);
        NewDownloadClient {
            auth_kind: if soulseek {
                DownloadClientAuthKind::ApiKey
            } else {
                DownloadClientAuthKind::Subnet
            },
            password: soulseek.then(|| "slskd-key".to_owned()),
            downloads_dir: soulseek.then(|| "/downloads".to_owned()),
            enabled,
            ..test_util::new_download_client(name, kind, url)
        }
    }

    // The URL a Soulseek client row is stored at; no test dials it.
    pub const SOULSEEK_URL: &str = "http://127.0.0.1:5030";

    pub async fn seed_client(storage: &Storage, kind: DownloadClientKind, url: &str) -> i64 {
        storage
            .download_clients()
            .create(&client_row(&format!("{kind} client"), kind, url, true))
            .await
            .expect("create client")
            .id
    }

    pub async fn recorded_clients(storage: &Storage) -> Vec<i64> {
        storage
            .grab_history()
            .list()
            .await
            .expect("grab history")
            .iter()
            .map(|grab| grab.download_client)
            .collect()
    }

    pub async fn qbit_adds(server: &MockServer) -> usize {
        server
            .received_requests()
            .await
            .expect("request recording")
            .iter()
            .filter(|request| request.url.path() == "/api/v2/torrents/add")
            .count()
    }

    pub fn held_response(template: ResponseTemplate) -> Held {
        let (arrived_tx, arrived) = oneshot::channel();
        let (release, release_rx) = mpsc::channel();
        Held {
            response: HeldResponse {
                template,
                arrived: Mutex::new(Some(arrived_tx)),
                release: Mutex::new(release_rx),
            },
            arrived,
            release,
        }
    }

    // Store `rows` in order, so the first is client 1.
    async fn store(storage: &Storage, rows: &[NewDownloadClient]) {
        for row in rows {
            storage
                .download_clients()
                .create(row)
                .await
                .expect("create client");
        }
    }

    fn magnet() -> ReleaseUrl {
        ReleaseUrl::Magnet("magnet:?xt=urn:btih:abc".to_owned())
    }

    #[tokio::test]
    async fn the_router_takes_the_lowest_id_client_whose_kind_accepts_the_release() {
        let TestStorage { storage, dir: _dir } = storage().await;
        store(
            &storage,
            &[
                client_row("slskd", DownloadClientKind::Soulseek, SOULSEEK_URL, true),
                client_row(
                    "qbit",
                    DownloadClientKind::Qbittorrent,
                    "http://127.0.0.1:8080",
                    true,
                ),
                client_row(
                    "second qbit",
                    DownloadClientKind::Qbittorrent,
                    "http://127.0.0.1:8081",
                    true,
                ),
            ],
        )
        .await;
        let router = StoredClients::new(
            storage.clone(),
            cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
        );

        let chosen = router.route(&magnet()).await.expect("a client accepts it");

        assert_eq!(2, chosen.id, "the lowest-id qBittorrent takes the magnet");
        storage.close().await;
    }

    async fn qbittorrent_needing_a_login() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .and(body_string_contains("username="))
            .and(body_string_contains("password="))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("set-cookie", "SID=cider-session; HttpOnly; path=/")
                    .set_body_string("Ok."),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(|request: &Request| {
                if request.headers.contains_key("cookie") {
                    ResponseTemplate::new(200).set_body_json(serde_json::json!([]))
                } else {
                    ResponseTemplate::new(403)
                }
            })
            .mount(&server)
            .await;
        server
    }

    async fn qbit_logins(server: &MockServer) -> usize {
        server
            .received_requests()
            .await
            .expect("request recording")
            .iter()
            .filter(|request| request.url.path() == "/api/v2/auth/login")
            .count()
    }

    #[tokio::test]
    async fn routers_share_one_client_and_so_one_qbittorrent_login() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = qbittorrent_needing_a_login().await;
        store(
            &storage,
            &[NewDownloadClient {
                auth_kind: DownloadClientAuthKind::Password,
                username: Some("admin".to_owned()),
                password: Some("secret".to_owned()),
                ..client_row("qbit", DownloadClientKind::Qbittorrent, &server.uri(), true)
            }],
        )
        .await;

        let clients = cider_search::AdapterCache::with_policy(EgressPolicy::new(true));
        for _tick in 0..2 {
            let chosen = StoredClients::new(storage.clone(), clients.clone())
                .route(&magnet())
                .await
                .expect("routed");
            chosen.client.queue().await.expect("the queue reads");
        }

        assert_eq!(
            1,
            qbit_logins(&server).await,
            "the second router reuses the first one's signed-in client"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_router_refuses_a_release_no_enabled_kind_accepts() {
        let TestStorage { storage, dir: _dir } = storage().await;
        store(
            &storage,
            &[client_row(
                "slskd",
                DownloadClientKind::Soulseek,
                SOULSEEK_URL,
                true,
            )],
        )
        .await;
        let router = StoredClients::new(
            storage.clone(),
            cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
        );

        let Err(err) = router.route(&magnet()).await.map_err(map_search_error) else {
            panic!("a Soulseek client cannot take a magnet");
        };

        assert!(
            matches!(&err, ImportError::NoCapableClient { detail }
                if *detail == cider_search::unserviceable_release_message(&magnet())
                    && detail.contains("qBittorrent")),
            "the refusal names the client the release needs, got {err:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_router_passes_over_an_egress_blocked_row_to_the_next_capable_one() {
        let TestStorage { storage, dir: _dir } = storage().await;
        store(
            &storage,
            &[
                client_row(
                    "local qbit",
                    DownloadClientKind::Qbittorrent,
                    "http://192.168.1.10:8080",
                    true,
                ),
                client_row(
                    "hosted qbit",
                    DownloadClientKind::Qbittorrent,
                    "https://qbit.example",
                    true,
                ),
            ],
        )
        .await;
        let router = StoredClients::new(
            storage.clone(),
            cider_search::AdapterCache::with_policy(EgressPolicy::new(false)),
        );

        let chosen = router.route(&magnet()).await.map(|chosen| chosen.id);

        assert_eq!(
            Ok(2),
            chosen.map_err(|err| err.to_string()),
            "the hosted qBittorrent takes the magnet the blocked local one cannot",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_router_builds_only_the_chosen_record_once() {
        let TestStorage { storage, dir: _dir } = storage().await;
        store(
            &storage,
            &[
                client_row(
                    "broken slskd",
                    DownloadClientKind::Soulseek,
                    "not a url",
                    true,
                ),
                client_row(
                    "qbit",
                    DownloadClientKind::Qbittorrent,
                    "http://127.0.0.1:8080",
                    true,
                ),
            ],
        )
        .await;
        let router = StoredClients::new(
            storage.clone(),
            cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
        );

        let first = router.route(&magnet()).await.expect("the first route");
        let second = router.route(&magnet()).await.expect("the second route");

        assert_eq!(
            (2, 2),
            (first.id, second.id),
            "both routes choose the qBittorrent row, past the broken Soulseek one",
        );
        assert!(
            std::sync::Arc::ptr_eq(&first.client, &second.client),
            "a second route reuses the client the first one built",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_router_skips_a_disabled_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        store(
            &storage,
            &[
                client_row(
                    "off qbit",
                    DownloadClientKind::Qbittorrent,
                    "http://127.0.0.1:8080",
                    false,
                ),
                client_row(
                    "on qbit",
                    DownloadClientKind::Qbittorrent,
                    "http://127.0.0.1:8081",
                    true,
                ),
            ],
        )
        .await;
        let router = StoredClients::new(
            storage.clone(),
            cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
        );

        let chosen = router.route(&magnet()).await.expect("a client accepts it");

        assert_eq!(2, chosen.id, "the disabled row is never chosen");
        storage.close().await;
    }

    #[tokio::test]
    async fn the_opt_in_lets_the_router_build_a_loopback_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        store(
            &storage,
            &[new_client("local qbit", "http://127.0.0.1:8082")],
        )
        .await;
        let router = StoredClients::new(
            storage.clone(),
            cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
        );

        router
            .route(&magnet())
            .await
            .expect("an opted-in loopback client still builds");
        storage.close().await;
    }

    #[tokio::test]
    async fn a_blocked_row_leaves_no_client_only_when_nothing_else_routes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        store(
            &storage,
            &[client_row(
                "local qbit",
                DownloadClientKind::Qbittorrent,
                "http://192.168.1.10:8080",
                true,
            )],
        )
        .await;
        let alone = StoredClients::new(
            storage.clone(),
            cider_search::AdapterCache::with_policy(EgressPolicy::new(false)),
        );
        assert_eq!(
            Some(PRIVATE_HOST_REASON.to_owned()),
            alone
                .egress_block_leaving_no_client(&VIDEO_TRANSPORTS)
                .await
                .expect("the rows read"),
            "the only client is blocked: nothing is left to route to",
        );

        store(
            &storage,
            &[client_row(
                "hosted qbit",
                DownloadClientKind::Qbittorrent,
                "https://qbit.example",
                true,
            )],
        )
        .await;
        let beside = StoredClients::new(
            storage.clone(),
            cider_search::AdapterCache::with_policy(EgressPolicy::new(false)),
        );
        assert_eq!(
            None,
            beside
                .egress_block_leaving_no_client(&VIDEO_TRANSPORTS)
                .await
                .expect("the rows read"),
            "a permitted client is still routable",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_permitted_client_that_takes_no_movie_or_episode_release_leaves_none_to_route_to() {
        let TestStorage { storage, dir: _dir } = storage().await;
        store(
            &storage,
            &[
                client_row(
                    "local qbit",
                    DownloadClientKind::Qbittorrent,
                    "http://192.168.1.10:8080",
                    true,
                ),
                client_row(
                    "hosted slskd",
                    DownloadClientKind::Soulseek,
                    "https://slskd.example",
                    true,
                ),
            ],
        )
        .await;

        let refusal = StoredClients::new(
            storage.clone(),
            cider_search::AdapterCache::with_policy(EgressPolicy::new(false)),
        )
        .egress_block_leaving_no_client(&VIDEO_TRANSPORTS)
        .await
        .expect("the rows read");

        assert_eq!(
            Some(PRIVATE_HOST_REASON.to_owned()),
            refusal,
            "a permitted Soulseek client leaves a movie or an episode nowhere to go, so the \
             blocked qBittorrent's refusal is the answer",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_blocked_client_that_takes_no_movie_or_episode_release_is_no_refusal() {
        let TestStorage { storage, dir: _dir } = storage().await;
        store(
            &storage,
            &[client_row(
                "local slskd",
                DownloadClientKind::Soulseek,
                "http://192.168.1.11:5030",
                true,
            )],
        )
        .await;

        let refusal = StoredClients::new(
            storage.clone(),
            cider_search::AdapterCache::with_policy(EgressPolicy::new(false)),
        )
        .egress_block_leaving_no_client(&VIDEO_TRANSPORTS)
        .await
        .expect("the rows read");

        assert_eq!(
            None, refusal,
            "a blocked Soulseek client is no reason to refuse a movie or an episode",
        );
        storage.close().await;
    }

    async fn seed_grab(
        storage: &Storage,
        handle: &str,
        status: GrabStatus,
        media_target: Option<GrabTarget>,
    ) {
        if let Some(target) = media_target {
            seed_title(storage, target).await;
        }
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(handle.to_owned()),
                media_target,
                status,
                ..test_util::new_grab(&format!("rid-{handle}"), "Series.S01.1080p", 100)
            })
            .await
            .expect("insert grab");
    }

    const SERIES_TARGET: GrabTarget = GrabTarget {
        kind: GrabTargetKind::Series,
        id: 7,
    };

    #[tokio::test]
    async fn loop_claim_reads_an_already_terminal_typed_grab_as_terminal() {
        // The claim read only the grab's media target, never its status, so
        // a grab already retired as `failed` — whose torrent keeps seeding, and so
        // keeps reappearing as a completed queue item — was re-classified and
        // re-retired on every 15s tick, spraying one junk failure-history row per
        // covered child per tick and holding the re-search damper open forever.
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_grab(
            &storage,
            "hash-failed",
            GrabStatus::Failed,
            Some(SERIES_TARGET),
        )
        .await;
        seed_grab(
            &storage,
            "hash-imported",
            GrabStatus::Imported,
            Some(SERIES_TARGET),
        )
        .await;

        for (handle, why) in [
            (
                "hash-failed",
                "a retired grab's disposition is already decided",
            ),
            (
                "hash-imported",
                "an already-imported grab's disposition is already decided",
            ),
        ] {
            assert_eq!(
                LoopClaim::Terminal(Box::new(ClaimedGrab {
                    target_id: 7,
                    record: newest_grab(&storage, handle).await,
                })),
                loop_claim(&storage, 1, handle, MediaType::Tv, &[]).await,
                "{why}, and the claim carries the row it read",
            );
        }
        storage.close().await;
    }

    async fn newest_grab(storage: &Storage, handle: &str) -> GrabRecord {
        storage
            .grab_history()
            .on_client_handle(1, handle)
            .await
            .expect("the grab reads")
            .into_iter()
            .next()
            .expect("the grab row")
    }

    // Each import loop's claim on the download `handle`, movies then TV then music.
    async fn claims_of_every_loop(storage: &Storage, handle: &str) -> [LoopClaim; 3] {
        [
            loop_claim(storage, 1, handle, MediaType::Movies, &[]).await,
            loop_claim(storage, 1, handle, MediaType::Tv, &[]).await,
            loop_claim(storage, 1, handle, MediaType::Music, &[]).await,
        ]
    }

    #[tokio::test]
    async fn loop_claim_skips_a_failed_grab_with_no_typed_target() {
        // A title delete (and migration 0078) retires and detaches every grab of
        // the title. A detached grab's torrent can still sit Completed on the
        // client; read as untargeted it was claimed by every loop each tick and
        // title-matched into whichever library title now fits it.
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_grab(&storage, "hash-detached-failed", GrabStatus::Failed, None).await;

        assert_eq!(
            [LoopClaim::Skip, LoopClaim::Skip, LoopClaim::Skip],
            claims_of_every_loop(&storage, "hash-detached-failed").await,
            "no loop claims a retired grab that has no typed target",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn loop_claim_skips_an_imported_grab_with_no_typed_target() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_grab(
            &storage,
            "hash-detached-imported",
            GrabStatus::Imported,
            None,
        )
        .await;

        assert_eq!(
            [LoopClaim::Skip, LoopClaim::Skip, LoopClaim::Skip],
            claims_of_every_loop(&storage, "hash-detached-imported").await,
            "no loop claims an already-imported grab that has no typed target",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn loop_claim_still_claims_an_open_typed_grab_and_the_untargeted_paths() {
        // The terminal gate must narrow ONLY the terminal cases. An open typed
        // grab still claims with its target id, a download with no grab row is
        // still claimed untargeted by every loop, and an OPEN grab with no typed
        // target keeps falling back to the per-loop title match, since no loop
        // owns it by target.
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_grab(
            &storage,
            "hash-open",
            GrabStatus::Grabbed,
            Some(SERIES_TARGET),
        )
        .await;
        seed_grab(&storage, "hash-untargeted", GrabStatus::Grabbed, None).await;
        seed_grab(
            &storage,
            "hash-movie",
            GrabStatus::Grabbed,
            Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 3,
            }),
        )
        .await;

        assert_eq!(
            LoopClaim::Claim(Box::new(ClaimedGrab {
                target_id: 7,
                record: newest_grab(&storage, "hash-open").await,
            })),
            loop_claim(&storage, 1, "hash-open", MediaType::Tv, &[]).await,
            "an open series grab claims with its target id and the row the claim read",
        );
        assert_eq!(
            LoopClaim::Untargeted(Some(Box::new(
                newest_grab(&storage, "hash-untargeted").await
            ))),
            loop_claim(&storage, 1, "hash-untargeted", MediaType::Tv, &[]).await,
            "an open untargeted grab keeps the per-loop title-match fallback, with the row it read",
        );
        assert_eq!(
            LoopClaim::Untargeted(None),
            loop_claim(&storage, 1, "hash-none", MediaType::Tv, &[]).await,
            "a download with no grab row is claimed untargeted",
        );
        assert_eq!(
            LoopClaim::Skip,
            loop_claim(&storage, 1, "hash-movie", MediaType::Tv, &[]).await,
            "another media type's grab is still another loop's to process",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_shared_download_is_served_to_each_open_grab_before_an_ended_one_decides() {
        const HANDLE: &str = "hash-shared";
        const MOVIE_TARGET: GrabTarget = GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 3,
        };
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut ids = Vec::new();
        for (status, target) in [
            (GrabStatus::Grabbed, None),
            (GrabStatus::Grabbed, Some(SERIES_TARGET)),
            (GrabStatus::Grabbed, Some(SERIES_TARGET)),
            (GrabStatus::Failed, Some(MOVIE_TARGET)),
        ] {
            seed_grab(&storage, HANDLE, status, target).await;
            ids.push(storage.grab_history().newest_id().await.expect("its id"));
        }
        let served = async |media: MediaType, passed: &[i64]| {
            let claim = loop_claim(&storage, 1, HANDLE, media, passed).await;
            let kind = match claim {
                LoopClaim::Claim(_) => "claim",
                LoopClaim::Untargeted(_) => "untargeted",
                LoopClaim::Terminal(_) => "terminal",
                LoopClaim::Overdue => "overdue",
                LoopClaim::Skip => "skip",
            };
            (kind, claim.record().map(|grab| grab.id))
        };

        let mut claims = vec![
            served(MediaType::Tv, &[]).await,
            served(MediaType::Tv, &[ids[2]]).await,
            served(MediaType::Tv, &[ids[2], ids[1]]).await,
            served(MediaType::Movies, &[]).await,
        ];
        let grabs = storage.grab_history();
        grabs
            .mark_imported(&[ids[1], ids[2]], 500)
            .await
            .expect("the series grabs end");
        claims.push(served(MediaType::Movies, &[]).await);
        grabs
            .fail_by_id(ids[0], "refused", 600)
            .await
            .expect("ends");
        grabs
            .mark_status(ids[1], GrabStatus::Imported, 700)
            .await
            .expect("this one ended last");
        claims.push(served(MediaType::Tv, &[]).await);
        claims.push(served(MediaType::Movies, &[]).await);

        assert_eq!(
            vec![
                ("claim", Some(ids[2])),
                ("claim", Some(ids[1])),
                ("skip", None),
                ("skip", None),
                ("untargeted", Some(ids[0])),
                ("terminal", Some(ids[1])),
                ("skip", None),
            ],
            claims,
            "the newest open series grab, the next once that one waits, nobody once both do; \
             never a movie while they are open, then the untargeted grab, and at last the grab \
             that ended last",
        );
        storage.close().await;
    }

    // The router timeout drops a search-missing request wherever it is; a grab
    // it already started must still reach its end, not stop between the
    // enqueue and its records.
    #[tokio::test]
    async fn a_detached_grab_runs_to_its_end_after_its_caller_is_dropped() {
        let (proceed, proceed_rx) = tokio::sync::oneshot::channel::<()>();
        let (finished, finished_rx) = tokio::sync::oneshot::channel::<()>();
        let caller = run_detached(async move {
            proceed_rx.await.expect("the test lets the grab proceed");
            finished.send(()).expect("the test awaits the grab's end");
            Ok(())
        });

        let cut = tokio::time::timeout(std::time::Duration::ZERO, caller).await;

        assert!(cut.is_err(), "the caller is dropped while the grab waits");
        proceed
            .send(())
            .expect("the grab outlives its dropped caller");
        finished_rx
            .await
            .expect("the grab runs to its end after its caller was dropped");
    }

    #[tokio::test]
    async fn a_detached_grab_hands_its_outcome_to_its_caller() {
        let outcome = run_detached(async { Err(ImportError::ProviderRateLimited) }).await;

        assert!(
            matches!(outcome, Err(ImportError::ProviderRateLimited)),
            "the grab's error is its caller's: {outcome:?}",
        );
    }

    fn panicking_grab() -> Result<(), ImportError> {
        panic!("MARK_detached_grab_panicked")
    }

    #[tokio::test]
    async fn a_panic_in_a_detached_grab_resumes_in_its_caller() {
        let caller = tokio::spawn(run_detached(async { panicking_grab() }));

        let joined = caller
            .await
            .expect_err("the grab's panic reaches its caller");

        assert_eq!(
            Some(&"MARK_detached_grab_panicked"),
            joined.into_panic().downcast_ref::<&str>(),
            "the caller panics with the grab's own payload",
        );
    }

    fn failed_grab(marker: &str) -> ImportError {
        ImportError::InvalidReference {
            kind: "release_url",
            detail: marker.to_owned(),
        }
    }

    pub fn capture() -> &'static LogCapture {
        LogCapture::global(&cider_common::tracing::default_filter_directives(
            "ciderd",
            &[],
        ))
    }

    // Once the router timeout dropped the request, nobody is left to log the
    // grab's error or record the failure, so the grab's own task logs it. The
    // single-threaded runtime runs the grab's task only while this test awaits,
    // so each step below lands in the order written.
    #[tokio::test(flavor = "current_thread")]
    async fn a_detached_grab_that_fails_after_its_caller_is_dropped_logs_its_error() {
        const MARKER: &str = "MARK_detached_grab_failed_after_its_caller";
        let capture = capture();
        let (proceed, proceed_rx) = tokio::sync::oneshot::channel::<()>();
        let (failing, failing_rx) = tokio::sync::oneshot::channel::<()>();
        let caller = run_detached(async move {
            proceed_rx.await.expect("the test lets the grab proceed");
            failing
                .send(())
                .expect("the test awaits the grab's failure");
            Err(failed_grab(MARKER))
        });

        let cut = tokio::time::timeout(std::time::Duration::ZERO, caller).await;
        assert!(cut.is_err(), "the caller is dropped while the grab waits");
        proceed
            .send(())
            .expect("the grab outlives its dropped caller");
        failing_rx.await.expect("the grab fails");

        assert!(
            capture.has_line_with(&["WARN", "its failure is not recorded", MARKER]),
            "the failure nobody waits for is logged at warn with its error",
        );
    }

    // The grab can fail after the router timeout fired but before the dropped
    // caller took the error: dropping the caller then logs it.
    #[tokio::test(flavor = "current_thread")]
    async fn a_detached_grab_failure_its_dropped_caller_never_took_is_logged() {
        const MARKER: &str = "MARK_detached_grab_failure_never_taken";
        let capture = capture();
        let (proceed, proceed_rx) = tokio::sync::oneshot::channel::<()>();
        let (failing, failing_rx) = tokio::sync::oneshot::channel::<()>();
        let mut caller = Box::pin(run_detached(async move {
            proceed_rx.await.expect("the test lets the grab proceed");
            failing
                .send(())
                .expect("the test awaits the grab's failure");
            Err(failed_grab(MARKER))
        }));

        let cut = tokio::time::timeout(std::time::Duration::ZERO, &mut caller).await;
        assert!(cut.is_err(), "the caller waits while the grab waits");
        proceed.send(()).expect("the grab is still running");
        failing_rx.await.expect("the grab fails");
        assert!(
            !capture.has_line_with(&[MARKER]),
            "a failure its caller may still take is not logged",
        );
        drop(caller);

        assert!(
            capture.has_line_with(&["WARN", "its failure is not recorded", MARKER]),
            "the failure the dropped caller never took is logged at warn with its error",
        );
    }

    // Every grab refuses a link outside the grab schemes before it is fetched,
    // as a bad release reference.
    #[test]
    fn a_link_no_grab_takes_is_a_bad_release_reference() {
        for link in ["ftp://evil.example/payload", "file:///etc/passwd"] {
            let refused =
                cider_search::parse_release_url(link).expect_err("not a scheme cider grabs");
            let err = map_push_error(PushError::Link(refused));
            assert!(
                matches!(
                    &err,
                    ImportError::InvalidReference {
                        kind: "release_url",
                        ..
                    }
                ),
                "{link} is a bad release reference, got {err:?}",
            );
        }
    }

    // A download client the connect-time egress guard refused is the operator's
    // configuration: the grab must surface as an egress block, which the
    // acquisition engine exempts from the failure backoff, not as a failed grab.
    #[test]
    fn a_grab_the_connect_time_guard_refuses_is_egress_blocked() {
        let err = map_push_error(PushError::Push(SearchServiceError::from(
            cider_download::DownloadError::Unreachable {
                source: cider_http::Error::EgressRefused(cider_http::test_util::egress_refused(
                    "download-client url: private",
                )),
            },
        )));
        assert!(
            matches!(&err, ImportError::EgressBlocked { detail }
                if detail == "download-client url: private"),
            "a guard-refused grab is an egress block, got {err:?}",
        );
    }

    #[test]
    fn an_indexer_build_error_keeps_its_cause_through_the_import_error() {
        let err = map_search_error(SearchServiceError::IndexerBuild(IndexerError::AuthFailed {
            reason: "refused".to_owned(),
        }));
        assert_eq!(
            "download client: download client error: invalid request: indexer auth failed: refused",
            err.to_string(),
            "the configuration error renders as it did as a string",
        );
        let ImportError::Download(download) = &err else {
            panic!("a build error is a download-layer error, got {err:?}");
        };
        let cause = Error::source(download)
            .and_then(Error::source)
            .and_then(|source| source.downcast_ref::<IndexerError>());
        assert!(
            matches!(cause, Some(IndexerError::AuthFailed { reason }) if reason == "refused"),
            "the chain reaches the indexer's own error, got {cause:?}",
        );
    }
}
