//! TV-library composition: the long-lived collaborators the TV import pipeline
//! needs, and the background import loop the composition root spawns.
//!
//! The movie and TV import loops both poll the **same** enabled download client
//! and both walk every `Completed` item — the qBit category the grab recorded is
//! not used to dispatch. Routing is by library match inside each pipeline.

mod acquisition;
mod grab;
mod plan;
mod port;
mod rss;
#[cfg(test)]
mod test_support;

pub use rss::run_rss_sync_loop;

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;

use cider_api::EventHub;
use cider_download::QueueState;
use cider_events::EventBus;
use cider_import::settle::fingerprint::Program;
use cider_import::tv::{SeriesGrab, TvImportOutcome, TvImportPipeline};
use cider_import::{AdoptionLock, ImportError};
use cider_mediaserver::{JellyfinClient, LibraryNotifier, PlexClient};
use cider_metadata::{Freshness, SeriesMetadataProviderCore};
use cider_requests::SeriesListing;
use cider_storage::{EpisodeFailure, GrabRecord, Storage, StorageError};

use cider_core::{FailureReason, LengthRefusal, MediaType};

use crate::acquire::{self, ClaimedGrab, LoopClaim, import_loop, loop_claim};
use crate::reconcile::{Refused, UnusableContent};
use crate::requests::RequestCollaborators;

/// The TV loops' name, which an automatic grab claims its episodes under.
pub const LOOP_KIND: &str = "tv";

/// The owned TV-library collaborators, shared behind an `Arc` by the background
/// import loop.
///
/// The download client is intentionally *not* held — it is built per tick from the
/// enabled stored rows, so a runtime client change is picked up on the next
/// tick.
pub struct TvCollaborators {
    storage: Storage,
    adapter_cache: cider_search::AdapterCache,
    series: Arc<dyn SeriesMetadataProviderCore>,
    events: Arc<EventBus>,
    notifiers: Vec<Arc<dyn LibraryNotifier>>,
    adoptions: AdoptionLock,
    lengths: Option<Program>,
}

impl TvCollaborators {
    /// The TV collaborators over the `series` provider, asking `plex` and
    /// `jellyfin`, when given, to rescan after an import, each file of which
    /// lands on a turn of `adoptions`.
    #[must_use]
    pub fn build(
        storage: Storage,
        series: Arc<dyn SeriesMetadataProviderCore>,
        events: Arc<EventBus>,
        adapter_cache: cider_search::AdapterCache,
        plex: Option<Arc<PlexClient>>,
        jellyfin: Option<Arc<JellyfinClient>>,
        adoptions: AdoptionLock,
    ) -> Self {
        Self {
            storage,
            adapter_cache,
            series,
            events,
            notifiers: crate::adapters::media_servers(plex, jellyfin),
            adoptions,
            lengths: None,
        }
    }

    /// These collaborators reading an imported file's length through `program`.
    /// With none, no download whose length must be known lands.
    #[must_use]
    pub fn measured_by(mut self, program: Option<Program>) -> Self {
        self.lengths = program;
        self
    }

    /// Assemble the collaborators directly from their parts. Test-only seam.
    /// Plex and Jellyfin stay unconfigured, and the tests' stand-in answers
    /// lengths.
    #[cfg(test)]
    #[must_use]
    pub(super) fn from_parts(
        storage: Storage,
        series: Arc<dyn SeriesMetadataProviderCore>,
        events: Arc<EventBus>,
        adapter_cache: cider_search::AdapterCache,
    ) -> Self {
        Self {
            storage,
            adapter_cache,
            series,
            events,
            notifiers: Vec::new(),
            adoptions: AdoptionLock::default(),
            lengths: Some(Program::new(
                cider_test_support::media_files::LENGTH_CHILD.into(),
            )),
        }
    }

