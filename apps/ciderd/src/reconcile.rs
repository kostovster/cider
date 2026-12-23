//! The failed-download reconciliation loop: it retires each open grab whose
//! download failed, stalled or vanished, so its title is searched again.

use std::collections::{HashMap, HashSet};
use std::fmt::Display;

use cider_common::redact;
use cider_core::{FailureReason, GrabTargetKind, LengthRefusal};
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
    /// the library can take. Its release is blocklisted for good, or for a
    /// while when a held file is at fault.
    Unusable(UnusableContent),
    /// A completed download landed nothing because of cider's own state rather
    /// than the release: the series its grab targeted has left the library, or
    /// the files are that series' (bar extras carrying no `SxxEyy`) but none of
    /// their episodes is monitored and the grab recorded no coverage to vouch
    /// for them. The TV import loop retires it WITHOUT blocklisting — the
    /// release was never judged bad, so it stays acquirable once the series is
    /// back or monitored. Produced only by the import loop.
    Unwanted,
}

impl FailReason {
    // Safe to persist wherever it lands: the only caller-supplied half is the client's own words, already redacted and bounded by their type.
    fn stored(&self) -> FailureReason {
        match self {
            Self::Stalled => FailureReason::Stalled,
            Self::Errored(reason) | Self::DeadPost(reason) => {
                FailureReason::ClientError(reason.to_string())
            }
            Self::Removed => FailureReason::Vanished,
            Self::Unusable(content) => content.stored(),
            Self::Unwanted => FailureReason::EpisodesUnwanted,
        }
    }

    // A vanished download has nothing left to remove; an errored or stalled one does.
    const fn remove_from_client(&self) -> bool {
        matches!(self, Self::Stalled | Self::Errored(_) | Self::DeadPost(_))
    }

    // `Unusable` and `Unwanted` are retired through the import loops' own
    // storage-only seam ([`retire_refused_grab`]), which never touches the
    // client, so their client-removal answer is only ever read as `false` by
    // omission.

