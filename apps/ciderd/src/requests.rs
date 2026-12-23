//! Request-orchestration wiring: the composition-root adapters that bind the
//! request and browse ports over the owned movie / TV collaborators.
//!
//! The composition root is the only place adapters get wired to API ports.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use cider_api::movie_routes::handlers::MOVIES_DISABLED;
use cider_api::request_routes::browse::ResolvedSeries;
use cider_api::search_missing;
use cider_api::series_routes::handlers::SERIES_DISABLED;
use cider_api::{
    AddSeries, EventHub, MovieLibrary, RequestOps, SearchMissingSummary, SeasonMonitor,
    SeriesLibrary, SeriesSource,
};
use cider_core::{
    MediaType, RequestTarget, SeasonPartial, Series, SeriesStatus, TargetSummary, TmdbId, TvdbId,
};
use cider_events::{EventBus, LibraryPublisher};
use cider_import::{AddMovie, ImportError};
use cider_metadata::tmdb::TmdbProvider;
use cider_metadata::{
    Freshness, MovieMetadataProviderCore as _, SeriesMetadataProviderCore,
    SeriesMetadataProviderExt as _,
};
use cider_requests::{
    ImportedTarget, LibraryError, MetadataLookupError, RequestLibrary, RequestMetadata,
    RequestService, SeriesListing, TitleHold,
};
use cider_storage::repo::ApprovedTitle;
use cider_storage::{GrabClaim, Storage, StorageError, WebhooksSettings};
use futures_util::StreamExt as _;
use futures_util::future::BoxFuture;
use jiff::Timestamp;
use tokio::sync::MutexGuard;

use crate::library_publisher::HubLibraryPublisher;
use crate::movies::{self, MovieCollaborators};
use crate::tv::{self, TvCollaborators};

// A grab's push or a file's landing is over in seconds; longer, and the requester
// is asked to try again.
const TITLE_HOLD_WAIT: Duration = Duration::from_secs(10);

const NO_MOVIE_ROOT_FOLDER: &str =
    "movie library has no root folder: add one in Settings → Library";
const NO_TV_ROOT_FOLDER: &str = "tv library has no root folder: add one in Settings → Library";
const NO_MOVIE_QUALITY_PROFILE: &str =
    "movie library has no quality profile: add one in Settings → Quality";
const NO_TV_QUALITY_PROFILE: &str =
    "tv library has no quality profile: add one in Settings → Quality";

/// The composition-root adapter wiring the request orchestrator's two ports
/// over the owned movie / TV collaborators and storage.
///
/// A bundle that is `None` means the matching metadata provider is
/// unconfigured; the ports then answer that target kind with an `Unconfigured`
/// [`MetadataLookupError`] / [`LibraryError`] carrying the library's sentence.
pub struct RequestCollaborators {
    storage: Storage,
    events: Arc<EventBus>,
    movies: Option<Arc<MovieCollaborators>>,
    tv: Option<Arc<TvCollaborators>>,
    hub: EventHub,
    library_publisher: HubLibraryPublisher,
}

impl RequestCollaborators {
    #[must_use]
    pub fn new(
        storage: Storage,
        events: Arc<EventBus>,
        movies: Option<Arc<MovieCollaborators>>,
        tv: Option<Arc<TvCollaborators>>,
        hub: EventHub,
    ) -> Self {
        Self {
            storage,
            events,
            movies,
            tv,
            library_publisher: HubLibraryPublisher::new(hub.clone()),
            hub,
        }
    }

    fn movies(&self) -> Result<Arc<MovieCollaborators>, LibraryError> {
        self.movies
            .clone()
            .ok_or(LibraryError::Unconfigured(MOVIES_DISABLED))
    }

    fn tv(&self) -> Result<Arc<TvCollaborators>, LibraryError> {
        self.tv
            .clone()
            .ok_or(LibraryError::Unconfigured(SERIES_DISABLED))
    }

    async fn held_movie(&self, tmdb_id: TmdbId) -> Result<Option<ApprovedTitle>, StorageError> {
        self.storage
            .movies()
            .by_tmdb_id(tmdb_id)
            .await
            .map(|movie| {
                movie.map(|movie| ApprovedTitle {
                    id: movie.id,
                    added: false,
                })
            })
    }

    async fn series_id(&self, tvdb_id: TvdbId) -> Result<Option<i64>, StorageError> {
        self.storage
            .series()
            .by_tvdb_id(tvdb_id)
            .await
            .map(|series| series.map(|s| s.id))
    }

    async fn episode_ids(&self, tvdb_id: TvdbId) -> Result<Vec<i64>, StorageError> {
        let Some(series_id) = self.series_id(tvdb_id).await? else {
            return Ok(Vec::new());
        };
        self.storage
            .episodes()
            .by_series(series_id)
            .await
            .map(|episodes| episodes.into_iter().map(|episode| episode.id).collect())
    }

    async fn first_unlisted(
        &self,
        series_id: i64,
        season_numbers: &BTreeSet<u16>,
    ) -> Result<Option<u16>, StorageError> {
        let listed: BTreeSet<u16> = self
            .storage
            .seasons()
            .by_series(series_id)
            .await?
            .into_iter()
            .map(|season| season.number)
            .collect();
        Ok(season_numbers.difference(&listed).next().copied())
    }

    async fn list_requested_seasons(
        &self,
        held: &Series,
        partial: Option<&SeasonPartial>,
    ) -> Result<(), LibraryError> {
        let tv = self.tv()?;
        let lacks_one = match partial {
            // The next sync brings a running series the seasons it lacks,
            // monitored; none reads an ended one.
            None => matches!(held.status, SeriesStatus::Ended),
            Some(asked) => self
                .first_unlisted(held.id, &asked.season_numbers)
                .await?
                .is_some(),
        };
        if lacks_one {
            tv.refresh_series(held.id, Timestamp::now())
                .await
                .map_err(add_failure)?;
        }
        let unlisted = match partial {
            Some(asked) => self.first_unlisted(held.id, &asked.season_numbers).await?,
            None => None,
        };
        unlisted.map_or(Ok(()), |number| {
            Err(LibraryError::SeasonNotListed { number })
        })
    }

    // A season announced since the provider was last read is not in the cache.
    async fn require_provider_lists(
        &self,
        tvdb_id: TvdbId,
        asked: &SeasonPartial,
    ) -> Result<(), LibraryError> {
        let provider = self.tv()?.series();
        let mut unlisted = None;
        for freshness in [Freshness::Cached, Freshness::Fresh] {
            let listed = provider
                .get_series_full(tvdb_id, freshness)
                .await
                .map_err(|err| add_failure(err.into()))?
                .season_numbers();
            unlisted = asked.season_numbers.difference(&listed).next().copied();
            if unlisted.is_none() {
                break;
            }
        }
        unlisted.map_or(Ok(()), |number| {
            Err(LibraryError::SeasonNotListed { number })
        })
    }
}

#[async_trait]
impl RequestMetadata for RequestCollaborators {
    async fn movie_summary(
        &self,
        tmdb_id: TmdbId,
    ) -> Result<Option<TargetSummary>, MetadataLookupError> {
        let Some(movies) = &self.movies else {
            return Err(MetadataLookupError::Unconfigured(MOVIES_DISABLED));
        };
        movies
            .movie_summary(tmdb_id)
            .await
            .map_err(|err| MetadataLookupError::Failed {
                reason: err.to_string(),
            })
    }

    async fn series_listing(
        &self,
        tvdb_id: TvdbId,
    ) -> Result<Option<SeriesListing>, MetadataLookupError> {
        let Some(tv) = &self.tv else {
            return Err(MetadataLookupError::Unconfigured(SERIES_DISABLED));
        };
        tv.series_listing(tvdb_id)
            .await
            .map_err(|err| MetadataLookupError::Failed {
                reason: err.to_string(),
            })
    }
}

#[async_trait]
impl RequestLibrary for RequestCollaborators {
    async fn add_movie(&self, tmdb_id: TmdbId) -> Result<ApprovedTitle, LibraryError> {
        // An already-present movie IS the goal state — adding it again is
        // idempotent-OK, not a failure (the race where a title is imported by
        // another path before the approve lands). The pre-check skips the
        // wasted metadata fetch + duplicate insert when it is already tracked,
        // and hands back the existing row id.
        if let Some(held) = self.held_movie(tmdb_id).await? {
            return Ok(held);
        }
        let movies = self.movies()?;
        let root_folder_id = self
            .storage
            .root_folders()
            .default_for(MediaType::Movies)
            .await?
            .ok_or(LibraryError::Unconfigured(NO_MOVIE_ROOT_FOLDER))?;
        let quality_profile_id = self
            .storage
            .quality_profiles()
            .default_for(MediaType::Movies)
            .await?
            .ok_or(LibraryError::Unconfigured(NO_MOVIE_QUALITY_PROFILE))?;
        let request = AddMovie {
            tmdb_id,
            root_folder_id,
            quality_profile_id,
            monitored: false,
        };
        // The pre-check has a TOCTOU window under concurrent approves; a
        // duplicate that slips through surfaces as a typed `AlreadyExists`,
        // which is still the goal state, so re-read the existing id rather than
        // hard-failing on what is already the goal state.
        match movies.add(&request, Timestamp::now()).await {
            Ok(movie) => Ok(ApprovedTitle {
                id: movie.id,
                added: true,
            }),
            Err(err) if is_already_exists(&err) => {
                self.held_movie(tmdb_id)
                    .await?
                    .ok_or_else(|| LibraryError::Failed {
                        reason: "movie reported already-exists but is absent on re-read".to_owned(),
                    })
            }
            Err(err) => Err(add_failure(err)),
        }
    }

    async fn add_series(
        &self,
        tvdb_id: TvdbId,
        partial: Option<&SeasonPartial>,
    ) -> Result<ApprovedTitle, LibraryError> {
        if let Some(series) = self.storage.series().by_tvdb_id(tvdb_id).await? {
            self.list_requested_seasons(&series, partial).await?;
            Ok(ApprovedTitle {
                id: series.id,
                added: false,
            })
        } else {
            // Asked before the insert, so a refused approval leaves no series
            // behind that only its request brought.
            if let Some(asked) = partial {
                self.require_provider_lists(tvdb_id, asked).await?;
            }
            self.add_new_series(tvdb_id).await
        }
    }