    /// The [`SeriesListing`] for `tvdb_id`, `None` when the provider cleanly
    /// reports no such series, or an error when the lookup itself failed.
    ///
    /// # Errors
    /// Returns the [`MetadataError`](cider_metadata::MetadataError) the provider
    /// surfaces on a non-`NotFound` failure.
    pub async fn series_listing(
        &self,
        tvdb_id: cider_core::TvdbId,
    ) -> Result<Option<SeriesListing>, cider_metadata::MetadataError> {
        match self
            .series
            .get_series_full(tvdb_id, Freshness::Cached)
            .await
        {
            Ok(full) => Ok(Some(SeriesListing {
                seasons: full.season_numbers(),
                summary: cider_core::TargetSummary {
                    title: full.detail.title,
                    year: full.detail.year,
                    poster_url: full.detail.poster_url.map(|url| url.to_string()),
                },
            })),
            Err(cider_metadata::MetadataError::NotFound) => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub(super) const fn storage(&self) -> &Storage {
        &self.storage
    }

    /// The app-scoped adapter cache.
    pub(super) const fn adapter_cache(&self) -> &cider_search::AdapterCache {
        &self.adapter_cache
    }

    pub fn series(&self) -> Arc<dyn SeriesMetadataProviderCore> {
        Arc::clone(&self.series)
    }

    /// The bundle's media servers, Plex first.
    #[must_use]
    pub fn notifiers(&self) -> &[Arc<dyn LibraryNotifier>] {
        &self.notifiers
    }

    /// The lock each file's import takes its turn on.
    pub const fn adoptions(&self) -> &AdoptionLock {
        &self.adoptions
    }

    fn import_pipeline(&self) -> TvImportPipeline<'_> {
        TvImportPipeline::new(
            &self.storage,
            &self.events,
            &self.notifiers,
            self.adoptions.clone(),
        )
        .measured_by(self.lengths.as_ref())
    }

    /// The running webhook bus.
    pub(super) fn events(&self) -> &EventBus {
        &self.events
    }

    fn request_collaborators(self: &Arc<Self>) -> RequestCollaborators {
        RequestCollaborators::new(
            self.storage.clone(),
            Arc::clone(&self.events),
            None,
            Some(Arc::clone(self)),
            // The reconciles only move a request's status: nothing goes out, and
            // nobody listens here.
            EventHub::new(),
        )
    }
}

#[async_trait]
impl import_loop::ImportLeg for Arc<TvCollaborators> {
    const MEDIA: MediaType = MediaType::Tv;
    const LABEL: &'static str = LOOP_KIND;
    type Carry = ();

    fn storage(&self) -> &Storage {
        &self.storage
    }

    async fn clients(&self) -> Result<Vec<acquire::EnabledClient>, ImportError> {
        acquire::enabled_video_clients(&self.storage, &self.adapter_cache).await
    }

