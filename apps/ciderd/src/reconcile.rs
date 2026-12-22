//! The failed-download reconciliation loop: it retires each open grab whose
//! download failed, stalled or vanished, so its title is searched again.

use std::collections::{HashMap, HashSet};
use std::fmt::Display;

use cider_common::redact;
use cider_core::GrabTargetKind;
use cider_download::{DownloadClientKind, TransferFailures};
use cider_search::{
    AdapterCache, ErrorCause, QueueItemView, QueueStateView, SearchService, SearchServiceError,
};
use cider_storage::{
    AlbumEntry, AlbumTracks, BlocklistKind, ClientReportedError, DownloadClientRecord, EntryGrab,
    EpisodeFailure, GrabRecord, MatcherVersion, MovieFailure, ReconcileSettings, Storage,
    StorageError,
};
use jiff::Timestamp;

use crate::acquire::SearchWakes;

#[cfg(test)]
pub mod dead_post;

/// Runtime knobs for the reconcile loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileConfig {
    /// Downloading time (seconds) a grab may go without progress before it is
    /// judged stalled; time spent paused, queued or relocating does not count.
    pub stall_ttl_secs: i64,
    /// A grab missing from the client queue is retired as removed only once it
    /// has been missing for longer than this many seconds — the grace window that
    /// tolerates a torrent briefly missing from one queue snapshot. Applies to
    /// qBittorrent (and any non-Soulseek) grab.
    pub removal_grace_secs: i64,
    /// The removal grace for a **Soulseek** grab, which routinely far exceeds
    /// [`Self::removal_grace_secs`]. After enqueue a Soulseek batch sits "Queued,
    /// Remotely" and does not appear in slskd's transfer list until the remote
    /// peer grants an upload slot — for a busy peer that wait regularly runs past
    /// the qBittorrent-tuned 5-minute grace, so keying vanish detection off the
    /// same window flips a healthy in-flight download to `failed`.
    pub soulseek_removal_grace_secs: i64,
    /// Whether a retired errored/stalled grab's torrent (and its partial files)
    /// is removed from the download client. It gates the sweep of errored
    /// Soulseek batches whose grab had already retired the same way: on, they
    /// are removed with their files; off, they stay in slskd, as a retirement
    /// leaves them.
    pub remove_failed_from_client: bool,
}

/// Why a grab is being retired. Carries the client-supplied message for an
/// errored download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailReason {
    /// A downloading grab made no progress within the stall TTL.
    Stalled,
    /// The download client reported an error for the item, in the client's own
    /// words. Held as a [`ClientReportedError`] rather than a `String` because
    /// this text is the only part of a retirement cider did not author: it is
    /// copied into the blocklist reason and every per-child `Failed` row, and on
    /// a private tracker it routinely quotes the announce URL back. The type
    /// sanitises at construction, so none of those writers can spread an
    /// unredacted passkey however they compose their sentence.
    Errored(ClientReportedError),
    /// The download client gave a Usenet job up because its provider no longer
    /// holds enough of the post, in the client's own words.
    DeadPost(ClientReportedError),
    /// The item is no longer present in the client queue and is past the
    /// removal grace window.
    Removed,
    /// A completed download the movie or TV import loop claimed holds nothing
    /// the library can use, through the release's own fault. Blocklisted for
    /// good.
    Unusable(UnusableContent),
    /// A completed download landed nothing because of cider's own state rather
    /// than the release: the series its grab targeted has left the library, or
    /// the files are that series' (bar extras carrying no `SxxEyy`) but none of
    /// their episodes is monitored and the grab recorded no coverage to vouch
    /// for them. The TV import loop retires it WITHOUT blocklisting — the
    /// release was never judged bad, so it stays acquirable once the series is
    /// back or monitored. Produced only by the import loop.
    Unwanted,
    /// A completed download's one video file went to another movie grabbed from
    /// the same download. Blocklisted for a while, so the next search takes
    /// another copy than the one that is the other movie's.
    AnotherMovies,
}

impl FailReason {
    // Safe to persist wherever it lands: the only caller-supplied half is the client's own words, already redacted and bounded by their type.
    fn label(&self) -> String {
        match self {
            Self::Stalled => "stalled: no download progress within the stall TTL".to_owned(),
            Self::Errored(reason) | Self::DeadPost(reason) => {
                format!("download client reported an error: {reason}")
            }
            Self::Removed => "download vanished from the client before completing".to_owned(),
            Self::Unusable(content) => content.label().to_owned(),
            Self::Unwanted => "completed download matched no episode the library wants \
                 (series removed, or none monitored or grabbed); release not blocklisted"
                .to_owned(),
            Self::AnotherMovies => "the download holds one film, and it went to another movie \
                 grabbed from the same download"
                .to_owned(),
        }
    }

    // A vanished download has nothing left to remove; an errored or stalled one does.
    const fn remove_from_client(&self) -> bool {
        matches!(self, Self::Stalled | Self::Errored(_) | Self::DeadPost(_))
    }

    // What an import loop refuses is retired through its own storage-only seam
    // ([`retire_refused_grab`]), which never touches the client, so its
    // client-removal answer is only ever read as `false` by omission.

    // A stall or an error the client reported may pass, so it bars the copy for
    // a while; the wrong content bars the release for good. A vanished download
    // was deleted outside cider and an unwanted one was refused by cider's own
    // library state: neither judged the release.
    const fn blocklist_kind(&self) -> Option<BlocklistKind> {
        match self {
            Self::Stalled | Self::Errored(_) | Self::DeadPost(_) | Self::AnotherMovies => {
                Some(BlocklistKind::Temporary)
            }
            Self::Unusable(_) => Some(BlocklistKind::Permanent),
            Self::Removed | Self::Unwanted => None,
        }
    }

    const fn is_peer_fault(&self, client_kind: Option<DownloadClientKind>) -> bool {
        matches!(client_kind, Some(DownloadClientKind::Soulseek))
            && matches!(self, Self::Stalled | Self::Errored(_))
    }
}

/// What made a claimed completed download unusable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnusableContent {
    /// Every file matched no library series, named no episode in the release,
    /// or held only episodes its grab never covered and nobody monitors.
    NoWantedEpisode,
    /// It holds no video file cider imports, such as only an archive.
    NoVideoFile,
    /// Its movie file is too small for the movie's runtime at its resolution.
    TooSmallForRuntime,
}

impl UnusableContent {
    const fn label(self) -> &'static str {
        match self {
            Self::NoWantedEpisode => "completed download matched no wanted episode in the library",
            Self::NoVideoFile => "completed download holds no video file cider imports",
            Self::TooSmallForRuntime => {
                "completed download's movie file is too small for the movie's runtime"
            }
        }
    }
}

/// Why the movie or TV import loop refused a completed download it claimed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// It holds nothing the library can use, through the release's own fault.
    Unusable(UnusableContent),
    /// Its series has left the library, or none of its episodes is monitored or
    /// covered by its grab: cider's own state, not the release, refused it.
    Unwanted,
    /// Its one video file went to another movie grabbed from the same download.
    AnotherMovies,
}

impl Refused {
    const fn fail_reason(self) -> FailReason {
        match self {
            Self::Unusable(content) => FailReason::Unusable(content),
            Self::Unwanted => FailReason::Unwanted,
            Self::AnotherMovies => FailReason::AnotherMovies,
        }
    }
}

// What a retirement leaves the titles its grab covered: the `Failed` rows the
// failure backoff counts; nothing, for a Soulseek peer that would not deliver,
// which is no reason to hold the album back; or a search at once, for a dead
// post.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildHistory {
    Failed,
    Unchanged,
    RetryAtOnce,
}

impl ChildHistory {
    async fn of(
        storage: &Storage,
        grab: &GrabRecord,
        reason: &FailReason,
        client_kind: Option<DownloadClientKind>,
        now: Timestamp,
    ) -> Result<Self, StorageError> {
        if reason.is_peer_fault(client_kind) {
            return Ok(Self::Unchanged);
        }
        if !matches!(reason, FailReason::DeadPost(_)) {
            return Ok(Self::Failed);
        }
        let taken = storage.grab_history().retries_taken(grab, now).await?;
        Ok(
            if taken.is_some_and(|taken| taken < cider_core::MAX_RETRIES_AT_ONCE) {
                Self::RetryAtOnce
            } else {
                Self::Failed
            },
        )
    }

    fn owed_search(self, grab: &GrabRecord) -> Option<GrabTargetKind> {
        debug_assert!(
            self != Self::RetryAtOnce || grab.media_target.is_some(),
            "a grab owing a search at once names its title",
        );
        grab.media_target
            .filter(|_target| self == Self::RetryAtOnce)
            .map(|target| target.kind)
    }
}

/// The reconciler's decision for one open grab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Leave the grab open — it is completed, in-flight, or too young to judge.
    Leave,
    /// Retire the grab for the given reason.
    Fail(FailReason),
}

// What a pass judges against besides the queue: its own reading of the clock,
// the process start the stall window is floored at, and the absence clock the
// removal grace runs from.
#[derive(Debug, Clone, Copy)]
struct PassClock<'a> {
    now: Timestamp,
    started_at: i64,
    missing_since: &'a MissingSince,
}

// When each open grab was first read missing from its client's queue, by grab
// id. The loop keeps it between ticks and a restart forgets it, so a removal
// grace then starts over: the safe direction.
#[derive(Debug, Default)]
struct MissingSince(HashMap<i64, i64>);

#[derive(Debug)]
struct PassOutcome {
    missing_since: MissingSince,
    owed_at_once: Vec<GrabTargetKind>,
}

#[derive(Debug, Clone, Copy)]
enum Sighting<'a> {
    InQueue(&'a QueueItemView),
    MissingSince(i64),
}

/// Reconcile open grabs against the live queue forever, ticking on the
/// configured interval. A tick that left a title owed a search at once wakes
/// that title's media in `wakes`.
///
/// A read failure is fail-closed, retiring nothing
/// rather than acting on a partial view. The loop never exits, so a transient
/// error does not stop reconciliation.
pub async fn run(storage: Storage, adapter_cache: AdapterCache, wakes: SearchWakes) {
    // Process-start anchor for the stall clock. The stall predicate takes the
    // LATER of a grab's progress timestamp and this, so every torrent gets a full
    // `stall_ttl` grace after a restart — a stale persisted `last_progress_at`
    // (whose `queue_poll` byte baseline resets on restart) cannot trigger a
    // destructive false-stall on the first tick.
    let started_at = Timestamp::now().as_second();
    let (storage, adapter_cache, wakes) = (&storage, &adapter_cache, &wakes);
    tracing::info!("reconcile loop started");
    // Re-read the `reconcile_settings` row every cycle: the
    // cadence, the policy (stall/grace/remove), and the enabled flag all apply
    // without a restart. Always spawned, idle while disabled — the cleanup-loop
    // shape, still sleeping its period.
    crate::reload::every(
        || crate::reload::reconcile(storage),
        |settings: &ReconcileSettings| settings.reconcile_interval_secs.duration(),
        MissingSince::default(),
        move |settings: ReconcileSettings, mut missing_since: MissingSince| async move {
            if settings.reconcile_enabled {
                let config = ReconcileConfig {
                    stall_ttl_secs: settings.stall_ttl_secs,
                    removal_grace_secs: settings.removal_grace_secs,
                    soulseek_removal_grace_secs: settings.soulseek_removal_grace_secs,
                    remove_failed_from_client: settings.remove_failed_from_client,
                };
                reconcile_tick(
                    storage,
                    adapter_cache,
                    &config,
                    started_at,
                    &mut missing_since,
                    wakes,
                )
                .await;
            }
            missing_since
        },
    )
    .await;
}

// A read failure is fail-closed — the tick retires nothing rather than acting on a partial view — and never stops the loop.
async fn reconcile_tick(
    storage: &Storage,
    adapter_cache: &AdapterCache,
    config: &ReconcileConfig,
    started_at: i64,
    missing_since: &mut MissingSince,
    wakes: &SearchWakes,
) {
    // Before the queue fetch, so entries expire whether or not a download
    // client answers.
    expire_blocklist(storage, Timestamp::now()).await;
    let search = SearchService::new(storage, adapter_cache.clone());
    // A grab registering now is on its client with no row yet, so its download
    // would read as one no grab waits on.
    let Some(settled) = storage.try_settled_grabs() else {
        tracing::debug!("reconcile: a grab is registering; skipping tick");
        return;
    };
    let items = match search.queue().await {
        Ok(items) => items,
        Err(SearchServiceError::NoDownloadClient) => {
            tracing::trace!("reconcile: no enabled download client; skipping tick");
            return;
        }
        Err(err) => {
            tracing::warn!(error = %err, "reconcile: queue fetch failed; retrying next tick");
            return;
        }
    };
    let clients = match storage.download_clients().list().await {
        Ok(records) => client_index(&records),
        Err(err) => {
            tracing::warn!(error = %err, "reconcile: download-client read failed; skipping tick");
            return;
        }
    };
    let grabs = match storage.grab_history().open_grabs().await {
        Ok(grabs) => grabs,
        Err(err) => {
            tracing::warn!(error = %err, "reconcile: open-grabs read failed; skipping tick");
            return;
        }
    };
    let Some((items, grabs)) = settled.confirm((items, grabs)) else {
        tracing::debug!("reconcile: a grab registered during the queue read; skipping tick");
        return;
    };
    let outcome = reconcile_queue(
        storage,
        &search,
        &items,
        &grabs,
        &clients,
        config,
        PassClock {
            now: Timestamp::now(),
            started_at,
            missing_since,
        },
    )
    .await;
    *missing_since = outcome.missing_since;
    for kind in outcome.owed_at_once {
        wakes.wake(kind);
    }
}

/// Delete the blocklist entries that no longer bar their release at `now`: a
/// temporary entry 14 days after its release last failed, and a music
/// matcher's refusal once a newer matcher runs. A failure is logged and leaves
/// the entries in force until the next call.
pub async fn expire_blocklist(storage: &Storage, now: Timestamp) {
    match storage
        .blocklist()
        .expire(
            now.as_second(),
            MatcherVersion::new(cider_import::MATCHER_VERSION),
        )
        .await
    {
        Ok(expired) => {
            for entry in expired {
                tracing::info!(
                    release_id = %entry.release_id,
                    title = %entry
                        .title
                        .as_deref()
                        .map_or_else(String::new, cider_common::redact::log_excerpt),
                    target = ?entry.target,
                    kind = ?entry.kind,
                    "blocklist entry expired: the release can be grabbed again",
                );
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "could not expire blocklist entries; they stay in force");
        }
    }
}

// Reconcile one tick's live queue against grab history: retire the open grabs
// that will never complete, then sweep the errored Soulseek batches and the
// completed movie and series downloads whose grab had already retired. All
// three passes judge against the same `grabs` snapshot, read once per tick, so
// a grab this tick retires is removed from its client once — by its
// retirement — and never swept a second time.
async fn reconcile_queue(
    storage: &Storage,
    search: &SearchService<'_>,
    items: &[QueueItemView],
    grabs: &[GrabRecord],
    clients: &ClientIndex,
    config: &ReconcileConfig,
    clock: PassClock<'_>,
) -> PassOutcome {
    let outcome = reconcile_open_grabs(storage, search, items, grabs, clients, config, clock).await;
    if config.remove_failed_from_client {
        let open = open_handles(grabs);
        for sweep in [RetiredSweep::SoulseekErrors, RetiredSweep::VideoDownloads] {
            sweep_retired(storage, search, items, &open, &clients.kinds, sweep).await;
        }
    }
    outcome
}

// A row cider cannot build could not have produced a live grab, so it never
// needs a grace decision; a disabled client's queue is never read.
struct ClientIndex {
    kinds: HashMap<i64, DownloadClientKind>,
    disabled: HashSet<i64>,
}

fn client_index(records: &[DownloadClientRecord]) -> ClientIndex {
    ClientIndex {
        kinds: records
            .iter()
            .map(|record| (record.id, record.kind))
            .collect(),
        disabled: records
            .iter()
            .filter(|record| !record.enabled)
            .map(|record| record.id)
            .collect(),
    }
}