    async fn hold(&self, target: RequestTarget) -> Result<Box<dyn TitleHold + '_>, LibraryError> {
        self.hold_within(target, TITLE_HOLD_WAIT).await
    }

    fn start_search(&self, target: RequestTarget, id: i64) {
        if let Some(approval) = self.search_after_approval(target, id, Timestamp::now()) {
            search_missing::start_after_add(self.hub.clone(), approval.media, id, approval.search);
        }
    }
}

// `_imports` is `None` while the leg that imports the title is not configured.
struct LibraryHold<'library> {
    _grabs: GrabClaim<'library>,
    _imports: Option<MutexGuard<'library, ()>>,
}

impl TitleHold for LibraryHold<'_> {}

struct ApprovalSearch {
    media: MediaType,
    search: BoxFuture<'static, Result<Option<SearchMissingSummary>, ImportError>>,
}

impl RequestCollaborators {
    async fn hold_within(
        &self,
        target: RequestTarget,
        wait: Duration,
    ) -> Result<Box<dyn TitleHold + '_>, LibraryError> {
        let (kind, items, adoptions) = match target {
            RequestTarget::Movie { tmdb_id } => (
                movies::LOOP_KIND,
                self.held_movie(tmdb_id)
                    .await?
                    .map(|movie| movie.id)
                    .into_iter()
                    .collect(),
                self.movies.as_deref().map(MovieCollaborators::adoptions),
            ),
            RequestTarget::Series { tvdb_id, .. } => (
                tv::LOOP_KIND,
                self.episode_ids(tvdb_id).await?,
                self.tv.as_deref().map(TvCollaborators::adoptions),
            ),
        };
        tokio::time::timeout(wait, async {
            let grabs = self.storage.claim_when_no_grab_runs(kind, &items).await;
            let imports = match adoptions {
                Some(adoptions) => Some(adoptions.turn().await),
                None => None,
            };
            LibraryHold {
                _grabs: grabs,
                _imports: imports,
            }
        })
        .await
        .map(|held| -> Box<dyn TitleHold + '_> { Box::new(held) })
        .map_err(|_elapsed| LibraryError::TitleBusy)
    }

    fn service<'service>(&'service self, events: &'service EventBus) -> RequestService<'service> {
        RequestService::new(
            &self.storage,
            events,
            self.metadata(),
            self.library(),
            self.library_publisher(),
        )
    }

    // `None` while the leg that holds `target` is not configured.
    fn search_after_approval(
        &self,
        target: RequestTarget,
        id: i64,
        now: Timestamp,
    ) -> Option<ApprovalSearch> {
        match target {
            RequestTarget::Movie { .. } => self.movies.clone().map(|movies| ApprovalSearch {
                media: MediaType::Movies,
                search: Box::pin(
                    async move { MovieLibrary::search_missing(&*movies, id, now).await },
                ),
            }),
            RequestTarget::Series { .. } => self.tv.clone().map(|tv| ApprovalSearch {
                media: MediaType::Tv,
                search: Box::pin(async move { tv.search_missing(id, now).await }),
            }),
        }
    }

    // A duplicate that races past the pre-check surfaces as a typed `AlreadyExists`; re-read the existing id rather than hard-failing on what is already the goal state.
    async fn add_new_series(&self, tvdb_id: TvdbId) -> Result<ApprovedTitle, LibraryError> {
        let tv = self.tv()?;
        let root_folder_id = self
            .storage
            .root_folders()
            .default_for(MediaType::Tv)
            .await?
            .ok_or(LibraryError::Unconfigured(NO_TV_ROOT_FOLDER))?;
        let quality_profile_id = self
            .storage
            .quality_profiles()
            .default_for(MediaType::Tv)
            .await?
            .ok_or(LibraryError::Unconfigured(NO_TV_QUALITY_PROFILE))?;
        let add = AddSeries {
            source: SeriesSource::Tvdb(tvdb_id),
            root_folder_id,
            quality_profile_id,
            monitored: true,
            season_monitor: SeasonMonitor::None,
        };
        match tv.add(&add, Timestamp::now()).await {
            Ok(series) => Ok(ApprovedTitle {
                id: series.id,
                added: true,
            }),
            Err(err) if is_already_exists(&err) => self
                .series_id(tvdb_id)
                .await?
                .map(|id| ApprovedTitle { id, added: false })
                .ok_or_else(|| LibraryError::Failed {
                    reason: "series reported already-exists but is absent on re-read".to_owned(),
                }),
            Err(err) => Err(add_failure(err)),
        }
    }
}

impl RequestOps for RequestCollaborators {
    fn metadata(&self) -> &dyn RequestMetadata {
        self
    }
    fn library(&self) -> &dyn RequestLibrary {
        self
    }
    fn library_publisher(&self) -> &dyn LibraryPublisher {
        &self.library_publisher
    }
}

/// Reconcile a set of just-imported targets against the approved requests,
/// completing any whose coverage is now satisfied (the import-completion hook).
///
/// A [`RequestError`](cider_requests::RequestError) here is logged and SWALLOWED —
/// it must never turn an import tick into a failure. A
/// re-run over the same target is an idempotent no-op.
///
/// `targets` is expected pre-deduplicated by the caller.
pub async fn reconcile_imports(
    collaborators: &RequestCollaborators,
    events: &EventBus,
    targets: impl IntoIterator<Item = ImportedTarget>,
) {
    let service = collaborators.service(events);
    let now = Timestamp::now();
    for target in targets {
        match service.reconcile_imports(&target, now).await {
            Ok(completed) if !completed.is_empty() => {
                tracing::info!(?target, completed = ?completed, "request(s) completed by import");
            }
            Ok(_) => {}
            Err(err) => {
                // A request-side failure must not break the import tick.
                tracing::warn!(?target, error = %err, "request reconcile failed; import unaffected");
            }
        }
    }
}

/// Return to pending, every import-poll interval and forever, each approved
/// request whose title has left the library; a failed pass is logged and the
/// next interval retries.
pub async fn run_removal_reconcile_loop(collaborators: Arc<RequestCollaborators>) {
    let collaborators = &collaborators;
    crate::reload::every(
        || crate::reload::webhooks(&collaborators.storage),
        |settings: &WebhooksSettings| settings.import_poll_secs.duration(),
        (),
        move |_settings: WebhooksSettings, ()| async move {
            reconcile_removed_targets(collaborators).await;
        },
    )
    .await;
}

// Each returned request logs at INFO under this crate's target, which the
// default filter shows, with the decision the return cleared: no event records
// the return.
async fn reconcile_removed_targets(collaborators: &RequestCollaborators) {
    let service = collaborators.service(&collaborators.events);
    let reconcile = service.reconcile_removed_targets().await;
    for request in &reconcile.reopened {
        tracing::info!(
            request_id = request.id,
            prior_decided_at = ?request.decided_at,
            prior_decided_by = ?request.decided_by,
            "approved request returned to pending: title no longer in the library",
        );
    }
    if let Some(err) = reconcile.error {
        tracing::warn!(error = %err, "request removal reconcile failed; retrying next interval");
    }
}

/// The composition-root adapter wiring the `cider_api::BrowseProvider` port over
/// the TMDB provider and the series metadata provider the movie / TV bundles hold.
///
/// `cider-api` may not name `cider-metadata`, so the `MetadataError →
/// BrowseError` mapping lives here, where both types are visible.
///
/// Series default discovery has no native trending endpoint, so it is built from
/// TMDB-TV trending resolved to TVDB ids; entries with no TVDB cross-reference are dropped.
pub struct BrowseCollaborators {
    tmdb: Option<Arc<TmdbProvider>>,
    series: Option<Arc<dyn SeriesMetadataProviderCore>>,
    trending_series_cache: tokio::sync::Mutex<Option<TrendingSeriesCacheEntry>>,
}

struct TrendingSeriesCacheEntry {
    built_at: tokio::time::Instant,
    series: Vec<ResolvedSeries>,
}

// Lifetime of the resolved series-trending cache (1 h), matching the TMDB trending refresh cadence.
const TRENDING_TTL: Duration = Duration::from_hours(1);

const TVDB_RESOLUTIONS_AT_ONCE: usize = 4;

impl BrowseCollaborators {
    #[must_use]
    pub fn new(
        tmdb: Option<Arc<TmdbProvider>>,
        series: Option<Arc<dyn SeriesMetadataProviderCore>>,
    ) -> Self {
        Self {
            tmdb,
            series,
            trending_series_cache: tokio::sync::Mutex::new(None),
        }
    }

    fn tmdb(&self) -> Result<&TmdbProvider, cider_api::BrowseError> {
        self.tmdb
            .as_deref()
            .ok_or(cider_api::BrowseError::Unconfigured(MOVIES_DISABLED))
    }

    fn series(&self) -> Result<&dyn SeriesMetadataProviderCore, cider_api::BrowseError> {
        self.series
            .as_deref()
            .ok_or(cider_api::BrowseError::Unconfigured(SERIES_DISABLED))
    }

    // The lock is released before the caller decides to rebuild.
    async fn cached_trending_series(&self) -> Option<Vec<ResolvedSeries>> {
        let guard = self.trending_series_cache.lock().await;
        let fresh = guard.as_ref().and_then(|entry| {
            (entry.built_at.elapsed() < TRENDING_TTL).then(|| entry.series.clone())
        });
        drop(guard);
        fresh
    }

    // TMDB supplies the TMDB-TV trending source; the series provider supplies the resolver. Both must be wired.
    async fn build_trending_series(&self) -> Result<Vec<ResolvedSeries>, cider_api::BrowseError> {
        let candidates = self
            .tmdb()?
            .trending_tv_candidates()
            .await
            .map_err(map_metadata_error)?;
        self.resolve_series_tvdb_ids(candidates).await
    }

    // A candidate whose TVDB id cannot be resolved (no TMDB id, or a failed
    // lookup) cannot be requested, so it is dropped.
    async fn resolve_series_tvdb_ids(
        &self,
        candidates: Vec<cider_core::SeriesCandidate>,
    ) -> Result<Vec<ResolvedSeries>, cider_api::BrowseError> {
        let series = self.series()?;
        Ok(futures_util::stream::iter(candidates)
            .map(|candidate| async move {
                let tvdb_id = match candidate.tmdb_id {
                    Some(tmdb_id) => series.resolve_tvdb_from_tmdb(tmdb_id).await.unwrap_or_else(
                        |err| {
                            tracing::warn!(
                                title = %candidate.title,
                                error = %err,
                                "series tvdb id resolution failed; the candidate is unresolvable",
                            );
                            None
                        },
                    ),
                    None => None,
                };
                if tvdb_id.is_none() {
                    tracing::debug!(
                        title = %candidate.title,
                        "dropping a series with no resolvable tvdb id",
                    );
                }
                tvdb_id.map(|tvdb_id| ResolvedSeries { candidate, tvdb_id })
            })
            .buffered(TVDB_RESOLUTIONS_AT_ONCE)
            .filter_map(std::future::ready)
            .collect()
            .await)
    }
}