    async fn import_client(
        &self,
        client_id: i64,
        client: &dyn cider_download::DownloadClient,
        _ticks: &mut (),
    ) -> Result<BTreeSet<i64>, ImportError> {
        import_completed_with_client(self, client_id, client).await
    }
}

// The client is a parameter so the loop-level tests can inject a fake and see its
// remove-on-import; `acquire::settled_queue` decides when the tick defers.
async fn import_completed_with_client(
    collaborators: &Arc<TvCollaborators>,
    download_client_id: i64,
    download_client: &dyn cider_download::DownloadClient,
) -> Result<BTreeSet<i64>, ImportError> {
    let mut changed = BTreeSet::new();
    let Some(items) = acquire::settled_queue("tv", &collaborators.storage, download_client).await?
    else {
        return Ok(changed);
    };
    let completed: Vec<String> = items
        .into_iter()
        .filter(|item| item.state == QueueState::Completed)
        .map(|item| item.handle.external_id)
        .collect();
    if completed.is_empty() {
        return Ok(changed);
    }
    let pipeline = collaborators.import_pipeline();
    let now = Timestamp::now();
    let mut imported_tvdbs = std::collections::BTreeSet::new();
    for external_id in completed {
        // Skip downloads grabbed for a movie / album — their own loops own them —
        // and series grabs whose disposition is already decided, which a still-
        // seeding retired torrent otherwise re-offers every tick. An OPEN
        // series-targeted or untargeted download is processed; the TV pipeline
        // matches it internally by title+SxxEyy (an untargeted non-TV file is a
        // quiet NoSeriesMatch outcome, not an error).
        let DownloadClaim::Import(claimed) =
            claim_download(&collaborators.storage, download_client_id, &external_id).await
        else {
            continue;
        };
        let grab = claimed.as_deref().map(|claimed| &claimed.scope);
        match pipeline
            .on_download_complete(download_client, &external_id, grab, now)
            .await
        {
            Ok(outcomes) => {
                log_outcomes(&external_id, &outcomes);
                retire_after_import(
                    collaborators,
                    download_client,
                    &external_id,
                    &outcomes,
                    claimed.as_deref(),
                    now,
                )
                .await;
                // Only a grab's import unmonitors at the cutoff.
                if let Some(claimed) = claimed.as_deref() {
                    let landed: Vec<i64> = outcomes
                        .iter()
                        .flat_map(TvImportOutcome::landed_episode_ids)
                        .copied()
                        .collect();
                    crate::acquire::auto_unmonitor::after_episode_import(
                        &collaborators.storage,
                        claimed.scope.series_id,
                        &landed,
                        now,
                    )
                    .await;
                }
                let landed_series = changed_series(&collaborators.storage, &outcomes).await;
                imported_tvdbs
                    .extend(imported_series_tvdbs(&collaborators.storage, &landed_series).await);
                changed.extend(landed_series);
            }
            Err(err) => {
                let storage = &collaborators.storage;
                handle_failed_import(storage, claimed.as_deref(), &external_id, err, now).await;
            }
        }
    }
    if !imported_tvdbs.is_empty() {
        crate::requests::reconcile_imports(
            &collaborators.request_collaborators(),
            collaborators.events(),
            imported_tvdbs
                .into_iter()
                .map(|tvdb_id| cider_requests::ImportedTarget::Series { tvdb_id }),
        )
        .await;
    }
    Ok(changed)
}

async fn handle_failed_import(
    storage: &Storage,
    claimed: Option<&ClaimedSeriesGrab>,
    external_id: &str,
    err: ImportError,
    now: Timestamp,
) {
    match (err, claimed) {
        // A series grab's download holding no video file never will: the
        // release is at fault. An untargeted one may be another loop's.
        (ImportError::NoMediaFile { .. }, Some(claimed)) => {
            let content = UnusableContent::NoVideoFile;
            retire_unusable(storage, &claimed.record, content, external_id, now).await;
        }
        (ImportError::NoMediaFile { save_path }, None) => {
            tracing::debug!(
                external_id = %external_id,
                save_path = %save_path,
                "tv import loop skipped a download with no video file",
            );
        }
        (err @ (ImportError::GrabEnded { .. } | ImportError::SeriesNotFound { .. }), _) => {
            tracing::debug!(
                external_id = %external_id,
                error = %err,
                "tv import loop skipped a completed download nothing waits for any more",
            );
        }
        (err, _) => {
            tracing::warn!(
                external_id = %external_id,
                error = %err,
                "tv import loop could not import a completed download",
            );
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum GrabDisposition<'grab> {
    // Flip the grab to `imported`: it landed at least one episode, or its
    // episodes already hold their files.
    Imported,
    // Retire the grab as a failure — a series pack that matched nothing wanted.
    Retire(&'grab ClaimedSeriesGrab),
    // Retire the grab as unusable: nothing landed and a file's length refused it.
    RefuseLength(&'grab ClaimedSeriesGrab, LengthRefusal),
    // Leave the grab `grabbed`: nothing landed beside a file whose episode has
    // no row yet (a later tick lands it once the row appears), an untargeted
    // download the loop must not judge, or a conflict that is not the release's
    // fault.
    Leave,
}

#[derive(Debug, PartialEq, Eq)]
struct ClaimedSeriesGrab {
    record: GrabRecord,
    scope: SeriesGrab,
}

enum DownloadClaim {
    // Another loop's, already decided, or its grab unreadable (retried next tick).
    Skip,
    // Import it against its open series grab, or untargeted when `None`.
    Import(Option<Box<ClaimedSeriesGrab>>),
}

async fn claim_download(
    storage: &Storage,
    download_client_id: i64,
    external_id: &str,
) -> DownloadClaim {
    let claimed = match loop_claim(storage, download_client_id, external_id, MediaType::Tv).await {
        LoopClaim::Claim(claimed) => Some(claimed),
        LoopClaim::Untargeted(_) => None,
        LoopClaim::Terminal(_) | LoopClaim::Skip => return DownloadClaim::Skip,
    };
    // Fail-closed like the claim: without its coverage a series grab's episodes
    // would be judged as if nobody had grabbed them.
    match claimed_series_grab(storage, claimed).await {
        Ok(claimed) => DownloadClaim::Import(claimed.map(Box::new)),
        Err(err) => {
            tracing::warn!(
                external_id = %external_id,
                error = %err,
                "tv import loop could not read the series grab behind a download; skipping this tick",
            );
            DownloadClaim::Skip
        }
    }
}

// Built on the row the claim read, so the scope is the grab the claim judged open and series-typed, never a later state of it.
async fn claimed_series_grab(
    storage: &Storage,
    claimed: Option<Box<ClaimedGrab>>,
) -> Result<Option<ClaimedSeriesGrab>, StorageError> {
    let Some(claimed) = claimed else {
        return Ok(None);
    };
    let ClaimedGrab {
        target_id: series_id,
        record,
    } = *claimed;
    let covered_episode_ids = storage
        .episode_history()
        .episode_ids_for_grab(record.id)
        .await?
        .into_iter()
        .collect();
    Ok(Some(ClaimedSeriesGrab {
        scope: SeriesGrab {
            grab_id: record.id,
            series_id,
            covered_episode_ids,
        },
        record,
    }))
}

// An untargeted download is never retired here; only the landed-any rule flips it.
fn classify_grab<'grab>(
    outcomes: &[TvImportOutcome],
    grab: Option<&'grab ClaimedSeriesGrab>,
) -> GrabDisposition<'grab> {
    if imported_any(outcomes) {
        return GrabDisposition::Imported;
    }
    // Nothing landed, so a file naming an episode with no row yet keeps the grab
    // open: the next tick lands it once metadata sync adds the row.
    if outcomes
        .iter()
        .any(|outcome| matches!(outcome, TvImportOutcome::NoEpisodeMatch { .. }))
    {
        return GrabDisposition::Leave;
    }
    // Nothing landed and nothing is pending a late row. Only a series-typed grab
    // is retired; an untargeted download is left for whatever owns it.
    let Some(grab) = grab else {
        return GrabDisposition::Leave;
    };
    // A conflict is not the release's fault (the destination was already taken),
    // so it never retires — leave the grab for the operator / next tick.
    if outcomes
        .iter()
        .any(|outcome| matches!(outcome, TvImportOutcome::Conflict { .. }))
    {
        return GrabDisposition::Leave;
    }
    // A pack one of whose files is already in the library, from an earlier tick
    // that could not judge the rest, ends as if that file landed on this one.
    let landed_before = outcomes
        .iter()
        .any(|outcome| matches!(outcome, TvImportOutcome::SkippedIdentical { .. }));
    let refusals = || outcomes.iter().filter_map(length_refusal);
    if let Some(refusal) = refusals()
        .find(|refusal| refusal.blames_the_release())
        .or_else(|| refusals().next())
        .filter(|_refusal| !landed_before)
    {
        return GrabDisposition::RefuseLength(grab, refusal);
    }
    // A re-grab whose wanted episodes already hold their file (a byte-identical
    // skip, or a held file this one does not replace) while its remaining files
    // simply do not belong — a stray other-series file, one carrying no
    // `SxxEyy`, or an episode nobody wants — is still complete: at least one
    // such file, nothing landed, and every file is either that or an unmatched
    // non-episode. NoEpisodeMatch / Conflict / imported-any have all been ruled
    // out above, so this flips the grab `imported` (the satisfied episodes)
    // rather than leaving it `grabbed` forever.
    if outcomes.iter().any(holds_its_file)
        && outcomes.iter().all(|outcome| {
            holds_its_file(outcome)
                || matches!(
                    outcome,
                    TvImportOutcome::NoSeriesMatch { .. }
                        | TvImportOutcome::NoEpisodeInRelease { .. }
                        | TvImportOutcome::NotWanted { .. }
                        | TvImportOutcome::LengthRefused { .. }
                )
        })
    {
        return GrabDisposition::Imported;
    }
    if !outcomes.is_empty()
        && outcomes.iter().all(|outcome| {
            matches!(
                outcome,
                TvImportOutcome::NoSeriesMatch { .. }
                    | TvImportOutcome::NoEpisodeInRelease { .. }
                    | TvImportOutcome::NotWanted { .. }
            )
        })
    {
        return GrabDisposition::Retire(grab);
    }
    GrabDisposition::Leave
}

const fn length_refusal(outcome: &TvImportOutcome) -> Option<LengthRefusal> {
    match outcome {
        TvImportOutcome::LengthRefused { refusal, .. } => Some(*refusal),
        _ => None,
    }
}

// `outcomes` is non-empty: the retire path only reaches here once every file was judged.
fn refused_by_library(
    outcomes: &[TvImportOutcome],
    scope: &SeriesGrab,
    series_present: bool,
) -> bool {
    debug_assert!(
        !outcomes.is_empty(),
        "precondition: a download reaching retirement has outcomes"
    );
    let unwanted_of_target = |outcome: &TvImportOutcome| {
        matches!(
            outcome,
            TvImportOutcome::NotWanted { series_id, .. } if *series_id == scope.series_id
        )
    };
    !series_present
        || (scope.covered_episode_ids.is_empty()
            && outcomes.iter().any(unwanted_of_target)
            && outcomes.iter().all(|outcome| {
                unwanted_of_target(outcome)
                    || matches!(outcome, TvImportOutcome::NoEpisodeInRelease { .. })
            }))
}

async fn retire_after_import(
    collaborators: &Arc<TvCollaborators>,
    download_client: &dyn cider_download::DownloadClient,
    external_id: &str,
    outcomes: &[TvImportOutcome],
    claimed: Option<&ClaimedSeriesGrab>,
    now: Timestamp,
) {
    match classify_grab(outcomes, claimed) {
        GrabDisposition::Imported => {
            // A covered episode that did not land reads `failed`: the reconciler
            // never sees an `imported` grab, and the failure backoff must count
            // the miss.
            let fully_landed = record_pack_gap_failures(
                &collaborators.storage,
                claimed,
                external_id,
                outcomes,
                now,
            );
            acquire::shared::finalize_imported(
                &collaborators.storage,
                LOOP_KIND,
                download_client,
                external_id,
                claimed.and_then(|claimed| claimed.record.media_target),
                now,
                fully_landed,
            )
            .await;
        }
        GrabDisposition::Retire(grab) => {
            retire_nothing_landed(&collaborators.storage, grab, outcomes, external_id, now).await;
        }
        GrabDisposition::RefuseLength(grab, refusal) => {
            let content = UnusableContent::Length(refusal);
            retire_unusable(
                &collaborators.storage,
                &grab.record,
                content,
                external_id,
                now,
            )
            .await;
        }
        GrabDisposition::Leave => {}
    }
}

// The series' presence is read after the import, so a series deleted while the
// tick imported counts as cider's miss, not the release's; a failed read leaves
// the grab open rather than guess at a blocklist.
async fn retire_nothing_landed(
    storage: &Storage,
    grab: &ClaimedSeriesGrab,
    outcomes: &[TvImportOutcome],
    external_id: &str,
    now: Timestamp,
) {
    let series_present = match storage.series().by_id(grab.scope.series_id).await {
        Ok(series) => series.is_some(),
        Err(err) => {
            tracing::warn!(external_id = %external_id, error = %err, "tv import loop could not read the grab's series; leaving the grab for a later tick");
            return;
        }
    };
    if refused_by_library(outcomes, &grab.scope, series_present) {
        retire_unwanted(storage, &grab.record, external_id, now).await;
    } else {
        retire_unusable(
            storage,
            &grab.record,
            UnusableContent::NoWantedEpisode,
            external_id,
            now,
        )
        .await;
    }
}

async fn retire_unusable(
    storage: &Storage,
    grab: &GrabRecord,
    content: UnusableContent,
    external_id: &str,
    now: Timestamp,
) {
    match crate::reconcile::retire_refused_grab(storage, grab, Refused::Unusable(content), now)
        .await
    {
        // The one operator-visible line for a grab going terminal: the claim
        // skips a grab that already went terminal, so it fires once.
        Ok(()) => {
            tracing::warn!(
                external_id = %external_id,
                grab_id = grab.id,
                release_id = %grab.release_id,
                content = ?content,
                "tv import loop retired a series grab whose completed download it refused; the release is blocklisted and the reconciler removes the download with its files while failed downloads are removed from the client",
            );
        }
        Err(err) => {
            tracing::warn!(external_id = %external_id, error = %err, "tv import loop could not retire a series grab whose download it refused");
        }
    }
}

// Retire `grab` as unwanted — cider's own library state refused its download — without a blocklist entry, and log the transition.
async fn retire_unwanted(storage: &Storage, grab: &GrabRecord, external_id: &str, now: Timestamp) {
    match crate::reconcile::retire_refused_grab(storage, grab, Refused::Unwanted, now).await {
        // Transition-only, like the unusable line above.
        Ok(()) => {
            tracing::warn!(
                external_id = %external_id,
                grab_id = grab.id,
                release_id = %grab.release_id,
                "tv import loop retired a series grab the library does not want: its series was removed, or nothing the download holds is monitored or was grabbed; the release is NOT blocklisted, and unless its series was deleted the reconciler removes the download with its files while failed downloads are removed from the client",
            );
        }
        Err(err) => {
            tracing::warn!(external_id = %external_id, error = %err, "tv import loop could not retire an unwanted series grab");
        }
    }
}

fn imported_any(outcomes: &[TvImportOutcome]) -> bool {
    outcomes
        .iter()
        .any(|outcome| !outcome.landed_episode_ids().is_empty())
}

// Whether the file's episodes hold their file after the import: this very file
// (a byte-identical skip), or one it does not replace.
fn holds_its_file(outcome: &TvImportOutcome) -> bool {
    matches!(
        outcome,
        TvImportOutcome::SkippedIdentical { .. } | TvImportOutcome::NotAnUpgrade { .. }
    )
}

// Returns whether the grab **fully landed**, computed from the same covered-vs-satisfied pass so the gate and the gap-failure writes can never disagree.
async fn record_pack_gap_failures(
    storage: &Storage,
    claimed: Option<&ClaimedSeriesGrab>,
    external_id: &str,
    outcomes: &[TvImportOutcome],
    now: Timestamp,
) -> bool {
    // An untargeted download covers no episode cider knows of.
    let Some(ClaimedSeriesGrab {
        record: grab,
        scope: SeriesGrab {
            covered_episode_ids: covered,
            ..
        },
    }) = claimed
    else {
        return false;
    };
    // A byte-identical skip names no episode, so its episodes pass by the
    // has-file check below instead.
    let landed: std::collections::BTreeSet<i64> = outcomes
        .iter()
        .flat_map(TvImportOutcome::landed_episode_ids)
        .copied()
        .collect();
    let mut fully_landed = !covered.is_empty();
    for &episode_id in covered {
        if landed.contains(&episode_id) {
            continue;
        }
        match storage.episode_files().for_episode(episode_id).await {
            Ok(files) if !files.is_empty() => continue,
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(external_id = %external_id, episode_id, error = %err, "tv import loop could not check file presence for a gap failure; skipping");
                // Unconfirmed coverage must not authorize removal, but a read
                // error must not fabricate a `Failed` row either.
                fully_landed = false;
                continue;
            }
        }
        // Confirmed covered-but-file-less: a real gap. It fails the pack (blocks
        // removal) and earns its terminal `Failed` row — once. This writer is
        // reached again whenever the pass repeats over an unchanged gap (the
        // status flip that would end the re-walk is not guaranteed to have
        // committed), and every duplicate row would refresh the failure streak's
        // clock the backoff reads.
        fully_landed = false;
        if let Err(err) = storage
            .episode_history()
            .record_failed_once(
                episode_id,
                EpisodeFailure::Release {
                    release_title: &grab.title,
                    reason: &FailureReason::EpisodeMissing,
                    grab_id: Some(grab.id),
                },
                now,
            )
            .await
        {
            tracing::warn!(external_id = %external_id, episode_id, error = %err, "tv import loop could not record a pack-gap failure");
        }
    }
    fully_landed
}

// A lookup failure is logged and skipped — the reconcile is best-effort and must not abort the import tick.
async fn imported_series_tvdbs(
    storage: &Storage,
    series_ids: &BTreeSet<i64>,
) -> BTreeSet<cider_core::TvdbId> {
    let mut tvdbs = BTreeSet::new();
    for &series_id in series_ids {
        match storage.series().by_id(series_id).await {
            Ok(Some(series)) => {
                tvdbs.insert(series.tvdb_id);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(series_id, error = %err, "resolve imported series tvdb for reconcile");
            }
        }
    }
    tvdbs
}

// The series the landed files of `outcomes` belong to. An episode that cannot
// be read back is logged and left out.
async fn changed_series(storage: &Storage, outcomes: &[TvImportOutcome]) -> BTreeSet<i64> {
    let mut series = BTreeSet::new();
    // A file's episodes all belong to one series, so its first one names it.
    for episode_id in outcomes
        .iter()
        .filter_map(|outcome| outcome.landed_episode_ids().first().copied())
    {
        match storage.episodes().by_id(episode_id).await {
            Ok(Some(episode)) => {
                series.insert(episode.series_id);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(episode_id, error = %err, "resolve an imported episode's series");
            }
        }
    }
    series
}

// Log the per-file outcomes of one completed TV download at debug level, and
// each file that left a held file in place, with why, at info.
fn log_outcomes(external_id: &str, outcomes: &[TvImportOutcome]) {
    for outcome in outcomes {
        if let TvImportOutcome::NotAnUpgrade { source, reason } = outcome {
            tracing::info!(
                external_id,
                source,
                ?reason,
                "tv import kept the episodes' held file"
            );
        }
        if let TvImportOutcome::LengthRefused { source, refusal } = outcome {
            tracing::info!(
                external_id,
                source,
                ?refusal,
                "tv import refused a file for its length and kept the episodes' held file"
            );
        }
    }
    let imported = outcomes
        .iter()
        .filter(|outcome| !outcome.landed_episode_ids().is_empty())
        .count();
    tracing::debug!(
        external_id,
        files = outcomes.len(),
        imported,
        "tv import loop processed completed download",
    );
}

#[cfg(test)]
mod test;