// A per-grab retirement failure is logged and skipped so one bad grab does not
// wedge the tick.
async fn reconcile_open_grabs(
    storage: &Storage,
    search: &SearchService<'_>,
    items: &[QueueItemView],
    grabs: &[GrabRecord],
    clients: &ClientIndex,
    config: &ReconcileConfig,
    clock: PassClock<'_>,
) -> PassOutcome {
    let PassClock {
        now: now_dt,
        started_at,
        missing_since,
    } = clock;
    let now = now_dt.as_second();
    let mut missing = HashMap::new();
    let mut owed_at_once = Vec::new();
    // Index the aggregated multi-client queue by the `(client_id, handle)` pair,
    // not the handle alone: two enabled clients of the same kind can each
    // report the same info-hash for a separate physical download, so keying on the
    // handle alone would let one client's queue item shadow the other's and judge a
    // grab against a download that is not its own.
    let index: HashMap<(i64, &str), &QueueItemView> = items
        .iter()
        .map(|item| ((item.client_id, item.id.as_str()), item))
        .collect();
    // Retiring a grab flips every still-open grab on that client's handle,
    // whatever it retires for, so a second grab on the same pair is already
    // retired, and retiring it again would double-write its child `Failed`
    // history. A same-hash grab on another client is judged on its own.
    let mut retired_handles: HashSet<(i64, &str)> = HashSet::new();
    let mut retired = 0_usize;
    let mut left = 0_usize;
    for grab in grabs {
        if let Some(external_id) = grab.external_id.as_deref()
            && retired_handles.contains(&(grab.download_client, external_id))
        {
            retired += 1;
            continue;
        }
        // A disabled client's queue is not read, so its grab's download is
        // neither seen nor missing.
        if clients.disabled.contains(&grab.download_client) {
            left += 1;
            continue;
        }
        let queue_item = grab
            .external_id
            .as_deref()
            .and_then(|external_id| index.get(&(grab.download_client, external_id)).copied());
        let sighting = queue_item.map_or_else(
            || {
                let since = missing_since.0.get(&grab.id).copied().unwrap_or(now);
                missing.insert(grab.id, since);
                Sighting::MissingSince(since)
            },
            Sighting::InQueue,
        );
        let client_kind = clients.kinds.get(&grab.download_client).copied();
        match classify(grab, sighting, now, started_at, client_kind, config) {
            Verdict::Fail(reason) => {
                if let (Some(failures), Some(external_id)) = (
                    queue_item.and_then(transfer_failures),
                    grab.external_id.as_deref(),
                ) && retry_timed_out_files(storage, grab, failures, now, || {
                    search.resume_on_client(grab.download_client, external_id)
                })
                .await
                {
                    left += 1;
                    continue;
                }
                match retire_grab(storage, search, grab, &reason, client_kind, now_dt, config).await
                {
                    Ok(history) => {
                        retired += 1;
                        if let Some(external_id) = grab.external_id.as_deref() {
                            retired_handles.insert((grab.download_client, external_id));
                        }
                        owed_at_once.extend(history.owed_search(grab));
                    }
                    Err(err) => {
                        left += 1;
                        tracing::warn!(grab_id = grab.id, error = %err, "reconcile: failed to retire grab");
                    }
                }
            }
            Verdict::Leave => {
                left += 1;
                if let Some(item) = queue_item
                    && restarts_stall_clock(&item.state)
                    && let Err(err) = storage
                        .grab_history()
                        .touch_waiting(grab.download_client, &item.id, now)
                        .await
                {
                    tracing::warn!(grab_id = grab.id, error = %err, "reconcile: could not restart a waiting grab's stall clock");
                }
            }
        }
    }
    tracing::debug!(
        open = grabs.len(),
        retired,
        left,
        "reconcile: tick complete",
    );
    PassOutcome {
        missing_since: MissingSince(missing),
        owed_at_once,
    }
}

fn transfer_failures(item: &QueueItemView) -> Option<TransferFailures> {
    match &item.state {
        QueueStateView::Errored {
            cause: ErrorCause::Undelivered(failures),
            ..
        } => Some(*failures),
        _ => None,
    }
}

/// Take the open grab's one retry of a Soulseek batch whose `failures` hold a
/// timed-out file, and ask the peer for those files again through `resume`.
/// `true` means judge the batch next tick: the retry was taken now, or could
/// not be recorded. `false` means judge it now: no file timed out, the batch
/// waited out its day (a re-request could not outlive it), or the grab
/// already had its retry.
pub async fn retry_timed_out_files<F, Fut, E>(
    storage: &Storage,
    grab: &GrabRecord,
    failures: TransferFailures,
    now: i64,
    resume: F,
) -> bool
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<(), E>>,
    E: Display,
{
    if failures.timed_out() == 0 || failures.waited_out() {
        return false;
    }
    match storage
        .grab_history()
        .take_timeout_retry(grab.id, now)
        .await
    {
        Ok(false) => false,
        Ok(true) => {
            if let Err(err) = resume().await {
                tracing::warn!(grab_id = grab.id, download_client = grab.download_client, title = %redact::log_excerpt(&grab.title), error = %err, "could not ask the Soulseek peer again for the batch's timed-out files");
            }
            true
        }
        Err(err) => {
            tracing::warn!(grab_id = grab.id, download_client = grab.download_client, title = %redact::log_excerpt(&grab.title), error = %err, "could not record the Soulseek batch's retry; judging it next tick");
            true
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum RetiredSweep {
    // A completed batch is left alone — the music import loop claims a completed download whose grab went terminal and imports or drains it, so removing it here would race that import.
    SoulseekErrors,
    // A completed movie or series download whose grab retired is one the movie and
    // TV loops refused and skip on every later tick; cider is done with it.
    VideoDownloads,
}

impl RetiredSweep {
    const fn takes_client(self, kind: DownloadClientKind) -> bool {
        let soulseek = matches!(kind, DownloadClientKind::Soulseek);
        match self {
            Self::SoulseekErrors => soulseek,
            Self::VideoDownloads => !soulseek,
        }
    }

    const fn takes(self, item: &QueueItemView) -> bool {
        match self {
            Self::SoulseekErrors => matches!(item.state, QueueStateView::Errored { .. }),
            Self::VideoDownloads => matches!(item.state, QueueStateView::Completed),
        }
    }

    async fn finds<'tick>(
        self,
        storage: &Storage,
        client: i64,
        items: &'tick [QueueItemView],
        open: &HashSet<(i64, &str)>,
    ) -> Result<Vec<&'tick QueueItemView>, StorageError> {
        let candidates: Vec<&QueueItemView> = items
            .iter()
            .filter(|item| {
                item.client_id == client
                    && self.takes(item)
                    && !open.contains(&(client, item.id.as_str()))
            })
            .collect();
        let handles: Vec<&str> = candidates.iter().map(|item| item.id.as_str()).collect();
        let retired = self.retired(storage, client, &handles).await?;
        Ok(candidates
            .into_iter()
            .filter(|item| retired.contains(&item.id))
            .collect())
    }

    async fn retired(
        self,
        storage: &Storage,
        client: i64,
        handles: &[&str],
    ) -> Result<HashSet<String>, StorageError> {
        let grabs = storage.grab_history();
        match self {
            Self::SoulseekErrors => grabs.retired_handles(client, handles).await,
            Self::VideoDownloads => {
                let mut retired = grabs.retired_video_handles(client, handles).await?;
                // An import that left a gap keeps the download for it.
                for handle in handles {
                    if retired.contains(*handle)
                        && crate::acquire::shared::an_import_lacks_something(
                            storage, client, handle,
                        )
                        .await?
                    {
                        retired.remove(*handle);
                    }
                }
                Ok(retired)
            }
        }
    }

    const fn read_failed(self) -> &'static str {
        match self {
            Self::SoulseekErrors => {
                "reconcile: retired-grab read failed; skipping the Soulseek sweep this tick"
            }
            Self::VideoDownloads => {
                "reconcile: retired-grab read failed; skipping the refused-download sweep this tick"
            }
        }
    }

    const fn removed(self) -> &'static str {
        match self {
            Self::SoulseekErrors => {
                "reconcile: removed an errored Soulseek batch whose grab had already retired"
            }
            Self::VideoDownloads => {
                "reconcile: removed a completed download whose movie or series grab had retired, with its files"
            }
        }
    }

    const fn not_removed(self) -> &'static str {
        match self {
            Self::SoulseekErrors => {
                "reconcile: could not remove an errored Soulseek batch whose grab had already retired"
            }
            Self::VideoDownloads => {
                "reconcile: could not remove a completed download whose movie or series grab had retired"
            }
        }
    }
}

async fn sweep_retired(
    storage: &Storage,
    search: &SearchService<'_>,
    items: &[QueueItemView],
    open: &HashSet<(i64, &str)>,
    client_kinds: &HashMap<i64, DownloadClientKind>,
    sweep: RetiredSweep,
) {
    let clients = client_kinds
        .iter()
        .filter(|(_client, kind)| sweep.takes_client(**kind))
        .map(|(client, _kind)| *client);
    for client in clients {
        let swept = match sweep.finds(storage, client, items, open).await {
            Ok(swept) => swept,
            Err(err) => {
                tracing::warn!(download_client = client, error = %err, "{}", sweep.read_failed());
                continue;
            }
        };
        for item in swept {
            match search.remove_on_client(client, &item.id, true).await {
                Ok(()) => tracing::info!(
                    download_client = client,
                    name = %redact::log_excerpt(&item.name),
                    "{}",
                    sweep.removed(),
                ),
                Err(err) => tracing::warn!(
                    download_client = client,
                    name = %redact::log_excerpt(&item.name),
                    error = %err,
                    "{}",
                    sweep.not_removed(),
                ),
            }
        }
    }
}

fn open_handles(grabs: &[GrabRecord]) -> HashSet<(i64, &str)> {
    grabs
        .iter()
        .filter_map(|grab| {
            grab.external_id
                .as_deref()
                .map(|external_id| (grab.download_client, external_id))
        })
        .collect()
}

// A grab with no client handle cannot be correlated to the queue at all, so it
// is always read missing: past its removal grace it is retired as vanished,
// like a grab whose handle disappeared, and is not blocklisted, since only the
// handle was lost.
//
// `Queued` is waiting on the
// client's own max-active-downloads limiter, not dead, so it is never
// stall-eligible.
// A Soulseek grab uses a much longer grace than
// qBittorrent, because a just-enqueued batch legitimately stays absent from
// slskd's transfer list until a peer grants a slot.
fn classify(
    grab: &GrabRecord,
    sighting: Sighting<'_>,
    now: i64,
    started_at: i64,
    client_kind: Option<DownloadClientKind>,
    config: &ReconcileConfig,
) -> Verdict {
    match sighting {
        Sighting::InQueue(item) => classify_present(grab, item, now, started_at, config),
        Sighting::MissingSince(since) => classify_missing(since, now, client_kind, config),
    }
}

fn classify_present(
    grab: &GrabRecord,
    item: &QueueItemView,
    now: i64,
    started_at: i64,
    config: &ReconcileConfig,
) -> Verdict {
    match &item.state {
        QueueStateView::Errored {
            reason,
            cause: ErrorCause::DeadPost,
        } => Verdict::Fail(FailReason::DeadPost(ClientReportedError::new(reason))),
        QueueStateView::Errored {
            reason,
            cause: ErrorCause::Unspecified | ErrorCause::Undelivered(_),
        } => Verdict::Fail(FailReason::Errored(ClientReportedError::new(reason))),
        // Only an actively downloading torrent is stall-eligible.
        QueueStateView::Downloading => {
            classify_active(grab, item.progress, now, started_at, config)
        }
        // Completed is the import loop's success to own; Queued is waiting on the
        // client's max-active-downloads limiter (not dead); Paused is operator
        // intent; Relocating is a byte-complete torrent the client is moving —
        // structurally exempt from the stall timer (a large library move on
        // spinning disks can exceed stall_ttl at progress 1.0, and that is healthy);
        // Removed is never emitted by a live queue snapshot.
        QueueStateView::Completed
        | QueueStateView::Queued
        | QueueStateView::Paused
        | QueueStateView::Relocating
        | QueueStateView::Removed => Verdict::Leave,
    }
}

const fn restarts_stall_clock(state: &QueueStateView) -> bool {
    match state {
        QueueStateView::Queued | QueueStateView::Paused | QueueStateView::Relocating => true,
        QueueStateView::Downloading
        | QueueStateView::Completed
        | QueueStateView::Errored { .. }
        | QueueStateView::Removed => false,
    }
}

fn classify_active(
    grab: &GrabRecord,
    progress: f32,
    now: i64,
    started_at: i64,
    config: &ReconcileConfig,
) -> Verdict {
    if within_stall_window(grab, now, started_at, config.stall_ttl_secs) {
        return Verdict::Leave;
    }
    if progress < 1.0_f32 {
        Verdict::Fail(FailReason::Stalled)
    } else {
        Verdict::Leave
    }
}

// The stall clock starts at the later of the grab's last progress and its last
// waiting stamp (a waiting read or its client's re-enable; else its grab time)
// and the process start, so a stale stored anchor cannot false-stall a download
// on the first tick after a restart.
fn within_stall_window(grab: &GrabRecord, now: i64, started_at: i64, stall_ttl_secs: i64) -> bool {
    let progress_anchor = grab
        .last_progress_at
        .max(grab.last_waiting_at)
        .unwrap_or(grab.grabbed_at);
    now - progress_anchor.max(started_at) <= stall_ttl_secs
}

const fn removal_grace_for(
    client_kind: Option<DownloadClientKind>,
    config: &ReconcileConfig,
) -> i64 {
    match client_kind {
        Some(DownloadClientKind::Soulseek) => config.soulseek_removal_grace_secs,
        Some(
            DownloadClientKind::Qbittorrent
            | DownloadClientKind::Sabnzbd
            | DownloadClientKind::Nzbget,
        )
        | None => config.removal_grace_secs,
    }
}

fn classify_missing(
    since: i64,
    now: i64,
    client_kind: Option<DownloadClientKind>,
    config: &ReconcileConfig,
) -> Verdict {
    if now - since > removal_grace_for(client_kind, config) {
        Verdict::Fail(FailReason::Removed)
    } else {
        Verdict::Leave
    }
}

async fn retire_grab(
    storage: &Storage,
    search: &SearchService<'_>,
    grab: &GrabRecord,
    reason: &FailReason,
    client_kind: Option<DownloadClientKind>,
    now_dt: Timestamp,
    config: &ReconcileConfig,
) -> Result<ChildHistory, StorageError> {
    let history = ChildHistory::of(storage, grab, reason, client_kind, now_dt).await?;
    retire_in_storage(storage, grab, reason, history, now_dt).await?;
    tracing::info!(
        grab_id = grab.id,
        release_id = %grab.release_id,
        target = ?grab.media_target,
        reason = %reason.label(),
        "reconcile: retired a failed grab",
    );
    // A client-removal failure is only logged: the grab is already retired in the
    // database and must not be reconsidered.
    if reason.remove_from_client()
        && config.remove_failed_from_client
        && let Some(external_id) = grab.external_id.as_deref()
        && let Err(err) = search
            .remove_on_client(grab.download_client, external_id, true)
            .await
    {
        tracing::warn!(grab_id = grab.id, error = %err, "reconcile: could not remove failed download from client");
    }
    Ok(history)
}

// The caller flips the status after it: a crash between the two leaves the grab
// open for the next tick to replay, and the opposite order could leave a failed
// grab whose release is still acquirable.
async fn record_retirement(
    storage: &Storage,
    grab: &GrabRecord,
    reason: &FailReason,
    history: ChildHistory,
    now_dt: Timestamp,
) -> Result<(), StorageError> {
    if let Some(kind) = reason.blocklist_kind() {
        storage
            .blocklist()
            .insert_for_grab(grab, &reason.label(), now_dt.as_second(), kind)
            .await?;
    }
    if history == ChildHistory::Failed {
        record_child_failures(storage, grab, reason, now_dt).await?;
    }
    Ok(())
}

// The download itself failed, so every open grab on it ends.
async fn retire_in_storage(
    storage: &Storage,
    grab: &GrabRecord,
    reason: &FailReason,
    history: ChildHistory,
    now_dt: Timestamp,
) -> Result<(), StorageError> {
    record_retirement(storage, grab, reason, history, now_dt).await?;
    let label = reason.label();
    // Keyed by client handle where there is one, so a second same-kind client
    // holding the same info-hash is not retired with it; by row id
    // otherwise, because a grab with no handle is still a grab that failed.
    match grab.external_id.as_deref() {
        Some(external_id) if history == ChildHistory::RetryAtOnce => {
            storage
                .grab_history()
                .fail_asking_for_a_retry(
                    grab.download_client,
                    external_id,
                    &label,
                    now_dt.as_second(),
                )
                .await?;
        }
        Some(external_id) => {
            storage
                .grab_history()
                .fail_by_client_handle(
                    grab.download_client,
                    external_id,
                    &label,
                    now_dt.as_second(),
                )
                .await?;
        }
        None => {
            debug_assert_ne!(
                ChildHistory::RetryAtOnce,
                history,
                "a dead post is read off the queue by its grab's handle",
            );
            storage
                .grab_history()
                .fail_by_id(grab.id, &label, now_dt.as_second())
                .await?;
        }
    }
    Ok(())
}

/// Retire a grab whose completed download the movie or TV import loop refused:
/// a `Failed` history row for each child it covered and that grab alone
/// `failed`, its release blocklisted as `refused` says. The download is left on
/// its client, where another grab on it is still served.
pub async fn retire_refused_grab(
    storage: &Storage,
    grab: &GrabRecord,
    refused: Refused,
    now_dt: Timestamp,
) -> Result<(), StorageError> {
    let reason = refused.fail_reason();
    record_retirement(storage, grab, &reason, ChildHistory::Failed, now_dt).await?;
    storage
        .grab_history()
        .fail_by_id(grab.id, &reason.label(), now_dt.as_second())
        .await
}

// Every arm writes at most once per child per retirement: a retired torrent keeps seeding and so keeps being offered back to the loops.
async fn record_child_failures(
    storage: &Storage,
    grab: &GrabRecord,
    reason: &FailReason,
    now_dt: Timestamp,
) -> Result<(), StorageError> {
    let Some(target) = grab.media_target else {
        return Ok(());
    };
    match target.kind {
        GrabTargetKind::Movie => fail_movie_once(storage, target.id, grab, reason, now_dt).await,
        GrabTargetKind::Series => fail_covered_episodes_once(storage, grab, reason, now_dt).await,
        GrabTargetKind::Album => storage
            .track_history()
            .record_album(
                target.id,
                AlbumTracks::All,
                &AlbumEntry {
                    release_title: &grab.title,
                    grab: EntryGrab::LinkedOnce(grab.id),
                    created_at: now_dt,
                },
            )
            .await
            .map(|_written| ()),
    }
}