#[async_trait]
impl cider_api::BrowseProvider for BrowseCollaborators {
    async fn search_movies(
        &self,
        query: &str,
    ) -> Result<Vec<cider_core::MovieCandidate>, cider_api::BrowseError> {
        self.tmdb()?
            .search_movie(query, None)
            .await
            .map_err(map_metadata_error)
    }

    async fn trending_movies(
        &self,
    ) -> Result<Vec<cider_core::MovieCandidate>, cider_api::BrowseError> {
        self.tmdb()?
            .trending_movies()
            .await
            .map_err(map_metadata_error)
    }

    async fn get_movie(
        &self,
        tmdb_id: TmdbId,
    ) -> Result<cider_core::MovieDetail, cider_api::BrowseError> {
        self.tmdb()?
            .get_movie(tmdb_id, Freshness::Cached)
            .await
            .map_err(map_metadata_error)
    }

    async fn search_series(
        &self,
        query: &str,
    ) -> Result<Vec<ResolvedSeries>, cider_api::BrowseError> {
        let candidates = self
            .series()?
            .search_series(query, None)
            .await
            .map_err(map_metadata_error)?;
        self.resolve_series_tvdb_ids(candidates).await
    }

    async fn trending_series(&self) -> Result<Vec<ResolvedSeries>, cider_api::BrowseError> {
        // Serve the resolved list from cache while it is fresh. The lock is taken
        // only to read / write the slot, never held across the (network-bound)
        // rebuild — so a slow rebuild does not block concurrent readers.
        if let Some(fresh) = self.cached_trending_series().await {
            return Ok(fresh);
        }
        // Rebuild (and pay the per-candidate TVDB resolution once) outside the
        // lock, then store. A concurrent caller may rebuild too on a cold cache;
        // the duplicate work is bounded (hourly) and the last write wins.
        let series = self.build_trending_series().await?;
        let mut guard = self.trending_series_cache.lock().await;
        *guard = Some(TrendingSeriesCacheEntry {
            built_at: tokio::time::Instant::now(),
            series: series.clone(),
        });
        drop(guard);
        Ok(series)
    }

    async fn get_series(
        &self,
        tvdb_id: TvdbId,
    ) -> Result<cider_core::SeriesFull, cider_api::BrowseError> {
        self.series()?
            .get_series_full(tvdb_id, Freshness::Cached)
            .await
            .map_err(map_metadata_error)
    }
}

// The detailed cause is logged server-side, never returned to the caller, who may be any signed-in account.
const BROWSE_UPSTREAM_PUBLIC_MSG: &str = "metadata provider request failed";

// A transport error can carry the api_key in its URL: log the detail, answer a fixed 502.
fn map_metadata_error(err: cider_metadata::MetadataError) -> cider_api::BrowseError {
    match err {
        cider_metadata::MetadataError::NotFound => cider_api::BrowseError::NotFound,
        other => {
            tracing::warn!(error = %other, "browse metadata provider request failed");
            cider_api::BrowseError::Upstream(BROWSE_UPSTREAM_PUBLIC_MSG.to_owned())
        }
    }
}

// Matched on the typed `StorageError::AlreadyExists` variant the orchestrator's `add` surfaces (the `#[from]` wrap preserves it), never on the message string.
fn is_already_exists(err: &ImportError) -> bool {
    matches!(err, ImportError::Storage(StorageError::AlreadyExists(_)))
}

