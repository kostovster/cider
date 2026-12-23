//! TV-library composition: the long-lived collaborators the TV import pipeline
//! needs, and the background import loop the composition root spawns.
//!
//! The movie and TV import loops both poll the **same** enabled download client
//! and both walk every `Completed` item — the qBit category the grab recorded is
//! not used to dispatch. Routing is by library match inside each pipeline.

mod acquisition;
mod port;
mod rss;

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
use cider_metadata::{Freshness, SeriesMetadataProviderCore, SeriesMetadataProviderExt as _};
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
            notifiers: crate::movies::media_servers(plex, jellyfin),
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::{Storage, TvCollaborators, import_completed_with_client};
    use async_trait::async_trait;
    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{
        EpisodeFile, EpisodeHistoryKind, GrabStatus, GrabTargetKind, MediaType, QualityTier,
    };
    use cider_download::{
        ClientEndpoint, DownloadClient, DownloadClientId, DownloadClientKind, DownloadError,
        DownloadHandle, EnqueueRequest, FinishedOutput, NetworkSession, QueueItem, ReleaseUrl,
    };
    use cider_events::{BusConfig, EventBus};
    use cider_import::tv::TvImportOutcome;
    use cider_search::AdapterCache;
    use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
    use cider_storage::{
        BlocklistKind, ConsecutiveFailures, GrabTarget, NewDownloadClient, NewEpisode,
        NewEpisodeHistory, NewGrab, NewSeason, NewSeries, QualityProfileUpdate,
    };
    use cider_test_support::FakeDownloadClient;
    use cider_test_support::fake_series_metadata::FakeSeriesMetadataProvider;
    use cider_test_support::file_grab_link::{FileTable, file_grab_links, forget_file_row};
    use cider_test_support::media_files::LengthAnswer::{self, Stated};
    use cider_test_support::mocks::{
        nzbget_capture, nzbget_client_row, nzbget_mock_serving, sabnzbd_capture,
        sabnzbd_client_row, sabnzbd_mock_serving,
    };
    use jiff::Timestamp;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tempfile::TempDir;
    use url::Url;
    use wiremock::MockServer;

    use crate::acquire::import_loop::ImportLeg as _;
    use crate::acquire::{ClientRouter as _, StoredClients};

    async fn seed_pack_grab(storage: &Storage, series_id: i64, covered: &[i64]) -> i64 {
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-pack".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
                ..test_util::new_grab("rid-pack", "Series.S01.1080p", 100)
            })
            .await
            .expect("grab");
        for &episode_id in covered {
            storage
                .episode_history()
                .record(&NewEpisodeHistory {
                    episode_id,
                    kind: EpisodeHistoryKind::Grabbed,
                    release_title: None,
                    quality: None,
                    error: None,
                    grab_id: Some(grab.id),
                    created_at: at(100),
                })
                .await
                .expect("grabbed row");
        }
        grab.id
    }

    fn imported_outcome(episode_id: i64) -> TvImportOutcome {
        TvImportOutcome::Imported {
            file: EpisodeFile {
                id: 0,
                path: "/data/tv/ep.mkv".to_owned(),
                size_bytes: 1,
                quality: None,
                parsed: None,
                imported_at: at(300),
                grab_id: None,
            },
            episode_ids: vec![episode_id],
        }
    }

    async fn failed_count(storage: &Storage, episode_id: i64) -> usize {
        storage
            .episode_history()
            .by_episode(episode_id)
            .await
            .expect("history")
            .into_iter()
            .filter(|row| row.kind == EpisodeHistoryKind::Failed)
            .count()
    }

    #[tokio::test]
    async fn pack_gap_failure_is_written_for_a_covered_but_unlanded_episode() {
        // A season pack that grabbed episodes A and B but landed
        // only A must write a terminal `Failed` row for B (the grab is flipped to
        // `imported`, so the reconciler never sees it) — and NOT for A.
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_rooted(&storage, "/data/tv", 2).await;
        let (ep_a, ep_b) = (episodes[0], episodes[1]);
        seed_pack_grab(&storage, series_id, &episodes).await;
        // The import landed episode A only.
        record_pack_gaps(&storage, &[imported_outcome(ep_a)], at(400)).await;

        assert_eq!(
            0,
            failed_count(&storage, ep_a).await,
            "the landed episode gets no failure",
        );
        assert_eq!(
            1,
            failed_count(&storage, ep_b).await,
            "the unlanded covered episode gets a terminal failure",
        );
    }

    #[tokio::test]
    async fn mixed_pack_import_writes_no_failure_for_a_byte_identical_episode() {
        // A mixed pack import — one episode freshly Imported, one
        // covered episode whose file was byte-identical (SkippedIdentical, which
        // carries no episode ids) — must NOT write a Failed row for the episode
        // that HAS its file. Only a covered episode that is genuinely file-less
        // after the import gets one.
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_rooted(&storage, "/data/tv", 3).await;
        let (ep_a, ep_b, ep_c) = (episodes[0], episodes[1], episodes[2]);
        seed_pack_grab(&storage, series_id, &episodes).await;
        // Episode B already has its file (the byte-identical one on disk).
        let file = storage
            .episode_files()
            .create(&cider_storage::test_util::episode_file(
                "/data/tv/Series/S01E02.mkv".to_owned(),
                1,
                None,
                None,
                at(50),
            ))
            .await
            .expect("episode file");
        storage
            .episode_files()
            .attach(file.id, &[ep_b])
            .await
            .expect("attach");

        // The import landed A fresh and skipped B as byte-identical; C got nothing.
        let outcomes = [
            imported_outcome(ep_a),
            TvImportOutcome::SkippedIdentical {
                path: "/data/tv/Series/S01E02.mkv".to_owned(),
            },
        ];
        record_pack_gaps(&storage, &outcomes, at(400)).await;

        assert_eq!(
            0,
            failed_count(&storage, ep_a).await,
            "the freshly-imported episode gets no failure",
        );
        assert_eq!(
            0,
            failed_count(&storage, ep_b).await,
            "the byte-identical episode HAS its file — a Failed row would be a lie",
        );
        assert_eq!(
            1,
            failed_count(&storage, ep_c).await,
            "the genuinely file-less covered episode still gets its failure",
        );
    }

    #[tokio::test]
    async fn a_repeated_pack_gap_pass_writes_one_failure_per_episode() {
        // `acquire::shared::finalize_imported` awaits this writer whether or not
        // the status flip committed, so a grab that stays `grabbed` — a failing
        // `grab_history` write with `episode_history` writes still working — is
        // re-walked, re-classified `Imported` off its all-`SkippedIdentical` outcomes, and earns
        // another identical `Failed` row per unlanded episode every tick. The writer
        // holds the invariant on its own, independent of the claim-side skip, and
        // the surviving row keeps its original timestamp so the damper's streak
        // clock is not refreshed.
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, episodes) = seed_series_rooted(&storage, "/data/tv", 2).await;
        let (ep_a, ep_b) = (episodes[0], episodes[1]);
        seed_pack_grab(&storage, series_id, &episodes).await;

        record_pack_gaps(&storage, &[imported_outcome(ep_a)], at(400)).await;
        record_pack_gaps(&storage, &[imported_outcome(ep_a)], at(900)).await;

        assert_eq!(
            0,
            failed_count(&storage, ep_a).await,
            "the landed episode still gets no failure",
        );
        assert_eq!(
            1,
            failed_count(&storage, ep_b).await,
            "a repeated pass over the same gap adds no second Failed row",
        );
        let surviving = storage
            .episode_history()
            .by_episode(ep_b)
            .await
            .expect("history")
            .into_iter()
            .find(|row| row.kind == EpisodeHistoryKind::Failed)
            .expect("the gap failure");
        assert_eq!(
            at(400),
            surviving.created_at,
            "the surviving row keeps its original timestamp",
        );
    }

    #[tokio::test]
    async fn pack_gap_reports_fully_landed_only_when_every_covered_episode_is_satisfied() {
        // `record_pack_gap_failures` returns true iff the whole pack
        // landed. A full pack reports true (removal may fire); a partial reports
        // false (the missing episode still needs the torrent's bytes).
        let full = {
            let TestStorage { storage, dir: _dir } = storage().await;
            let (series_id, episodes) = seed_series_rooted(&storage, "/data/tv", 2).await;
            let (ep_a, ep_b) = (episodes[0], episodes[1]);
            seed_pack_grab(&storage, series_id, &episodes).await;
            record_pack_gaps(
                &storage,
                &[imported_outcome(ep_a), imported_outcome(ep_b)],
                at(400),
            )
            .await
        };
        assert!(full, "a fully-landed pack reports fully_landed");

        let partial = {
            let TestStorage { storage, dir: _dir } = storage().await;
            let (series_id, episodes) = seed_series_rooted(&storage, "/data/tv", 2).await;
            let ep_a = episodes[0];
            seed_pack_grab(&storage, series_id, &episodes).await;
            record_pack_gaps(&storage, &[imported_outcome(ep_a)], at(400)).await
        };
        assert!(
            !partial,
            "a partial pack (one episode missing) is not fully landed"
        );
    }

    // Over the pack grab `seed_pack_grab` left open.
    async fn record_pack_gaps(
        storage: &Storage,
        outcomes: &[TvImportOutcome],
        now: Timestamp,
    ) -> bool {
        let super::DownloadClaim::Import(claimed) =
            super::claim_download(storage, 1, "hash-pack").await
        else {
            panic!("the pack grab is open");
        };
        super::record_pack_gap_failures(storage, claimed.as_deref(), "hash-pack", outcomes, now)
            .await
    }

    async fn seed_series_rooted(storage: &Storage, root_path: &str, count: u16) -> (i64, Vec<i64>) {
        let placement = Placement::seed(
            storage,
            root_path,
            test_util::quality_profile(
                "P",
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
                ..test_util::new_series(1, "Series", placement)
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
        let mut episode_ids = Vec::new();
        for number in 1..=count {
            episode_ids.push(
                storage
                    .episodes()
                    .create(&NewEpisode {
                        series_id: series.id,
                        season_id: season.id,
                        number,
                        absolute_number: Some(number),
                        title: None,
                        aired_at: Some(at(100)),
                        monitored: true,
                    })
                    .await
                    .expect("episode")
                    .id,
            );
        }
        (series.id, episode_ids)
    }

    // Write a dummy `.mkv` file (TV import is extension-based, not byte-parsed).
    fn write_episode(dir: &std::path::Path, number: u16) {
        let path = dir.join(format!("Series.S01E{number:02}.1080p.WEB-DL.mkv"));
        std::fs::write(&path, b"fake mkv bytes").expect("write episode fixture");
    }

    async fn import_pack(
        land_all: bool,
    ) -> (
        cider_test_support::FakeDownloadClient,
        Storage,
        Vec<i64>,
        (TempDir, TempDir, TempDir),
    ) {
        let pack = stage_pack(land_all).await;
        import_completed_with_client(&pack.collaborators, 1, &pack.client)
            .await
            .expect("import tick");
        (pack.client, pack.storage, pack.episodes, pack.dirs)
    }

    struct StagedPack {
        client: cider_test_support::FakeDownloadClient,
        storage: Storage,
        episodes: Vec<i64>,
        collaborators: Arc<TvCollaborators>,
        // Held so the temp dirs live as long as the pack.
        dirs: (TempDir, TempDir, TempDir),
    }

    async fn stage_pack(land_all: bool) -> StagedPack {
        let lib = TempDir::new().expect("library dir");
        let TestStorage {
            storage,
            dir: db_dir,
        } = storage().await;
        let root_path = lib.path().to_string_lossy().into_owned();
        let (series_id, episodes) = seed_series_rooted(&storage, &root_path, 2).await;
        seed_pack_grab(&storage, series_id, &episodes).await;

        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Series.S01.1080p.WEB-DL");
        std::fs::create_dir_all(&release).expect("mkdir release");
        write_episode(&release, 1);
        if land_all {
            write_episode(&release, 2);
        }

        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-pack", "Series.S01", release);
        let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let collaborators = Arc::new(TvCollaborators::from_parts(
            storage.clone(),
            Arc::new(FakeSeriesMetadataProvider::new()),
            Arc::new(bus),
            cider_search::AdapterCache::default(),
        ));
        StagedPack {
            client,
            storage,
            episodes,
            collaborators,
            dirs: (lib, db_dir, dl),
        }
    }

    async fn grab_status(storage: &Storage, external_id: &str) -> GrabStatus {
        storage
            .grab_history()
            .by_external_id(external_id)
            .await
            .expect("grab lookup")
            .expect("grab row")
            .status
    }

    #[tokio::test]
    async fn a_fully_landed_pack_is_removed_from_its_client_with_its_files() {
        let (client, storage, _episodes, _dirs) = import_pack(true).await;
        let removed = client.removed();
        assert_eq!(1, removed.len(), "exactly one removal for the full pack");
        assert_eq!("hash-pack", removed[0].0.external_id);
        assert!(
            removed[0].1,
            "removal must delete the files (delete_files=true)"
        );
        assert_eq!(
            GrabStatus::Imported,
            grab_status(&storage, "hash-pack").await,
            "the grab still flips to imported",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_pack_goes_to_its_open_grab_once_a_newer_one_was_taken_back() {
        let pack = stage_pack(true).await;
        let repo = pack.storage.grab_history();
        let older = repo
            .by_external_id("hash-pack")
            .await
            .expect("the grab reads")
            .expect("the pack's grab");
        let newer = repo
            .insert(&NewGrab {
                external_id: Some("hash-pack".to_owned()),
                media_target: older.media_target,
                ..test_util::new_grab("rid-again", "Series.S01.1080p", 200)
            })
            .await
            .expect("the newer grab");
        repo.fail_by_id(newer.id, "its request was taken back", 300)
            .await
            .expect("the newer grab ends");

        import_completed_with_client(&pack.collaborators, 1, &pack.client)
            .await
            .expect("import tick");

        let older = repo
            .by_id(older.id)
            .await
            .expect("the grab reads")
            .expect("the pack's grab");
        assert_eq!(
            (GrabStatus::Imported, 1),
            (older.status, pack.client.removed().len()),
            "the download is imported for the grab that waits on it, and leaves by what that \
             grab covered",
        );
        pack.storage.close().await;
    }

    #[tokio::test]
    async fn a_fully_landed_pack_whose_flip_fails_stays_on_its_client() {
        let pack = stage_pack(true).await;
        cider_test_support::fault::fail_updates(&pack.storage, "grab_history").await;

        import_completed_with_client(&pack.collaborators, 1, &pack.client)
            .await
            .expect("import tick");

        assert_eq!(
            (Vec::new(), GrabStatus::Grabbed),
            (
                pack.client.removed(),
                grab_status(&pack.storage, "hash-pack").await
            ),
            "a flip that did not commit removes nothing, so the reconciler never reads a \
             grabbed row whose download is gone",
        );
        pack.storage.close().await;
    }

    #[tokio::test]
    async fn remove_on_import_keeps_a_partial_pack_torrent() {
        // A partial season pack (an episode never landed)
        // keeps its torrent. The status still flips and the still-missing
        // episode's gap-Failed row is still written.
        let (client, storage, episodes, _dirs) = import_pack(false).await;
        assert!(
            client.removed().is_empty(),
            "a partial pack must NOT be removed from the client",
        );
        assert_eq!(
            GrabStatus::Imported,
            grab_status(&storage, "hash-pack").await,
            "a partial import still flips the grab to imported",
        );
        // The season's second episode never landed → one terminal Failed row.
        let mut failed = 0_usize;
        for episode_id in episodes {
            failed += failed_count(&storage, episode_id).await;
        }
        assert_eq!(1, failed, "the one unlanded episode gets its Failed row");
        storage.close().await;
    }

    async fn seed_one_ep_series(storage: &Storage, tvdb: u32, title: &str) -> (i64, i64, TempDir) {
        let lib = TempDir::new().expect("library dir");
        let placement = Placement::seed(
            storage,
            &lib.path().to_string_lossy(),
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
                ..test_util::new_series(tvdb, title, placement)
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
        let episode_id = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number: 1,
                absolute_number: Some(1),
                title: None,
                aired_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("episode")
            .id;
        (series.id, episode_id, lib)
    }

    async fn import_series_tick(
        storage: &Storage,
        collaborators: &Arc<TvCollaborators>,
        tvdb: u32,
        title: &str,
        handle: &str,
    ) -> (cider_test_support::FakeDownloadClient, (TempDir, TempDir)) {
        let (series_id, episode_id, lib) = seed_one_ep_series(storage, tvdb, title).await;
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(handle.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
                ..test_util::new_grab(
                    &format!("rid-{handle}"),
                    &format!("{title}.S01E01.1080p"),
                    100,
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
                created_at: at(100),
            })
            .await
            .expect("grabbed row");

        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join(format!("{title}.S01.1080p.WEB-DL"));
        std::fs::create_dir_all(&release).expect("mkdir release");
        std::fs::write(
            release.join(format!("{title}.S01E01.1080p.WEB-DL.mkv")),
            b"fake mkv bytes",
        )
        .expect("write episode fixture");
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(handle, &format!("{title}.S01"), release);
        import_completed_with_client(collaborators, 1, &client)
            .await
            .expect("import tick");
        (client, (lib, dl))
    }

    // The live two-file SABnzbd job `history-two-file.json` reports completed: a season folder.
    const SAB_SEASON_JOB: &str = "979103e1-9d17-4126-8b44-743df2d49cf7";
    // That job's folder below SABnzbd's completed-downloads directory, as its `storage` names it.
    const SAB_SEASON_FOLDER: &str = "cider/Cider.Pack.Show.S01.1080p.WEB-DL.x264-GRP";
    // The two episode files the job's NZB held.
    const SAB_SEASON_FILES: [&str; 2] = [
        "Cider.Pack.Show.S01E01.1080p.WEB-DL.x264-GRP.mkv",
        "Cider.Pack.Show.S01E02.1080p.WEB-DL.x264-GRP.mkv",
    ];
    // The handle of the one-episode job `history-episode-success.json` reports (NZBID 3).
    // An NZBGet handle is the job id and the first 16 hex characters of the
    // SHA-256 of its `NZBFilename`.
    const NZBGET_EPISODE_JOB: &str = "3:b229971d71c32687";
    // That job's folder below NZBGet's `DestDir`, as its `DestDir` names it.
    const NZBGET_EPISODE_FOLDER: &str = "cider/Cider.Long.Show.S01E01.1080p.WEB-DL.x264-GRP";
    // The one episode file the job's NZB held.
    const NZBGET_EPISODE_FILE: &str = "Cider.Long.Show.S01E01.1080p.WEB-DL.x264-GRP.mkv";

    async fn import_usenet_series(
        storage: &Storage,
        server: &MockServer,
        row: fn(&MockServer, &Path) -> NewDownloadClient,
        downloads: &Path,
        (series_id, covered): (i64, &[i64]),
        (handle, folder, files): (&str, &str, &[&str]),
    ) {
        storage
            .download_clients()
            .create(&row(server, downloads))
            .await
            .expect("store the Usenet client");
        let routed = StoredClients::new(
            storage.clone(),
            cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
        )
        .route(&ReleaseUrl::NzbFile {
            url: Url::parse("https://indexer.example/getnzb/1.nzb").expect("nzb url"),
            content: None,
        })
        .await
        .expect("an .nzb routes to the stored Usenet client");
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                download_client: routed.id,
                external_id: Some(handle.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
                ..test_util::new_grab(&format!("rid-{handle}"), folder, 100)
            })
            .await
            .expect("grab");
        for &episode_id in covered {
            storage
                .episode_history()
                .record(&NewEpisodeHistory {
                    episode_id,
                    kind: EpisodeHistoryKind::Grabbed,
                    release_title: None,
                    quality: None,
                    error: None,
                    grab_id: Some(grab.id),
                    created_at: at(100),
                })
                .await
                .expect("grabbed row");
        }
        let job = downloads.join(folder);
        std::fs::create_dir_all(&job).expect("mkdir job folder");
        for file in files {
            std::fs::write(job.join(file), b"fake mkv bytes").expect("write episode file");
        }
        let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let collaborators = Arc::new(TvCollaborators::from_parts(
            storage.clone(),
            Arc::new(FakeSeriesMetadataProvider::new()),
            Arc::new(bus),
            AdapterCache::default(),
        ));
        import_completed_with_client(&collaborators, routed.id, routed.client.as_ref())
            .await
            .expect("import tick");
    }

    #[tokio::test]
    async fn a_completed_sabnzbd_season_folder_imports_its_episodes() {
        // The live two-file job names its folder as `storage`; both episode
        // files in it land.
        let TestStorage { storage, dir: _db } = storage().await;
        let (series_id, first, _lib) = seed_one_ep_series(&storage, 2, "Cider Pack Show").await;
        let season = storage
            .seasons()
            .by_series(series_id)
            .await
            .expect("seasons")[0]
            .id;
        let second = storage
            .episodes()
            .create(&NewEpisode {
                series_id,
                season_id: season,
                number: 2,
                absolute_number: Some(2),
                title: None,
                aired_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("second episode")
            .id;
        let sab = sabnzbd_mock_serving(
            sabnzbd_capture("queue-empty.json"),
            sabnzbd_capture("history-two-file.json"),
        )
        .await;
        let downloads = TempDir::new().expect("download dir");

        import_usenet_series(
            &storage,
            &sab,
            sabnzbd_client_row,
            downloads.path(),
            (series_id, &[first, second]),
            (SAB_SEASON_JOB, SAB_SEASON_FOLDER, &SAB_SEASON_FILES),
        )
        .await;

        assert_eq!(
            (GrabStatus::Imported, 1, 1),
            (
                grab_status(&storage, SAB_SEASON_JOB).await,
                file_count(&storage, first).await,
                file_count(&storage, second).await,
            ),
            "the season grab is imported with one file per episode",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_completed_nzbget_episode_imports_from_its_dest_dir() {
        // No script moved this job (`FinalDir` is empty), so its file is read in
        // its `DestDir`.
        let TestStorage { storage, dir: _db } = storage().await;
        let (series_id, episode, _lib) = seed_one_ep_series(&storage, 3, "Cider Long Show").await;
        let nzbget = nzbget_mock_serving(
            nzbget_capture("status-downloading.json"),
            nzbget_capture("listgroups-dead-provider.json"),
            nzbget_capture("history-episode-success.json"),
        )
        .await;
        let downloads = TempDir::new().expect("download dir");

        import_usenet_series(
            &storage,
            &nzbget,
            nzbget_client_row,
            downloads.path(),
            (series_id, &[episode]),
            (
                NZBGET_EPISODE_JOB,
                NZBGET_EPISODE_FOLDER,
                &[NZBGET_EPISODE_FILE],
            ),
        )
        .await;

        assert_eq!(
            (GrabStatus::Imported, 1),
            (
                grab_status(&storage, NZBGET_EPISODE_JOB).await,
                file_count(&storage, episode).await,
            ),
            "the episode grab is imported with the episode's file",
        );
        storage.close().await;
    }

    // The series section the test Plex client carries.
    const SERIES_SECTION: &str = "7";

    // The bundle refreshes the series section of the Plex client it was built
    // with, the one boot builds from the settings row.
    #[tokio::test]
    async fn an_import_refreshes_the_series_section_its_plex_client_carries() {
        let server = cider_test_support::mocks::plex_mock().await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let collaborators = plex_wired_tv_collaborators(&storage, &server);

        let (_client, _dirs) =
            import_series_tick(&storage, &collaborators, 1, "Relocated", "hash-plex").await;

        assert_eq!(
            vec![format!("/library/sections/{SERIES_SECTION}/refresh")],
            cider_test_support::mocks::plex_refreshed_section_paths(&server).await,
            "the import refreshes the series section of the bundle's Plex client",
        );
        storage.close().await;
    }

    // The bundle's Jellyfin client reaches the episode import, so a landed
    // episode asks Jellyfin to rescan its TV library and nothing else.
    #[tokio::test]
    async fn an_import_with_a_live_jellyfin_client_refreshes_its_tv_library() {
        let server = cider_test_support::mocks::jellyfin_mock().await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let mut config = crate::config::CiderdConfig::default();
        config.metadata.tmdb.api_key = Some(cider_common::config::SecretString::new(
            "test-key".to_owned(),
        ));
        let live_jellyfin = crate::movies::build_jellyfin(
            &crate::config::JellyfinBlock {
                url: Some(server.uri()),
                api_key: Some(cider_common::config::SecretString::new(
                    cider_test_support::mocks::JELLYFIN_API_KEY.to_owned(),
                )),
            },
            cider_common::settings_validation::EgressPolicy::new(true),
        )
        .expect("the Jellyfin block builds")
        .map(Arc::new);
        let collaborators = Arc::new(TvCollaborators::build(
            storage.clone(),
            crate::movies::build_tmdb(&config.metadata.tmdb)
                .expect("the TMDB block builds")
                .map(
                    |tmdb| -> Arc<dyn cider_metadata::SeriesMetadataProviderCore> {
                        Arc::new(tmdb)
                    },
                )
                .expect("a TMDB key builds the provider"),
            Arc::new(bus),
            cider_search::AdapterCache::default(),
            None,
            live_jellyfin,
            cider_import::AdoptionLock::default(),
        ));

        let (_client, _dirs) =
            import_series_tick(&storage, &collaborators, 1, "Jellyfin", "hash-jellyfin").await;
        assert_eq!(
            GrabStatus::Imported,
            grab_status(&storage, "hash-jellyfin").await,
            "precondition: the import landed the episode, so a refresh was due",
        );

        assert_eq!(
            vec![format!(
                "/Items/{}/Refresh",
                cider_test_support::mocks::JELLYFIN_TV_ITEM_ID
            )],
            cider_test_support::mocks::jellyfin_refreshed_item_paths(&server).await,
            "the import refreshes the Jellyfin TV library once",
        );
        storage.close().await;
    }

    // TV collaborators built the way the composition root builds them at boot:
    // a TMDB key (the series provider, never called by an import) and the Plex
    // client of a Plex block pointing at `server` with `SERIES_SECTION`.
    fn plex_wired_tv_collaborators(
        storage: &Storage,
        server: &wiremock::MockServer,
    ) -> Arc<TvCollaborators> {
        let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let mut config = crate::config::CiderdConfig::default();
        config.metadata.tmdb.api_key = Some(cider_common::config::SecretString::new(
            "test-key".to_owned(),
        ));
        let live_plex = crate::movies::build_plex(
            &crate::config::PlexBlock {
                url: Some(server.uri()),
                token: Some(cider_common::config::SecretString::new(
                    "boot-token".to_owned(),
                )),
                movies_section: None,
                series_section: Some(SERIES_SECTION.to_owned()),
                music_section: None,
            },
            cider_common::settings_validation::EgressPolicy::new(true),
        )
        .expect("the boot Plex block builds")
        .map(Arc::new);
        Arc::new(TvCollaborators::build(
            storage.clone(),
            crate::movies::build_tmdb(&config.metadata.tmdb)
                .expect("the TMDB block builds")
                .map(
                    |tmdb| -> Arc<dyn cider_metadata::SeriesMetadataProviderCore> {
                        Arc::new(tmdb)
                    },
                )
                .expect("a TMDB key builds the provider"),
            Arc::new(bus),
            cider_search::AdapterCache::default(),
            live_plex,
            None,
            cider_import::AdoptionLock::default(),
        ))
    }

    pub(in crate::tv) fn tv_collaborators(storage: &Storage) -> Arc<TvCollaborators> {
        let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        Arc::new(TvCollaborators::from_parts(
            storage.clone(),
            Arc::new(FakeSeriesMetadataProvider::new()),
            Arc::new(bus),
            cider_search::AdapterCache::default(),
        ))
    }

    async fn seed_series_grab(
        storage: &Storage,
        series_id: i64,
        covered: &[i64],
        handle: &str,
        release_id: &str,
    ) -> i64 {
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(handle.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
                ..test_util::new_grab(release_id, "Series.S01.1080p", 100)
            })
            .await
            .expect("grab");
        for &episode_id in covered {
            storage
                .episode_history()
                .record(&NewEpisodeHistory {
                    episode_id,
                    kind: EpisodeHistoryKind::Grabbed,
                    release_title: None,
                    quality: None,
                    error: None,
                    grab_id: Some(grab.id),
                    created_at: at(100),
                })
                .await
                .expect("grabbed row");
        }
        grab.id
    }

    async fn tick_over_files(
        collaborators: &Arc<TvCollaborators>,
        handle: &str,
        release_name: &str,
        filenames: &[&str],
    ) -> (cider_test_support::FakeDownloadClient, TempDir) {
        let (client, dl) = completed_download(handle, release_name, filenames);
        import_completed_with_client(collaborators, 1, &client)
            .await
            .expect("import tick");
        (client, dl)
    }

    // A fake client listing one completed download on `handle`: a release dir
    // `release_name` holding `filenames` (each `b"fake mkv bytes"`).
    fn completed_download(
        handle: &str,
        release_name: &str,
        filenames: &[&str],
    ) -> (cider_test_support::FakeDownloadClient, TempDir) {
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join(release_name);
        std::fs::create_dir_all(&release).expect("mkdir release");
        for name in filenames {
            std::fs::write(release.join(name), b"fake mkv bytes").expect("write media");
        }
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(handle, release_name, release);
        (client, dl)
    }

    async fn tick_over_episodes(
        collaborators: &Arc<TvCollaborators>,
        handle: &str,
        numbers: &[u16],
    ) -> (cider_test_support::FakeDownloadClient, TempDir) {
        let names: Vec<String> = numbers
            .iter()
            .map(|n| format!("Series.S01E{n:02}.1080p.WEB-DL.mkv"))
            .collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        tick_over_files(collaborators, handle, "Series.S01.1080p.WEB-DL", &refs).await
    }

    // Copied from cider-search's `torrent_meta::torrent_bytes` test builder,
    // cut to files directly under the torrent's root.
    pub(in crate::tv) fn pack_torrent(name: &str, files: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"d4:infod5:filesl");
        for file in files {
            out.extend_from_slice(
                format!("d6:lengthi10e4:pathl{}:{file}ee", file.len()).as_bytes(),
            );
        }
        out.extend_from_slice(format!("e4:name{}:{name}ee", name.len()).as_bytes());
        out
    }

    pub(in crate::tv) async fn seeded_tv(
        count: u16,
    ) -> (Storage, i64, Vec<i64>, (TempDir, TempDir)) {
        let TestStorage {
            storage,
            dir: db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("library dir");
        let root_path = lib.path().to_string_lossy().into_owned();
        let (series_id, episodes) = seed_series_rooted(&storage, &root_path, count).await;
        (storage, series_id, episodes, (lib, db_dir))
    }

    #[tokio::test]
    async fn a_season_pack_pass_reports_its_series_changed_once() {
        let (storage, series_id, episodes, _dirs) = seeded_tv(2).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-pack", "rid-pack").await;
        let (client, _dl) = completed_download(
            "hash-pack",
            "Series.S01.1080p.WEB-DL",
            &[
                "Series.S01E01.1080p.WEB-DL.mkv",
                "Series.S01E02.1080p.WEB-DL.mkv",
            ],
        );

        let changed = import_completed_with_client(&collaborators, 1, &client)
            .await
            .expect("import tick");

        assert_eq!(
            std::collections::BTreeSet::from([series_id]),
            changed,
            "a pass landing two episodes of one series reports that series once",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn all_skipped_identical_series_grab_flips_to_imported_and_is_removed() {
        // A series-typed grab whose files are ALL already present
        // (byte-identical, nothing new lands) is still done — the grab flips to
        // `imported` rather than sticking `grabbed` forever.
        let (storage, series_id, episodes, _dirs) = seeded_tv(2).await;
        let collaborators = tv_collaborators(&storage);

        // Tick 1: a first grab lands both episodes.
        seed_series_grab(&storage, series_id, &episodes, "hash-1", "rid-1").await;
        tick_over_episodes(&collaborators, "hash-1", &[1, 2]).await;

        // Tick 2: a fresh grab over a byte-identical download — every file is a
        // SkippedIdentical no-op, but the grab still retires.
        seed_series_grab(&storage, series_id, &episodes, "hash-2", "rid-2").await;
        let (client, _dl) = tick_over_episodes(&collaborators, "hash-2", &[1, 2]).await;

        let removal = (
            DownloadHandle {
                client_id: client.id(),
                external_id: "hash-2".to_owned(),
            },
            true,
        );
        assert_eq!(
            (GrabStatus::Imported, vec![removal]),
            (grab_status(&storage, "hash-2").await, client.removed()),
            "an all-SkippedIdentical series grab still retires to imported, and its \
             download leaves the client with its files",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_skipped_plus_unmatched_series_pack_flips_to_imported() {
        // A series-typed pack whose per-file outcomes MIX SkippedIdentical
        // (wanted episodes already present byte-identical) with NoSeriesMatch (a
        // stray file from another series) — nothing new lands, no NoEpisodeMatch,
        // no Conflict — is still complete: the wanted episodes are satisfied, so
        // the grab retires `imported` instead of sticking `grabbed` forever.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);

        // Tick 1: a first grab lands E01.
        seed_series_grab(&storage, series_id, &episodes, "hash-1", "rid-1").await;
        tick_over_episodes(&collaborators, "hash-1", &[1]).await;

        // Tick 2: a series-typed re-grab over a byte-identical E01
        // (SkippedIdentical) alongside a stray file from another series
        // (NoSeriesMatch).
        seed_series_grab(&storage, series_id, &episodes, "hash-mix", "rid-mix").await;
        tick_over_files(
            &collaborators,
            "hash-mix",
            "Series.S01.1080p.WEB-DL",
            &[
                "Series.S01E01.1080p.WEB-DL.mkv",
                "Unrelated.Show.S01E02.1080p.WEB-DL.mkv",
            ],
        )
        .await;

        assert_eq!(
            GrabStatus::Imported,
            grab_status(&storage, "hash-mix").await,
            "a SkippedIdentical + NoSeriesMatch series pack retires to imported",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_skipped_plus_no_episode_series_pack_flips_to_imported() {
        // The same mix, but the stray file carries no `SxxEyy` tag
        // (NoEpisodeInRelease — a recap file) rather than matching another
        // series. Still complete → the grab retires `imported`.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);

        seed_series_grab(&storage, series_id, &episodes, "hash-1", "rid-1").await;
        tick_over_episodes(&collaborators, "hash-1", &[1]).await;

        seed_series_grab(&storage, series_id, &episodes, "hash-mix", "rid-mix").await;
        tick_over_files(
            &collaborators,
            "hash-mix",
            "Series.S01.1080p.WEB-DL",
            &[
                "Series.S01E01.1080p.WEB-DL.mkv",
                "Series.Recap.1080p.WEB-DL.mkv",
            ],
        )
        .await;

        assert_eq!(
            GrabStatus::Imported,
            grab_status(&storage, "hash-mix").await,
            "a SkippedIdentical + NoEpisodeInRelease series pack retires to imported",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_pack_whose_held_episode_sits_beside_a_row_less_file_keeps_its_grab() {
        // Nothing lands: E01 already holds this very file and E02 has no row
        // yet, so the grab stays open for the tick that finds the row.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-1", "rid-1").await;
        tick_over_episodes(&collaborators, "hash-1", &[1]).await;
        seed_series_grab(&storage, series_id, &episodes, "hash-pack", "rid-pack").await;

        tick_over_episodes(&collaborators, "hash-pack", &[1, 2]).await;

        assert_eq!(
            GrabStatus::Grabbed,
            grab_status(&storage, "hash-pack").await,
            "a pass that lands nothing beside a row-less file leaves the grab open",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_pack_whose_only_unlanded_file_has_no_episode_row_closes_its_grab() {
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-pack", "rid-pack").await;

        tick_over_episodes(&collaborators, "hash-pack", &[1, 9]).await;

        assert_eq!(
            GrabStatus::Imported,
            grab_status(&storage, "hash-pack").await,
            "the covered episode landed; a file naming an episode the metadata lacks never keeps the grab open",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_claimed_series_download_holding_only_an_archive_retires_and_blocklists_its_grab() {
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-rar", "rid-rar").await;

        tick_over_files(
            &collaborators,
            "hash-rar",
            "Series.S01E01.1080p.WEB-DL",
            &["series.s01e01.1080p.web-dl.rar"],
        )
        .await;

        assert_eq!(
            (GrabStatus::Failed, true),
            (
                grab_status(&storage, "hash-rar").await,
                is_blocklisted(&storage, "rid-rar").await,
            ),
            "a download the import can never use is retired as unusable, not left open forever",
        );
        storage.close().await;
    }

    const WHOLE: LengthAnswer = Stated(Duration::from_mins(45));
    const SHORT: LengthAnswer = Stated(Duration::from_mins(6));

    // A series whose first two episodes hold an SDTV file each, and the completed
    // download of WEB-DL 1080p copies that would replace them.
    struct StagedCopies {
        storage: Storage,
        client: FakeDownloadClient,
        release: PathBuf,
        held: Vec<PathBuf>,
        episodes: Vec<i64>,
        _dirs: [TempDir; 3],
    }

    #[derive(Debug, PartialEq, Eq)]
    struct CopiesVerdict {
        status: GrabStatus,
        reason: Option<String>,
        blocklisted: Option<BlocklistKind>,
        // Whether each episode's held file is still on disk.
        held: [bool; 2],
    }

    impl StagedCopies {
        // The copies are of the first episodes, one per entry of `copies`.
        async fn stage(held: [LengthAnswer; 2], copies: &[LengthAnswer]) -> Self {
            let (storage, series_id, episodes, (lib, db)) = seeded_tv(2).await;
            let mut files = Vec::new();
            for (number, (episode, answer)) in (1..).zip(episodes.iter().zip(held)) {
                files.push(hold_episode(&storage, lib.path(), (number, *episode), answer).await);
            }
            let series = storage
                .series()
                .by_id(series_id)
                .await
                .expect("the series reads")
                .expect("the series");
            let profile = test_util::quality_profile(
                "P",
                MediaType::Tv,
                &[QualityTier::WebDl1080p, QualityTier::Sdtv],
                QualityTier::WebDl1080p,
            );
            storage
                .quality_profiles()
                .update(series.quality_profile_id, &QualityProfileUpdate { profile })
                .await
                .expect("the profile update")
                .expect("the profile");
            seed_series_grab(&storage, series_id, &episodes, "hash-copies", "rid-copies").await;
            let (client, dl) = completed_download("hash-copies", "Series.S01.1080p.WEB-DL", &[]);
            let staged = Self {
                storage,
                client,
                release: dl.path().join("Series.S01.1080p.WEB-DL"),
                held: files,
                episodes,
                _dirs: [lib, db, dl],
            };
            for (number, answer) in (1..).zip(copies) {
                staged.copy_answers(number, *answer);
            }
            staged
        }

        fn copy_answers(&self, number: u16, answer: LengthAnswer) {
            let copy = self
                .release
                .join(format!("Series.S01E{number:02}.1080p.WEB-DL.mkv"));
            let content = format!("copy {number} {}", answer.file_end());
            std::fs::write(copy, content).expect("write the copy");
        }

        async fn tick(&self) -> CopiesVerdict {
            import_completed_with_client(&tv_collaborators(&self.storage), 1, &self.client)
                .await
                .expect("import tick");
            let grab = self
                .storage
                .grab_history()
                .by_external_id("hash-copies")
                .await
                .expect("grab lookup")
                .expect("grab row");
            let blocklisted = self
                .storage
                .blocklist()
                .list()
                .await
                .expect("blocklist")
                .into_iter()
                .find(|entry| entry.release_id == grab.release_id)
                .map(|entry| entry.kind);
            CopiesVerdict {
                status: grab.status,
                reason: grab.failure_reason,
                blocklisted,
                held: [self.held[0].exists(), self.held[1].exists()],
            }
        }
    }

    async fn hold_episode(
        storage: &Storage,
        lib: &Path,
        (number, episode_id): (u16, i64),
        answer: LengthAnswer,
    ) -> PathBuf {
        let path = lib.join(format!(
            "Series/Season 01/Series - S01E{number:02} SDTV.mkv"
        ));
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
        std::fs::write(&path, answer.file_end()).expect("write the held file");
        let row = storage
            .episode_files()
            .create(&test_util::episode_file(
                path.display().to_string(),
                4,
                Some(QualityTier::Sdtv),
                None,
                at(1),
            ))
            .await
            .expect("the held row");
        storage
            .episode_files()
            .attach(row.id, &[episode_id])
            .await
            .expect("the held file's episode");
        path
    }

    #[tokio::test]
    async fn a_series_download_of_a_far_shorter_episode_retires_and_blocklists_its_grab() {
        for copies in [&[SHORT][..], &[SHORT, SHORT]] {
            let staged = StagedCopies::stage([WHOLE; 2], copies).await;

            let verdict = staged.tick().await;

            assert_eq!(
                CopiesVerdict {
                    status: GrabStatus::Failed,
                    reason: Some(
                        "completed download's video is only 6 of 45 minutes long".to_owned()
                    ),
                    blocklisted: Some(BlocklistKind::Permanent),
                    held: [true, true],
                },
                verdict,
                "nothing landed, so the release is at fault: {copies:?}",
            );
            staged.storage.close().await;
        }
    }

    #[tokio::test]
    async fn a_pack_that_lands_beside_a_far_shorter_episode_is_imported() {
        let staged = StagedCopies::stage([WHOLE; 2], &[SHORT, WHOLE]).await;

        let verdict = staged.tick().await;

        assert_eq!(
            imported_keeping([true, false]),
            verdict,
            "the whole episode replaced its file and the short one replaced nothing",
        );
        staged.storage.close().await;
    }

    #[tokio::test]
    async fn copies_refused_for_the_held_episode_files_blocklist_their_release_for_a_while() {
        let staged = StagedCopies::stage([LengthAnswer::Unstated; 2], &[WHOLE, WHOLE]).await;

        let verdict = staged.tick().await;

        assert_eq!(
            CopiesVerdict {
                status: GrabStatus::Failed,
                reason: Some(
                    "the file in the library states no length cider can read, so it was not \
                     replaced"
                        .to_owned()
                ),
                blocklisted: Some(BlocklistKind::Temporary),
                held: [true, true],
            },
            verdict,
            "the release is not at fault for held files of unknown length",
        );
        for episode in &staged.episodes {
            let failures = staged
                .storage
                .episode_history()
                .consecutive_failures(*episode)
                .await
                .expect("the episode's failure streak");
            assert_ne!(
                ConsecutiveFailures::none(),
                failures,
                "the refusal counts for the backoff, which spaces the next searches",
            );
        }
        staged.storage.close().await;
    }

    #[tokio::test]
    async fn a_pack_refused_for_a_held_file_and_for_its_own_is_blocklisted_for_its_own() {
        let staged = StagedCopies::stage([LengthAnswer::Unstated, WHOLE], &[WHOLE, SHORT]).await;

        let verdict = staged.tick().await;

        assert_eq!(
            CopiesVerdict {
                status: GrabStatus::Failed,
                reason: Some("completed download's video is only 6 of 45 minutes long".to_owned()),
                blocklisted: Some(BlocklistKind::Permanent),
                held: [true, true],
            },
            verdict,
        );
        staged.storage.close().await;
    }

    #[tokio::test]
    async fn a_pack_cider_could_not_ask_for_a_length_waits_for_the_next_tick() {
        for (then, keeps) in [(WHOLE, [false, false]), (SHORT, [false, true])] {
            let staged = StagedCopies::stage([WHOLE; 2], &[WHOLE, LengthAnswer::Fails]).await;

            let failed = staged.tick().await;
            staged.copy_answers(2, then);
            let asked_again = staged.tick().await;

            assert_eq!(
                [
                    CopiesVerdict {
                        status: GrabStatus::Grabbed,
                        reason: None,
                        blocklisted: None,
                        held: [false, true],
                    },
                    imported_keeping(keeps),
                ],
                [failed, asked_again],
                "the first file landed and nothing is decided of the second until it answers \
                 {then:?}",
            );
            staged.storage.close().await;
        }
    }

    const fn imported_keeping(held: [bool; 2]) -> CopiesVerdict {
        CopiesVerdict {
            status: GrabStatus::Imported,
            reason: None,
            blocklisted: None,
            held,
        }
    }

    #[tokio::test]
    async fn an_untargeted_download_holding_only_an_archive_is_left_alone() {
        let (storage, _series_id, _episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-raw-rar".to_owned()),
                ..test_util::new_grab("rid-raw-rar", "Series.S01E01.1080p.WEB-DL", 100)
            })
            .await
            .expect("grab");

        tick_over_files(
            &collaborators,
            "hash-raw-rar",
            "Series.S01E01.1080p.WEB-DL",
            &["series.s01e01.1080p.web-dl.rar"],
        )
        .await;

        assert_eq!(
            (GrabStatus::Grabbed, false),
            (
                grab_status(&storage, "hash-raw-rar").await,
                is_blocklisted(&storage, "rid-raw-rar").await,
            ),
            "a download no series grab is behind may belong to another loop, so the tv loop never retires it",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_tv_import_loop_does_not_poll_a_soulseek_client() {
        let (storage, _series_id, _episodes, _dirs) = seeded_tv(1).await;
        let slskd = MockServer::start().await;
        crate::acquire::shared::test::seed_client(
            &storage,
            DownloadClientKind::Soulseek,
            &slskd.uri(),
        )
        .await;
        let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let collaborators = Arc::new(TvCollaborators::from_parts(
            storage.clone(),
            Arc::new(FakeSeriesMetadataProvider::new()),
            Arc::new(bus),
            AdapterCache::with_policy(EgressPolicy::new(true)),
        ));

        let mut carry = ();
        for client in collaborators.clients().await.expect("the enabled clients") {
            collaborators
                .import_client(client.id, client.client.as_ref(), &mut carry)
                .await
                .expect("import tick");
        }

        assert_eq!(
            0,
            slskd.received_requests().await.unwrap_or_default().len(),
            "Soulseek carries no episode download, so the tv import tick never asks slskd",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_no_episode_match_pack_still_imports_the_matched_episode() {
        // The matched episode of a mixed pack imports even though a sibling
        // file has no episode row (per-file isolation at the loop level).
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-pack", "rid-pack").await;

        tick_over_episodes(&collaborators, "hash-pack", &[1, 2]).await;

        assert_eq!(
            1,
            storage
                .episode_files()
                .for_episode(episodes[0])
                .await
                .expect("e1")
                .len(),
            "the matched episode imports despite the row-less sibling",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_untargeted_download_at_the_cutoff_unmonitors_nothing_and_stays_on_its_client() {
        // Only a grab's import unmonitors: a download cider never grabbed lands
        // E01 at the cutoff and leaves it monitored.
        let (storage, series_id, _episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);

        let (client, _dl) = tick_over_episodes(&collaborators, "hash-external", &[1]).await;

        let episodes = storage
            .episodes()
            .by_series(series_id)
            .await
            .expect("episodes");
        assert_eq!(
            (1, true, Vec::new()),
            (
                storage
                    .episode_files()
                    .for_episode(episodes[0].id)
                    .await
                    .expect("e1 files")
                    .len(),
                episodes[0].monitored,
                client.removed(),
            ),
            "the untargeted download lands E01, leaves it monitored and stays on its client",
        );
        storage.close().await;
    }

    // Full setup + tick for the unusable-series-grab case: a monitored `Series`
    // with a series-typed grab, driven over a download whose only file matches no
    // monitored series (all `NoSeriesMatch`).
    async fn run_unusable_series_tick() -> (Storage, (TempDir, TempDir, TempDir)) {
        let (storage, series_id, episodes, (lib, db_dir)) = seeded_tv(2).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-pack", "rid-pack").await;
        let (_client, dl) = tick_over_files(
            &collaborators,
            "hash-pack",
            "Unrelated.Show.S01.1080p.WEB-DL",
            &["Unrelated.Show.S01E01.1080p.WEB-DL.mkv"],
        )
        .await;
        (storage, (lib, db_dir, dl))
    }

    #[tokio::test]
    async fn an_unusable_series_grab_flips_to_failed() {
        // A series-typed grab whose download matches nothing usable is a
        // failure — the grab flips `failed`, never left `grabbed`.
        let (storage, _dirs) = run_unusable_series_tick().await;
        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-pack").await,
            "an unusable series grab is retired failed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_unusable_series_grab_blocklists_the_release() {
        // The unusable release is blocklisted so search never re-acquires it.
        let (storage, _dirs) = run_unusable_series_tick().await;
        assert!(
            storage
                .blocklist()
                .release_ids()
                .await
                .expect("release_ids")
                .contains("rid-pack"),
            "an unusable release is blocklisted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_retired_series_grab_is_not_re_retired_on_a_later_tick() {
        // Retirement blocklists the release and flips the grab `failed`, but
        // the torrent keeps seeding, so the client keeps reporting it Completed and
        // the loop walked it again every 15s — re-classifying it, re-retiring it,
        // and appending one more `Failed` row per covered episode each pass (4 rows
        // per tick, ~23k/day in production). Worse, each fresh row refreshed the
        // streak's MAX(created_at) that the re-search damper reads, so the target
        // could never come back up for search. A later tick must be a no-op.
        let (storage, series_id, episodes, _dirs) = seeded_tv(2).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-dead", "rid-dead").await;

        let (_first, _dl_first) = tick_over_files(
            &collaborators,
            "hash-dead",
            "Unrelated.Show.S01.1080p.WEB-DL",
            &["Unrelated.Show.S01E01.1080p.WEB-DL.mkv"],
        )
        .await;
        for &episode_id in &episodes {
            assert_eq!(
                1,
                failed_count(&storage, episode_id).await,
                "the first tick retires the grab exactly once",
            );
        }

        let (_second, _dl_second) = tick_over_files(
            &collaborators,
            "hash-dead",
            "Unrelated.Show.S01.1080p.WEB-DL",
            &["Unrelated.Show.S01E01.1080p.WEB-DL.mkv"],
        )
        .await;
        for &episode_id in &episodes {
            assert_eq!(
                1,
                failed_count(&storage, episode_id).await,
                "a later tick over the still-seeding download writes no new history",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn a_series_download_behind_an_untargeted_grab_stays_on_its_client_after_its_import() {
        assert_eq!(
            (GrabStatus::Imported, 1, Vec::new()),
            land_e01_behind_a_grab_covering_nothing(false).await,
            "a download behind a grab with no library target lands E01, flips the grab and \
             stays on its client",
        );
    }

    #[tokio::test]
    async fn a_series_grab_covering_no_episode_keeps_its_download_after_its_import() {
        assert_eq!(
            (GrabStatus::Imported, 1, Vec::new()),
            land_e01_behind_a_grab_covering_nothing(true).await,
            "a series grab that recorded no covered episode lands E01, flips and keeps its \
             download",
        );
    }

    #[tokio::test]
    async fn an_untargeted_grab_is_left_untouched_by_the_tv_loop() {
        // A download with no series target (a raw grab or another loop's) is
        // not retired by the tv loop even when its files match no series — the tv
        // loop only retires series-typed grabs.
        let (storage, _series_id, _episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-raw".to_owned()),
                ..test_util::new_grab("rid-raw", "Unrelated", 100)
            })
            .await
            .expect("grab");

        tick_over_files(
            &collaborators,
            "hash-raw",
            "Unrelated.Show.S01.1080p.WEB-DL",
            &["Unrelated.Show.S01E01.1080p.WEB-DL.mkv"],
        )
        .await;

        assert_eq!(
            GrabStatus::Grabbed,
            grab_status(&storage, "hash-raw").await,
            "the tv loop must not retire an untargeted (non-series) grab",
        );
        assert!(
            !storage
                .blocklist()
                .release_ids()
                .await
                .expect("release_ids")
                .contains("rid-raw"),
            "and must not blocklist an untargeted grab's release",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_recreated_episode_row_lets_the_next_tick_flip_the_grab_imported() {
        // A download that landed nothing because its episode row was
        // missing recovers on a later tick: once metadata sync adds the row, the
        // on-disk file imports and the grab flips imported.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await; // only E01
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-pack", "rid-pack").await;

        // Tick 1: E02 has no row and nothing else lands → grab stays grabbed.
        tick_over_episodes(&collaborators, "hash-pack", &[2]).await;
        assert_eq!(
            GrabStatus::Grabbed,
            grab_status(&storage, "hash-pack").await,
            "tick 1 leaves the grab open (transient NoEpisodeMatch)",
        );

        // Metadata sync adds episode 2 to the existing season 1.
        let seasons = storage
            .seasons()
            .by_series(series_id)
            .await
            .expect("seasons");
        let season_id = seasons
            .into_iter()
            .find(|row| row.number == 1)
            .expect("season 1")
            .id;
        storage
            .episodes()
            .create(&NewEpisode {
                series_id,
                season_id,
                number: 2,
                absolute_number: Some(2),
                title: None,
                aired_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("late episode 2");

        // Tick 2 over the same content: E02 now imports.
        tick_over_episodes(&collaborators, "hash-pack", &[2]).await;
        assert_eq!(
            GrabStatus::Imported,
            grab_status(&storage, "hash-pack").await,
            "once the row exists the remaining file imports and the grab retires imported",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_pack_grabbed_for_episodes_monitored_in_an_unmonitored_season_imports_them() {
        // Monitoring is leaf-owned: the grabbed episodes land; E03, neither monitored
        // nor grabbed, does not.
        let (storage, series_id, episodes, _dirs) = seeded_tv(3).await;
        set_monitoring(
            &storage,
            series_id,
            false,
            &[
                (episodes[0], true),
                (episodes[1], true),
                (episodes[2], false),
            ],
        )
        .await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes[..2], "hash-leaf", "rid-leaf").await;

        tick_over_episodes(&collaborators, "hash-leaf", &[1, 2, 3]).await;

        assert_eq!(
            GrabStatus::Imported,
            grab_status(&storage, "hash-leaf").await,
            "the grab lands its episodes and retires imported",
        );
        assert_eq!(
            vec![1, 1, 0],
            vec![
                file_count(&storage, episodes[0]).await,
                file_count(&storage, episodes[1]).await,
                file_count(&storage, episodes[2]).await,
            ],
            "the two grabbed episodes land; the unmonitored, ungrabbed E03 does not",
        );
        assert!(
            !is_blocklisted(&storage, "rid-leaf").await,
            "the good release is not blocklisted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_manual_grab_of_an_unmonitored_series_imports_the_episodes_it_covered() {
        // A picker grab is operator intent: its recorded coverage names the
        // episodes it was for, and those import whether or not they are
        // monitored — the import does not re-decide what the operator chose.
        let (storage, series_id, episodes, _dirs) = seeded_tv(2).await;
        set_monitoring(
            &storage,
            series_id,
            false,
            &[(episodes[0], false), (episodes[1], false)],
        )
        .await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-pick", "rid-pick").await;

        tick_over_episodes(&collaborators, "hash-pick", &[1, 2]).await;

        assert_eq!(
            GrabStatus::Imported,
            grab_status(&storage, "hash-pick").await,
            "a manual grab of an unmonitored series lands and retires imported",
        );
        assert_eq!(
            vec![1, 1],
            vec![
                file_count(&storage, episodes[0]).await,
                file_count(&storage, episodes[1]).await,
            ],
            "every covered episode takes its file",
        );
        assert!(
            !is_blocklisted(&storage, "rid-pick").await,
            "the operator's release is not blocklisted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_series_deleted_mid_download_retires_its_grab_without_blocklisting() {
        // The series left the library while its release downloaded, so nothing
        // can land — cider's own state, not the release's fault. The grab
        // retires (it must not sit open forever) but the release stays grabbable.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-gone", "rid-gone").await;
        storage
            .series()
            .delete(series_id)
            .await
            .expect("the series is deleted");

        tick_over_episodes(&collaborators, "hash-gone", &[1]).await;

        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-gone").await,
            "the orphaned grab is retired, not left open",
        );
        assert!(
            !is_blocklisted(&storage, "rid-gone").await,
            "a release retired for cider's own state is not blocklisted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_uncovered_grab_of_an_unmonitored_series_retires_without_blocklisting() {
        // A picker grab whose title names no season records no coverage, so
        // nothing vouches for the series' unmonitored episodes: nothing lands.
        // The files ARE the series' — the miss is cider's monitor state, so the
        // release is not blocklisted.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        set_monitoring(&storage, series_id, false, &[(episodes[0], false)]).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &[], "hash-bare", "rid-bare").await;

        tick_over_episodes(&collaborators, "hash-bare", &[1]).await;

        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-bare").await,
            "the grab is retired",
        );
        assert_eq!(
            0,
            file_count(&storage, episodes[0]).await,
            "an unmonitored episode no grab covered takes no file",
        );
        assert!(
            !is_blocklisted(&storage, "rid-bare").await,
            "a miss on cider's monitor state does not blocklist the release",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_uncovered_grab_mixing_an_unwanted_episode_with_another_show_is_blocklisted() {
        // Only a download that is wholly the target's own unwanted episodes is a
        // miss on cider's state. One stray file of another show makes the
        // release wrong, so an uncovered grab still blocklists it.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        set_monitoring(&storage, series_id, false, &[(episodes[0], false)]).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &[], "hash-mixed", "rid-mixed").await;

        tick_over_files(
            &collaborators,
            "hash-mixed",
            "Series.S01.1080p.WEB-DL",
            &[
                "Series.S01E01.1080p.WEB-DL.mkv",
                "Unrelated.Show.S01E02.1080p.WEB-DL.mkv",
            ],
        )
        .await;

        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-mixed").await,
            "the grab is retired",
        );
        assert!(
            is_blocklisted(&storage, "rid-mixed").await,
            "a release carrying another show's file is blocklisted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_uncovered_unwanted_pack_with_a_non_episode_file_retires_without_blocklisting() {
        // A video file carrying no `SxxEyy` (a recap or other extra the companion
        // filter lets through) is a harmless stray, so it does not make a
        // pack of the target's own unmonitored episodes a wrong release: the miss
        // is still cider's monitor state.
        let (storage, series_id, episodes, _dirs) = seeded_tv(2).await;
        set_monitoring(
            &storage,
            series_id,
            false,
            &[(episodes[0], false), (episodes[1], false)],
        )
        .await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &[], "hash-extras", "rid-extras").await;

        tick_over_files(
            &collaborators,
            "hash-extras",
            "Series.S01.1080p.WEB-DL",
            &[
                "Series.S01E01.1080p.WEB-DL.mkv",
                "Series.S01E02.1080p.WEB-DL.mkv",
                "Series.Recap.1080p.WEB-DL.mkv",
            ],
        )
        .await;

        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-extras").await,
            "the grab is retired",
        );
        assert!(
            !is_blocklisted(&storage, "rid-extras").await,
            "a non-episode file beside the unwanted episodes does not blocklist the release",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_uncovered_grab_holding_only_non_episode_files_is_blocklisted() {
        // A download of nothing but files carrying no `SxxEyy` holds no episode
        // of the series for cider's monitor state to have refused, so the release
        // is the wrong one and an uncovered grab still blocklists it.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        set_monitoring(&storage, series_id, false, &[(episodes[0], false)]).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(
            &storage,
            series_id,
            &[],
            "hash-only-extras",
            "rid-only-extras",
        )
        .await;

        tick_over_files(
            &collaborators,
            "hash-only-extras",
            "Series.S01.1080p.WEB-DL",
            &["Series.Recap.1080p.WEB-DL.mkv"],
        )
        .await;

        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-only-extras").await,
            "the grab is retired",
        );
        assert!(
            is_blocklisted(&storage, "rid-only-extras").await,
            "a release of nothing but non-episode files is blocklisted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_uncovered_grab_whose_release_is_another_show_is_blocklisted() {
        // No recorded coverage does not excuse a release of the wrong show.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        set_monitoring(&storage, series_id, false, &[(episodes[0], false)]).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(
            &storage,
            series_id,
            &[],
            "hash-other-bare",
            "rid-other-bare",
        )
        .await;

        tick_over_files(
            &collaborators,
            "hash-other-bare",
            "Unrelated.Show.S01.1080p.WEB-DL",
            &["Unrelated.Show.S01E01.1080p.WEB-DL.mkv"],
        )
        .await;

        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-other-bare").await,
            "the grab is retired",
        );
        assert!(
            is_blocklisted(&storage, "rid-other-bare").await,
            "a wrong-show release is blocklisted whatever the grab's coverage",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_failed_coverage_read_skips_the_download_for_the_tick() {
        // Without its recorded coverage a series grab's episodes would be judged
        // as if nobody had grabbed them, so a coverage read that fails skips the
        // download for the tick: nothing imports, nothing retires. Renaming the
        // column the coverage read keys on breaks that read alone — the import's
        // own history writes never name it, so an import attempted here would
        // still land.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-blind", "rid-blind").await;
        cider_test_support::rename_column(&storage, "episode_history", "grab_id", "grab_ref").await;

        tick_over_episodes(&collaborators, "hash-blind", &[1]).await;

        assert_eq!(
            GrabStatus::Grabbed,
            grab_status(&storage, "hash-blind").await,
            "the grab is left open for a later tick",
        );
        assert_eq!(
            0,
            file_count(&storage, episodes[0]).await,
            "nothing is imported without the grab's coverage",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_failed_series_read_at_retirement_leaves_the_grab_grabbed() {
        // Whether a release that landed nothing is blocklisted turns on its
        // series still being in the library, so a presence read that fails
        // retires nothing and blocklists nothing: the grab waits for a later
        // tick. The download holds only a non-episode file, so nothing before
        // retirement reads the series, and renaming a column the presence read
        // selects breaks that read alone.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(
            &storage,
            series_id,
            &episodes,
            "hash-presence",
            "rid-presence",
        )
        .await;
        cider_test_support::rename_column(&storage, "series", "network", "network_ref").await;

        tick_over_files(
            &collaborators,
            "hash-presence",
            "Series.S01.1080p.WEB-DL",
            &["Series.Recap.1080p.WEB-DL.mkv"],
        )
        .await;

        assert_eq!(
            GrabStatus::Grabbed,
            grab_status(&storage, "hash-presence").await,
            "the grab is left open for a later tick",
        );
        assert!(
            !is_blocklisted(&storage, "rid-presence").await,
            "no blocklist entry is written on an unread series",
        );
        assert_eq!(
            0,
            failed_count(&storage, episodes[0]).await,
            "the covered episode gets no Failed history",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_failed_unwanted_retirement_leaves_the_grab_grabbed() {
        // An unwanted retirement that cannot flip the grab leaves it open for a
        // later tick and does not fall back to blocklisting the release. It
        // writes no blocklist or child row on this uncovered grab, so the flip
        // is its only write, and a trigger refusing grab updates fails it.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        set_monitoring(&storage, series_id, false, &[(episodes[0], false)]).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &[], "hash-unflipped", "rid-unflipped").await;
        cider_test_support::fail_updates(&storage, "grab_history").await;

        tick_over_episodes(&collaborators, "hash-unflipped", &[1]).await;

        assert_eq!(
            GrabStatus::Grabbed,
            grab_status(&storage, "hash-unflipped").await,
            "the grab is left open for a later tick",
        );
        assert!(
            !is_blocklisted(&storage, "rid-unflipped").await,
            "a failed unwanted retirement does not blocklist the release",
        );
        assert_eq!(
            0,
            failed_count(&storage, episodes[0]).await,
            "the episode gets no Failed history",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_release_holding_only_episodes_its_grab_did_not_cover_is_blocklisted() {
        // Grabbed for E01, the release delivers only E02, which the operator
        // does not monitor: a genuinely wrong release. Nothing lands and the
        // release is blocklisted so the next search for E01 skips it.
        let (storage, series_id, episodes, _dirs) = seeded_tv(2).await;
        set_monitoring(&storage, series_id, true, &[(episodes[1], false)]).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(
            &storage,
            series_id,
            &episodes[..1],
            "hash-wrong-ep",
            "rid-wrong-ep",
        )
        .await;

        tick_over_episodes(&collaborators, "hash-wrong-ep", &[2]).await;

        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-wrong-ep").await,
            "the grab is retired",
        );
        assert_eq!(
            0,
            file_count(&storage, episodes[1]).await,
            "the unmonitored episode the grab never asked for takes no file",
        );
        assert!(
            is_blocklisted(&storage, "rid-wrong-ep").await,
            "a release carrying the wrong episodes is blocklisted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_wrong_show_release_for_an_unmonitored_series_is_still_blocklisted() {
        // Coverage vouches for the grab's own series only: a download of another
        // show is a genuinely wrong release whatever the target's monitor state.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        set_monitoring(&storage, series_id, false, &[(episodes[0], false)]).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-other", "rid-other").await;

        tick_over_files(
            &collaborators,
            "hash-other",
            "Unrelated.Show.S01.1080p.WEB-DL",
            &["Unrelated.Show.S01E01.1080p.WEB-DL.mkv"],
        )
        .await;

        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-other").await,
            "the grab is retired",
        );
        assert!(
            is_blocklisted(&storage, "rid-other").await,
            "a wrong-show release is blocklisted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_series_deleted_while_the_tick_imports_retires_its_grab_without_blocklisting() {
        // The claim still sees the series; it is deleted before the tick weighs
        // what landed. Its absence then is cider's own state, not the release's
        // fault, so the grab retires without a blocklist entry.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-mid", "rid-mid").await;
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Series.S01.1080p.WEB-DL");
        std::fs::create_dir_all(&release).expect("mkdir release");
        std::fs::write(
            release.join("Series.S01E01.1080p.WEB-DL.mkv"),
            b"fake mkv bytes",
        )
        .expect("write media");
        let inner = FakeDownloadClient::new();
        inner.add_completed("hash-mid", "Series.S01.1080p.WEB-DL", release);
        let client = DeletesSeriesMidTick {
            inner,
            storage: storage.clone(),
            series_id,
            queue_reads: AtomicUsize::new(0),
        };

        import_completed_with_client(&collaborators, 1, &client)
            .await
            .expect("import tick");

        assert_eq!(
            GrabStatus::Failed,
            grab_status(&storage, "hash-mid").await,
            "the orphaned grab is retired",
        );
        assert!(
            !is_blocklisted(&storage, "rid-mid").await,
            "a series gone by the time the tick weighs the download does not blocklist its release",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_single_episode_download_links_its_file_to_the_landing_grab() {
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);
        let grab = seed_series_grab(&storage, series_id, &episodes, "hash-1", "rid-1").await;

        let from = Timestamp::now().as_second();
        let _tick = tick_over_episodes(&collaborators, "hash-1", &[1]).await;
        let to = Timestamp::now().as_second();

        assert_eq!(
            vec![(Some(grab), true)],
            episode_file_links(&storage, from, to).await,
            "the imported episode file's row records the grab it landed from, stamped at \
             the tick",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_season_pack_links_every_file_to_the_pack_grab() {
        let (storage, series_id, episodes, _dirs) = seeded_tv(2).await;
        let collaborators = tv_collaborators(&storage);
        let grab = seed_series_grab(&storage, series_id, &episodes, "hash-pack", "rid-pack").await;

        let from = Timestamp::now().as_second();
        let _tick = tick_over_episodes(&collaborators, "hash-pack", &[1, 2]).await;
        let to = Timestamp::now().as_second();

        assert_eq!(
            vec![(Some(grab), true); 2],
            episode_file_links(&storage, from, to).await,
            "every file a season pack lands records the pack's grab",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_multi_episode_file_links_its_one_row_to_the_grab() {
        let (storage, series_id, episodes, _dirs) = seeded_tv(2).await;
        let collaborators = tv_collaborators(&storage);
        let grab = seed_series_grab(&storage, series_id, &episodes, "hash-dual", "rid-dual").await;

        let from = Timestamp::now().as_second();
        let _tick = tick_over_files(
            &collaborators,
            "hash-dual",
            "Series.S01E01E02.1080p.WEB-DL",
            &["Series.S01E01E02.1080p.WEB-DL.mkv"],
        )
        .await;
        let to = Timestamp::now().as_second();
        let backed = match file_grab_links(&storage, FileTable::Episode)
            .await
            .as_slice()
        {
            [only] => storage
                .episode_files()
                .episode_ids(only.file_id)
                .await
                .expect("backed episodes"),
            _ => Vec::new(),
        };

        assert_eq!(
            (vec![(Some(grab), true)], episodes),
            (episode_file_links(&storage, from, to).await, backed),
            "one file row backs both episodes and records the grab once",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_episode_download_adopting_an_orphaned_file_links_it_to_that_grab() {
        // The landed file is still in the library but its row is gone; a second
        // grab of the same episode finds it byte-identical and adopts it.
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);
        seed_series_grab(&storage, series_id, &episodes, "hash-1", "rid-1").await;
        let _first = tick_over_episodes(&collaborators, "hash-1", &[1]).await;
        for link in file_grab_links(&storage, FileTable::Episode).await {
            forget_file_row(&storage, FileTable::Episode, link.file_id).await;
        }
        let adopting = seed_series_grab(&storage, series_id, &episodes, "hash-2", "rid-2").await;

        let from = Timestamp::now().as_second();
        let _second = tick_over_episodes(&collaborators, "hash-2", &[1]).await;
        let to = Timestamp::now().as_second();

        assert_eq!(
            vec![(Some(adopting), true)],
            episode_file_links(&storage, from, to).await,
            "the adopted orphan's new row records the grab whose download adopted it",
        );
        storage.close().await;
    }

    async fn episode_file_links(storage: &Storage, from: i64, to: i64) -> Vec<(Option<i64>, bool)> {
        file_grab_links(storage, FileTable::Episode)
            .await
            .into_iter()
            .map(|link| (link.grab_id, (from..=to).contains(&link.stamped_at)))
            .collect()
    }

    // Without the season switch's cascade — the state the per-episode switch leaves behind.
    async fn set_monitoring(
        storage: &Storage,
        series_id: i64,
        season_monitored: bool,
        episodes: &[(i64, bool)],
    ) {
        let season_id = storage
            .seasons()
            .by_series(series_id)
            .await
            .expect("seasons")
            .into_iter()
            .find(|row| row.number == 1)
            .expect("season 1")
            .id;
        storage
            .seasons()
            .set_monitored_with_episodes(season_id, season_monitored)
            .await
            .expect("season monitored");
        for &(episode_id, monitored) in episodes {
            storage
                .episodes()
                .set_monitored(episode_id, monitored)
                .await
                .expect("episode monitored");
        }
    }

    async fn is_blocklisted(storage: &Storage, release_id: &str) -> bool {
        storage
            .blocklist()
            .release_ids()
            .await
            .expect("release_ids")
            .contains(release_id)
    }

    async fn file_count(storage: &Storage, episode_id: i64) -> usize {
        storage
            .episode_files()
            .for_episode(episode_id)
            .await
            .expect("episode files")
            .len()
    }

    // A download client that deletes `series_id` from the library the second time its queue is read.
    struct DeletesSeriesMidTick {
        inner: FakeDownloadClient,
        storage: Storage,
        series_id: i64,
        queue_reads: AtomicUsize,
    }

    #[async_trait]
    impl DownloadClient for DeletesSeriesMidTick {
        fn id(&self) -> DownloadClientId {
            self.inner.id()
        }
        fn name(&self) -> &str {
            self.inner.name()
        }
        fn endpoint(&self) -> ClientEndpoint {
            self.inner.endpoint()
        }
        async fn enqueue(&self, request: EnqueueRequest) -> Result<DownloadHandle, DownloadError> {
            self.inner.enqueue(request).await
        }
        async fn queue(&self) -> Result<Vec<QueueItem>, DownloadError> {
            if self.queue_reads.fetch_add(1, Ordering::SeqCst) == 1 {
                cider_test_support::delete_behind_the_repo(&self.storage, "series", self.series_id)
                    .await;
            }
            self.inner.queue().await
        }
        async fn pause(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
            self.inner.pause(handle).await
        }
        async fn resume(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
            self.inner.resume(handle).await
        }
        async fn remove(
            &self,
            handle: &DownloadHandle,
            delete_files: bool,
        ) -> Result<(), DownloadError> {
            self.inner.remove(handle, delete_files).await
        }
        async fn finished_output(
            &self,
            handle: &DownloadHandle,
        ) -> Result<Option<FinishedOutput>, DownloadError> {
            self.inner.finished_output(handle).await
        }
        async fn health(&self) -> Result<(), DownloadError> {
            self.inner.health().await
        }
        async fn default_save_path(&self) -> Result<PathBuf, DownloadError> {
            self.inner.default_save_path().await
        }
        fn network_session(&self) -> Option<&dyn NetworkSession> {
            None
        }
    }

    async fn land_e01_behind_a_grab_covering_nothing(
        typed: bool,
    ) -> (GrabStatus, usize, Vec<(DownloadHandle, bool)>) {
        let (storage, series_id, episodes, _dirs) = seeded_tv(1).await;
        let collaborators = tv_collaborators(&storage);
        if typed {
            seed_series_grab(&storage, series_id, &[], "hash-grab", "rid-grab").await;
        } else {
            storage
                .grab_history()
                .insert(&NewGrab {
                    external_id: Some("hash-grab".to_owned()),
                    ..test_util::new_grab("rid-grab", "Series.S01.1080p", 100)
                })
                .await
                .expect("grab");
        }

        let (client, _dl) = tick_over_episodes(&collaborators, "hash-grab", &[1]).await;

        let landed = storage
            .episode_files()
            .for_episode(episodes[0])
            .await
            .expect("e1 files")
            .len();
        let status = grab_status(&storage, "hash-grab").await;
        storage.close().await;
        (status, landed, client.removed())
    }
}