// The release rides in the detail, so the once check is per grab: a movie's two open grabs retiring in one tick are two misses the backoff counts.
async fn fail_movie_once(
    storage: &Storage,
    movie_id: i64,
    grab: &GrabRecord,
    reason: &FailReason,
    now_dt: Timestamp,
) -> Result<(), StorageError> {
    storage
        .movie_history()
        .record_failed_once(
            movie_id,
            MovieFailure::Retired {
                grab_id: grab.id,
                reason: &reason.label(),
                release_title: &grab.title,
            },
            now_dt,
        )
        .await
        .map(|_written| ())
}

async fn fail_covered_episodes_once(
    storage: &Storage,
    grab: &GrabRecord,
    reason: &FailReason,
    now_dt: Timestamp,
) -> Result<(), StorageError> {
    let reason = reason.label();
    let episode_ids = storage
        .episode_history()
        .episode_ids_for_grab(grab.id)
        .await?;
    for episode_id in episode_ids {
        storage
            .episode_history()
            .record_failed_once(
                episode_id,
                EpisodeFailure::Release {
                    release_title: &grab.title,
                    reason: &reason,
                    grab_id: None,
                },
                now_dt,
            )
            .await?;
    }
    Ok(())
}

#[cfg(test)]
pub mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::Sighting::InQueue as Seen;
    use super::dead_post::DeadPosts;
    use super::{
        ChildHistory, DownloadClientKind, FailReason, MissingSince, PassClock, ReconcileConfig,
        Sighting, UnusableContent, Verdict, classify, client_index, reconcile_open_grabs,
        reconcile_queue, reconcile_tick, retire_in_storage, within_stall_window,
    };
    use crate::acquire::SearchWakes;
    use crate::acquire::shared::test::ALWAYS_BLOCKED_CLIENT_URL;
    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{
        EpisodeHistoryKind, GrabStatus, GrabTargetKind, MediaType, QualityProfile, QualityTier,
    };
    use cider_download::{DownloadClient, DownloadHandle, TransferFailures, TransferOutcome};
    use cider_search::{
        AdapterCache, ErrorCause, QueueItemView, QueueStateView, SearchService, SearchServiceError,
    };
    use cider_storage::test_util::{self, Placement, TestStorage, seed_title, storage};
    use cider_storage::{
        BlocklistEntry, ClientReportedError, ConsecutiveFailures, DownloadClientUpdate, GrabRecord,
        GrabTarget, GrabbedBy, NewBlocklistEntry, NewDownloadClient, NewEpisode, NewEpisodeHistory,
        NewGrab, NewMovie, NewQualityProfile, NewRootFolder, NewSeason, NewSeries, RetryScope,
        Storage,
    };
    use cider_test_support::mocks::{
        NzbgetEdit, SabnzbdDelete, nzbget_capture, nzbget_client_row, nzbget_edits,
        nzbget_mock_serving, sabnzbd_capture, sabnzbd_client_row, sabnzbd_deletes,
        sabnzbd_mock_serving,
    };
    use futures_util::FutureExt as _;
    use jiff::{SignedDuration, Timestamp};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;
    use wiremock::matchers::{any, body_string_contains, method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const STALL_TTL_SECS: i64 = 3_600;
    const REMOVAL_GRACE_SECS: i64 = 7_200;
    const SOULSEEK_REMOVAL_GRACE_SECS: i64 = 21_600;
    const BATCH: &str = "slsk://peer/Album";
    const BATCH_FILE: &[u8] = b"audio";
    const NOW: i64 = 1_000_000;
    // A process start far enough in the past that the process-start floor never rescues a stale progress timestamp.
    const STARTED_LONG_AGO: i64 = NOW - STALL_TTL_SECS * 100;

    fn config() -> ReconcileConfig {
        ReconcileConfig {
            stall_ttl_secs: STALL_TTL_SECS,
            removal_grace_secs: REMOVAL_GRACE_SECS,
            soulseek_removal_grace_secs: SOULSEEK_REMOVAL_GRACE_SECS,
            remove_failed_from_client: true,
        }
    }

    fn grab(
        external_id: Option<&str>,
        grabbed_at: i64,
        last_progress_at: Option<i64>,
    ) -> GrabRecord {
        GrabRecord {
            id: 1,
            release_id: "rid-1".to_owned(),
            title: "The.Matrix.1999.1080p.WEB-DL".to_owned(),
            indexer: None,
            download_client: 1,
            external_id: external_id.map(ToOwned::to_owned),
            target: None,
            media_target: None,
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at,
            last_progress_at,
            last_waiting_at: None,
            failure_reason: None,
            finished_at: None,
        }
    }

    fn queue_item(state: QueueStateView, progress: f32) -> QueueItemView {
        QueueItemView {
            id: "hash-1".to_owned(),
            client_id: 1,
            name: "The.Matrix.1999.1080p.WEB-DL".to_owned(),
            client: "qbittorrent".to_owned(),
            category: "movies".to_owned(),
            progress,
            state,
            size_bytes: 100,
            downloaded_bytes: 50,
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
    fn completed_is_left() {
        let record = grab(
            Some("hash-1"),
            NOW - STALL_TTL_SECS - 1,
            Some(NOW - STALL_TTL_SECS - 1),
        );
        let item = queue_item(QueueStateView::Completed, 1.0);
        assert_eq!(
            Verdict::Leave,
            classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
        );
    }

    #[test]
    fn fresh_progress_is_left() {
        // Downloading with a progress timestamp inside the stall TTL: in-flight,
        // never re-grabbed.
        let record = grab(Some("hash-1"), NOW - STALL_TTL_SECS - 100, Some(NOW - 10));
        let item = queue_item(QueueStateView::Downloading, 0.4);
        assert_eq!(
            Verdict::Leave,
            classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
        );
    }

    #[test]
    fn null_progress_within_ttl_of_grab_is_left() {
        // A downloading torrent with no progress recorded yet, but grabbed within
        // the stall TTL: still in-flight, never re-grabbed.
        let record = grab(Some("hash-1"), NOW - 10, None);
        let item = queue_item(QueueStateView::Downloading, 0.0);
        assert_eq!(
            Verdict::Leave,
            classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
        );
    }

    #[test]
    fn stale_progress_incomplete_is_stalled() {
        let record = grab(
            Some("hash-1"),
            NOW - STALL_TTL_SECS - 100,
            Some(NOW - STALL_TTL_SECS - 1),
        );
        let item = queue_item(QueueStateView::Downloading, 0.4);
        assert_eq!(
            Verdict::Fail(FailReason::Stalled),
            classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
        );
    }

    #[test]
    fn null_progress_past_ttl_is_stalled() {
        // A downloading torrent that has never recorded progress and was grabbed
        // past the stall TTL (with an old process start) is stalled. Only
        // `Downloading` is stall-eligible — the `Queued` case is covered by
        // `queued_past_stall_ttl_is_left`.
        let record = grab(Some("hash-1"), NOW - STALL_TTL_SECS - 1, None);
        let item = queue_item(QueueStateView::Downloading, 0.0);
        assert_eq!(
            Verdict::Fail(FailReason::Stalled),
            classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
        );
    }

    #[test]
    fn stale_but_complete_bytes_is_left() {
        // Fully downloaded yet not marked Completed by the client, and past the
        // stall TTL: left for the client/import to finalize, never failed.
        let record = grab(
            Some("hash-1"),
            NOW - STALL_TTL_SECS - 100,
            Some(NOW - STALL_TTL_SECS - 1),
        );
        let item = queue_item(QueueStateView::Downloading, 1.0);
        assert_eq!(
            Verdict::Leave,
            classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
        );
    }

    #[test]
    fn errored_is_failed_with_reason() {
        let record = grab(Some("hash-1"), NOW - 10, Some(NOW - 10));
        let item = queue_item(
            QueueStateView::Errored {
                reason: "disk full".to_owned(),
                cause: ErrorCause::Unspecified,
            },
            0.4,
        );
        assert_eq!(
            Verdict::Fail(FailReason::Errored(ClientReportedError::new("disk full"))),
            classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
        );
    }

    #[test]
    fn relocating_is_left_regardless_of_duration() {
        // A `moving` torrent (files being relocated) is byte-complete and healthy.
        // A large library move on spinning disks can run far past the stall TTL at
        // progress 1.0; the reconciler must leave it structurally — never stalled,
        // never errored, never retired — rather than deleting a torrent mid-move.
        // Grabbed and last-progressed long before the stall window, with an
        // old process start so no restart grace rescues it: still left.
        let record = grab(
            Some("hash-1"),
            NOW - STALL_TTL_SECS * 10,
            Some(NOW - STALL_TTL_SECS * 10),
        );
        let item = queue_item(QueueStateView::Relocating, 1.0);
        assert_eq!(
            Verdict::Leave,
            classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config()),
        );
    }

    #[test]
    fn paused_is_left() {
        let record = grab(
            Some("hash-1"),
            NOW - STALL_TTL_SECS - 1,
            Some(NOW - STALL_TTL_SECS - 1),
        );
        let item = queue_item(QueueStateView::Paused, 0.4);
        assert_eq!(
            Verdict::Leave,
            classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
        );
    }

    #[test]
    fn absent_within_grace_is_left() {
        let record = grab(Some("hash-1"), NOW - 10, None);
        assert_eq!(
            Verdict::Leave,
            classify(
                &record,
                Sighting::MissingSince(record.grabbed_at),
                NOW,
                STARTED_LONG_AGO,
                None,
                &config()
            )
        );
    }

    #[test]
    fn soulseek_absent_past_qbt_grace_but_within_soulseek_grace_is_left() {
        // A Soulseek batch sits "Queued, Remotely" and stays
        // absent from slskd's transfer list until a peer grants an upload slot —
        // routinely past the 5-minute qBittorrent grace. Absent, older than the
        // qBittorrent grace but younger than the Soulseek grace: still in-flight,
        // left open rather than retired as vanished.
        let grabbed_at = NOW - REMOVAL_GRACE_SECS - 1;
        assert!(
            grabbed_at > NOW - SOULSEEK_REMOVAL_GRACE_SECS,
            "fixture: past the qBittorrent grace yet within the Soulseek grace",
        );
        let record = grab(Some("hash-1"), grabbed_at, None);
        assert_eq!(
            Verdict::Leave,
            classify(
                &record,
                Sighting::MissingSince(record.grabbed_at),
                NOW,
                STARTED_LONG_AGO,
                Some(DownloadClientKind::Soulseek),
                &config(),
            )
        );
    }

    #[test]
    fn qbittorrent_absent_past_grace_is_still_removed() {
        // The same absence age retires a qBittorrent grab unchanged — the per-kind
        // grace does not weaken genuine-removal detection for qBittorrent.
        let record = grab(Some("hash-1"), NOW - REMOVAL_GRACE_SECS - 1, None);
        assert_eq!(
            Verdict::Fail(FailReason::Removed),
            classify(
                &record,
                Sighting::MissingSince(record.grabbed_at),
                NOW,
                STARTED_LONG_AGO,
                Some(DownloadClientKind::Qbittorrent),
                &config(),
            )
        );
    }

    #[test]
    fn a_sabnzbd_grab_uses_the_standard_removal_grace() {
        // A SABnzbd job is listed from the moment it is added, so its absence
        // is judged on the standard grace, not Soulseek's peer-queue one.
        let record = grab(Some("SABnzbd_nzo_1"), NOW - REMOVAL_GRACE_SECS - 1, None);
        assert_eq!(
            Verdict::Fail(FailReason::Removed),
            classify(
                &record,
                Sighting::MissingSince(record.grabbed_at),
                NOW,
                STARTED_LONG_AGO,
                Some(DownloadClientKind::Sabnzbd),
                &config(),
            ),
            "a SABnzbd grab absent past the standard grace is removed"
        );
    }

    #[test]
    fn an_nzbget_grab_uses_the_standard_removal_grace() {
        // An NZBGet job is listed from the moment it is appended, so its
        // absence is judged on the standard grace, not Soulseek's one.
        let record = grab(
            Some("11:b229971d71c32687"),
            NOW - REMOVAL_GRACE_SECS - 1,
            None,
        );
        assert_eq!(
            Verdict::Fail(FailReason::Removed),
            classify(
                &record,
                Sighting::MissingSince(record.grabbed_at),
                NOW,
                STARTED_LONG_AGO,
                Some(DownloadClientKind::Nzbget),
                &config(),
            ),
            "an NZBGet grab absent past the standard grace is removed"
        );
    }

    #[test]
    fn soulseek_absent_past_soulseek_grace_is_removed() {
        // A Soulseek grab absent beyond even the long grace is genuinely gone and
        // retires — the longer window defers detection, it does not disable it.
        let record = grab(Some("hash-1"), NOW - SOULSEEK_REMOVAL_GRACE_SECS - 1, None);
        assert_eq!(
            Verdict::Fail(FailReason::Removed),
            classify(
                &record,
                Sighting::MissingSince(record.grabbed_at),
                NOW,
                STARTED_LONG_AGO,
                Some(DownloadClientKind::Soulseek),
                &config(),
            )
        );
    }

    #[test]
    fn within_stall_window_uses_grab_time_when_no_progress() {
        let record = grab(Some("hash-1"), NOW - 10, None);
        assert!(within_stall_window(
            &record,
            NOW,
            STARTED_LONG_AGO,
            STALL_TTL_SECS
        ));
        let old = grab(Some("hash-1"), NOW - STALL_TTL_SECS - 1, None);
        assert!(!within_stall_window(
            &old,
            NOW,
            STARTED_LONG_AGO,
            STALL_TTL_SECS
        ));
    }

    #[test]
    fn within_stall_window_floors_on_process_start() {
        // A progress timestamp older than the stall TTL is rescued by a recent
        // process start (the restart grace); an old process start does not rescue.
        let stale = grab(
            Some("hash-1"),
            NOW - STALL_TTL_SECS - 100,
            Some(NOW - STALL_TTL_SECS - 1),
        );
        assert!(within_stall_window(&stale, NOW, NOW - 10, STALL_TTL_SECS));
        assert!(!within_stall_window(
            &stale,
            NOW,
            STARTED_LONG_AGO,
            STALL_TTL_SECS
        ));
    }

    #[test]
    fn queued_past_stall_ttl_is_left() {
        // A queued item is waiting on the client's max-active-downloads limiter,
        // not dead — it must never be stalled, even well past the TTL.
        let record = grab(Some("hash-1"), NOW - STALL_TTL_SECS - 1, None);
        let item = queue_item(QueueStateView::Queued, 0.0);
        assert_eq!(
            Verdict::Leave,
            classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
        );
    }

    #[test]
    fn downloading_stale_progress_but_recent_start_is_left() {
        // The persisted last_progress_at is stale, but the reconciler just
        // started, so the process-start grace keeps the torrent in-flight for a
        // full TTL — no destructive false-stall on the first tick after a restart.
        let record = grab(
            Some("hash-1"),
            NOW - STALL_TTL_SECS - 100,
            Some(NOW - STALL_TTL_SECS - 1),
        );
        let item = queue_item(QueueStateView::Downloading, 0.4);
        assert_eq!(
            Verdict::Leave,
            classify(&record, Seen(&item), NOW, NOW - 10, None, &config())
        );
    }

    #[test]
    fn remove_from_client_gates_on_reason() {
        // Destructive client removal (torrent + partial files) is allowed only
        // for reasons whose files are still on the client.
        assert!(FailReason::Stalled.remove_from_client());
        assert!(FailReason::Errored(ClientReportedError::new("disk full")).remove_from_client());
        assert!(
            !FailReason::Removed.remove_from_client(),
            "a vanished download has nothing left to remove",
        );
    }

    const fn long_running(now: Timestamp, missing_since: &MissingSince) -> PassClock<'_> {
        PassClock {
            now,
            started_at: STARTED_LONG_AGO,
            missing_since,
        }
    }

    fn missing_since_grabbed(grabs: &[GrabRecord]) -> MissingSince {
        MissingSince(
            grabs
                .iter()
                .map(|grab| (grab.id, grab.grabbed_at))
                .collect(),
        )
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_second(NOW + secs).expect("timestamp")
    }

    async fn seed_open_grab(storage: &Storage, external_id: &str, grabbed_at: i64) {
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(external_id.to_owned()),
                ..test_util::new_grab(
                    &format!("rid-{external_id}"),
                    "The.Matrix.1999.1080p.WEB-DL",
                    grabbed_at,
                )
            })
            .await
            .expect("seed grab");
    }

    fn item_for(external_id: &str, state: QueueStateView) -> QueueItemView {
        QueueItemView {
            id: external_id.to_owned(),
            ..queue_item(state, 0.4)
        }
    }

    async fn pass_at(storage: &Storage, items: &[QueueItemView], now: Timestamp) {
        let grabs = storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs");
        reconcile_open_grabs(
            storage,
            &SearchService::new(storage, AdapterCache::default()),
            items,
            &grabs,
            &client_index(&[]),
            &ReconcileConfig {
                remove_failed_from_client: false,
                ..config()
            },
            long_running(now, &MissingSince::default()),
        )
        .await;
    }

    // A pass over `grabs` against the stored clients, read now, with no download
    // read missing before; what other modules' tests drive the reconciler with.
    pub async fn open_grabs_pass(
        storage: &Storage,
        search: &SearchService<'_>,
        items: &[QueueItemView],
        grabs: &[GrabRecord],
        config: &ReconcileConfig,
        started_at: i64,
    ) {
        let clients = storage
            .download_clients()
            .list()
            .await
            .map(|records| client_index(&records))
            .expect("the test storage lists its download clients");
        reconcile_open_grabs(
            storage,
            search,
            items,
            grabs,
            &clients,
            config,
            PassClock {
                now: Timestamp::now(),
                started_at,
                missing_since: &MissingSince::default(),
            },
        )
        .await;
    }

    // One pass over the open grabs as stored, now, against no client, each grab
    // read missing since it was grabbed.
    async fn pass_now(storage: &Storage, items: &[QueueItemView]) {
        let search = SearchService::new(storage, AdapterCache::default());
        let grabs = storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs");
        reconcile_open_grabs(
            storage,
            &search,
            items,
            &grabs,
            &client_index(&[]),
            &config(),
            long_running(Timestamp::now(), &missing_since_grabbed(&grabs)),
        )
        .await;
    }

    #[tokio::test]
    async fn a_job_resumed_after_waiting_past_the_ttl_gets_a_full_ttl_of_downloading() {
        // The stall clock counts only time spent downloading. A job that waited
        // (paused, queued, or relocating) for longer than the TTL is left on the
        // first pass that sees it downloading again, and retired only once it has
        // downloaded nothing for a whole TTL.
        for waiting in [
            QueueStateView::Paused,
            QueueStateView::Queued,
            QueueStateView::Relocating,
        ] {
            let label = format!("{waiting:?}");
            let TestStorage { storage, dir: _dir } = storage().await;
            seed_open_grab(&storage, "hash-resumed", NOW - 10 * STALL_TTL_SECS).await;
            let downloading = [item_for("hash-resumed", QueueStateView::Downloading)];

            pass_at(&storage, &[item_for("hash-resumed", waiting)], at(0)).await;
            pass_at(&storage, &downloading, at(60)).await;
            let first_tick_after_resume = grab_state(&storage, "hash-resumed").await;
            pass_at(&storage, &downloading, at(STALL_TTL_SECS)).await;
            let one_ttl_after_the_wait = grab_state(&storage, "hash-resumed").await;
            pass_at(&storage, &downloading, at(60 + STALL_TTL_SECS)).await;

            assert_eq!(
                [left_open(), left_open(), retired_blocklisted()],
                [
                    first_tick_after_resume,
                    one_ttl_after_the_wait,
                    grab_state(&storage, "hash-resumed").await,
                ],
                "a job resumed from {label} stalls only after a full TTL of downloading",
            );
            storage.close().await;
        }
    }

    #[tokio::test]
    async fn reading_a_job_waiting_never_dates_its_download_progress() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_open_grab(&storage, "hash-waiting", NOW).await;

        pass_at(
            &storage,
            &[item_for("hash-waiting", QueueStateView::Queued)],
            at(60),
        )
        .await;

        let grab = storage
            .grab_history()
            .by_external_id("hash-waiting")
            .await
            .expect("grab lookup")
            .expect("grab row");
        assert_eq!(
            (None, Some(NOW + 60)),
            (grab.last_progress_at, grab.last_waiting_at),
            "a queued read restarts the stall clock without claiming the bytes moved",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_job_downloading_without_progress_throughout_stalls_after_the_ttl() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_open_grab(&storage, "hash-dead", NOW).await;
        let downloading = [item_for("hash-dead", QueueStateView::Downloading)];

        pass_at(&storage, &downloading, at(60)).await;
        let within_ttl = grab_state(&storage, "hash-dead").await;
        pass_at(&storage, &downloading, at(STALL_TTL_SECS + 1)).await;

        assert_eq!(
            (left_open(), retired_blocklisted()),
            (within_ttl, grab_state(&storage, "hash-dead").await),
            "a job that never progresses is left within the TTL, then retired",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_job_queued_behind_another_is_never_retired() {
        // The client's max-active-downloads limiter holds one job queued while
        // another downloads; however long it waits, it is never stalled.
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_open_grab(&storage, "hash-active", NOW).await;
        seed_open_grab(&storage, "hash-queued", NOW - 10 * STALL_TTL_SECS).await;
        let queue = [
            item_for("hash-active", QueueStateView::Downloading),
            item_for("hash-queued", QueueStateView::Queued),
        ];

        for secs in [0, 5 * STALL_TTL_SECS, 10 * STALL_TTL_SECS] {
            // The active job advances between passes, as the queue poll records.
            storage
                .grab_history()
                .touch_progress(1, "hash-active", NOW + secs)
                .await
                .expect("stamp progress");
            pass_at(&storage, &queue, at(secs)).await;
        }

        assert_eq!(
            [left_open(), left_open()],
            [
                grab_state(&storage, "hash-active").await,
                grab_state(&storage, "hash-queued").await,
            ],
            "the downloading job and the job queued behind it both stay open",
        );
        storage.close().await;
    }

    async fn failure_reason_of(storage: &Storage, external_id: &str) -> Option<String> {
        storage
            .grab_history()
            .by_external_id(external_id)
            .await
            .expect("grab lookup")
            .expect("grab row")
            .failure_reason
    }

    #[tokio::test]
    async fn a_vanished_retirement_records_why_on_the_grab() {
        // A vanished retirement deliberately writes no blocklist row.
        let TestStorage { storage, dir: _dir } = storage().await;
        let record = storage
            .grab_history()
            .insert(&NewGrab {
                indexer: Some("rutracker".to_owned()),
                external_id: Some("hash-vanished-trace".to_owned()),
                ..test_util::new_grab(
                    "rid-vanished-trace",
                    "Gone.Torrent.2024",
                    NOW - REMOVAL_GRACE_SECS - 1,
                )
            })
            .await
            .expect("insert grab");

        retire_in_storage(
            &storage,
            &record,
            &FailReason::Removed,
            ChildHistory::Failed,
            Timestamp::now(),
        )
        .await
        .expect("retire");

        assert!(
            storage
                .blocklist()
                .list()
                .await
                .expect("blocklist")
                .is_empty(),
            "a vanished release stays acquirable",
        );
        assert_eq!(
            Some(FailReason::Removed.label()),
            failure_reason_of(&storage, "hash-vanished-trace").await,
            "but the grab records why it was retired",
        );
    }

    #[tokio::test]
    async fn a_stalled_release_is_blocklisted_for_fourteen_days_and_an_operators_delete_for_good() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now();
        for (release_id, days_ago) in [("rid-stalled-long-ago", 15), ("rid-stalled-lately", 13)] {
            let grab = storage
                .grab_history()
                .insert(&NewGrab {
                    external_id: Some(format!("hash-{release_id}")),
                    ..test_util::new_grab(
                        release_id,
                        "Dead.Swarm.2024",
                        (now - SignedDuration::from_hours(24 * (days_ago + 1))).as_second(),
                    )
                })
                .await
                .expect("insert grab");
            retire_in_storage(
                &storage,
                &grab,
                &FailReason::Stalled,
                ChildHistory::Failed,
                now - SignedDuration::from_hours(24 * days_ago),
            )
            .await
            .expect("retire");
        }
        storage
            .blocklist()
            .insert(&NewBlocklistEntry {
                release_id: "rid-deleted-by-operator".to_owned(),
                title: None,
                target: None,
                reason: "deleted by operator".to_owned(),
                indexer: None,
                blocklisted_at: (now - SignedDuration::from_hours(24 * 15)).as_second(),
            })
            .await
            .expect("the operator's entry lands");

        tick(&storage, NOW).await;

        let kept = storage
            .blocklist()
            .release_ids()
            .await
            .expect("release_ids");
        assert_eq!(
            [false, true, true],
            [
                "rid-stalled-long-ago",
                "rid-stalled-lately",
                "rid-deleted-by-operator"
            ]
            .map(|release_id| kept.contains(release_id)),
            "only the stall older than fourteen days is dropped",
        );
    }

    #[test]
    fn a_handleless_grab_is_classified_retirable_once_past_the_grace() {
        // A grab with no handle can
        // never be correlated to a queue item, so it can never be observed
        // completing — left open it wedges its target behind the no-double-grab
        // gate forever. Asserted at `classify`, because a test that calls
        // `retire_in_storage` directly passes whether or not the loop ever
        // produces the verdict that reaches it.
        let young = grab(None, NOW - REMOVAL_GRACE_SECS + 1, None);
        assert_eq!(
            Verdict::Leave,
            classify(
                &young,
                Sighting::MissingSince(young.grabbed_at),
                NOW,
                STARTED_LONG_AGO,
                None,
                &config()
            ),
            "inside the grace window the handle may still be reported",
        );

        let old = grab(None, NOW - REMOVAL_GRACE_SECS - 1, None);
        assert_eq!(
            Verdict::Fail(FailReason::Removed),
            classify(
                &old,
                Sighting::MissingSince(old.grabbed_at),
                NOW,
                STARTED_LONG_AGO,
                None,
                &config()
            ),
            "past it there is nothing left to correlate against",
        );
    }

    #[tokio::test]
    async fn a_grab_with_no_client_handle_still_leaves_a_trace() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let record = storage
            .grab_history()
            .insert(&NewGrab {
                indexer: Some("mixtapetorrent".to_owned()),
                ..test_util::new_grab(
                    "rid-no-handle",
                    "Handleless.Release.2024",
                    NOW - REMOVAL_GRACE_SECS - 1,
                )
            })
            .await
            .expect("insert grab");

        retire_in_storage(
            &storage,
            &record,
            &FailReason::Stalled,
            ChildHistory::Failed,
            Timestamp::now(),
        )
        .await
        .expect("retire");

        assert!(
            storage
                .grab_history()
                .open_grabs()
                .await
                .expect("open grabs")
                .is_empty(),
            "the handleless grab is retired, not left open forever",
        );
        let listed = storage.blocklist().list().await.expect("blocklist");
        assert_eq!(1, listed.len(), "a stalled retirement blocklists");
        assert_eq!(
            Some("mixtapetorrent".to_owned()),
            listed[0].indexer,
            "and the entry names the indexer that produced it",
        );
        let reloaded = storage
            .grab_history()
            .by_id(record.id)
            .await
            .expect("grab lookup")
            .expect("grab row");
        assert_eq!(Some(FailReason::Stalled.label()), reloaded.failure_reason);
    }

    #[tokio::test]
    async fn the_client_error_text_survives_onto_the_grab() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let record = storage
            .grab_history()
            .insert(&NewGrab {
                indexer: Some("rutracker".to_owned()),
                external_id: Some("hash-errored".to_owned()),
                ..test_util::new_grab("rid-errored", "Broken.Release.2024", NOW)
            })
            .await
            .expect("insert grab");

        let reason = FailReason::Errored(ClientReportedError::new(
            "torrent not registered with this tracker",
        ));
        retire_in_storage(
            &storage,
            &record,
            &reason,
            ChildHistory::Failed,
            Timestamp::now(),
        )
        .await
        .expect("retire");

        let recorded = failure_reason_of(&storage, "hash-errored")
            .await
            .expect("a reason is recorded");
        assert!(
            recorded.contains("torrent not registered with this tracker"),
            "the tracker's own words survive: {recorded}",
        );
    }

    #[tokio::test]
    async fn vanished_grab_retires_and_flips_status_but_does_not_blocklist() {
        // A vanished (Removed) download was deleted OUTSIDE cider
        // (operator/cron cleanup), so the release was often good and must stay
        // acquirable — the retire flips the status but must NOT blocklist.
        let TestStorage { storage, dir: _dir } = storage().await;
        let new_grab = NewGrab {
            external_id: Some("hash-vanished".to_owned()),
            ..test_util::new_grab(
                "rid-vanished",
                "Gone.Torrent.2024",
                NOW - REMOVAL_GRACE_SECS - 1,
            )
        };
        let record = storage
            .grab_history()
            .insert(&new_grab)
            .await
            .expect("insert grab");

        let verdict = classify(
            &record,
            Sighting::MissingSince(record.grabbed_at),
            NOW,
            STARTED_LONG_AGO,
            None,
            &config(),
        );
        assert_eq!(Verdict::Fail(FailReason::Removed), verdict);
        let Verdict::Fail(reason) = verdict else {
            panic!("expected a failure verdict");
        };

        retire_in_storage(
            &storage,
            &record,
            &reason,
            ChildHistory::Failed,
            Timestamp::now(),
        )
        .await
        .expect("retire");

        assert!(
            storage
                .grab_history()
                .open_grabs()
                .await
                .expect("open grabs")
                .is_empty(),
            "the retired grab must no longer be open",
        );
        // But the release is NOT blocklisted — it may have been a good release the
        // external cleanup deleted, so it stays re-acquirable.
        assert!(
            !storage
                .blocklist()
                .release_ids()
                .await
                .expect("release_ids")
                .contains("rid-vanished"),
            "a vanished release must NOT be blocklisted",
        );
    }

    #[tokio::test]
    async fn stalled_grab_is_blocklisted_on_retire() {
        // A stalled/errored retire IS a release-quality
        // signal and still blocklists.
        let TestStorage { storage, dir: _dir } = storage().await;
        let record = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-stalled".to_owned()),
                ..test_util::new_grab("rid-stalled", "Dead.Swarm.2024", NOW)
            })
            .await
            .expect("insert grab");
        retire_in_storage(
            &storage,
            &record,
            &FailReason::Stalled,
            ChildHistory::Failed,
            Timestamp::now(),
        )
        .await
        .expect("retire");
        assert!(
            storage
                .blocklist()
                .release_ids()
                .await
                .expect("release_ids")
                .contains("rid-stalled"),
            "a stalled release stays blocklisted (a real release-quality signal)",
        );
    }

    #[tokio::test]
    async fn vanished_series_grab_still_records_child_failures_without_blocklisting() {
        // A vanished retire skips the blocklist but
        // STILL writes the per-child Failed history so the backoff counts it.
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episode_id) = seed_series(&storage, 7).await;
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-vs".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
                ..test_util::new_grab(
                    "rid-vanished-series",
                    "Show.S01.1080p",
                    NOW - REMOVAL_GRACE_SECS - 1,
                )
            })
            .await
            .expect("grab");
        storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: None,
                quality: None,
                error: None,
                grab_id: Some(grab.id),
                created_at: Timestamp::from_second(200).expect("ts"),
            })
            .await
            .expect("grabbed row");

        retire_in_storage(
            &storage,
            &grab,
            &FailReason::Removed,
            ChildHistory::Failed,
            Timestamp::now(),
        )
        .await
        .expect("retire");

        assert!(
            !storage
                .blocklist()
                .release_ids()
                .await
                .expect("release_ids")
                .contains("rid-vanished-series"),
            "vanished: not blocklisted",
        );
        let failed = storage
            .episode_history()
            .by_episode(episode_id)
            .await
            .expect("history")
            .into_iter()
            .filter(|row| row.kind == EpisodeHistoryKind::Failed)
            .count();
        assert_eq!(
            1, failed,
            "the covered episode still gets a Failed row for the backoff"
        );
    }

    #[tokio::test]
    async fn retiring_the_same_series_grab_twice_writes_one_child_failure() {
        // A still-seeding retired grab keeps reappearing as a completed
        // download, so retirement runs again over the same grab and the same
        // covered episodes. The per-child write is idempotent: an unchanged retirement adds
        // nothing.
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episode_id) = seed_series(&storage, 11).await;
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-reretire".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
                ..test_util::new_grab("rid-reretire", "Show.S01.1080p", NOW)
            })
            .await
            .expect("grab");
        storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: None,
                quality: None,
                error: None,
                grab_id: Some(grab.id),
                created_at: Timestamp::from_second(200).expect("ts"),
            })
            .await
            .expect("grabbed row");

        let first = Timestamp::from_second(300).expect("ts");
        let second = Timestamp::from_second(900).expect("ts");
        retire_in_storage(
            &storage,
            &grab,
            &FailReason::Unusable(UnusableContent::NoWantedEpisode),
            ChildHistory::Failed,
            first,
        )
        .await
        .expect("first retire");
        retire_in_storage(
            &storage,
            &grab,
            &FailReason::Unusable(UnusableContent::NoWantedEpisode),
            ChildHistory::Failed,
            second,
        )
        .await
        .expect("second retire");

        let failures: Vec<_> = storage
            .episode_history()
            .by_episode(episode_id)
            .await
            .expect("history")
            .into_iter()
            .filter(|row| row.kind == EpisodeHistoryKind::Failed)
            .collect();
        assert_eq!(
            1,
            failures.len(),
            "a repeated retirement of the same grab adds no second Failed row",
        );
        assert_eq!(
            first, failures[0].created_at,
            "the surviving row keeps its original timestamp, so the damper's streak \
             clock is not refreshed by the re-walk",
        );
    }

    #[tokio::test]
    async fn an_errored_retirement_redacts_the_client_text_everywhere_it_lands() {
        // The client's error reaches three columns, not one: the grab's
        // `failure_reason`, the blocklist entry's `reason`, and the per-child
        // `Failed` history detail. A private tracker quotes its announce URL back
        // on a refusal, so an unredacted copy in any of them persists a passkey.
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                indexer: Some("rutracker".to_owned()),
                external_id: Some("hash-passkey".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: movie_id,
                }),
                ..test_util::new_grab("rid-passkey", "The.Matrix.1999.1080p", NOW)
            })
            .await
            .expect("grab");

        // Three shapes in one message: the passkey in a query, the same secret
        // in a PATH segment (which the display-form redactor deliberately keeps),
        // and in userinfo. All three must be gone from all three columns.
        let reason = FailReason::Errored(ClientReportedError::new(
            "tracker error: https://t.example/announce?passkey=s3cr3t&uid=9              https://t.example/s3cr3t/announce https://user:s3cr3t@t.example/a (403)",
        ));
        retire_in_storage(
            &storage,
            &grab,
            &reason,
            ChildHistory::Failed,
            Timestamp::now(),
        )
        .await
        .expect("retire");

        let stored_reason = failure_reason_of(&storage, "hash-passkey")
            .await
            .expect("a reason is recorded");
        let blocklisted = storage.blocklist().list().await.expect("blocklist");
        let detail = storage
            .movie_history()
            .by_movie(movie_id)
            .await
            .expect("history")
            .into_iter()
            .find(|row| row.event == cider_core::MovieHistoryKind::Failed)
            .and_then(|row| row.detail)
            .expect("a child failure is recorded");

        assert_eq!(1, blocklisted.len(), "an errored retirement blocklists");
        for landed in [
            stored_reason.as_str(),
            blocklisted[0].reason.as_str(),
            detail.as_str(),
        ] {
            assert!(
                !landed.contains("s3cr3t"),
                "the passkey must not be persisted: {landed}"
            );
            assert!(
                landed.contains("https://t.example/<redacted>"),
                "the tracker host survives, its path and query do not: {landed}"
            );
            assert!(
                landed.contains("https://<redacted>@t.example/<redacted>"),
                "userinfo is dropped too: {landed}"
            );
            assert!(
                landed.contains("403"),
                "the diagnosis around it survives: {landed}"
            );
        }
    }

    #[tokio::test]
    async fn a_replayed_retirement_dedups_through_the_storage_sanitiser() {
        // The dedup compares against the STORED column, which the repos fold on
        // write. Both inputs here make that fold non-trivial: a client error long
        // enough to trip the length cap, and a release title carrying a
        // whitespace run the fold collapses. Comparing the composed-but-unfolded
        // text would read "not recorded" on every replay and append a duplicate
        // `Failed` per child forever.
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let (series_id, episode_id) = seed_series(&storage, 21).await;
        let long_error = format!("tracker said: {}", "why ".repeat(400));

        for (target, target_id, external_id) in [
            (GrabTargetKind::Movie, movie_id, "hash-fold-movie"),
            (GrabTargetKind::Series, series_id, "hash-fold-series"),
        ] {
            let grab = storage
                .grab_history()
                .insert(&NewGrab {
                    external_id: Some(external_id.to_owned()),
                    media_target: Some(GrabTarget {
                        kind: target,
                        id: target_id,
                    }),
                    ..test_util::new_grab(
                        &format!("rid-fold-{external_id}"),
                        "The   Matrix    1999  1080p",
                        NOW,
                    )
                })
                .await
                .expect("grab");
            if matches!(target, GrabTargetKind::Series) {
                storage
                    .episode_history()
                    .record(&NewEpisodeHistory {
                        episode_id,
                        kind: EpisodeHistoryKind::Grabbed,
                        release_title: Some("The   Matrix    1999  1080p".to_owned()),
                        quality: None,
                        error: None,
                        grab_id: Some(grab.id),
                        created_at: Timestamp::from_second(NOW).expect("ts"),
                    })
                    .await
                    .expect("grabbed row");
            }
            let reason = FailReason::Errored(ClientReportedError::new(&long_error));
            // Both retirements land AFTER the seeded `Grabbed` row, so the
            // second one's newest row is the `Failed` row the first one wrote —
            // the row the dedup is supposed to recognise.
            for secs in [NOW + 300, NOW + 900] {
                retire_in_storage(
                    &storage,
                    &grab,
                    &reason,
                    ChildHistory::Failed,
                    Timestamp::from_second(secs).expect("ts"),
                )
                .await
                .expect("retire");
            }
        }

        let movie_failures = storage
            .movie_history()
            .by_movie(movie_id)
            .await
            .expect("movie history")
            .into_iter()
            .filter(|row| row.event == cider_core::MovieHistoryKind::Failed)
            .count();
        assert_eq!(1, movie_failures, "the movie arm dedups a replay");

        let episode_failures = storage
            .episode_history()
            .by_episode(episode_id)
            .await
            .expect("episode history")
            .into_iter()
            .filter(|row| matches!(row.kind, EpisodeHistoryKind::Failed))
            .count();
        assert_eq!(1, episode_failures, "the episode arm dedups a replay");
    }

    #[tokio::test]
    async fn a_replay_dedups_when_the_cap_falls_on_a_quoted_url() {
        // The sharpest shape of the same bug: the retirement label's 35-char
        // prefix shifts the client's quoted announce URL onto the cap boundary.
        // A character cut there leaves the truncation marker glued to a
        // URL-shaped token, which the repo's own fold re-reads as a URL and
        // rewrites — so the stored column and the composed comparison value
        // differ and every replay writes another `Failed` row.
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episode_id) = seed_series(&storage, 22).await;
        // 429 places the URL token's last character exactly on the cut.
        let client_error = format!(
            "{} https://tracker.example/aaaaaaaa/announce?passkey=s3cr3t tail",
            "y".repeat(429)
        );
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-cap-url".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
                ..test_util::new_grab("rid-cap-url", "Show.S01.1080p", NOW)
            })
            .await
            .expect("grab");
        storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: Some("Show.S01.1080p".to_owned()),
                quality: None,
                error: None,
                grab_id: Some(grab.id),
                created_at: Timestamp::from_second(NOW).expect("ts"),
            })
            .await
            .expect("grabbed row");

        let reason = FailReason::Errored(ClientReportedError::new(&client_error));
        for secs in [NOW + 300, NOW + 900] {
            retire_in_storage(
                &storage,
                &grab,
                &reason,
                ChildHistory::Failed,
                Timestamp::from_second(secs).expect("ts"),
            )
            .await
            .expect("retire");
        }

        let rows: Vec<_> = storage
            .episode_history()
            .by_episode(episode_id)
            .await
            .expect("episode history")
            .into_iter()
            .filter(|row| matches!(row.kind, EpisodeHistoryKind::Failed))
            .collect();
        assert_eq!(1, rows.len(), "a replay adds no second row");
        let stored = rows[0].error.as_deref().unwrap_or_default();
        assert!(
            !stored.contains("s3cr3t"),
            "and the passkey is still gone: {stored}"
        );
    }

    #[tokio::test]
    async fn retiring_a_movie_grab_twice_writes_one_child_failure() {
        // The same idempotency on the movie arm: its loop shares `loop_claim` and
        // this retirement seam, so it could spray the identical duplicate trail.
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-movie-reretire".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: movie_id,
                }),
                ..test_util::new_grab("rid-movie-reretire", "The.Matrix.1999.1080p", NOW)
            })
            .await
            .expect("grab");

        for secs in [300, 900] {
            retire_in_storage(
                &storage,
                &grab,
                &FailReason::Unusable(UnusableContent::NoWantedEpisode),
                ChildHistory::Failed,
                Timestamp::from_second(secs).expect("ts"),
            )
            .await
            .expect("retire");
        }

        let failures = storage
            .movie_history()
            .by_movie(movie_id)
            .await
            .expect("history")
            .into_iter()
            .filter(|row| row.event == cider_core::MovieHistoryKind::Failed)
            .count();
        assert_eq!(
            1, failures,
            "a repeated retirement of the same grab adds no second Failed row",
        );
    }

    #[tokio::test]
    async fn two_movie_grabs_retired_together_each_write_their_own_failure() {
        // The dedup must be per (child, grab), not per (child, reason): a movie can
        // carry two open grabs at once, and both
        // retiring in one tick are two real misses. Collapsing them would under-count
        // the backoff, which damps on the failure streak's length.
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let mut grabs = Vec::new();
        for release in ["The.Matrix.1999.1080p", "The.Matrix.1999.2160p"] {
            grabs.push(
                storage
                    .grab_history()
                    .insert(&NewGrab {
                        external_id: Some(format!("hash-{release}")),
                        media_target: Some(GrabTarget {
                            kind: GrabTargetKind::Movie,
                            id: movie_id,
                        }),
                        ..test_util::new_grab(&format!("rid-{release}"), release, NOW)
                    })
                    .await
                    .expect("grab"),
            );
        }

        let now = Timestamp::from_second(300).expect("ts");
        for grab in &grabs {
            retire_in_storage(
                &storage,
                grab,
                &FailReason::Stalled,
                ChildHistory::Failed,
                now,
            )
            .await
            .expect("retire");
        }

        let failures = storage
            .movie_history()
            .by_movie(movie_id)
            .await
            .expect("history")
            .into_iter()
            .filter(|row| row.event == cider_core::MovieHistoryKind::Failed)
            .count();
        assert_eq!(
            2, failures,
            "two distinct grabs failing the same movie are two misses, not one",
        );
    }

    async fn open_grab_of(storage: &Storage, target: GrabTarget, handle: &str) -> GrabRecord {
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(handle.to_owned()),
                media_target: Some(target),
                ..test_util::new_grab(&format!("rid-{handle}"), "Gone.Title.2024.1080p", NOW)
            })
            .await
            .expect("insert grab")
    }

    async fn retire_stalled(
        storage: &Storage,
        grab: &GrabRecord,
    ) -> (Result<(), String>, GrabRecord, Vec<BlocklistEntry>) {
        let outcome = retire_in_storage(
            storage,
            grab,
            &FailReason::Stalled,
            ChildHistory::Failed,
            at(0),
        )
        .await
        .map_err(|err| err.to_string());
        let row = storage
            .grab_history()
            .by_id(grab.id)
            .await
            .expect("grab lookup")
            .expect("grab row");
        (
            outcome,
            row,
            storage.blocklist().list().await.expect("blocklist"),
        )
    }

    fn retired_detached(grab: GrabRecord) -> (Result<(), String>, GrabRecord, Vec<BlocklistEntry>) {
        (
            Ok(()),
            GrabRecord {
                status: GrabStatus::Failed,
                failure_reason: Some(FailReason::Stalled.label()),
                finished_at: Some(NOW),
                media_target: None,
                ..grab
            },
            Vec::new(),
        )
    }

    #[tokio::test]
    async fn a_retirement_whose_movie_is_gone_completes_detached_and_blocklists_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let grab = open_grab_of(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            },
            "hash-gone-movie",
        )
        .await;
        cider_test_support::delete_behind_the_repo(&storage, "movies", movie_id).await;

        assert_eq!(
            retired_detached(grab.clone()),
            retire_stalled(&storage, &grab).await,
            "the retirement of a gone movie's grab completes, fails and detaches the grab, \
             and blocklists nothing for a title that no longer exists",
        );
    }

    #[tokio::test]
    async fn a_retirement_whose_series_is_gone_completes_detached_and_blocklists_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, _episode) = seed_series(&storage, 1).await;
        let grab = open_grab_of(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            },
            "hash-gone-series",
        )
        .await;
        cider_test_support::delete_behind_the_repo(&storage, "series", series_id).await;

        assert_eq!(
            retired_detached(grab.clone()),
            retire_stalled(&storage, &grab).await,
            "the retirement of a gone series' grab fails and detaches it and blocklists nothing",
        );
    }

    #[tokio::test]
    async fn a_retirement_whose_album_is_gone_completes_detached_and_blocklists_nothing() {
        const GONE_ALBUM: i64 = 999;
        let TestStorage { storage, dir: _dir } = storage().await;
        let album = GrabTarget {
            kind: GrabTargetKind::Album,
            id: GONE_ALBUM,
        };
        seed_title(&storage, album).await;
        let grab = open_grab_of(&storage, album, "hash-gone-album").await;
        cider_test_support::delete_behind_the_repo(&storage, "albums", GONE_ALBUM).await;

        assert_eq!(
            retired_detached(grab.clone()),
            retire_stalled(&storage, &grab).await,
            "the retirement of a gone album's grab fails and detaches it and blocklists nothing",
        );
    }

    #[tokio::test]
    async fn a_stale_retirement_writes_nothing_against_the_movie_that_took_the_freed_id() {
        // The retirement acts on the grab the tick read. A movie delete landing
        // after that read retires the grab itself, and the next movie added
        // takes the freed id: the stale retirement's blocklist row and
        // Failed history would otherwise land on that newcomer.
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let stale = open_grab_of(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            },
            "hash-stale",
        )
        .await;
        storage
            .movies()
            .delete(movie_id)
            .await
            .expect("delete movie");
        let newcomer = seed_movie_rooted(&storage, "/data/movies-2").await;
        assert_eq!(movie_id, newcomer, "the freed id is reused");

        let (outcome, _grab, blocklist) = retire_stalled(&storage, &stale).await;
        let history = storage
            .movie_history()
            .by_movie(newcomer)
            .await
            .expect("history");

        assert_eq!(
            (Ok(()), true, true),
            (outcome, blocklist.is_empty(), history.is_empty()),
            "the stale retirement completes and writes neither a blocklist row nor a Failed \
             row against the newcomer",
        );
    }

    async fn seed_movie(storage: &Storage) -> i64 {
        seed_movie_rooted(storage, "/data/movies").await
    }

    async fn seed_movie_rooted(storage: &Storage, root_path: &str) -> i64 {
        let placement = Placement::seed(
            storage,
            root_path,
            test_util::quality_profile(
                "P-movies",
                MediaType::Movies,
                &[QualityTier::WebDl1080p],
                QualityTier::WebDl1080p,
            ),
        )
        .await;
        storage
            .movies()
            .create(&NewMovie {
                year: Some(1999),
                ..test_util::new_movie(603, "The Matrix", placement)
            })
            .await
            .expect("movie")
            .id
    }

    async fn seed_series(storage: &Storage, tvdb: u32) -> (i64, i64) {
        let placement = Placement::seed(
            storage,
            &format!("/data/tv-{tvdb}"),
            test_util::quality_profile(
                &format!("P-{tvdb}"),
                MediaType::Tv,
                &[QualityTier::WebDl1080p],
                QualityTier::WebDl1080p,
            ),
        )
        .await;
        let series = storage
            .series()
            .create(&NewSeries {
                year: Some(2020),
                ..test_util::new_series(tvdb, "Series", placement)
            })
            .await
            .expect("series");
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: series.id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season");
        let episode = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number: 1,
                absolute_number: Some(1),
                title: None,
                aired_at: Some(Timestamp::from_second(100).expect("ts")),
                monitored: true,
            })
            .await
            .expect("episode");
        (series.id, episode.id)
    }

    #[tokio::test]
    async fn absent_series_grab_retires_even_after_the_series_was_deleted() {
        // A series-targeted grab that vanished past the removal grace must retire
        // cleanly even when the series (and its CASCADE-deleted episodes + history)
        // has since been removed from the library — the child-failure write finds
        // no covered episodes and completes without error.
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episode_id) = seed_series(&storage, 1).await;
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-series".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
                ..test_util::new_grab(
                    "rid-series",
                    "Series.S01.1080p",
                    NOW - REMOVAL_GRACE_SECS - 1,
                )
            })
            .await
            .expect("insert grab");
        // The grab covers the episode (a Grabbed history row linked to it).
        storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: None,
                quality: None,
                error: None,
                grab_id: Some(grab.id),
                created_at: Timestamp::from_second(200).expect("ts"),
            })
            .await
            .expect("grabbed row");
        // Now the series is removed from the library (CASCADE deletes episodes +
        // their history) — but the grab row survives, naming no series. Behind
        // the repo, whose delete would retire the grab itself, after the tick
        // read the grab.
        cider_test_support::delete_behind_the_repo(&storage, "series", series_id).await;

        let search = SearchService::new(&storage, AdapterCache::default());
        let grabs = [grab];
        reconcile_open_grabs(
            &storage,
            &search,
            &[],
            &grabs,
            &client_index(&[]),
            &config(),
            long_running(Timestamp::now(), &missing_since_grabbed(&grabs)),
        )
        .await;

        assert!(
            storage
                .grab_history()
                .open_grabs()
                .await
                .expect("open grabs")
                .is_empty(),
            "the grab retires cleanly despite the deleted series",
        );
        assert!(
            !storage
                .blocklist()
                .release_ids()
                .await
                .expect("release_ids")
                .contains("rid-series"),
            "a vanished release is not blocklisted",
        );
    }

    #[tokio::test]
    async fn two_open_grabs_sharing_one_handle_both_retire_when_absent() {
        // qBittorrent dedups a re-grab onto one info-hash, leaving two open grabs
        // on the same handle. When it vanishes, BOTH must retire — the older
        // one must not be stranded open forever.
        let TestStorage { storage, dir: _dir } = storage().await;
        let insert = |release_id: &str, grabbed_at: i64| {
            let storage = &storage;
            let release_id = release_id.to_owned();
            async move {
                storage
                    .grab_history()
                    .insert(&NewGrab {
                        external_id: Some("hash-dup".to_owned()),
                        ..test_util::new_grab(&release_id, "Dup.Torrent.2024", grabbed_at)
                    })
                    .await
                    .expect("insert grab")
            }
        };
        let older = insert("rid-older", NOW - REMOVAL_GRACE_SECS - 100).await;
        let newer = insert("rid-newer", NOW - REMOVAL_GRACE_SECS - 1).await;

        // open_grabs orders newest-first, matching the loop's real input.
        pass_now(&storage, &[]).await;

        assert!(
            storage
                .grab_history()
                .open_grabs()
                .await
                .expect("open grabs")
                .is_empty(),
            "both duplicate grabs on the shared handle retire; none stranded open",
        );
        assert_eq!(
            GrabStatus::Failed,
            storage
                .grab_history()
                .by_id(older.id)
                .await
                .expect("by_id")
                .expect("some")
                .status,
        );
        assert_eq!(
            GrabStatus::Failed,
            storage
                .grab_history()
                .by_id(newer.id)
                .await
                .expect("by_id")
                .expect("some")
                .status,
        );
    }

    #[tokio::test]
    async fn two_clients_sharing_one_hash_are_judged_and_retired_independently() {
        // Two enabled clients of the same kind each hold the same info-hash
        // for a separate physical download. The reconciler must judge each grab
        // against ITS OWN client's queue item — an errored download on client 1 is
        // retired while a byte-complete one on client 2 is left, and retiring
        // client 1's grab must not cross-flip or blocklist client 2's.
        // (Errored/Completed are clock-independent, unlike the
        // stall path.)
        let TestStorage { storage, dir: _dir } = storage().await;
        let errored = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-dup".to_owned()),
                ..test_util::new_grab("rid-errored", "Dead.On.One.2024", NOW)
            })
            .await
            .expect("client-1 grab");
        let healthy = storage
            .grab_history()
            .insert(&NewGrab {
                download_client: 2,
                external_id: Some("hash-dup".to_owned()),
                ..test_util::new_grab("rid-healthy", "Alive.On.Two.2024", NOW)
            })
            .await
            .expect("client-2 grab");

        // The same info-hash sits in both clients' queues: errored on client 1,
        // byte-complete (import's to own) on client 2.
        let on_one = QueueItemView {
            client_id: 1,
            id: "hash-dup".to_owned(),
            ..queue_item(
                QueueStateView::Errored {
                    reason: "disk full".to_owned(),
                    cause: ErrorCause::Unspecified,
                },
                0.4,
            )
        };
        let on_two = QueueItemView {
            client_id: 2,
            id: "hash-dup".to_owned(),
            ..queue_item(QueueStateView::Completed, 1.0)
        };

        pass_now(&storage, &[on_one, on_two]).await;

        assert_eq!(
            GrabStatus::Failed,
            storage
                .grab_history()
                .by_id(errored.id)
                .await
                .expect("by_id")
                .expect("some")
                .status,
            "the errored grab on client 1 is retired",
        );
        assert_eq!(
            GrabStatus::Grabbed,
            storage
                .grab_history()
                .by_id(healthy.id)
                .await
                .expect("by_id")
                .expect("some")
                .status,
            "the healthy grab on client 2 is judged against its own queue item and left open",
        );
        let blocklisted = storage
            .blocklist()
            .release_ids()
            .await
            .expect("release_ids");
        assert!(
            blocklisted.contains("rid-errored"),
            "the errored release is blocklisted",
        );
        assert!(
            !blocklisted.contains("rid-healthy"),
            "client 2's healthy release is not blocklisted by client 1's retirement",
        );
    }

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
            grab_status(&storage, client).await,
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
        let client =
            seed_download_client(&storage, DownloadClientKind::Soulseek, &slskd, None).await;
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

    async fn grab_status(storage: &Storage, client: i64) -> GrabStatus {
        storage
            .grab_history()
            .on_client_handle(client, BATCH)
            .await
            .expect("grab lookup")
            .first()
            .expect("grab row")
            .status
    }

    async fn seed_album_with_a_track(storage: &Storage) -> i64 {
        let created_at = Timestamp::from_second(1).expect("ts");
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/music".to_owned(),
                media_type: MediaType::Music,
                created_at,
            })
            .await
            .expect("root");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    upgrade_allowed: false,
                    ..test_util::quality_profile(
                        "P-music",
                        MediaType::Music,
                        &[QualityTier::Flac],
                        QualityTier::Flac,
                    )
                },
                created_at,
            })
            .await
            .expect("profile");
        let metadata = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")
            .first()
            .expect("a seeded metadata profile")
            .id;
        let artist = storage
            .artists()
            .create(&test_util::new_artist(
                "Artist",
                Placement {
                    root_folder_id: root.id,
                    quality_profile_id: profile.id,
                },
                metadata,
            ))
            .await
            .expect("artist");
        let album = storage
            .albums()
            .create(&cider_storage::NewAlbum {
                artist_id: artist.id,
                mb_id: None,
                title: "Album".to_owned(),
                release_type: cider_core::ReleaseType::Album,
                released_at: Some(created_at),
                monitored: true,
            })
            .await
            .expect("album");
        storage
            .tracks()
            .create(&cider_storage::NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Song".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("track");
        album.id
    }

    #[derive(Debug, PartialEq, Eq)]
    struct RetiredItem {
        status: GrabStatus,
        blocklist: Vec<BlocklistEntry>,
        album_failures: ConsecutiveFailures,
    }

    fn retired_item() -> RetiredItem {
        RetiredItem {
            status: GrabStatus::Failed,
            blocklist: Vec::new(),
            album_failures: ConsecutiveFailures::none(),
        }
    }

    async fn retire_item_grab(reason: &FailReason) -> RetiredItem {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_with_a_track(&storage).await;
        let track_id = storage
            .tracks()
            .by_album(album_id)
            .await
            .expect("the tracks read")[0]
            .id;
        let grab = open_grab_of(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            },
            "hash-item",
        )
        .await;
        let coverage = storage
            .grab_tracks()
            .insert(&cider_storage::NewGrabTrack {
                grab_id: grab.id,
                track_id,
                file: "Compilation/05 Song.flac",
            })
            .await
            .expect("the coverage writes");
        assert_eq!(cider_storage::Coverage::Recorded, coverage);

        retire_in_storage(
            &storage,
            &grab,
            reason,
            ChildHistory::Failed,
            Timestamp::now(),
        )
        .await
        .expect("the retirement");

        RetiredItem {
            status: storage
                .grab_history()
                .by_id(grab.id)
                .await
                .expect("grab lookup")
                .expect("grab row")
                .status,
            blocklist: storage.blocklist().list().await.expect("blocklist"),
            album_failures: storage
                .track_history()
                .album_failures(album_id)
                .await
                .expect("failure history"),
        }
    }

    #[tokio::test]
    async fn an_item_grab_whose_post_is_dead_backs_its_track_off_and_asks_for_no_retry() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_album_with_a_track(&storage).await;
        let track_id = storage
            .tracks()
            .by_album(album_id)
            .await
            .expect("the tracks read")[0]
            .id;
        let grab = open_grab_of(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            },
            "item-job",
        )
        .await;
        let coverage = storage
            .grab_tracks()
            .insert(&cider_storage::NewGrabTrack {
                grab_id: grab.id,
                track_id,
                file: "05 Song.flac",
            })
            .await
            .expect("the coverage writes");
        assert_eq!(cider_storage::Coverage::Recorded, coverage);
        let dead = QueueStateView::from(&cider_download::QueueState::DeadPost {
            reason: "Aborted".to_owned(),
        });

        reconcile_items(&storage, &[item_on(1, "item-job", dead)], &config()).await;

        let now = Timestamp::now();
        assert_eq!(
            (None, Some(1), 0),
            (
                storage
                    .track_history()
                    .album_failures(album_id)
                    .await
                    .expect("the album's streak")
                    .failure()
                    .map(|(count, _last)| count),
                storage
                    .grab_history()
                    .item_failures(track_id)
                    .await
                    .expect("the track's streak")
                    .failure()
                    .map(|(count, _last)| count),
                storage
                    .grab_history()
                    .retries_owed(RetryScope::Artist(1), now)
                    .await
                    .expect("the owed retries read")
                    .len(),
            ),
        );
    }

    #[tokio::test]
    async fn a_failed_repair_a_stall_and_a_vanished_job_back_their_movie_off_and_owe_no_retry() {
        let failed_repair = QueueStateView::from(&cider_download::QueueState::Errored {
            reason: "Repair failed, not enough repair blocks (38 short)".to_owned(),
        });
        for state in [Some(failed_repair), Some(QueueStateView::Downloading), None] {
            let TestStorage { storage, dir: _dir } = storage().await;
            let movie_id = seed_movie(&storage).await;
            open_grab_of(
                &storage,
                GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: movie_id,
                },
                "job",
            )
            .await;
            let items: Vec<QueueItemView> = state
                .iter()
                .map(|state| item_on(1, "job", state.clone()))
                .collect();

            reconcile_items(&storage, &items, &config()).await;

            assert_eq!(
                (Some(1), 0),
                (
                    storage
                        .movie_history()
                        .consecutive_failures(movie_id)
                        .await
                        .expect("the movie's streak")
                        .failure()
                        .map(|(count, _last)| count),
                    storage
                        .grab_history()
                        .retries_owed(RetryScope::Movie(movie_id), Timestamp::now())
                        .await
                        .expect("the owed retries read")
                        .len(),
                ),
                "{state:?}",
            );
        }
    }

    #[tokio::test]
    async fn a_stalled_item_torrent_writes_no_blocklist_row_and_no_failed_track_rows() {
        assert_eq!(
            retired_item(),
            retire_item_grab(&FailReason::Stalled).await,
            "a stalled item grab retires with no blocklist entry and no Failed track row",
        );
    }

    #[tokio::test]
    async fn an_errored_item_download_is_retired_without_a_blocklist_entry() {
        assert_eq!(
            retired_item(),
            retire_item_grab(&FailReason::Errored(ClientReportedError::new(
                "tracker error"
            )))
            .await,
            "an errored item grab retires with no blocklist entry and no Failed track row",
        );
    }

    #[tokio::test]
    async fn a_vanished_item_grab_writes_no_failed_track_rows() {
        assert_eq!(
            retired_item(),
            retire_item_grab(&FailReason::Removed).await,
            "a vanished item grab retires with no Failed track row",
        );
    }

    #[tokio::test]
    async fn an_errored_undelivered_one_file_item_batch_writes_no_blocklist_row() {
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
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                download_client: client,
                external_id: Some(BATCH.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Album,
                    id: album_id,
                }),
                ..test_util::new_grab(
                    &format!("rid-{BATCH}"),
                    "Various Artists - Compilation",
                    NOW,
                )
            })
            .await
            .expect("item grab");
        let track_id = storage
            .tracks()
            .by_album(album_id)
            .await
            .expect("the tracks read")[0]
            .id;
        let coverage = storage
            .grab_tracks()
            .insert(&cider_storage::NewGrabTrack {
                grab_id: grab.id,
                track_id,
                file: "01.flac",
            })
            .await
            .expect("the coverage writes");
        assert_eq!(cider_storage::Coverage::Recorded, coverage);

        reconcile_items(&storage, &[item_on(client, BATCH, errored())], &config()).await;

        assert_eq!(
            (GrabStatus::Failed, Vec::new(), ConsecutiveFailures::none()),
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
            "a one-file item batch its peer did not deliver retires through the reconciler \
             with no blocklist entry and no Failed track row",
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
        let album = GrabTarget {
            kind: GrabTargetKind::Album,
            id: seed_album_with_a_track(&storage).await,
        };
        seed_targeted_grab(&storage, client, BATCH, GrabStatus::Failed, Some(album)).await;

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

    #[tokio::test]
    async fn an_errored_qbittorrent_torrent_of_a_retired_grab_is_not_swept() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let qbit = MockServer::builder().start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&qbit)
            .await;
        let client =
            seed_download_client(&storage, DownloadClientKind::Qbittorrent, &qbit, None).await;
        seed_grab(&storage, client, "hash-retired", GrabStatus::Failed).await;

        reconcile_items(
            &storage,
            &[item_on(client, "hash-retired", errored())],
            &config(),
        )
        .await;

        qbit.verify().await;
    }

    // A 40-hex qBittorrent handle.
    const REFUSED_HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    async fn seed_targeted_grab(
        storage: &Storage,
        download_client: i64,
        external_id: &str,
        status: GrabStatus,
        media_target: Option<GrabTarget>,
    ) {
        storage
            .grab_history()
            .insert(&NewGrab {
                download_client,
                external_id: Some(external_id.to_owned()),
                media_target,
                status,
                ..test_util::new_grab(
                    &format!("rid-{external_id}"),
                    "Title.2024.1080p.WEB-DL",
                    NOW,
                )
            })
            .await
            .expect("seed grab");
    }

    async fn qbittorrent_expecting_removals(removals: u64) -> MockServer {
        let qbit = MockServer::builder().start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .and(body_string_contains(format!("hashes={REFUSED_HASH}")))
            .and(body_string_contains("deleteFiles=true"))
            .respond_with(ResponseTemplate::new(200))
            .expect(removals)
            .mount(&qbit)
            .await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&qbit)
            .await;
        qbit
    }

    #[tokio::test]
    async fn a_completed_torrent_the_movie_import_refused_is_removed_with_its_files() {
        // The movie loop retired its grab `Unusable` (an `.iso`, say) and left
        // the seeding torrent; cider is done with it, so the sweep removes it.
        let TestStorage { storage, dir: _dir } = storage().await;
        let qbit = qbittorrent_expecting_removals(1).await;
        let client =
            seed_download_client(&storage, DownloadClientKind::Qbittorrent, &qbit, None).await;
        let movie = seed_movie(&storage).await;
        seed_targeted_grab(
            &storage,
            client,
            REFUSED_HASH,
            GrabStatus::Failed,
            Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie,
            }),
        )
        .await;

        reconcile_items(
            &storage,
            &[item_on(client, REFUSED_HASH, QueueStateView::Completed)],
            &config(),
        )
        .await;

        qbit.verify().await;
    }

    #[tokio::test]
    async fn a_completed_download_no_retired_movie_or_series_grab_is_behind_is_never_swept() {
        // An untargeted grab's download, one behind an imported grab (a partial
        // import keeps its download) and an album's (the music loop re-walks
        // it) are not the sweep's.
        for (status, kind) in [
            (GrabStatus::Failed, None),
            (GrabStatus::Imported, Some(GrabTargetKind::Movie)),
            (GrabStatus::Failed, Some(GrabTargetKind::Album)),
        ] {
            let TestStorage { storage, dir: _dir } = storage().await;
            let target = match kind {
                Some(GrabTargetKind::Movie) => Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: seed_movie(&storage).await,
                }),
                Some(kind) => Some(GrabTarget {
                    kind,
                    id: seed_album_with_a_track(&storage).await,
                }),
                None => None,
            };
            let qbit = qbittorrent_expecting_removals(0).await;
            let client =
                seed_download_client(&storage, DownloadClientKind::Qbittorrent, &qbit, None).await;
            seed_targeted_grab(&storage, client, REFUSED_HASH, status, target).await;

            reconcile_items(
                &storage,
                &[item_on(client, REFUSED_HASH, QueueStateView::Completed)],
                &config(),
            )
            .await;

            qbit.verify().await;
        }
    }

    #[tokio::test]
    async fn a_failed_grabs_download_stays_while_an_import_from_it_still_lacks_something() {
        for kind in [GrabTargetKind::Series, GrabTargetKind::Album] {
            let TestStorage { storage, dir: _dir } = storage().await;
            let movie = seed_movie(&storage).await;
            let qbit = qbittorrent_expecting_removals(0).await;
            let client =
                seed_download_client(&storage, DownloadClientKind::Qbittorrent, &qbit, None).await;
            let (id, lacking) = if kind == GrabTargetKind::Album {
                (seed_album_with_a_track(&storage).await, None)
            } else {
                let (series, episode) = seed_series(&storage, 7).await;
                (series, Some(episode))
            };
            for (status, kind, id) in [
                (GrabStatus::Imported, kind, id),
                (GrabStatus::Failed, GrabTargetKind::Movie, movie),
            ] {
                let target = Some(GrabTarget { kind, id });
                seed_targeted_grab(&storage, client, REFUSED_HASH, status, target).await;
            }
            if let Some(episode_id) = lacking {
                let grabs = storage
                    .grab_history()
                    .on_client_handle(client, REFUSED_HASH)
                    .await
                    .expect("the grabs");
                let imported = grabs
                    .iter()
                    .find(|grab| grab.status == GrabStatus::Imported)
                    .expect("the imported grab");
                storage
                    .episode_history()
                    .record(&NewEpisodeHistory {
                        episode_id,
                        kind: EpisodeHistoryKind::Grabbed,
                        release_title: None,
                        quality: None,
                        error: None,
                        grab_id: Some(imported.id),
                        created_at: Timestamp::from_second(NOW).expect("ts"),
                    })
                    .await
                    .expect("the coverage");
            }

            reconcile_items(
                &storage,
                &[item_on(client, REFUSED_HASH, QueueStateView::Completed)],
                &config(),
            )
            .await;

            qbit.verify().await;
        }
    }

    #[tokio::test]
    async fn a_tick_during_which_a_grab_registers_removes_nothing() {
        for registers_in_the_queue_read in [false, true] {
            let TestStorage { storage, dir: _dir } = storage().await;
            let (sab, client, _downloads, job_file) = sab_with_its_completed_job(&storage).await;
            let (series, _episode) = seed_series(&storage, 7).await;
            let target = Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series,
            });
            seed_targeted_grab(
                &storage,
                client,
                SAB_ONE_FILE_JOB,
                GrabStatus::Failed,
                target,
            )
            .await;
            let registering = if registers_in_the_queue_read {
                let grabbing = storage.clone();
                Mock::given(query_param("mode", "history"))
                    .respond_with(move |_request: &Request| {
                        drop(grabbing.grab_registration());
                        ResponseTemplate::new(200)
                            .set_body_json(sabnzbd_capture("history-one-file.json"))
                    })
                    .with_priority(1)
                    .mount(&sab)
                    .await;
                None
            } else {
                Some(storage.grab_registration())
            };

            tick(&storage, STARTED_LONG_AGO).await;
            drop(registering);

            assert_eq!(
                (0, true),
                (sabnzbd_deletes(&sab).await.len(), job_file.exists()),
                "the job a new grab took over is kept (registered in the read: \
                 {registers_in_the_queue_read})",
            );
            storage.close().await;
        }
    }

    // What the sweep of refused downloads removes from the fake `client`, which
    // no stored row builds.
    pub async fn sweep_fake(storage: &Storage, client: &dyn DownloadClient) {
        let items: Vec<QueueItemView> = client
            .queue()
            .await
            .expect("the queue")
            .iter()
            .map(|item| QueueItemView {
                client_id: item.handle.client_id.row(),
                id: item.handle.external_id.clone(),
                ..queue_item(QueueStateView::from(&item.state), item.progress)
            })
            .collect();
        let grabs = storage.grab_history().open_grabs().await.expect("grabs");
        let found = super::RetiredSweep::VideoDownloads
            .finds(
                storage,
                client.id().row(),
                &items,
                &super::open_handles(&grabs),
            )
            .await
            .expect("the sweep reads");
        for item in found {
            let handle = DownloadHandle {
                client_id: client.id(),
                external_id: item.id.clone(),
            };
            cider_search::remove_from_client(storage, client, &handle, true)
                .await
                .expect("nothing waits on a swept download");
        }
    }

    #[tokio::test]
    async fn a_refused_download_stays_on_its_client_while_failed_removal_is_off() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let qbit = qbittorrent_expecting_removals(0).await;
        let client =
            seed_download_client(&storage, DownloadClientKind::Qbittorrent, &qbit, None).await;
        let movie = seed_movie(&storage).await;
        seed_targeted_grab(
            &storage,
            client,
            REFUSED_HASH,
            GrabStatus::Failed,
            Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie,
            }),
        )
        .await;
        let keep = ReconcileConfig {
            remove_failed_from_client: false,
            ..config()
        };

        reconcile_items(
            &storage,
            &[item_on(client, REFUSED_HASH, QueueStateView::Completed)],
            &keep,
        )
        .await;

        qbit.verify().await;
    }

    #[tokio::test]
    async fn a_completed_usenet_job_the_series_import_refused_leaves_with_its_completed_output() {
        // SABnzbd keeps a finished job's completed folder when its history row
        // goes, so the removal deletes it inside the complete directory.
        let TestStorage { storage, dir: _dir } = storage().await;
        let downloads = TempDir::new().expect("complete dir");
        let job_file = downloads.path().join(
            "cider/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP/\
             Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.mkv",
        );
        std::fs::create_dir_all(job_file.parent().expect("job folder")).expect("job folder");
        std::fs::write(&job_file, b"refused").expect("job file");
        let sab = sabnzbd_mock_serving(
            sabnzbd_capture("queue-empty.json"),
            sabnzbd_capture("history-one-file.json"),
        )
        .await;
        let client = storage
            .download_clients()
            .create(&sabnzbd_client_row(&sab, downloads.path()))
            .await
            .expect("store the Usenet client")
            .id;
        let (series, _episode) = seed_series(&storage, 7).await;
        seed_targeted_grab(
            &storage,
            client,
            SAB_ONE_FILE_JOB,
            GrabStatus::Failed,
            Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series,
            }),
        )
        .await;

        tick(&storage, STARTED_LONG_AGO).await;

        let delete = |list: &str| SabnzbdDelete {
            list: list.to_owned(),
            job: SAB_ONE_FILE_JOB.to_owned(),
            delete_files: true,
        };
        assert_eq!(
            (vec![delete("queue"), delete("history")], false),
            (sabnzbd_deletes(&sab).await, job_file.exists()),
            "the job leaves SABnzbd's history and its completed file the complete directory",
        );
        storage.close().await;
    }

    // A SABnzbd client whose complete directory maps to a tempdir holding `history-one-file.json`'s completed job file.
    async fn sab_with_its_completed_job(storage: &Storage) -> (MockServer, i64, TempDir, PathBuf) {
        let downloads = TempDir::new().expect("complete dir");
        let job_file = downloads.path().join(
            "cider/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP/\
             Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.mkv",
        );
        std::fs::create_dir_all(job_file.parent().expect("job folder")).expect("job folder");
        std::fs::write(&job_file, b"job").expect("job file");
        let sab = sabnzbd_mock_serving(
            sabnzbd_capture("queue-empty.json"),
            sabnzbd_capture("history-one-file.json"),
        )
        .await;
        let client = storage
            .download_clients()
            .create(&sabnzbd_client_row(&sab, downloads.path()))
            .await
            .expect("store the Usenet client")
            .id;
        (sab, client, downloads, job_file)
    }

    #[tokio::test]
    async fn a_completed_usenet_job_an_open_grab_waits_on_keeps_its_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (sab, client, _downloads, job_file) = sab_with_its_completed_job(&storage).await;
        let (series, _episode) = seed_series(&storage, 7).await;
        seed_targeted_grab(
            &storage,
            client,
            SAB_ONE_FILE_JOB,
            GrabStatus::Grabbed,
            Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series,
            }),
        )
        .await;

        let removed =
            SearchService::new(&storage, AdapterCache::with_policy(EgressPolicy::new(true)))
                .remove_on_client(client, SAB_ONE_FILE_JOB, true)
                .await;

        assert_eq!(
            (true, true, 0),
            (
                removed.is_err(),
                job_file.exists(),
                sabnzbd_deletes(&sab).await.len()
            ),
            "a removal with files of a download an open grab still waits on is refused whole",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_completed_usenet_job_an_older_open_grab_waits_on_keeps_its_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (sab, client, _downloads, job_file) = sab_with_its_completed_job(&storage).await;
        let (series, _episode) = seed_series(&storage, 7).await;
        for status in [GrabStatus::Grabbed, GrabStatus::Failed] {
            seed_targeted_grab(
                &storage,
                client,
                SAB_ONE_FILE_JOB,
                status,
                Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series,
                }),
            )
            .await;
        }

        let removed =
            SearchService::new(&storage, AdapterCache::with_policy(EgressPolicy::new(true)))
                .remove_on_client(client, SAB_ONE_FILE_JOB, true)
                .await;

        assert_eq!(
            (true, true, 0),
            (
                removed.is_err(),
                job_file.exists(),
                sabnzbd_deletes(&sab).await.len()
            ),
            "an open grab behind a newer retired one still keeps the download's files",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_refused_usenet_job_whose_mapped_folder_is_a_library_root_keeps_its_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (sab, client, downloads, job_file) = sab_with_its_completed_job(&storage).await;
        let movie = seed_movie_rooted(&storage, downloads.path().to_str().expect("utf-8")).await;
        seed_targeted_grab(
            &storage,
            client,
            SAB_ONE_FILE_JOB,
            GrabStatus::Failed,
            Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie,
            }),
        )
        .await;

        tick(&storage, STARTED_LONG_AGO).await;

        assert_eq!(
            (true, 0),
            (job_file.exists(), sabnzbd_deletes(&sab).await.len()),
            "a mapped folder that is a library root deletes nothing and keeps the job listed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_refused_usenet_job_whose_mapped_folder_lies_inside_cider_s_data_keeps_its_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let downloads = storage.data_dir().join("downloads");
        let job_file = downloads.join(
            "cider/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP/\
             Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.mkv",
        );
        std::fs::create_dir_all(job_file.parent().expect("job folder")).expect("job folder");
        std::fs::write(&job_file, b"job").expect("job file");
        let sab = sabnzbd_mock_serving(
            sabnzbd_capture("queue-empty.json"),
            sabnzbd_capture("history-one-file.json"),
        )
        .await;
        let client = storage
            .download_clients()
            .create(&sabnzbd_client_row(&sab, &downloads))
            .await
            .expect("store the Usenet client")
            .id;
        let movie = seed_movie(&storage).await;
        seed_targeted_grab(
            &storage,
            client,
            SAB_ONE_FILE_JOB,
            GrabStatus::Failed,
            Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie,
            }),
        )
        .await;

        tick(&storage, STARTED_LONG_AGO).await;

        assert_eq!(
            (true, 0),
            (job_file.exists(), sabnzbd_deletes(&sab).await.len()),
            "a mapped folder inside cider's data deletes nothing and keeps the job listed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_retired_grab_read_failure_skips_the_sweep() {
        // Fail-closed: without the grab-history read the sweep cannot tell a
        // retired grab's batch from the operator's own download, so it removes
        // nothing this tick.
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
        let records = storage
            .download_clients()
            .list()
            .await
            .expect("download clients");
        cider_test_support::drop_table(&storage, "grab_history").await;
        let search =
            SearchService::new(&storage, AdapterCache::with_policy(EgressPolicy::new(true)));

        reconcile_queue(
            &storage,
            &search,
            &[item_on(client, BATCH, errored())],
            &[],
            &client_index(&records),
            &config(),
            long_running(Timestamp::now(), &MissingSince::default()),
        )
        .await;

        slskd.verify().await;
        assert!(
            downloads.path().join("Album/01.flac").exists(),
            "an unreadable grab history removes nothing",
        );
    }

    #[tokio::test]
    async fn a_failed_sweep_removal_does_not_stop_the_sweep() {
        // Two errored batches of retired grabs on one client: slskd refuses the
        // first batch's record drop, and the second is still removed.
        let TestStorage { storage, dir: _dir } = storage().await;
        let downloads = TempDir::new().expect("downloads dir");
        let slskd = MockServer::builder().start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [
                    {"directory": "Album", "files": [
                        {"id": "f1", "filename": "Album\\01.flac", "state": "Completed, Errored",
                         "size": BATCH_FILE.len(), "bytesTransferred": BATCH_FILE.len()}
                    ]},
                    {"directory": "Other", "files": [
                        {"id": "g1", "filename": "Other\\01.flac", "state": "Completed, Errored",
                         "size": BATCH_FILE.len(), "bytesTransferred": BATCH_FILE.len()}
                    ]}
                ]}
            ])))
            .mount(&slskd)
            .await;
        for id in ["f1", "g1"] {
            Mock::given(method("DELETE"))
                .and(path(format!("/api/v0/transfers/downloads/peer/{id}")))
                .and(query_param("remove", "false"))
                .respond_with(ResponseTemplate::new(204))
                .expect(1)
                .mount(&slskd)
                .await;
        }
        Mock::given(method("DELETE"))
            .and(path("/api/v0/transfers/downloads/peer/f1"))
            .and(query_param("remove", "true"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&slskd)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/api/v0/transfers/downloads/peer/g1"))
            .and(query_param("remove", "true"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&slskd)
            .await;
        let client = seed_download_client(
            &storage,
            DownloadClientKind::Soulseek,
            &slskd,
            Some(downloads.path()),
        )
        .await;
        seed_grab(&storage, client, BATCH, GrabStatus::Failed).await;
        seed_grab(&storage, client, "slsk://peer/Other", GrabStatus::Failed).await;

        reconcile_items(
            &storage,
            &[
                item_on(client, BATCH, errored()),
                item_on(client, "slsk://peer/Other", errored()),
            ],
            &config(),
        )
        .await;

        slskd.verify().await;
    }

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

        let queue =
            SearchService::new(&storage, AdapterCache::with_policy(EgressPolicy::new(true)))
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

    // The failed job `history-failed.json` reports (its articles are not on the server).
    const SAB_FAILED_JOB: &str = "01ddceb5-8866-4b6a-8ea5-fbb2d796aaae";
    // `history-one-file.json`'s completed one-file job.
    const SAB_ONE_FILE_JOB: &str = "c56be3b3-99a4-4e63-8c5d-fe6737978b06";
    // The job `history-post-processing.json` reports running its post-processing script.
    const SAB_POST_PROCESSING_JOB: &str = "e97512d1-8f11-47d8-95b3-1419eb6e77b9";
    // The job `queue-downloading-multi.json` lists downloading, a few percent in.
    const SAB_DOWNLOADING_JOB: &str = "c2b94e61-ea61-4648-9a07-b6f4e1df53fc";
    // The two jobs `queue-downloading-multi.json` lists behind [`SAB_DOWNLOADING_JOB`], each reading `Downloading` at 0%.
    const SAB_WAITING_JOBS: [&str; 2] = [
        "c47b9bcb-d667-4730-a15f-9c71dd6d7979",
        "55a2f9bc-80c1-4a77-acf0-0e244e3e3d12",
    ];
    // The job `queue-globally-paused.json` lists while SABnzbd is paused.
    const SAB_GLOBALLY_PAUSED_JOB: &str = "0f059a5d-ad22-4a61-b7e3-2b7bee7ef4e8";
    // An NZBGet handle is the job id and the first 16 hex characters of the
    // SHA-256 of its `NZBFilename`.
    // The handle of `history-failures.json`'s `FAILURE/HEALTH` row (NZBID 14).
    const NZBGET_HEALTH_FAILED_JOB: &str = "14:7444375828b9004e";
    // The handle of `history-failures.json`'s `DELETED/MANUAL` row (NZBID 13).
    const NZBGET_DELETED_JOB: &str = "13:6c5021778c9016f3";
    // The handle of `listgroups-dead-provider.json`'s group, `DOWNLOADING` with no article fetched.
    const NZBGET_DEAD_PROVIDER_JOB: &str = "28:7e83a330d7bef5f0";
    // The handle of `listgroups-downloading.json`'s group, part-way through its download.
    const NZBGET_DOWNLOADING_JOB: &str = "11:b229971d71c32687";

    async fn seed_usenet_client(
        storage: &Storage,
        server: &MockServer,
        row: fn(&MockServer, &Path) -> NewDownloadClient,
    ) -> i64 {
        storage
            .download_clients()
            // The reconciler never reads the host side of the path mapping.
            .create(&row(server, Path::new("/srv/downloads")))
            .await
            .expect("store the Usenet client")
            .id
    }

    async fn tick(storage: &Storage, started_at: i64) {
        tick_waking(storage, started_at, &SearchWakes::default()).await;
    }

    async fn tick_waking(storage: &Storage, started_at: i64, wakes: &SearchWakes) {
        reconcile_tick(
            storage,
            &AdapterCache::with_policy(EgressPolicy::new(true)),
            &config(),
            started_at,
            &mut MissingSince::default(),
            wakes,
        )
        .await;
    }

    async fn tick_long_missing(storage: &Storage) {
        let grabs = storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs");
        reconcile_tick(
            storage,
            &AdapterCache::with_policy(EgressPolicy::new(true)),
            &config(),
            STARTED_LONG_AGO,
            &mut missing_since_grabbed(&grabs),
            &SearchWakes::default(),
        )
        .await;
    }

    #[derive(Debug, PartialEq, Eq)]
    struct GrabState {
        status: GrabStatus,
        blocklisted: bool,
    }

    async fn grab_state(storage: &Storage, external_id: &str) -> GrabState {
        let grab = storage
            .grab_history()
            .by_external_id(external_id)
            .await
            .expect("grab lookup")
            .expect("grab row");
        let blocklisted = storage
            .blocklist()
            .release_ids()
            .await
            .expect("release_ids")
            .contains(&grab.release_id);
        GrabState {
            status: grab.status,
            blocklisted,
        }
    }

    fn left_open() -> GrabState {
        GrabState {
            status: GrabStatus::Grabbed,
            blocklisted: false,
        }
    }

    fn retired_blocklisted() -> GrabState {
        GrabState {
            status: GrabStatus::Failed,
            blocklisted: true,
        }
    }

    fn retired_unblocklisted() -> GrabState {
        GrabState {
            status: GrabStatus::Failed,
            blocklisted: false,
        }
    }

    #[tokio::test]
    async fn a_failed_sabnzbd_job_is_retired_blocklisted_and_cleared_from_history() {
        // SABnzbd fails a job whose articles are missing and keeps it in its
        // history; the retirement removes it there, as it is no longer queued.
        let TestStorage { storage, dir: _dir } = storage().await;
        let sab = sabnzbd_mock_serving(
            sabnzbd_capture("queue-empty.json"),
            sabnzbd_capture("history-failed.json"),
        )
        .await;
        let client = seed_usenet_client(&storage, &sab, sabnzbd_client_row).await;
        seed_grab(&storage, client, SAB_FAILED_JOB, GrabStatus::Grabbed).await;

        tick(&storage, STARTED_LONG_AGO).await;

        let delete = |list: &str| SabnzbdDelete {
            list: list.to_owned(),
            job: SAB_FAILED_JOB.to_owned(),
            delete_files: true,
        };
        assert_eq!(
            (
                retired_blocklisted(),
                vec![delete("queue"), delete("history")]
            ),
            (
                grab_state(&storage, SAB_FAILED_JOB).await,
                sabnzbd_deletes(&sab).await
            ),
            "the failed job's grab retires, its release is blocklisted, and its history \
             row is deleted with its files",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_failed_nzbget_health_job_is_retired_and_blocklisted() {
        // NZBGet ends a job whose health fell below critical as
        // `FAILURE/HEALTH`; the retirement drops its history row.
        let TestStorage { storage, dir: _dir } = storage().await;
        let nzbget = nzbget_mock_serving(
            nzbget_capture("status-downloading.json"),
            nzbget_capture("listgroups-dead-provider.json"),
            nzbget_capture("history-failures.json"),
        )
        .await;
        let client = seed_usenet_client(&storage, &nzbget, nzbget_client_row).await;
        seed_grab(
            &storage,
            client,
            NZBGET_HEALTH_FAILED_JOB,
            GrabStatus::Grabbed,
        )
        .await;

        tick(&storage, STARTED_LONG_AGO).await;

        assert_eq!(
            (
                retired_blocklisted(),
                vec![NzbgetEdit {
                    command: "HistoryDelete".to_owned(),
                    jobs: vec![14],
                }]
            ),
            (
                grab_state(&storage, NZBGET_HEALTH_FAILED_JOB).await,
                nzbget_edits(&nzbget).await
            ),
            "the failed job's grab retires, its release is blocklisted, and its history \
             row is deleted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_dead_provider_job_stalls_out_after_the_ttl() {
        // With its provider gone a job reads `Downloading` at 0%
        // and is never reported failed. It is left while the stall window runs
        // and retired as stalled once it has passed.
        let TestStorage { storage, dir: _dir } = storage().await;
        let nzbget = nzbget_mock_serving(
            nzbget_capture("status-downloading.json"),
            nzbget_capture("listgroups-dead-provider.json"),
            nzbget_capture("history-success.json"),
        )
        .await;
        let client = seed_usenet_client(&storage, &nzbget, nzbget_client_row).await;
        seed_grab(
            &storage,
            client,
            NZBGET_DEAD_PROVIDER_JOB,
            GrabStatus::Grabbed,
        )
        .await;

        tick(&storage, Timestamp::now().as_second()).await;
        let within_ttl = grab_state(&storage, NZBGET_DEAD_PROVIDER_JOB).await;
        tick(&storage, STARTED_LONG_AGO).await;

        assert_eq!(
            (
                left_open(),
                retired_blocklisted(),
                vec![NzbgetEdit {
                    command: "GroupFinalDelete".to_owned(),
                    jobs: vec![28],
                }]
            ),
            (
                within_ttl,
                grab_state(&storage, NZBGET_DEAD_PROVIDER_JOB).await,
                nzbget_edits(&nzbget).await
            ),
            "the job is left within the stall window, then retired, blocklisted and \
             deleted with its files",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_dead_post_within_its_bound_wakes_its_media_search_loop() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie = GrabTarget {
            kind: GrabTargetKind::Movie,
            id: seed_movie(&storage).await,
        };
        let posts = DeadPosts::serve(&storage).await;
        let bound =
            usize::try_from(cider_core::MAX_RETRIES_AT_ONCE).expect("the bound counts posts");
        let mut woken = Vec::new();

        for job in 0..=bound {
            posts.retire(&storage, job, movie, &[]).await;
            woken.push(woken_loops(posts.wakes()));
        }

        let mut expected = vec![[true, false, false]; bound];
        expected.push([false, false, false]);
        assert_eq!(
            expected, woken,
            "each dead post within the bound wakes the movie loop alone, the one past it none",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_stalled_grab_wakes_no_search_loop() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let nzbget = nzbget_mock_serving(
            nzbget_capture("status-downloading.json"),
            nzbget_capture("listgroups-dead-provider.json"),
            nzbget_capture("history-success.json"),
        )
        .await;
        seed_usenet_client(&storage, &nzbget, nzbget_client_row).await;
        let movie = GrabTarget {
            kind: GrabTargetKind::Movie,
            id: seed_movie(&storage).await,
        };
        open_grab_of(&storage, movie, NZBGET_DEAD_PROVIDER_JOB).await;
        let wakes = SearchWakes::default();

        tick_waking(&storage, STARTED_LONG_AGO, &wakes).await;

        assert_eq!(
            (GrabStatus::Failed, [false, false, false]),
            (
                grab_state(&storage, NZBGET_DEAD_PROVIDER_JOB).await.status,
                woken_loops(&wakes),
            ),
            "a stalled grab retires and wakes no search loop",
        );
        storage.close().await;
    }

    fn woken_loops(wakes: &SearchWakes) -> [bool; 3] {
        [
            GrabTargetKind::Movie,
            GrabTargetKind::Series,
            GrabTargetKind::Album,
        ]
        .map(|kind| wakes.of(kind).notified().now_or_never().is_some())
    }

    #[tokio::test]
    async fn a_removal_nzbget_refuses_leaves_the_stalled_grab_retired() {
        // The mock keeps listing the group after the delete, and NZBGet's
        // reads after the edit show the adapter checked, so the removal is
        // refused. The retirement stands, as stalled, and a later tick does
        // not reopen it.
        let TestStorage { storage, dir: _dir } = storage().await;
        let nzbget = nzbget_mock_serving(
            nzbget_capture("status-downloading.json"),
            nzbget_capture("listgroups-dead-provider.json"),
            nzbget_capture("history-success.json"),
        )
        .await;
        let client = seed_usenet_client(&storage, &nzbget, nzbget_client_row).await;
        seed_grab(
            &storage,
            client,
            NZBGET_DEAD_PROVIDER_JOB,
            GrabStatus::Grabbed,
        )
        .await;

        tick(&storage, STARTED_LONG_AGO).await;
        let edits = nzbget_edits(&nzbget).await;
        let reads_after_the_edit = nzbget_calls_after_the_edit(&nzbget).await;
        tick(&storage, STARTED_LONG_AGO).await;

        assert_eq!(
            (
                retired_blocklisted(),
                Some(FailReason::Stalled.label()),
                vec![NzbgetEdit {
                    command: "GroupFinalDelete".to_owned(),
                    jobs: vec![28],
                }],
                vec!["listgroups".to_owned()],
            ),
            (
                grab_state(&storage, NZBGET_DEAD_PROVIDER_JOB).await,
                failure_reason_of(&storage, NZBGET_DEAD_PROVIDER_JOB).await,
                edits,
                reads_after_the_edit,
            ),
            "the delete is sent, NZBGet's groups are read again and still list the job, \
             and the refused removal leaves the grab retired as stalled and blocklisted",
        );
        storage.close().await;
    }

    async fn nzbget_calls_after_the_edit(server: &MockServer) -> Vec<String> {
        let methods: Vec<String> = server
            .received_requests()
            .await
            .expect("request recording is on for an NZBGet mock")
            .iter()
            .filter_map(|request| serde_json::from_slice::<serde_json::Value>(&request.body).ok())
            .map(|call| call["method"].as_str().unwrap_or_default().to_owned())
            .collect();
        let edited_at = methods
            .iter()
            .rposition(|method| method == "editqueue")
            .expect("NZBGet was asked for an edit");
        methods.into_iter().skip(edited_at + 1).collect()
    }

    #[tokio::test]
    async fn a_globally_paused_sabnzbd_job_is_never_stalled() {
        // Under a daemon-wide pause (`mode=pause`, a quota, a scheduled pause)
        // SABnzbd reads its jobs `Queued`; cider reports them paused, so none
        // stalls however long the pause. The failed job shows the tick read the
        // daemon.
        let TestStorage { storage, dir: _dir } = storage().await;
        let sab = sabnzbd_mock_serving(
            sabnzbd_capture("queue-globally-paused.json"),
            sabnzbd_capture("history-failed.json"),
        )
        .await;
        let client = seed_usenet_client(&storage, &sab, sabnzbd_client_row).await;
        for job in [SAB_GLOBALLY_PAUSED_JOB, SAB_FAILED_JOB] {
            seed_grab(&storage, client, job, GrabStatus::Grabbed).await;
        }

        tick(&storage, STARTED_LONG_AGO).await;

        assert_eq!(
            [left_open(), retired_blocklisted()],
            [
                grab_state(&storage, SAB_GLOBALLY_PAUSED_JOB).await,
                grab_state(&storage, SAB_FAILED_JOB).await,
            ],
            "a paused SABnzbd's job stays open past the stall window; its failed job retires",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_globally_paused_nzbget_job_is_never_stalled() {
        // Under `pausedownload` NZBGet keeps a job `DOWNLOADING` while its last
        // in-flight articles land; cider reports it paused, so it never stalls
        // however long the pause. The failed job shows the tick read the daemon.
        let TestStorage { storage, dir: _dir } = storage().await;
        let nzbget = nzbget_mock_serving(
            nzbget_capture("status-paused.json"),
            nzbget_capture("listgroups-downloading.json"),
            nzbget_capture("history-failures.json"),
        )
        .await;
        let client = seed_usenet_client(&storage, &nzbget, nzbget_client_row).await;
        for job in [NZBGET_DOWNLOADING_JOB, NZBGET_HEALTH_FAILED_JOB] {
            seed_grab(&storage, client, job, GrabStatus::Grabbed).await;
        }

        tick(&storage, STARTED_LONG_AGO).await;

        assert_eq!(
            [left_open(), retired_blocklisted()],
            [
                grab_state(&storage, NZBGET_DOWNLOADING_JOB).await,
                grab_state(&storage, NZBGET_HEALTH_FAILED_JOB).await,
            ],
            "a paused NZBGet's job stays open past the stall window; its failed job retires",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_post_processing_job_is_never_stalled() {
        // SABnzbd lists a job running its post-processing script in its
        // history, neither completed nor failed; it is finishing, never stalled.
        // The queue's long-stalled download shows the tick judged the job.
        let TestStorage { storage, dir: _dir } = storage().await;
        let sab = sabnzbd_mock_serving(
            sabnzbd_capture("queue-downloading-multi.json"),
            sabnzbd_capture("history-post-processing.json"),
        )
        .await;
        let client = seed_usenet_client(&storage, &sab, sabnzbd_client_row).await;
        seed_grab(
            &storage,
            client,
            SAB_POST_PROCESSING_JOB,
            GrabStatus::Grabbed,
        )
        .await;
        seed_grab(&storage, client, SAB_DOWNLOADING_JOB, GrabStatus::Grabbed).await;

        tick(&storage, STARTED_LONG_AGO).await;

        assert_eq!(
            (left_open(), retired_blocklisted()),
            (
                grab_state(&storage, SAB_POST_PROCESSING_JOB).await,
                grab_state(&storage, SAB_DOWNLOADING_JOB).await
            ),
            "a job being post-processed stays open past the stall window",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_operator_deleted_nzbget_job_retires_without_a_blocklist() {
        // NZBGet keeps an operator's deletion in its history as
        // `DELETED/MANUAL`, which cider does not report: the grab reads as
        // vanished, retires once past the grace, and its release stays
        // acquirable. Nothing is asked of NZBGet.
        let TestStorage { storage, dir: _dir } = storage().await;
        let nzbget = nzbget_mock_serving(
            nzbget_capture("status-downloading.json"),
            nzbget_capture("listgroups-dead-provider.json"),
            nzbget_capture("history-failures.json"),
        )
        .await;
        let client = seed_usenet_client(&storage, &nzbget, nzbget_client_row).await;
        seed_grab(&storage, client, NZBGET_DELETED_JOB, GrabStatus::Grabbed).await;

        tick_long_missing(&storage).await;

        assert_eq!(
            (retired_unblocklisted(), Vec::<NzbgetEdit>::new()),
            (
                grab_state(&storage, NZBGET_DELETED_JOB).await,
                nzbget_edits(&nzbget).await
            ),
            "the deleted job's grab retires unblocklisted and nothing is removed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_sabnzbd_job_waiting_behind_another_never_stalls() {
        // SABnzbd downloads one job at a time and reads every job waiting
        // its turn `Downloading` at 0%; those jobs are queued, never stalled.
        // Only the job actually downloading can stall out.
        let TestStorage { storage, dir: _dir } = storage().await;
        let sab = sabnzbd_mock_serving(
            sabnzbd_capture("queue-downloading-multi.json"),
            sabnzbd_capture("history-one-file.json"),
        )
        .await;
        let client = seed_usenet_client(&storage, &sab, sabnzbd_client_row).await;
        for job in [
            SAB_DOWNLOADING_JOB,
            SAB_WAITING_JOBS[0],
            SAB_WAITING_JOBS[1],
        ] {
            seed_grab(&storage, client, job, GrabStatus::Grabbed).await;
        }

        tick(&storage, STARTED_LONG_AGO).await;

        assert_eq!(
            [retired_blocklisted(), left_open(), left_open()],
            [
                grab_state(&storage, SAB_DOWNLOADING_JOB).await,
                grab_state(&storage, SAB_WAITING_JOBS[0]).await,
                grab_state(&storage, SAB_WAITING_JOBS[1]).await,
            ],
            "past the stall window the downloading job stalls out; the jobs waiting \
             their turn stay open",
        );
        storage.close().await;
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

    async fn seed_download_client(
        storage: &Storage,
        kind: DownloadClientKind,
        server: &MockServer,
        downloads_dir: Option<&Path>,
    ) -> i64 {
        storage
            .download_clients()
            .create(&NewDownloadClient {
                downloads_dir: downloads_dir
                    .map(|dir| dir.to_str().expect("utf-8 tempdir").to_owned()),
                ..test_util::new_download_client(kind.as_str(), kind, &server.uri())
            })
            .await
            .expect("seed download client")
            .id
    }

    async fn seed_grab(
        storage: &Storage,
        download_client: i64,
        external_id: &str,
        status: GrabStatus,
    ) {
        storage
            .grab_history()
            .insert(&NewGrab {
                download_client,
                external_id: Some(external_id.to_owned()),
                status,
                ..test_util::new_grab(&format!("rid-{external_id}"), "Artist - Album", NOW)
            })
            .await
            .expect("seed grab");
    }

    // Serve [`BATCH`] from slskd `server` — one completed and one errored file, so the batch aggregates `Errored`.
    async fn mount_batch(server: &MockServer, removals: u64) {
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [{"directory": "Album", "files": [
                    {"id": "f1", "filename": "Album\\01.flac", "state": "Completed, Succeeded",
                     "size": BATCH_FILE.len(), "bytesTransferred": BATCH_FILE.len()},
                    {"id": "f2", "filename": "Album\\02.flac", "state": "Completed, Errored",
                     "size": BATCH_FILE.len(), "bytesTransferred": 0}
                ]}]}
            ])))
            .expect(removals)
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v0/events"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "timestamp": "2026-11-21T10:42:00",
                    "type": "DownloadFileComplete",
                    "data": serde_json::json!({
                        "localFilename": "/downloads/Album/01.flac",
                        "transfer": {"id": "f1"},
                    })
                    .to_string(),
                }])),
            )
            .mount(server)
            .await;
        for id in ["f1", "f2"] {
            for remove in ["false", "true"] {
                Mock::given(method("DELETE"))
                    .and(path(format!("/api/v0/transfers/downloads/peer/{id}")))
                    .and(query_param("remove", remove))
                    .respond_with(ResponseTemplate::new(204))
                    .expect(removals)
                    .mount(server)
                    .await;
            }
        }
    }

    fn downloads_with_the_batch_file() -> TempDir {
        let downloads = TempDir::new().expect("downloads dir");
        std::fs::create_dir(downloads.path().join("Album")).expect("album folder");
        std::fs::write(downloads.path().join("Album/01.flac"), BATCH_FILE).expect("completed file");
        downloads
    }

    fn item_on(client_id: i64, external_id: &str, state: QueueStateView) -> QueueItemView {
        QueueItemView {
            client_id,
            id: external_id.to_owned(),
            ..queue_item(state, 0.5)
        }
    }

    fn errored() -> QueueStateView {
        undelivered(&[TransferOutcome::Rejected])
    }

    fn undelivered(outcomes: &[TransferOutcome]) -> QueueStateView {
        QueueStateView::from(&cider_download::QueueState::Undelivered {
            failures: TransferFailures::of(outcomes.iter().copied())
                .expect("a file that did not transfer"),
        })
    }

    async fn reconcile_items(storage: &Storage, items: &[QueueItemView], config: &ReconcileConfig) {
        let search =
            SearchService::new(storage, AdapterCache::with_policy(EgressPolicy::new(true)));
        let grabs = storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs");
        let records = storage
            .download_clients()
            .list()
            .await
            .expect("download clients");
        reconcile_queue(
            storage,
            &search,
            items,
            &grabs,
            &client_index(&records),
            config,
            long_running(Timestamp::now(), &missing_since_grabbed(&grabs)),
        )
        .await;
    }

    mod absent_grabs {
        use cider_core::GrabStatus;
        use cider_search::QueueItemView;
        use cider_storage::test_util::{TestStorage, storage};

        use super::{
            AdapterCache, BATCH, DownloadClientKind, DownloadClientUpdate, MissingSince,
            MockServer, NOW, QueueStateView, REMOVAL_GRACE_SECS, STARTED_LONG_AGO, SearchService,
            Storage, TempDir, at, client_index, config, grab_state, item_for, left_open,
            long_running, mount_queue, reconcile_open_grabs, retired_unblocklisted,
            seed_download_client, seed_grab, seed_open_grab, tick, tick_long_missing,
        };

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
                seed_download_client(&storage, DownloadClientKind::Qbittorrent, &dead_qbit, None)
                    .await;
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
                seed_download_client(&storage, DownloadClientKind::Qbittorrent, &dead_qbit, None)
                    .await;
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
}