fn add_failure(err: ImportError) -> LibraryError {
    match err {
        ImportError::Storage(storage) => LibraryError::Storage(storage),
        other => LibraryError::Failed {
            reason: other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use url::Url;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::RequestCollaborators;
    use cider_api::ws::{LibraryAction, LibraryChange};
    use cider_api::{BrowseProvider, EventHub, ServerEvent};
    use cider_common::base_url::BaseUrl;
    use cider_common::error::CiderError;
    use cider_core::{
        EpisodeDetail, MediaType, Movie, QualityProfile, QualityTier, Request, RequestStatus,
        RequestTarget, Role, SeasonPartial, SeriesCandidate, SeriesDetail, SeriesStatus, TmdbId,
        TvdbId,
    };
    use cider_events::{BusConfig, EventBus};
    use cider_import::AdoptionLock;
    use cider_requests::{
        Approver, ImportedTarget, LibraryError, RequestError, RequestLibrary, TitleHold,
    };
    use cider_search::AdapterCache;
    use cider_storage::test_util::{self, Placement, TestStorage, storage};
    use cider_storage::{
        DecideOutcome, NewEpisode, NewQualityProfile, NewRequest, NewRootFolder, NewSeason,
        NewSeasonWithEpisodes, NewSeries, RequestDecision, SeriesUpdate, Storage,
    };
    use jiff::{SignedDuration, Timestamp};
    use std::collections::{BTreeSet, HashMap};
    use std::sync::Arc;
    use std::time::Duration;
    use tempfile::TempDir;

    const TVDB: u32 = 318_970;

    struct ApprovedSeed {
        pending: Request,
        approved: Request,
    }

    fn movies_profile() -> QualityProfile {
        QualityProfile {
            upgrade_allowed: false,
            ..test_util::quality_profile(
                "HD",
                MediaType::Movies,
                &[QualityTier::WebDl1080p],
                QualityTier::WebDl1080p,
            )
        }
    }

    fn tv_profile() -> QualityProfile {
        QualityProfile {
            upgrade_allowed: false,
            ..test_util::quality_profile(
                "HD",
                MediaType::Tv,
                &[QualityTier::WebDl1080p],
                QualityTier::WebDl1080p,
            )
        }
    }

    async fn storage_only_collaborators() -> (RequestCollaborators, cider_storage::Storage, TempDir)
    {
        use cider_events::{BusConfig, EventBus};
        use std::sync::Arc;
        let TestStorage { storage, dir } = storage().await;
        let (events, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        // No bundle at all — the request service reads storage directly,
        // so these proofs need no metadata provider.
        let collaborators = RequestCollaborators::new(
            storage.clone(),
            Arc::new(events),
            None,
            None,
            EventHub::new(),
        );
        (collaborators, storage, dir)
    }

    fn tmdb(id: u32) -> TmdbId {
        TmdbId::try_from(id).expect("valid tmdb id")
    }

    #[tokio::test]
    async fn add_movie_is_ok_when_the_target_is_already_in_the_library() {
        // The race the fix targets: a request is approved for a title already
        // present in the library (imported by another path). The idempotent
        // library-add must treat that as success, not propagate a duplicate
        // error — so approve does not 502 and the request can complete. The
        // existence pre-check returns Ok without ever needing the movie bundle
        // (`movies: None` here), proving the duplicate never reaches the add.
        let (collaborators, storage, _dir) = storage_only_collaborators().await;
        seed_movie(&storage, tmdb(10378)).await;
        collaborators
            .add_movie(tmdb(10378))
            .await
            .expect("an already-present movie is idempotent-OK, not a hard error");
        storage.close().await;
    }

    #[tokio::test]
    async fn an_approval_switches_a_fileless_unmonitored_movie_on() {
        let (collaborators, storage, _dir) = storage_only_collaborators().await;
        seed_movie(&storage, tmdb(10378)).await;
        let movies = storage.movies();
        let id = movies
            .by_tmdb_id(tmdb(10378))
            .await
            .expect("read movie")
            .expect("movie present")
            .id;
        movies.set_monitored(id, false).await.expect("unmonitor");
        let request_id = pending_movie_request(&storage, tmdb(10378)).await;

        collaborators
            .service(&collaborators.events)
            .approve_request(request_id, Approver::Operator, Timestamp::now())
            .await
            .expect("the approval commits");

        assert!(
            movies
                .by_id(id)
                .await
                .expect("read movie")
                .expect("movie present")
                .movie
                .monitored,
            "a movie with no file is searched again",
        );
        storage.close().await;
    }

    async fn pending_movie_request(storage: &Storage, tmdb_id: TmdbId) -> i64 {
        let user = storage
            .users()
            .create("sam", "!seed", Role::User, 1)
            .await
            .expect("user");
        storage
            .requests()
            .create(&NewRequest {
                requester_id: user.id,
                target: RequestTarget::Movie { tmdb_id },
                target_title: "Fight Club".to_owned(),
                target_year: Some(1999),
                target_poster_url: None,
                partial: None,
                created_at: 1,
            })
            .await
            .expect("request")
            .id
    }

    #[tokio::test]
    async fn a_hold_gives_up_on_a_busy_title_and_keeps_grabs_and_imports_off_a_quiet_one() {
        let server = MockServer::start().await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let collaborators = wired_collaborators(&storage, &server);
        seed_movie(&storage, tmdb(550)).await;
        let movie_id = storage
            .movies()
            .by_tmdb_id(tmdb(550))
            .await
            .expect("read movie")
            .expect("movie present")
            .id;
        let target = RequestTarget::Movie { tmdb_id: tmdb(550) };
        let adoptions = collaborators
            .movies
            .as_ref()
            .expect("the movie leg is wired")
            .adoptions()
            .clone();
        let claim = || storage.claim_grab(crate::movies::LOOP_KIND, &[movie_id]);
        let busy = |held: Result<Box<dyn TitleHold + '_>, LibraryError>| {
            matches!(held, Err(LibraryError::TitleBusy))
        };
        let grab = claim();
        let while_grabbing = busy(collaborators.hold_within(target, Duration::ZERO).await);
        drop(grab);
        let import = adoptions.turn().await;
        let while_importing = busy(collaborators.hold_within(target, Duration::ZERO).await);
        drop(import);

        let held = collaborators.hold(target).await.expect("nothing is busy");
        let kept_off = (claim().is_none(), adoptions_are_taken(&adoptions).await);
        drop(held);

        assert_eq!(
            (true, true, (true, true), (true, false)),
            (
                while_grabbing,
                while_importing,
                kept_off,
                (claim().is_some(), adoptions_are_taken(&adoptions).await),
            ),
        );
        storage.close().await;
    }

    async fn adoptions_are_taken(adoptions: &AdoptionLock) -> bool {
        tokio::time::timeout(Duration::ZERO, adoptions.turn())
            .await
            .is_err()
    }

    #[tokio::test]
    async fn add_movie_adds_the_requested_movie_unmonitored() {
        use cider_events::{BusConfig, EventBus};
        use std::sync::Arc;

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/movie/550"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "title": "Fight Club" })),
            )
            .mount(&server)
            .await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let root = storage
            .root_folders()
            .create(&cider_storage::NewRootFolder {
                path: "/data/movies".to_owned(),
                media_type: MediaType::Movies,
                created_at: Timestamp::now(),
            })
            .await
            .expect("root folder");
        let profile_id = storage
            .quality_profiles()
            .list()
            .await
            .expect("quality profiles")
            .into_iter()
            .find(|record| record.profile.media_type == MediaType::Movies)
            .expect("a fresh DB seeds a movie quality profile")
            .id;
        let (events, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let events = Arc::new(events);
        let movies = Arc::new(MovieCollaborators::from_parts(
            storage.clone(),
            tmdb_provider(&server),
            Arc::clone(&events),
            cider_search::AdapterCache::default(),
        ));
        let collaborators =
            RequestCollaborators::new(storage.clone(), events, Some(movies), None, EventHub::new());

        let title = collaborators
            .add_movie(tmdb(550))
            .await
            .expect("the approved movie is added");
        let id = title.id;

        let stored = storage
            .movies()
            .by_id(id)
            .await
            .expect("read movie")
            .expect("movie present")
            .movie;
        // `added_at` is the approve-time wall clock the request path stamps
        // itself; it is copied from the row, the one field left uncovered.
        let expected = Movie {
            id,
            tmdb_id: tmdb(550),
            imdb_id: None,
            title: "Fight Club".to_owned(),
            original_title: None,
            original_language: None,
            year: None,
            runtime_minutes: None,
            overview: None,
            genres: Vec::new(),
            poster_url: None,
            backdrop_url: None,
            monitored: false,
            root_folder_id: root.id,
            quality_profile_id: profile_id,
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            added_at: stored.added_at,
            last_search_at: None,
        };
        assert_eq!(
            (true, expected),
            (title.added, stored),
            "a requested movie is stored under the default placement, for its approval to monitor",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn add_series_is_ok_when_the_series_is_already_in_the_library() {
        // The provider here knows no series, so the Ok proves that a running
        // series already present never reaches the add.
        let server = MockServer::start().await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let collaborators = wired_collaborators(&storage, &server);
        let tvdb = cider_core::TvdbId::try_from(81189u32).expect("tvdb");
        seed_series(&storage, tvdb).await;
        collaborators
            .add_series(tvdb, None)
            .await
            .expect("an already-present series is idempotent-OK, not a hard error");
        storage.close().await;
    }

    async fn seed_movie(storage: &cider_storage::Storage, tmdb_id: TmdbId) {
        let root = storage
            .root_folders()
            .create(&cider_storage::NewRootFolder {
                path: "/data/movies".to_owned(),
                media_type: MediaType::Movies,
                created_at: Timestamp::now(),
            })
            .await
            .expect("root folder");
        let profile = storage
            .quality_profiles()
            .create(&cider_storage::NewQualityProfile {
                profile: movies_profile(),
                created_at: Timestamp::now(),
            })
            .await
            .expect("quality profile");
        let placement = Placement {
            root_folder_id: root.id,
            quality_profile_id: profile.id,
        };
        storage
            .movies()
            .create(&cider_storage::NewMovie {
                year: Some(1999),
                added_at: Timestamp::now(),
                ..test_util::new_movie(tmdb_id.get(), "Fight Club", placement)
            })
            .await
            .expect("movie");
    }

    async fn seed_series(storage: &cider_storage::Storage, tvdb_id: cider_core::TvdbId) {
        let root = storage
            .root_folders()
            .create(&cider_storage::NewRootFolder {
                path: "/data/tv".to_owned(),
                media_type: MediaType::Tv,
                created_at: Timestamp::now(),
            })
            .await
            .expect("root folder");
        let profile = storage
            .quality_profiles()
            .create(&cider_storage::NewQualityProfile {
                profile: tv_profile(),
                created_at: Timestamp::now(),
            })
            .await
            .expect("quality profile");
        storage
            .series()
            .create(&cider_storage::NewSeries {
                year: Some(2002),
                status: SeriesStatus::Continuing,
                added_at: Timestamp::now(),
                ..test_util::new_series(
                    tvdb_id.get(),
                    "The Wire",
                    Placement {
                        root_folder_id: root.id,
                        quality_profile_id: profile.id,
                    },
                )
            })
            .await
            .expect("series");
    }

    async fn seed_landed_movie(storage: &cider_storage::Storage, tmdb_id: TmdbId) {
        let root = storage
            .root_folders()
            .create(&cider_storage::NewRootFolder {
                path: "/data/movies".to_owned(),
                media_type: MediaType::Movies,
                created_at: Timestamp::now(),
            })
            .await
            .expect("root folder");
        let profile = storage
            .quality_profiles()
            .create(&cider_storage::NewQualityProfile {
                profile: movies_profile(),
                created_at: Timestamp::now(),
            })
            .await
            .expect("quality profile");
        let placement = Placement {
            root_folder_id: root.id,
            quality_profile_id: profile.id,
        };
        let movie = storage
            .movies()
            .create(&cider_storage::NewMovie {
                year: Some(1999),
                added_at: Timestamp::now(),
                ..test_util::new_movie(tmdb_id.get(), "Fight Club", placement)
            })
            .await
            .expect("movie");
        storage
            .movie_files()
            .insert(&cider_storage::test_util::movie_file(
                movie.id,
                "/data/movies/fight.club.mkv".to_owned(),
                1_000,
                QualityTier::WebDl1080p,
                Timestamp::now(),
            ))
            .await
            .expect("movie file");
    }

    #[tokio::test]
    async fn reconcile_completes_an_approved_request_and_is_idempotent() {
        use cider_events::{BusConfig, EventBus};
        use cider_requests::ImportedTarget;

        let (collaborators, storage, _dir) = storage_only_collaborators().await;
        let (events, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");

        // A request user with an Approved movie request for tmdb 550.
        let user = storage
            .users()
            .create("ivan", "!seed", Role::User, 1)
            .await
            .expect("user");
        let request = storage
            .requests()
            .create(&cider_storage::NewRequest {
                requester_id: user.id,
                target: cider_core::RequestTarget::Movie { tmdb_id: tmdb(550) },
                target_title: "Fight Club".to_owned(),
                target_year: Some(1999),
                target_poster_url: None,
                partial: None,
                created_at: 1,
            })
            .await
            .expect("create request");
        storage
            .requests()
            .decide(
                request.id,
                &cider_storage::RequestDecision {
                    from: cider_core::RequestStatus::Pending,
                    status: cider_core::RequestStatus::Approved,
                    decided_at: 2,
                    decided_by: None,
                    decline_reason: None,
                },
            )
            .await
            .expect("approve");

        // The movie lands, then reconcile flips the request to Completed.
        seed_landed_movie(&storage, tmdb(550)).await;
        super::reconcile_imports(
            &collaborators,
            &events,
            [ImportedTarget::Movie { tmdb_id: tmdb(550) }],
        )
        .await;
        let after = storage
            .requests()
            .by_id(request.id)
            .await
            .expect("by_id")
            .expect("present");
        assert_eq!(
            cider_core::RequestStatus::Completed,
            after.status,
            "the approved request is completed once its movie imports",
        );

        // Idempotent: a second reconcile is a no-op (the row is no longer
        // Approved, so the guarded write refuses it — no error, no re-completion).
        super::reconcile_imports(
            &collaborators,
            &events,
            [ImportedTarget::Movie { tmdb_id: tmdb(550) }],
        )
        .await;
        let still = storage
            .requests()
            .by_id(request.id)
            .await
            .expect("by_id")
            .expect("present");
        assert_eq!(
            cider_core::RequestStatus::Completed,
            still.status,
            "a re-run leaves the completed request unchanged",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn removal_reconcile_returns_only_requests_whose_title_left_the_library() {
        // Three approved requests: a movie with a row but no file, a series
        // with a row but no monitored season, and a movie with no row. Only
        // the last returns.
        let (collaborators, storage, _dir) = storage_only_collaborators().await;
        let tvdb = TvdbId::try_from(81189u32).expect("tvdb");
        seed_movie(&storage, tmdb(550)).await;
        seed_series(&storage, tvdb).await;
        let user = storage
            .users()
            .create("ivan", "!seed", Role::User, 1)
            .await
            .expect("user");
        let movie = seed_approved_request(
            &storage,
            user.id,
            RequestTarget::Movie { tmdb_id: tmdb(550) },
        )
        .await;
        let series = seed_approved_request(
            &storage,
            user.id,
            RequestTarget::Series {
                tvdb_id: tvdb,
                tmdb_id: None,
            },
        )
        .await;
        let removed = seed_approved_request(
            &storage,
            user.id,
            RequestTarget::Movie {
                tmdb_id: tmdb(1_304_313),
            },
        )
        .await;

        let ids = [movie.approved.id, series.approved.id, removed.pending.id];

        super::reconcile_removed_targets(&collaborators).await;

        assert_eq!(
            vec![movie.approved, series.approved, removed.pending],
            stored_requests(&storage, &ids).await,
            "only the request whose movie has no library row returns to pending, its decision cleared",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_removal_loop_reopens_a_request_whose_title_left_the_library() {
        let (collaborators, storage, _dir) = storage_only_collaborators().await;
        let user = storage
            .users()
            .create("ivan", "!seed", Role::User, 1)
            .await
            .expect("user");
        let removed = seed_approved_request(
            &storage,
            user.id,
            RequestTarget::Movie {
                tmdb_id: tmdb(1_304_313),
            },
        )
        .await;

        // The first pass runs as the loop starts, before its first sleep, so the
        // test waits on that pass alone, on the real clock: a paused one would
        // jump past the pool's acquire deadline while the pass reads the database.
        let running = tokio::spawn(super::run_removal_reconcile_loop(std::sync::Arc::new(
            collaborators,
        )));
        let reopened = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let stored = stored_requests(&storage, &[removed.pending.id]).await;
                if stored == vec![removed.pending.clone()] {
                    break stored;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        running.abort();

        assert_eq!(
            Ok(vec![removed.pending]),
            reopened,
            "the loop returns the request whose movie has no library row to pending",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn removal_reconcile_reports_the_requests_it_returned_when_a_later_return_fails() {
        let (collaborators, storage, _dir) = storage_only_collaborators().await;
        let user = storage
            .users()
            .create("ivan", "!seed", Role::User, 1)
            .await
            .expect("user");
        let first = seed_approved_request(
            &storage,
            user.id,
            RequestTarget::Movie {
                tmdb_id: tmdb(1_304_313),
            },
        )
        .await;
        let second = seed_approved_request(
            &storage,
            user.id,
            RequestTarget::Movie { tmdb_id: tmdb(603) },
        )
        .await;
        cider_test_support::fault::fail_updates_matching(
            &storage,
            "requests",
            "id",
            second.approved.id,
        )
        .await;
        let service = collaborators.service(&collaborators.events);

        let ids = [first.pending.id, second.approved.id];

        let reconcile = service.reconcile_removed_targets().await;

        assert_eq!(vec![first.approved], reconcile.reopened);
        assert!(
            matches!(reconcile.error, Some(RequestError::Storage(_))),
            "the failed return to pending is the pass's Storage error: {:?}",
            reconcile.error,
        );
        assert_eq!(
            vec![first.pending, second.approved],
            stored_requests(&storage, &ids).await,
            "the first request returns to pending; the one whose write failed stays approved",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn removal_reconcile_changes_nothing_when_the_approved_read_fails() {
        let (collaborators, storage, _dir) = storage_only_collaborators().await;
        cider_test_support::fault::drop_table(&storage, "requests").await;
        let service = collaborators.service(&collaborators.events);

        let reconcile = service.reconcile_removed_targets().await;

        assert!(
            reconcile.reopened.is_empty(),
            "no request returns to pending when the approved read fails: {:?}",
            reconcile.reopened,
        );
        assert!(
            matches!(reconcile.error, Some(RequestError::Storage(_))),
            "the failed approved read is the pass's Storage error: {:?}",
            reconcile.error,
        );
        storage.close().await;
    }

    use super::BrowseCollaborators;
    use crate::movies::MovieCollaborators;
    use crate::tv::TvCollaborators;
    use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
    use cider_test_support::FakeFailure;
    use cider_test_support::fake_series_metadata::FakeSeriesMetadataProvider;

    fn resolver(
        map: &[(u32, u32)],
        search: Vec<cider_core::SeriesCandidate>,
    ) -> FakeSeriesMetadataProvider {
        map.iter().fold(
            FakeSeriesMetadataProvider::new().with_candidates(search),
            |fake, &(tmdb, tvdb)| {
                fake.with_tvdb_id(
                    TmdbId::try_from(tmdb).expect("valid tmdb id"),
                    cider_core::TvdbId::try_from(tvdb).expect("valid tvdb id"),
                )
            },
        )
    }

    fn tmdb_provider(server: &MockServer) -> TmdbProvider {
        let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
        let image = Url::parse(&format!("{}/img/", server.uri())).expect("image url");
        let config = TmdbConfig::new("test-key".to_owned())
            .expect("config")
            .with_base_urls(base, image);
        TmdbProvider::create(config).expect("provider")
    }

    async fn trending_tv_provider(server: &MockServer) -> TmdbProvider {
        Mock::given(method("GET"))
            .and(path("/3/trending/tv/week"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "page": 1,
                "results": [
                    { "id": 1396, "name": "Breaking Bad", "first_air_date": "2008-01-20" },
                    { "id": 9999, "name": "Unresolvable Show", "first_air_date": "2020-01-01" }
                ]
            })))
            .mount(server)
            .await;
        tmdb_provider(server)
    }

    async fn browse_with(
        server: &MockServer,
        resolver: FakeSeriesMetadataProvider,
    ) -> BrowseCollaborators {
        // Two independent providers, so TMDB is the trending source and the stub is the resolver.
        BrowseCollaborators::new(
            Some(Arc::new(trending_tv_provider(server).await)),
            Some(Arc::new(resolver)),
        )
    }

    #[tokio::test]
    async fn trending_series_resolves_tvdb_and_drops_unresolvable() {
        let server = MockServer::start().await;
        // The resolver maps tmdb 1396 → tvdb 81189; tmdb 9999 is unmapped.
        let resolver = resolver(&[(1396, 81189)], Vec::new());
        let browse = browse_with(&server, resolver).await;
        let series = cider_api::BrowseProvider::trending_series(&browse)
            .await
            .expect("trending_series");
        // The unresolvable row is dropped; only the mapped one survives, now
        // carrying its resolved TVDB id (the request / add key).
        assert_eq!(
            1,
            series.len(),
            "the unresolvable trending series is dropped"
        );
        assert_eq!(
            "Breaking Bad", series[0].candidate.title,
            "the mapped trending series survives"
        );
        assert_eq!(
            81189,
            series[0].tvdb_id.get(),
            "the surviving card carries the resolved tvdb id",
        );
    }

    #[tokio::test]
    async fn trending_series_is_cached_after_first_build() {
        // `/trending/tv/week` is mounted with no call cap; a second
        // `trending_series` must be served from the adapter's cache, so the
        // resolved list is identical without a rebuild.
        let server = MockServer::start().await;
        let resolver = resolver(&[(1396, 81189)], Vec::new());
        let browse = browse_with(&server, resolver).await;
        let first = cider_api::BrowseProvider::trending_series(&browse)
            .await
            .expect("first");
        let second = cider_api::BrowseProvider::trending_series(&browse)
            .await
            .expect("cached");
        assert_eq!(first.len(), second.len());
        assert_eq!(first[0].tvdb_id, second[0].tvdb_id);
    }

    fn search_candidate(title: &str, tmdb_id: u32) -> cider_core::SeriesCandidate {
        cider_core::SeriesCandidate {
            title: title.to_owned(),
            original_title: None,
            year: None,
            overview: None,
            tmdb_id: Some(tmdb(tmdb_id)),
            imdb_id: None,
            poster_url: None,
        }
    }

    #[tokio::test]
    async fn search_series_resolves_tvdb_and_drops_unresolvable() {
        let server = MockServer::start().await;
        let resolver = resolver(
            &[(1396, 81189)],
            vec![
                search_candidate("Breaking Bad", 1396),
                search_candidate("Unresolvable Show", 9999),
            ],
        );
        let browse = browse_with(&server, resolver).await;
        let results = cider_api::BrowseProvider::search_series(&browse, "show")
            .await
            .expect("search_series");
        assert_eq!(
            vec![("Breaking Bad", 81189)],
            results
                .iter()
                .map(|series| (series.candidate.title.as_str(), series.tvdb_id.get()))
                .collect::<Vec<_>>(),
            "a series that cannot be requested is not listed",
        );
    }

    #[tokio::test]
    async fn search_series_resolves_concurrently_and_keeps_the_search_order() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use cider_test_support::fake_series_metadata::SeriesCall;
        use tokio::sync::Notify;

        let server = MockServer::start().await;
        let entered = Arc::new(AtomicUsize::new(0));
        let second_entered = Arc::new(Notify::new());
        // The first resolution answers only once the second has started, and
        // then after it: a serial walk never starts the second, and the
        // answers arrive in the reverse of the search order.
        let hook: cider_test_support::fake_script::BeforeCall<SeriesCall> = Arc::new(move |call| {
            let (entered, second_entered) = (Arc::clone(&entered), Arc::clone(&second_entered));
            Box::pin(async move {
                if call != SeriesCall::ResolveTvdb {
                    return;
                }
                if entered.fetch_add(1, Ordering::SeqCst) == 0 {
                    second_entered.notified().await;
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                } else {
                    second_entered.notify_one();
                }
            })
        });
        let resolver = resolver(
            &[(1396, 81189), (1399, 121_361)],
            vec![
                search_candidate("Breaking Bad", 1396),
                search_candidate("Game of Thrones", 1399),
            ],
        )
        .before_each_call(hook);
        let browse = browse_with(&server, resolver).await;
        tokio::time::pause();

        let results = tokio::time::timeout(
            std::time::Duration::from_mins(1),
            cider_api::BrowseProvider::search_series(&browse, "show"),
        )
        .await
        .expect("the resolutions run concurrently, so the first is not left waiting")
        .expect("search_series");

        assert_eq!(
            vec![
                ("Breaking Bad".to_owned(), 81189),
                ("Game of Thrones".to_owned(), 121_361),
            ],
            results
                .iter()
                .map(|series| (series.candidate.title.clone(), series.tvdb_id.get()))
                .collect::<Vec<_>>(),
            "each candidate keeps its search position and its own tvdb id",
        );
    }

    #[tokio::test]
    async fn a_dark_browse_leg_answers_503_naming_its_setting() {
        use axum::response::IntoResponse as _;

        let browse = BrowseCollaborators::new(None, None);
        for (leg, err, message) in [
            (
                "movie",
                cider_api::BrowseProvider::search_movies(&browse, "x")
                    .await
                    .expect_err("a dark movie leg cannot search"),
                "movie library disabled: set a TMDB API key in Settings → Media servers",
            ),
            (
                "series",
                cider_api::BrowseProvider::search_series(&browse, "x")
                    .await
                    .expect_err("a dark series leg cannot search"),
                "tv library disabled: set a TMDB API key in Settings → Media servers",
            ),
        ] {
            let response = CiderError::from(err).into_response();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body reads");
            let body: serde_json::Value =
                serde_json::from_slice(&bytes).expect("an error envelope");
            assert_eq!(
                (
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    serde_json::json!({ "code": "unavailable", "message": message }),
                ),
                (status, body),
                "a browse call on the dark {leg} leg answers 503 naming its setting",
            );
        }
    }

    #[tokio::test]
    async fn a_dark_leg_answers_503_naming_its_setting() {
        use axum::http::StatusCode;
        use cider_requests::RequestMetadata as _;

        let (collaborators, storage, _dir) = storage_only_collaborators().await;
        let held = TvdbId::try_from(81190u32).expect("81190 is a valid TVDB id");
        seed_series(&storage, held).await;
        let movie = tmdb(603);
        let series = TvdbId::try_from(81189u32).expect("81189 is a valid TVDB id");
        let season_one = SeasonPartial {
            season_numbers: BTreeSet::from([1]),
        };
        let refusals = [
            (
                "movie lookup",
                RequestError::from(
                    collaborators
                        .movie_summary(movie)
                        .await
                        .expect_err("a dark movie leg cannot look up"),
                ),
                super::MOVIES_DISABLED,
            ),
            (
                "movie add",
                RequestError::from(
                    collaborators
                        .add_movie(movie)
                        .await
                        .expect_err("a dark movie leg cannot add"),
                ),
                super::MOVIES_DISABLED,
            ),
            (
                "series lookup",
                RequestError::from(
                    collaborators
                        .series_listing(series)
                        .await
                        .expect_err("a dark tv leg cannot look up"),
                ),
                super::SERIES_DISABLED,
            ),
            (
                "series add",
                RequestError::from(
                    collaborators
                        .add_series(series, None)
                        .await
                        .expect_err("a dark tv leg cannot add"),
                ),
                super::SERIES_DISABLED,
            ),
            (
                "season monitor on a held series",
                RequestError::from(
                    collaborators
                        .add_series(held, Some(&season_one))
                        .await
                        .expect_err("a dark tv leg cannot monitor a season"),
                ),
                super::SERIES_DISABLED,
            ),
        ];
        for (call, err, sentence) in refusals {
            let err = CiderError::from(err);
            assert_eq!(
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    sentence.to_owned()
                ),
                (err.status(), err.code(), err.public_message()),
                "a {call} on a dark leg answers 503 with its sentence",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn a_store_failure_in_a_library_add_answers_500() {
        use axum::http::StatusCode;

        let (collaborators, storage, _dir) = storage_only_collaborators().await;
        storage.close().await;
        let series = TvdbId::try_from(81189u32).expect("81189 is a valid TVDB id");
        let failures = [
            (
                "movie",
                RequestError::from(
                    collaborators
                        .add_movie(tmdb(603))
                        .await
                        .expect_err("a closed store cannot be read"),
                ),
            ),
            (
                "series",
                RequestError::from(
                    collaborators
                        .add_series(series, None)
                        .await
                        .expect_err("a closed store cannot be read"),
                ),
            ),
        ];
        for (add, err) in failures {
            assert_eq!(
                StatusCode::INTERNAL_SERVER_ERROR,
                CiderError::from(err).status(),
                "a failed store read in a {add} add answers 500",
            );
        }
    }

    fn wired_collaborators(storage: &Storage, server: &MockServer) -> RequestCollaborators {
        use std::sync::Arc;

        use cider_events::{BusConfig, EventBus};
        use cider_search::AdapterCache;

        let (events, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let events = Arc::new(events);
        let stub_series = || Arc::new(resolver(&[], Vec::new()));
        let movies = Arc::new(MovieCollaborators::from_parts(
            storage.clone(),
            tmdb_provider(server),
            Arc::clone(&events),
            AdapterCache::default(),
        ));
        let tv = Arc::new(TvCollaborators::from_parts(
            storage.clone(),
            stub_series(),
            Arc::clone(&events),
            AdapterCache::default(),
        ));
        RequestCollaborators::new(
            storage.clone(),
            events,
            Some(movies),
            Some(tv),
            EventHub::new(),
        )
    }

    #[tokio::test]
    async fn an_approved_titles_search_runs_on_the_leg_that_holds_it() {
        let server = MockServer::start().await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let series_target = RequestTarget::Series {
            tvdb_id: TvdbId::try_from(TVDB).expect("valid tvdb id"),
            tmdb_id: None,
        };
        let movie_target = RequestTarget::Movie { tmdb_id: tmdb(550) };
        // Row 1 is a series only, so a movie search of row 1 finds no movie.
        seed_series(&storage, TvdbId::try_from(TVDB).expect("valid tvdb id")).await;
        let collaborators = wired_collaborators(&storage, &server);
        let run = |target| {
            let approval = collaborators
                .search_after_approval(target, 1, Timestamp::now())
                .expect("both legs are wired");
            async move {
                (
                    approval.media,
                    approval.search.await.expect("search-missing").is_some(),
                )
            }
        };

        let series_then_movie = (run(series_target).await, run(movie_target).await);
        seed_movie(&storage, tmdb(550)).await;
        let movie_once_stored = run(movie_target).await;

        assert_eq!(
            (
                ((MediaType::Tv, true), (MediaType::Movies, false)),
                (MediaType::Movies, true),
            ),
            (series_then_movie, movie_once_stored),
            "a series approval searches the series, a movie approval the movie",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_approved_titles_search_tells_open_pages_once_it_ended() {
        let server = MockServer::start().await;
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_movie(&storage, tmdb(550)).await;
        let collaborators = wired_collaborators(&storage, &server);
        let mut frames = collaborators.hub.subscribe();

        collaborators.start_search(RequestTarget::Movie { tmdb_id: tmdb(550) }, 1);

        let told = tokio::time::timeout(Duration::from_secs(10), frames.recv())
            .await
            .expect("a frame is sent");
        assert_eq!(
            Ok(ServerEvent::LibraryUpdate(LibraryChange::new(
                MediaType::Movies,
                LibraryAction::Changed,
                1,
            ))),
            told,
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_approved_titles_search_does_nothing_on_an_unwired_leg() {
        let (collaborators, storage, _dir) = storage_only_collaborators().await;
        for target in [
            RequestTarget::Movie { tmdb_id: tmdb(550) },
            RequestTarget::Series {
                tvdb_id: TvdbId::try_from(TVDB).expect("valid tvdb id"),
                tmdb_id: None,
            },
        ] {
            assert!(
                collaborators
                    .search_after_approval(target, 1, Timestamp::now())
                    .is_none(),
                "no {target:?} leg is configured, so nothing searches",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn a_library_add_without_its_setup_answers_503_naming_the_setting() {
        use axum::http::StatusCode;
        use cider_storage::NewRootFolder;

        let server = MockServer::start().await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let collaborators = wired_collaborators(&storage, &server);
        let movie = tmdb(603);
        let series = TvdbId::try_from(81189u32).expect("81189 is a valid TVDB id");

        let without_root_folders = [
            (
                "movie add without a root folder",
                RequestError::from(
                    collaborators
                        .add_movie(movie)
                        .await
                        .expect_err("a movie add needs a movie root folder"),
                ),
                "movie library has no root folder: add one in Settings → Library",
            ),
            (
                "series add without a root folder",
                RequestError::from(
                    collaborators
                        .add_series(series, None)
                        .await
                        .expect_err("a series add needs a tv root folder"),
                ),
                "tv library has no root folder: add one in Settings → Library",
            ),
        ];
        for media_type in [MediaType::Movies, MediaType::Tv] {
            storage
                .root_folders()
                .create(&NewRootFolder {
                    path: format!("/data/{media_type:?}"),
                    media_type,
                    created_at: Timestamp::now(),
                })
                .await
                .expect("a root folder is created");
        }
        let profiles = storage.quality_profiles();
        for record in profiles.list().await.expect("quality profiles are listed") {
            profiles
                .delete(record.id)
                .await
                .expect("a seeded quality profile is deleted");
        }
        let without_quality_profiles = [
            (
                "movie add without a quality profile",
                RequestError::from(
                    collaborators
                        .add_movie(movie)
                        .await
                        .expect_err("a movie add needs a movie quality profile"),
                ),
                "movie library has no quality profile: add one in Settings → Quality",
            ),
            (
                "series add without a quality profile",
                RequestError::from(
                    collaborators
                        .add_series(series, None)
                        .await
                        .expect_err("a series add needs a tv quality profile"),
                ),
                "tv library has no quality profile: add one in Settings → Quality",
            ),
        ];
        for (add, err, sentence) in without_root_folders
            .into_iter()
            .chain(without_quality_profiles)
        {
            let err = CiderError::from(err);
            assert_eq!(
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    sentence.to_owned()
                ),
                (err.status(), err.code(), err.public_message()),
                "a {add} answers 503 naming the setting",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn a_store_failure_inside_a_library_add_answers_500() {
        use axum::http::StatusCode;
        use cider_storage::NewRootFolder;
        use cider_test_support::fault;

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/movie/603"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "title": "The Matrix" })),
            )
            .mount(&server)
            .await;
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/movies".to_owned(),
                media_type: MediaType::Movies,
                created_at: Timestamp::now(),
            })
            .await
            .expect("a movie root folder is created");
        let held = TvdbId::try_from(81190u32).expect("81190 is a valid TVDB id");
        seed_series(&storage, held).await;
        let collaborators = wired_collaborators(&storage, &server);
        fault::fail_inserts(&storage, "movies").await;
        fault::drop_table(&storage, "seasons").await;
        let season_one = SeasonPartial {
            season_numbers: BTreeSet::from([1]),
        };

        let failures = [
            (
                "movie insert",
                RequestError::from(
                    collaborators
                        .add_movie(tmdb(603))
                        .await
                        .expect_err("the movie insert fails"),
                ),
            ),
            (
                "season monitor",
                RequestError::from(
                    collaborators
                        .add_series(held, Some(&season_one))
                        .await
                        .expect_err("the season read fails"),
                ),
            ),
        ];
        for (step, err) in failures {
            assert_eq!(
                StatusCode::INTERNAL_SERVER_ERROR,
                CiderError::from(err).status(),
                "a store failure in the add's {step} answers 500",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn a_failed_library_add_answers_502() {
        use axum::http::StatusCode;
        use cider_storage::NewRootFolder;

        let server = MockServer::start().await;
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/movies".to_owned(),
                media_type: MediaType::Movies,
                created_at: Timestamp::now(),
            })
            .await
            .expect("a movie root folder is created");
        let collaborators = wired_collaborators(&storage, &server);

        let err = collaborators
            .add_movie(tmdb(604))
            .await
            .expect_err("a title the provider does not know cannot be added");
        assert_eq!(
            StatusCode::BAD_GATEWAY,
            CiderError::from(RequestError::from(err)).status(),
            "a failed add that is no store failure answers 502",
        );
        storage.close().await;
    }

    async fn seed_approved_request(
        storage: &Storage,
        requester_id: i64,
        target: RequestTarget,
    ) -> ApprovedSeed {
        let pending = storage
            .requests()
            .create(&NewRequest {
                requester_id,
                target,
                target_title: "title".to_owned(),
                target_year: None,
                target_poster_url: None,
                partial: None,
                created_at: 1,
            })
            .await
            .expect("create request");
        let outcome = storage
            .requests()
            .decide(
                pending.id,
                &RequestDecision {
                    from: RequestStatus::Pending,
                    status: RequestStatus::Approved,
                    decided_at: 2,
                    decided_by: None,
                    decline_reason: None,
                },
            )
            .await
            .expect("approve");
        let DecideOutcome::Decided(approved) = outcome else {
            panic!("the pending request approves, got {outcome:?}");
        };
        ApprovedSeed { pending, approved }
    }

    async fn stored_requests(storage: &Storage, ids: &[i64]) -> Vec<Request> {
        let mut rows = Vec::new();
        for id in ids {
            rows.push(
                storage
                    .requests()
                    .by_id(*id)
                    .await
                    .expect("by_id")
                    .expect("present"),
            );
        }
        rows
    }

    fn tvdb() -> TvdbId {
        TvdbId::try_from(TVDB).expect("tvdb")
    }

    fn days_ago(days: i64) -> Timestamp {
        Timestamp::now() - SignedDuration::from_hours(24 * days)
    }

    fn seasons_fake(episodes: Vec<(u16, u16, Timestamp)>) -> FakeSeriesMetadataProvider {
        FakeSeriesMetadataProvider::new()
            .with_series(
                tvdb(),
                SeriesDetail {
                    title: "Great Greek Myths".to_owned(),
                    original_title: None,
                    year: Some(2023),
                    status: SeriesStatus::Continuing,
                    overview: None,
                    imdb_id: None,
                    tmdb_id: None,
                    tvdb_id: Some(tvdb()),
                    genres: Vec::new(),
                    network: None,
                    poster_url: None,
                    backdrop_url: None,
                    original_language: None,
                    trailer_key: None,
                    cast: Vec::new(),
                    certification: None,
                },
            )
            .with_episodes(
                tvdb(),
                episodes
                    .into_iter()
                    .map(|(season_number, episode_number, aired_at)| EpisodeDetail {
                        season_number,
                        episode_number,
                        absolute_number: None,
                        title: None,
                        aired_at: Some(aired_at),
                        overview: None,
                    })
                    .collect(),
            )
    }

    // Specials, two aired seasons and a third airing now, as the metadata
    // lists them.
    fn four_seasons() -> Vec<(u16, u16, Timestamp)> {
        vec![
            (0, 1, days_ago(400)),
            (1, 1, days_ago(300)),
            (1, 2, days_ago(293)),
            (2, 1, days_ago(100)),
            (3, 1, days_ago(1)),
            (3, 2, Timestamp::now() + SignedDuration::from_hours(24 * 6)),
        ]
    }

    struct Harness {
        collaborators: RequestCollaborators,
        storage: Storage,
        root_id: i64,
        profile_id: i64,
        _dir: TempDir,
    }

    async fn harness(stub: FakeSeriesMetadataProvider) -> Harness {
        let TestStorage { storage, dir } = storage().await;
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/tv".to_owned(),
                media_type: MediaType::Tv,
                created_at: Timestamp::now(),
            })
            .await
            .expect("root");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: tv_profile(),
                created_at: Timestamp::now(),
            })
            .await
            .expect("profile");
        let (events, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let events = Arc::new(events);
        let tv = Arc::new(TvCollaborators::from_parts(
            storage.clone(),
            Arc::new(stub),
            Arc::clone(&events),
            AdapterCache::default(),
        ));
        let collaborators =
            RequestCollaborators::new(storage.clone(), events, None, Some(tv), EventHub::new());
        Harness {
            collaborators,
            storage,
            root_id: root.id,
            profile_id: profile.id,
            _dir: dir,
        }
    }

    // Store the series with `seasons` as `(number, monitored, aired_at of
    // each episode)`, returning the episode ids by season.
    async fn store_series(
        harness: &Harness,
        seasons: &[(u16, bool, Vec<Timestamp>)],
    ) -> Vec<Vec<i64>> {
        let groups: Vec<NewSeasonWithEpisodes> = seasons
            .iter()
            .map(|(number, monitored, aired)| NewSeasonWithEpisodes {
                season: NewSeason {
                    series_id: 0,
                    number: *number,
                    monitored: *monitored,
                },
                episodes: aired
                    .iter()
                    .zip(1_u16..)
                    .map(|(aired_at, episode)| NewEpisode {
                        series_id: 0,
                        season_id: 0,
                        number: episode,
                        absolute_number: None,
                        title: None,
                        aired_at: Some(*aired_at),
                        monitored: *monitored,
                    })
                    .collect(),
            })
            .collect();
        let series = harness
            .storage
            .series()
            .create_with_children(
                &NewSeries {
                    year: Some(2023),
                    added_at: Timestamp::now(),
                    ..test_util::new_series(
                        TVDB,
                        "Great Greek Myths",
                        Placement {
                            root_folder_id: harness.root_id,
                            quality_profile_id: harness.profile_id,
                        },
                    )
                },
                &groups,
            )
            .await
            .expect("series");
        let seasons_by_id: HashMap<i64, u16> = harness
            .storage
            .seasons()
            .by_series(series.id)
            .await
            .expect("seasons")
            .into_iter()
            .map(|season| (season.id, season.number))
            .collect();
        let mut by_season: Vec<Vec<i64>> = vec![Vec::new(); seasons.len()];
        for episode in harness
            .storage
            .episodes()
            .by_series(series.id)
            .await
            .expect("episodes")
        {
            let number = seasons_by_id[&episode.season_id];
            let index = seasons
                .iter()
                .position(|(season, _, _)| *season == number)
                .expect("seeded season");
            by_season[index].push(episode.id);
        }
        by_season
    }

    async fn file_episode(harness: &Harness, episode_id: i64) {
        let file = harness
            .storage
            .episode_files()
            .create(&cider_storage::test_util::episode_file(
                format!("/data/tv/{episode_id}.mkv"),
                1_000,
                Some(QualityTier::WebDl1080p),
                None,
                Timestamp::now(),
            ))
            .await
            .expect("file");
        harness
            .storage
            .episode_files()
            .attach(file.id, &[episode_id])
            .await
            .expect("attach");
    }

    // The series' monitored season numbers, and whether every episode of a
    // regular season is monitored.
    async fn monitoring(harness: &Harness) -> (BTreeSet<u16>, bool) {
        let series = harness
            .storage
            .series()
            .by_tvdb_id(tvdb())
            .await
            .expect("series read")
            .expect("series stored");
        let seasons = harness
            .storage
            .seasons()
            .by_series(series.id)
            .await
            .expect("seasons");
        let regular: BTreeSet<i64> = seasons
            .iter()
            .filter(|season| season.number != 0)
            .map(|season| season.id)
            .collect();
        let monitored = seasons
            .iter()
            .filter(|season| season.monitored)
            .map(|season| season.number)
            .collect();
        let episodes_followed = harness
            .storage
            .episodes()
            .by_series(series.id)
            .await
            .expect("episodes")
            .iter()
            .filter(|episode| regular.contains(&episode.season_id))
            .all(|episode| episode.monitored);
        (monitored, episodes_followed)
    }

    async fn pending_series_request(harness: &Harness, partial: Option<&[u16]>) -> i64 {
        let user = harness
            .storage
            .users()
            .create("sam", "!seed", Role::User, 1)
            .await
            .expect("user");
        harness
            .storage
            .requests()
            .create(&NewRequest {
                requester_id: user.id,
                target: RequestTarget::Series {
                    tvdb_id: tvdb(),
                    tmdb_id: None,
                },
                target_title: "Great Greek Myths".to_owned(),
                target_year: Some(2023),
                target_poster_url: None,
                partial: partial.map(|seasons| SeasonPartial {
                    season_numbers: seasons.iter().copied().collect(),
                }),
                created_at: 1,
            })
            .await
            .expect("request")
            .id
    }

    async fn approved_series_request(harness: &Harness, partial: Option<&[u16]>) -> i64 {
        let request_id = pending_series_request(harness, partial).await;
        harness
            .storage
            .requests()
            .decide(
                request_id,
                &RequestDecision {
                    from: RequestStatus::Pending,
                    status: RequestStatus::Approved,
                    decided_at: 2,
                    decided_by: None,
                    decline_reason: None,
                },
            )
            .await
            .expect("approve");
        request_id
    }

    async fn request_status(harness: &Harness, request_id: i64) -> RequestStatus {
        harness
            .storage
            .requests()
            .by_id(request_id)
            .await
            .expect("by_id")
            .expect("present")
            .status
    }

    async fn status_after_import(harness: &Harness, request_id: i64) -> RequestStatus {
        let (events, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        super::reconcile_imports(
            &harness.collaborators,
            &events,
            [ImportedTarget::Series { tvdb_id: tvdb() }],
        )
        .await;
        request_status(harness, request_id).await
    }

    async fn approve_series(harness: &Harness, partial: Option<&[u16]>) -> Request {
        let request_id = pending_series_request(harness, partial).await;
        harness
            .collaborators
            .service(&harness.collaborators.events)
            .approve_request(request_id, Approver::Operator, Timestamp::now())
            .await
            .expect("the approval commits")
    }

    #[tokio::test]
    async fn approving_a_whole_series_request_monitors_every_regular_season() {
        let harness = harness(seasons_fake(four_seasons())).await;

        approve_series(&harness, None).await;

        assert_eq!(
            (BTreeSet::from([1, 2, 3]), true),
            monitoring(&harness).await,
            "a whole-series request follows every regular season and its episodes, never Specials",
        );
        harness.storage.close().await;
    }

    #[tokio::test]
    async fn approving_a_whole_series_request_for_a_series_in_the_library_monitors_every_regular_season()
     {
        let harness = harness(seasons_fake(four_seasons())).await;
        store_series(
            &harness,
            &[
                (0, false, vec![days_ago(400)]),
                (1, false, vec![days_ago(300), days_ago(293)]),
                (2, false, vec![days_ago(100)]),
                (3, true, vec![days_ago(1)]),
            ],
        )
        .await;

        approve_series(&harness, None).await;

        assert_eq!(
            (BTreeSet::from([1, 2, 3]), true),
            monitoring(&harness).await,
            "the request turns on every regular season the library had not followed",
        );
        harness.storage.close().await;
    }

    async fn follows_new_seasons(harness: &Harness) -> Option<bool> {
        let series_id = harness
            .collaborators
            .series_id(tvdb())
            .await
            .expect("series read")
            .expect("series stored");
        harness
            .storage
            .series()
            .monitors_new_seasons(series_id)
            .await
            .expect("the switch")
    }

    #[tokio::test]
    async fn a_whole_series_request_turns_new_seasons_on() {
        for held in [false, true] {
            let harness = harness(seasons_fake(four_seasons())).await;
            if held {
                store_series(&harness, &[(1, false, vec![days_ago(300)])]).await;
            }

            let approved = approve_series(&harness, None).await;

            assert_eq!(
                (true, Some(true)),
                (
                    approved.turned_on_new_seasons,
                    follows_new_seasons(&harness).await
                ),
                "the request turns it on and says so, held before: {held}",
            );
            harness.storage.close().await;
        }
    }

    #[tokio::test]
    async fn a_request_for_one_season_leaves_new_seasons_alone() {
        for held in [false, true] {
            let harness = harness(seasons_fake(four_seasons())).await;
            if held {
                store_series(&harness, &[(1, false, vec![days_ago(300)])]).await;
            }

            let approved = approve_series(&harness, Some(&[1])).await;

            assert_eq!(
                (false, Some(false)),
                (
                    approved.turned_on_new_seasons,
                    follows_new_seasons(&harness).await
                ),
                "a later season was not asked for, held before: {held}",
            );
            assert_eq!(BTreeSet::from([1]), monitoring(&harness).await.0);
            harness.storage.close().await;
        }
    }

    async fn stored_seasons(harness: &Harness) -> Vec<(u16, bool)> {
        let id = harness
            .storage
            .series()
            .by_tvdb_id(tvdb())
            .await
            .expect("series read")
            .expect("series stored")
            .id;
        harness
            .storage
            .seasons()
            .by_series(id)
            .await
            .expect("seasons")
            .iter()
            .map(|season| (season.number, season.monitored))
            .collect()
    }

    #[tokio::test]
    async fn a_requested_season_the_library_does_not_list_yet_is_monitored_alone() {
        let harness = harness(seasons_fake(four_seasons())).await;
        store_series(&harness, &[(1, false, vec![days_ago(300)])]).await;

        approve_series(&harness, Some(&[1, 3])).await;
        let after_the_approval = stored_seasons(&harness).await;
        let tv = harness.collaborators.tv.clone().expect("tv");
        let series_id = harness
            .collaborators
            .series_id(tvdb())
            .await
            .expect("series read")
            .expect("series stored");
        cider_api::SeriesLibrary::refresh_series(&*tv, series_id, Timestamp::now())
            .await
            .expect("the next sync");

        let asked_for = vec![(0, false), (1, true), (2, false), (3, true)];
        assert_eq!(
            [asked_for.clone(), asked_for],
            [after_the_approval, stored_seasons(&harness).await],
            "season 2 came out meanwhile and nobody asked for it",
        );
        harness.storage.close().await;
    }

    #[tokio::test]
    async fn a_request_for_a_season_that_cannot_be_monitored_stays_waiting() {
        use cider_test_support::fake_series_metadata::SeriesCall;

        let unread = seasons_fake(four_seasons())
            .failing(SeriesCall::Series, FakeFailure::Unreachable(String::new()));
        let gone = seasons_fake(four_seasons());
        for (provider, asked, status) in [(unread, 3, 502), (gone, 9, 422)] {
            let harness = harness(provider).await;
            store_series(&harness, &[(1, false, vec![days_ago(300)])]).await;
            let request_id = pending_series_request(&harness, Some(&[1, asked])).await;

            let refused = harness
                .collaborators
                .service(&harness.collaborators.events)
                .approve_request(request_id, Approver::Operator, Timestamp::now())
                .await
                .expect_err("the approval fails");

            let label = refused.to_string();
            assert_eq!(
                (status, RequestStatus::Pending, Some(&(1, false))),
                (
                    CiderError::from(refused).status().as_u16(),
                    request_status(&harness, request_id).await,
                    stored_seasons(&harness)
                        .await
                        .iter()
                        .find(|(number, _)| *number == 1),
                ),
                "season 1 is not turned on alone: {label}",
            );
            harness.storage.close().await;
        }
    }

    #[tokio::test]
    async fn a_refused_approval_leaves_no_series_that_only_its_request_brought() {
        use cider_test_support::fake_series_metadata::SeriesCall;

        let unread = seasons_fake(four_seasons())
            .failing(SeriesCall::Series, FakeFailure::Unreachable(String::new()));
        for (provider, asked, status) in [
            (unread, [3].as_slice(), 502),
            (seasons_fake(four_seasons()), [1, 9].as_slice(), 422),
        ] {
            let harness = harness(provider).await;
            let request_id = pending_series_request(&harness, Some(asked)).await;

            let refused = harness
                .collaborators
                .service(&harness.collaborators.events)
                .approve_request(request_id, Approver::Operator, Timestamp::now())
                .await
                .expect_err("the approval fails");

            let label = refused.to_string();
            assert_eq!(
                (status, RequestStatus::Pending, None),
                (
                    CiderError::from(refused).status().as_u16(),
                    request_status(&harness, request_id).await,
                    harness
                        .collaborators
                        .series_id(tvdb())
                        .await
                        .expect("the series read"),
                ),
                "{label}",
            );
            harness.storage.close().await;
        }
    }

    #[tokio::test]
    async fn a_whole_series_request_brings_the_seasons_an_ended_series_does_not_list_yet() {
        let harness = harness(seasons_fake(four_seasons())).await;
        let tvdb_id = tvdb();
        store_series(&harness, &[(1, false, vec![days_ago(300)])]).await;
        let id = harness
            .storage
            .series()
            .by_tvdb_id(tvdb_id)
            .await
            .expect("series read")
            .expect("series stored")
            .id;
        harness
            .storage
            .series()
            .update(
                id,
                &SeriesUpdate {
                    status: Some(SeriesStatus::Ended),
                    ..SeriesUpdate::default()
                },
            )
            .await
            .expect("the series ended");

        approve_series(&harness, None).await;

        assert_eq!(
            vec![(0, false), (1, true), (2, true), (3, true)],
            stored_seasons(&harness).await,
            "no later sync reads an ended series, so the approval does",
        );
        harness.storage.close().await;
    }

    #[tokio::test]
    async fn a_whole_series_request_is_not_completed_by_one_episode() {
        let harness = harness(seasons_fake(Vec::new())).await;
        let episodes = store_series(
            &harness,
            &[(1, true, vec![days_ago(30), days_ago(23), days_ago(16)])],
        )
        .await;
        let request_id = approved_series_request(&harness, None).await;
        file_episode(&harness, episodes[0][0]).await;

        assert_eq!(
            RequestStatus::Approved,
            status_after_import(&harness, request_id).await,
            "two aired episodes still lack a file, so the request stays open",
        );
        harness.storage.close().await;
    }

    #[tokio::test]
    async fn a_season_request_is_not_completed_while_an_aired_episode_has_no_file() {
        let harness = harness(seasons_fake(Vec::new())).await;
        let episodes = store_series(
            &harness,
            &[
                (1, false, vec![days_ago(400)]),
                (2, true, vec![days_ago(30), days_ago(23)]),
            ],
        )
        .await;
        let request_id = approved_series_request(&harness, Some(&[2])).await;
        file_episode(&harness, episodes[1][0]).await;

        assert_eq!(
            RequestStatus::Approved,
            status_after_import(&harness, request_id).await,
            "season 2 still misses an aired episode, so its request stays open",
        );
        harness.storage.close().await;
    }

    #[tokio::test]
    async fn a_request_for_a_monitored_season_with_nothing_wanted_is_not_a_duplicate() {
        let harness = harness(seasons_fake(four_seasons())).await;
        let episodes =
            store_series(&harness, &[(1, true, vec![days_ago(300), days_ago(293)])]).await;
        for &episode in &episodes[0] {
            harness
                .storage
                .episodes()
                .set_monitored(episode, false)
                .await
                .expect("unmonitor episode");
        }
        let user = harness
            .storage
            .users()
            .create("sam", "!seed", Role::User, 1)
            .await
            .expect("user");
        let service = harness.collaborators.service(&harness.collaborators.events);

        let created = service
            .create_request(
                user.id,
                RequestTarget::Series {
                    tvdb_id: tvdb(),
                    tmdb_id: None,
                },
                Some(SeasonPartial {
                    season_numbers: BTreeSet::from([1]),
                }),
                &HashMap::new(),
                Timestamp::now(),
            )
            .await;

        assert!(
            created.is_ok(),
            "season 1 is flagged on but wants no episode, so asking for it is no duplicate: {created:?}",
        );
        harness.storage.close().await;
    }

    fn one_failing_resolver() -> FakeSeriesMetadataProvider {
        FakeSeriesMetadataProvider::new()
            .with_candidates(
                ["Breaking Bad", "Better Call Saul"]
                    .into_iter()
                    .zip([1396_u32, 60059])
                    .map(|(title, tmdb)| SeriesCandidate {
                        title: title.to_owned(),
                        original_title: None,
                        year: None,
                        overview: None,
                        tmdb_id: TmdbId::try_from(tmdb).ok(),
                        imdb_id: None,
                        poster_url: None,
                    })
                    .collect(),
            )
            .with_tvdb_id(
                TmdbId::try_from(1396_u32).expect("tmdb"),
                TvdbId::try_from(81_189_u32).expect("tvdb"),
            )
            .failing_resolve(
                TmdbId::try_from(60059_u32).expect("tmdb"),
                FakeFailure::NotFound,
            )
    }

    #[tokio::test]
    async fn a_series_search_keeps_its_results_when_one_cross_reference_fails() {
        let browse = BrowseCollaborators::new(None, Some(Arc::new(one_failing_resolver())));

        let titles = BrowseProvider::search_series(&browse, "breaking")
            .await
            .map(|found| {
                found
                    .into_iter()
                    .map(|series| (series.candidate.title, series.tvdb_id.get()))
                    .collect::<Vec<_>>()
            });

        assert_eq!(
            Ok(vec![("Breaking Bad".to_owned(), 81_189)]),
            titles.map_err(|err| err.to_string()),
            "one candidate's failed cross-reference leaves it out, never the whole search failed",
        );
    }
}