    // A stall or an error the client reported may pass, so it bars the copy for
    // a while; the content decides for itself. A vanished download
    // was deleted outside cider and an unwanted one was refused by cider's own
    // library state: neither judged the release.
    const fn blocklist_kind(&self) -> Option<BlocklistKind> {
        match self {
            Self::Stalled | Self::Errored(_) | Self::DeadPost(_) => Some(BlocklistKind::Temporary),
            Self::Unusable(content) => Some(content.blocklist_kind()),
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
    /// Its movie or episode file was refused for how long it, or the file it
    /// would replace, is.
    Length(LengthRefusal),
}

impl UnusableContent {
    const fn stored(self) -> FailureReason {
        match self {
            Self::NoWantedEpisode => FailureReason::NoWantedEpisode,
            Self::NoVideoFile => FailureReason::NoVideoFile,
            Self::TooSmallForRuntime => FailureReason::TooSmallForRuntime,
            Self::Length(refusal) => FailureReason::VideoLength(refusal),
        }
    }

    // The wrong content stays wrong. A copy refused for the held file has no
    // fault, so another title, a missing episode or a pick may take it later.
    const fn blocklist_kind(self) -> BlocklistKind {
        match self {
            Self::Length(refusal) if !refusal.blames_the_release() => BlocklistKind::Temporary,
            Self::NoWantedEpisode
            | Self::NoVideoFile
            | Self::TooSmallForRuntime
            | Self::Length(_) => BlocklistKind::Permanent,
        }
    }
}

/// Why the movie or TV import loop refused a completed download it claimed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// It holds nothing the library can take.
    Unusable(UnusableContent),
    /// Its series has left the library, or none of its episodes is monitored or
    /// covered by its grab: cider's own state, not the release, refused it.
    Unwanted,
}

impl Refused {
    const fn fail_reason(self) -> FailReason {
        match self {
            Self::Unusable(content) => FailReason::Unusable(content),
            Self::Unwanted => FailReason::Unwanted,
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
    match storage.grab_history().open_grabs().await {
        Ok(grabs) => {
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
        Err(err) => {
            tracing::warn!(error = %err, "reconcile: open-grabs read failed; skipping tick");
        }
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
    for sweep in [RetiredSweep::SoulseekErrors, RetiredSweep::VideoDownloads] {
        sweep_retired(storage, search, items, grabs, &clients.kinds, config, sweep).await;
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
                ) && retry_timed_out_files(
                    storage,
                    grab.download_client,
                    external_id,
                    failures,
                    now,
                    || search.resume_on_client(grab.download_client, external_id),
                )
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
    download_client: i64,
    external_id: &str,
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
        .take_timeout_retry(download_client, external_id, now)
        .await
    {
        Ok(false) => false,
        Ok(true) => {
            if let Err(err) = resume().await {
                tracing::warn!(download_client, external_id = %redact::log_excerpt(external_id), error = %err, "could not ask the Soulseek peer again for the batch's timed-out files");
            }
            true
        }
        Err(err) => {
            tracing::warn!(download_client, external_id = %redact::log_excerpt(external_id), error = %err, "could not record the Soulseek batch's retry; judging it next tick");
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

    async fn retired(
        self,
        storage: &Storage,
        client: i64,
        handles: &[&str],
    ) -> Result<HashSet<String>, StorageError> {
        let grabs = storage.grab_history();
        match self {
            Self::SoulseekErrors => grabs.retired_handles(client, handles).await,
            Self::VideoDownloads => grabs.retired_video_handles(client, handles).await,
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
    grabs: &[GrabRecord],
    client_kinds: &HashMap<i64, DownloadClientKind>,
    config: &ReconcileConfig,
    sweep: RetiredSweep,
) {
    if !config.remove_failed_from_client {
        return;
    }
    let open = open_handles(grabs);
    let clients = client_kinds
        .iter()
        .filter(|(_client, kind)| sweep.takes_client(**kind))
        .map(|(client, _kind)| *client);
    for client in clients {
        let swept: Vec<&QueueItemView> = items
            .iter()
            .filter(|item| {
                item.client_id == client
                    && sweep.takes(item)
                    && !open.contains(&(client, item.id.as_str()))
            })
            .collect();
        let handles: Vec<&str> = swept.iter().map(|item| item.id.as_str()).collect();
        let retired = match sweep.retired(storage, client, &handles).await {
            Ok(retired) => retired,
            Err(err) => {
                tracing::warn!(download_client = client, error = %err, "{}", sweep.read_failed());
                continue;
            }
        };
        for item in swept.into_iter().filter(|item| retired.contains(&item.id)) {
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
        reason = %reason.stored(),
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

async fn retire_in_storage(
    storage: &Storage,
    grab: &GrabRecord,
    reason: &FailReason,
    history: ChildHistory,
    now_dt: Timestamp,
) -> Result<(), StorageError> {
    // The status flip goes last: a crash between steps leaves the grab open for
    // the next tick to replay, and the opposite order could leave a failed grab
    // whose release is still acquirable.
    let why = reason.stored();
    if let Some(kind) = reason.blocklist_kind() {
        storage
            .blocklist()
            .insert_for_grab(grab, why.clone(), now_dt.as_second(), kind)
            .await?;
    }
    if history == ChildHistory::Failed {
        record_child_failures(storage, grab, reason, now_dt).await?;
    }
    // Keyed by client handle where there is one, so a second same-kind client
    // holding the same info-hash is not retired with it; by row id
    // otherwise, because a grab with no handle is still a grab that failed.
    match grab.external_id.as_deref() {
        Some(external_id) if history == ChildHistory::RetryAtOnce => {
            storage
                .grab_history()
                .fail_asking_for_a_retry(grab.download_client, external_id, why, now_dt.as_second())
                .await?;
        }
        Some(external_id) => {
            storage
                .grab_history()
                .fail_by_client_handle(grab.download_client, external_id, why, now_dt.as_second())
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
                .fail_by_id(grab.id, why, now_dt.as_second())
                .await?;
        }
    }
    Ok(())
}

/// Retire a grab whose completed download the movie or TV import loop refused:
/// a `Failed` history row for each child it covered and the grab `failed`, its
/// release blocklisted for good when [`Refused::Unusable`], never when
/// [`Refused::Unwanted`]. The download is left on its client.
pub async fn retire_refused_grab(
    storage: &Storage,
    grab: &GrabRecord,
    refused: Refused,
    now_dt: Timestamp,
) -> Result<(), StorageError> {
    retire_in_storage(
        storage,
        grab,
        &refused.fail_reason(),
        ChildHistory::Failed,
        now_dt,
    )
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
                reason: &reason.stored(),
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
    let reason = reason.stored();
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
pub mod test;
