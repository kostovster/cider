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
use cider_metadata::{Freshness, MovieMetadataProviderCore as _, SeriesMetadataProviderCore};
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
mod tests;
