//! Movie-library composition: the seams the `cider-import` `MovieService` needs,
//! wired from owned adapters.
//!
//! The API may not name the adapter crates (`cider-metadata`, `cider-download`,
//! `cider-mediaserver`) the movie collaborators come from, so the composition
//! root holds them.

use std::collections::{BTreeSet, HashSet};
use std::num::NonZeroUsize;
use std::sync::Arc;

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};

use cider_api::EventHub;
use cider_common::base_url::BaseUrl;
use cider_common::settings_validation::{EgressPolicy, JELLYFIN_URL_LABEL, PLEX_URL_LABEL};
use cider_core::{
    BetterCopy, FailureReason, GrabTargetKind, ImdbId, LeafWant, MediaType, Movie, MovieCandidate,
    MovieDetail, MovieHistory, MovieHistoryKind, QualityTier, SearchTurn, SearchedItem, Sought,
    TargetSummary, TitledWork, TmdbId,
};
use cider_download::{DownloadClient, FileSelection, QueueState, ReleaseUrlKind};
use cider_events::{BusConfig, Event, EventBus, MediaGrabbed};
use cider_import::settle::fingerprint::Program;
use cider_import::{
    AddMovie, AdoptionLock, GrabRequest, ImportError, ImportOutcome, ImportPipeline, MatchHint,
    MovieMetadataService, MoviePatch, MovieSearchPort, MovieService, SearchResult, length,
    reference, settle,
};
use cider_mediaserver::{
    JellyfinClient, JellyfinConfig, LibraryNotifier, PlexClient, PlexConfig, PlexSections,
};
use cider_metadata::musicbrainz::{MusicBrainzConfig, MusicBrainzProvider};
use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
use cider_metadata::wikimedia::{WikimediaClient, WikimediaConfig};
use cider_metadata::{
    Freshness, MovieMetadataProviderCore, MusicMetadataProviderCore, SeriesMetadataProviderCore,
};
use cider_search::{
    AdapterCache, Diagnosed, GrabRelease, MovieSearch, MovieSearchOutcome, PushRequest, PushTarget,
    ReleaseSearchView, ReleaseView, SearchService, SearchServiceError,
};
use cider_storage::{
    ActivitySubject, ConsecutiveFailures, GrabTarget, GrabbedBy, MovieFilter, NewMovieHistory,
    RetryScope, SearchEnd, Storage, TrackedMovie, WebhooksSettings,
};
use tokio::sync::Notify;

use crate::acquire;
use crate::acquire::query::{self, SearchCategories};
use crate::acquire::shared::HeldLengths;
use crate::acquire::strategy::{
    Candidate, MatchPolicy, MediaAcquisition, PlanOutcome, TickMetrics,
};
use crate::acquire::{
    ClaimedGrab, ClientRouter, LoopClaim, StoredClients, VIDEO_TRANSPORTS, loop_claim,
};
use crate::acquire::{engine, import_loop};
use crate::config::{JellyfinBlock, MusicBrainzBlock, PlexBlock, TmdbBlock};
use crate::reconcile::{Refused, UnusableContent};
use crate::requests::RequestCollaborators;
use crate::search_budget::SEARCH_MONITORED_BUDGET;

/// The movie loops' name, which an automatic grab of a movie claims it under.
pub const LOOP_KIND: &str = "movie";

/// The owned movie-library collaborators.
#[derive(Clone)]
pub struct MovieCollaborators {
    storage: Storage,
    adapter_cache: AdapterCache,
    metadata: Arc<TmdbProvider>,
    events: Arc<EventBus>,
    notifiers: Vec<Arc<dyn LibraryNotifier>>,
    adoptions: AdoptionLock,
    lengths: Option<Program>,
}

impl MovieCollaborators {
    /// The movie collaborators over the shared `tmdb` provider, asking `plex`
    /// and `jellyfin`, when given, to rescan after an import, each file of
    /// which lands on a turn of `adoptions`.
    #[must_use]
    pub fn build(
        storage: Storage,
        tmdb: Arc<TmdbProvider>,
        events: Arc<EventBus>,
        adapter_cache: AdapterCache,
        plex: Option<Arc<PlexClient>>,
        jellyfin: Option<Arc<JellyfinClient>>,
        adoptions: AdoptionLock,
    ) -> Self {
        Self {
            storage,
            adapter_cache,
            metadata: tmdb,
            events,
            notifiers: media_servers(plex, jellyfin),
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

    /// Assemble the collaborators directly from their parts, with Plex and
    /// Jellyfin unconfigured and lengths answered by the tests' stand-in.
    #[cfg(test)]
    #[must_use]
    pub fn from_parts(
        storage: Storage,
        metadata: TmdbProvider,
        events: Arc<EventBus>,
        adapter_cache: AdapterCache,
    ) -> Self {
        Self {
            storage,
            adapter_cache,
            metadata: Arc::new(metadata),
            events,
            notifiers: Vec::new(),
            adoptions: AdoptionLock::default(),
            lengths: None,
        }
        .measured_by_the_stand_in()
    }

    #[cfg(test)]
    #[must_use]
    fn measured_by_the_stand_in(self) -> Self {
        let stand_in = cider_test_support::media_files::LENGTH_CHILD.into();
        self.measured_by(Some(Program::new(stand_in)))
    }

    #[must_use]
    pub(crate) const fn storage(&self) -> &Storage {
        &self.storage
    }

    #[must_use]
    pub fn tmdb(&self) -> Arc<TmdbProvider> {
        Arc::clone(&self.metadata)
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

    fn import_pipeline(&self) -> ImportPipeline<'_> {
        ImportPipeline::new(
            &self.storage,
            &self.events,
            &self.notifiers,
            self.adoptions.clone(),
        )
        .measured_by(self.lengths.as_ref())
    }

    /// The TMDB [`TargetSummary`] of `tmdb_id`, `None` when the provider cleanly
    /// reports no such movie, or an error when the lookup itself failed.
    ///
    /// # Errors
    /// Returns the [`MetadataError`](cider_metadata::MetadataError) the provider
    /// surfaces on a non-`NotFound` failure.
    pub async fn movie_summary(
        &self,
        tmdb_id: TmdbId,
    ) -> Result<Option<TargetSummary>, cider_metadata::MetadataError> {
        match self.metadata.get_movie(tmdb_id, Freshness::Cached).await {
            Ok(detail) => Ok(Some(TargetSummary {
                title: detail.title,
                year: detail.year,
                poster_url: detail.poster_url.map(|url| url.to_string()),
            })),
            Err(cider_metadata::MetadataError::NotFound) => Ok(None),
            Err(err) => Err(err),
        }
    }
}

/// REST surface of the movie library; a download-client change applies from
/// the next request.
#[async_trait]
impl cider_api::MovieLibrary for MovieCollaborators {
    async fn lookup(
        &self,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<MovieCandidate>, ImportError> {
        self.metadata
            .search_movie(query, year)
            .await
            .map_err(ImportError::from)
    }

    async fn detail(&self, tmdb_id: TmdbId) -> Result<MovieDetail, ImportError> {
        self.metadata
            .get_movie(tmdb_id, Freshness::Cached)
            .await
            .map_err(ImportError::from)
    }

    async fn detail_by_imdb(&self, imdb_id: &ImdbId) -> Result<Option<MovieDetail>, ImportError> {
        self.metadata
            .get_movie_by_imdb(imdb_id)
            .await
            .map_err(ImportError::from)
    }

    async fn add(&self, request: &AddMovie, now: Timestamp) -> Result<Movie, ImportError> {
        let clients = self.clients();
        let search = self.search_port(&clients);
        self.service(&self.metadata, &search)
            .add(request, now)
            .await
    }

    async fn get(&self, id: i64) -> Result<Option<TrackedMovie>, ImportError> {
        self.storage
            .movies()
            .by_id(id)
            .await
            .map_err(ImportError::from)
    }

    async fn list(&self, filter: &MovieFilter) -> Result<Vec<TrackedMovie>, ImportError> {
        self.storage
            .movies()
            .list(filter)
            .await
            .map_err(ImportError::from)
    }

    async fn update(&self, id: i64, patch: &MoviePatch) -> Result<Option<Movie>, ImportError> {
        let clients = self.clients();
        let search = self.search_port(&clients);
        self.service(&self.metadata, &search)
            .update(id, patch)
            .await
    }

    async fn history(&self, movie_id: i64) -> Result<Vec<MovieHistory>, ImportError> {
        let clients = self.clients();
        let search = self.search_port(&clients);
        self.service(&self.metadata, &search)
            .history(movie_id)
            .await
    }

    async fn delete(&self, id: i64, delete_from_disk: bool) -> Result<(), ImportError> {
        let clients = self.clients();
        let search = self.search_port(&clients);
        self.service(&self.metadata, &search)
            .delete(id, delete_from_disk)
            .await
    }

    async fn search(&self, id: i64, now: Timestamp) -> Result<ReleaseSearchView, ImportError> {
        let Some(tracked) = self.storage.movies().by_id(id).await? else {
            return Err(ImportError::MovieNotFound { id });
        };
        engine::run_ranked_search(&MovieAcquisition::by_hand(self), &tracked.movie, now).await
    }

    async fn grab(
        &self,
        id: i64,
        release: &SearchResult,
        now: Timestamp,
    ) -> Result<Option<String>, ImportError> {
        let movie = GrabTarget {
            kind: GrabTargetKind::Movie,
            id,
        };
        acquire::shared::refuse_a_copy_downloading(&self.storage, &release.release_id, movie)
            .await?;
        let by = GrabbedBy::Operator { episode_id: None };
        self.grab_routed(&self.clients(), id, release, by, now)
            .await
    }

    async fn refresh_movie(&self, id: i64, now: Timestamp) -> Result<Movie, ImportError> {
        // Refresh is metadata-only (storage + provider); it never touches the
        // search / grab seam, so it must not require an enabled download client.
        MovieMetadataService::new(&*self.metadata, &self.storage)
            .refresh(id, now)
            .await
    }

    async fn search_missing(
        &self,
        id: i64,
        now: Timestamp,
    ) -> Result<Option<cider_api::SearchMissingSummary>, ImportError> {
        let storage = &self.storage;
        let Some(tracked) = storage.movies().by_id(id).await? else {
            return Ok(None);
        };
        let movie = tracked.movie;
        // An unmonitored movie is never auto-grabbed: considered=0.
        if !movie.monitored {
            return Ok(Some(cider_api::SearchMissingSummary::default()));
        }
        acquire::shared::egress_gate(&self.clients(), &VIDEO_TRANSPORTS).await?;
        let strategy = MovieAcquisition::new(self);
        let metrics = engine::run_search_missing(
            &strategy,
            &movie,
            engine::advancing_from(now),
            SEARCH_MONITORED_BUDGET,
        )
        .await?;
        Ok(Some(metrics.into_summary()))
    }
}

impl MovieCollaborators {
    async fn search_movie_diagnosed(
        &self,
        movie: &Movie,
        gate: ReleaseGate,
        now: Timestamp,
    ) -> Result<Diagnosed<MovieSearchOutcome>, SearchServiceError> {
        let profile = self
            .storage
            .quality_profiles()
            .by_id(movie.quality_profile_id)
            .await?
            .ok_or_else(|| {
                SearchServiceError::Invalid(format!(
                    "movie {} references a missing quality profile {}",
                    movie.id, movie.quality_profile_id
                ))
            })?
            .profile;
        let service = SearchService::new(&self.storage, self.adapter_cache.clone());
        let movie_search = MovieSearch::new(&service);
        let categories = SearchCategories::MOVIES.set();
        match gate {
            ReleaseGate::Binding => {
                movie_search
                    .search_diagnosed(movie, profile, &categories, &[], now)
                    .await
            }
            ReleaseGate::ByHand => movie_search
                .search_by_hand_diagnosed(movie, profile, &categories, &[], now)
                .await
                .map(|found| found.map(|releases| MovieSearchOutcome::Searched { releases })),
        }
    }

    fn search_port<'a>(&'a self, router: &'a dyn ClientRouter) -> SearchPortAdapter<'a> {
        SearchPortAdapter::new(&self.storage, &self.adapter_cache, router)
    }

    fn service<'a>(
        &'a self,
        metadata: &'a TmdbProvider,
        search: &'a SearchPortAdapter<'a>,
    ) -> MovieService<'a> {
        MovieService::new(metadata, &self.storage, search)
    }

    // The client took the release, so the grab stands: an announcement that
    // cannot be built or queued is logged.
    async fn announce_grab(&self, movie_id: i64, release: &SearchResult) {
        match self.storage.movies().by_id(movie_id).await {
            Ok(Some(tracked)) => {
                let event = Event::MediaGrabbed(MediaGrabbed {
                    movie_id,
                    tmdb_id: tracked.movie.tmdb_id,
                    title: tracked.movie.title,
                    year: tracked.movie.year,
                    release_name: release.title.clone(),
                    quality: cider_parser::parse(&release.title).quality_tier(),
                });
                if let Err(err) = self.events.publish(event) {
                    tracing::warn!(movie_id, error = ?err, "movie grab could not publish MediaGrabbed");
                }
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(movie_id, error = %err, "movie grab could not read the movie to announce the grab; the grab stands");
            }
        }
    }

    // The verb routes through a router of its own, the loop through its tick's.
    async fn grab_routed(
        &self,
        router: &dyn ClientRouter,
        id: i64,
        release: &SearchResult,
        by: GrabbedBy,
        now: Timestamp,
    ) -> Result<Option<String>, ImportError> {
        let search = self.search_port(router);
        let handle = self
            .service(&self.metadata, &search)
            .grab(id, release, by, now)
            .await?;
        self.announce_grab(id, release).await;
        Ok(handle)
    }

    // It reads and builds nothing until a grab routes through it.
    fn clients(&self) -> StoredClients {
        StoredClients::new(self.storage.clone(), self.adapter_cache.clone())
    }

    fn request_collaborators(self: &Arc<Self>) -> RequestCollaborators {
        RequestCollaborators::new(
            self.storage.clone(),
            Arc::clone(&self.events),
            Some(Arc::clone(self)),
            None,
            // The reconciles only move a request's status: nothing goes out, and
            // nobody listens here.
            EventHub::new(),
        )
    }
}

/// Build the EventBus over the enabled stored subscribers.
///
/// `egress` is the live policy cell, not a boot copy of its value, so a later
/// opt-in flip re-filters the list.
///
/// # Errors
/// Returns the storage error when the subscriber rows cannot be read, or
/// `reqwest::Error` when the bus's HTTP delivery client fails to build.
pub async fn build_event_bus(
    storage: &Storage,
    workers: usize,
    egress: &EgressPolicy,
) -> Result<(Arc<EventBus>, tokio::task::JoinHandle<()>), anyhow::Error> {
    let subscribers = cider_api::live_subscribers(storage, egress).await?;
    let config = BusConfig {
        workers,
        egress: egress.clone(),
        ..BusConfig::default()
    };
    let (bus, dispatcher) = EventBus::start(config, subscribers)?;
    Ok((Arc::new(bus), dispatcher))
}

struct SearchPortAdapter<'a> {
    storage: &'a Storage,
    adapter_cache: &'a AdapterCache,
    router: &'a dyn ClientRouter,
}

impl<'a> SearchPortAdapter<'a> {
    const fn new(
        storage: &'a Storage,
        adapter_cache: &'a AdapterCache,
        router: &'a dyn ClientRouter,
    ) -> Self {
        Self {
            storage,
            adapter_cache,
            router,
        }
    }
}

fn to_search_result(view: &ReleaseView) -> SearchResult {
    SearchResult {
        release_id: view.release_id.clone(),
        title: view.title.clone(),
        download_url: view.download_url.clone(),
        size_bytes: view.size_bytes,
        seeders: view.seeders,
        score_total: view.score.total,
        quality: view.quality.clone(),
        published_at: view.published_at,
        tracker: Some(view.served_by.clone()),
    }
}

#[async_trait]
impl MovieSearchPort for SearchPortAdapter<'_> {
    async fn grab(
        &self,
        request: &GrabRequest,
        now_unix: i64,
    ) -> Result<Option<String>, ImportError> {
        let release = GrabRelease {
            release_id: request.release_id.clone(),
            title: request.title.clone(),
            download_url: request.download_url.clone(),
            indexer: request.indexer.clone(),
        };
        let pushed = SearchService::new(self.storage, self.adapter_cache.clone())
            .push_release(
                PushRequest {
                    release: &release,
                    // The label tells an `.nzb` from a `.torrent`; the fetch
                    // finds a cookie tracker by the link's host, so a renamed
                    // indexer row still lends the `.torrent` its session.
                    fetch_by_label: false,
                    target: PushTarget::Title {
                        link: GrabTarget {
                            kind: GrabTargetKind::Movie,
                            id: request.movie_id,
                        },
                        pack: FileSelection::Whole,
                    },
                    by: request.by,
                    hint: None,
                    nzb: None,
                },
                self.router,
                now_unix,
            )
            .await
            .map_err(acquire::map_push_error)?;
        Ok(pushed.grab.external_id)
    }
}

/// Build a TMDB provider from the TMDB config, or `None` when no key is set.
///
/// # Errors
/// Returns an error string when the key is present but the provider fails to
/// build (TLS / HTTP-client init).
pub fn build_tmdb(config: &TmdbBlock) -> Result<Option<TmdbProvider>, String> {
    let Some(api_key) = &config.api_key else {
        return Ok(None);
    };
    let mut tmdb_config = TmdbConfig::new(api_key.expose().to_owned())
        .map_err(|err| format!("invalid TMDB config: {err}"))?
        .with_region(config.region.clone());
    if let Some(base) = &config.base_url {
        let base_url =
            BaseUrl::parse(base).map_err(|err| format!("invalid TMDB base_url: {err}"))?;
        let raw_image = config.image_base_url.as_deref().ok_or_else(|| {
            "[metadata.tmdb].image_base_url is required when base_url is set".to_owned()
        })?;
        let image_url = url::Url::parse(raw_image)
            .map_err(|err| format!("invalid TMDB image_base_url: {err}"))?;
        tmdb_config = tmdb_config.with_base_urls(base_url, image_url);
    }
    TmdbProvider::create(tmdb_config)
        .map(Some)
        .map_err(|err| format!("build TMDB provider: {err}"))
}

/// Build a MusicBrainz provider from the MusicBrainz config, or `None` when no
/// `user_agent` is set.
///
/// MusicBrainz bans the default `cider/<version>` UA, so without a configured
/// descriptive UA the music surface fails closed (unconfigured) rather than
/// reaching MusicBrainz with a banned UA and earning a block.
///
/// # Errors
/// Returns an error string when the `user_agent` is present but the provider
/// fails to build (blank UA, malformed base-URL override, a non-https /
/// non-loopback base-URL scheme, or TLS / HTTP-client init).
pub fn build_musicbrainz(config: &MusicBrainzBlock) -> Result<Option<MusicBrainzProvider>, String> {
    let Some(user_agent) = &config.user_agent else {
        return Ok(None);
    };
    let mut mb_config = MusicBrainzConfig::new(user_agent.clone())
        .map_err(|err| format!("invalid MusicBrainz config: {err}"))?;
    if let Some(base) = &config.base_url {
        let base_url =
            BaseUrl::parse(base).map_err(|err| format!("invalid MusicBrainz base_url: {err}"))?;
        require_secure_base_url(base_url.as_url())?;
        mb_config = mb_config.with_base_url(base_url);
    }
    MusicBrainzProvider::create(mb_config)
        .map(Some)
        .map_err(|err| format!("build MusicBrainz provider: {err}"))
}

/// Build the keyless Wikimedia image/bio enrichment client from the same
/// MusicBrainz config, reusing its descriptive `user_agent` (Wikimedia's
/// UA policy is the same shape as MusicBrainz's). `Ok(None)` when no `user_agent`
/// is set — enrichment then stays unwired and artists simply carry no image/bio.
///
/// # Errors
/// Returns an error string when the `user_agent` is present but the client fails
/// to build (blank UA, or TLS / HTTP-client init).
pub fn build_wikimedia(config: &MusicBrainzBlock) -> Result<Option<WikimediaClient>, String> {
    let Some(user_agent) = &config.user_agent else {
        return Ok(None);
    };
    let wm_config = WikimediaConfig::new(user_agent.clone())
        .map_err(|err| format!("invalid Wikimedia config: {err}"))?;
    WikimediaClient::create(wm_config)
        .map(Some)
        .map_err(|err| format!("build Wikimedia client: {err}"))
}

// The only legitimate `http` use is a local mirror or the test wiremock server on `127.0.0.1` / `localhost`.
fn require_secure_base_url(url: &url::Url) -> Result<(), String> {
    if url.scheme() == "https" {
        return Ok(());
    }
    let is_loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "::1"));
    if url.scheme() == "http" && is_loopback {
        return Ok(());
    }
    Err(format!(
        "[metadata.music].base_url must be https (got scheme {:?}); http is allowed only for a \
         loopback mirror",
        url.scheme(),
    ))
}

// Fails the build when a provider stops implementing the trait the TV or music
// library holds it as.
const _: fn() = || {
    fn assert_series_provider<T: SeriesMetadataProviderCore>() {}
    fn assert_music_provider<T: MusicMetadataProviderCore>() {}
    assert_series_provider::<TmdbProvider>();
    assert_music_provider::<MusicBrainzProvider>();
};

/// Build a Plex client from the Plex config, or `None` when it is incomplete
/// (no URL or no token — Plex is optional). Every request the client makes is
/// judged by `egress`, a live handle, so an operator's opt-out reaches it
/// without a rebuild.
///
/// # Errors
/// Returns an error string when both URL and token are present but the URL is
/// malformed or the client fails to build.
pub fn build_plex(config: &PlexBlock, egress: EgressPolicy) -> Result<Option<PlexClient>, String> {
    let (Some(raw_url), Some(token)) = (&config.url, &config.token) else {
        return Ok(None);
    };
    let url = BaseUrl::parse(raw_url).map_err(|err| format!("invalid plex url: {err}"))?;
    let sections = PlexSections {
        movies: config.movies_section.clone(),
        series: config.series_section.clone(),
        music: config.music_section.clone(),
    };
    let plex_config = PlexConfig::new(
        url,
        cider_common::config::SecretString::new(token.expose().to_owned()),
        sections,
        cider_http::egress::EgressGuard::for_policy(egress, PLEX_URL_LABEL),
    );
    let limiter = server_limiter(PLEX_RATE_LIMIT_CAPACITY, PLEX_RATE_LIMIT_REFILL_SECS);
    PlexClient::create(plex_config, limiter, cider_http::retry::DEFAULT_POLICY)
        .map(Some)
        .map_err(|err| format!("build plex client: {err}"))
}

const PLEX_RATE_LIMIT_CAPACITY: std::num::NonZeroU32 = match std::num::NonZeroU32::new(30) {
    Some(cap) => cap,
    None => unreachable!(),
};
// A cleanup asks Plex once per 200 views of its whole watch history and once
// per title enough accounts watched, so a window of a minute would hold a run
// for minutes.
const PLEX_RATE_LIMIT_REFILL_SECS: u64 = 1;

/// Build a Jellyfin client from the overlaid settings row, or `None` when it
/// is incomplete (no URL or no API key — Jellyfin is optional). Every request
/// the client makes is judged by `egress`, a live handle, so an operator's
/// opt-out reaches it without a rebuild.
///
/// # Errors
/// Returns an error string when both URL and key are present but the URL is
/// malformed or the client fails to build.
pub fn build_jellyfin(
    config: &JellyfinBlock,
    egress: EgressPolicy,
) -> Result<Option<JellyfinClient>, String> {
    let (Some(raw_url), Some(api_key)) = (&config.url, &config.api_key) else {
        return Ok(None);
    };
    let url = BaseUrl::parse(raw_url).map_err(|err| format!("invalid jellyfin url: {err}"))?;
    let jellyfin_config = JellyfinConfig::new(
        url,
        cider_common::config::SecretString::new(api_key.expose().to_owned()),
        cider_http::egress::EgressGuard::for_policy(egress, JELLYFIN_URL_LABEL),
    );
    let limiter = server_limiter(
        JELLYFIN_RATE_LIMIT_CAPACITY,
        JELLYFIN_RATE_LIMIT_REFILL_SECS,
    );
    JellyfinClient::create(jellyfin_config, limiter, cider_http::retry::DEFAULT_POLICY)
        .map(Some)
        .map_err(|err| format!("build jellyfin client: {err}"))
}

fn server_limiter(
    capacity: std::num::NonZeroU32,
    refill_secs: u64,
) -> cider_http::rate_limit::PerHostBucket {
    cider_http::rate_limit::PerHostBucket::new(cider_http::rate_limit::BucketConfig {
        capacity,
        refill_period: std::time::Duration::from_secs(refill_secs),
    })
}

/// The media servers a bundle refreshes after an import, Plex first.
#[must_use]
pub fn media_servers(
    plex: Option<Arc<PlexClient>>,
    jellyfin: Option<Arc<JellyfinClient>>,
) -> Vec<Arc<dyn LibraryNotifier>> {
    let plex = plex.map(|client| -> Arc<dyn LibraryNotifier> { client });
    let jellyfin = jellyfin.map(|client| -> Arc<dyn LibraryNotifier> { client });
    plex.into_iter().chain(jellyfin).collect()
}

// A refresh costs one listing plus one POST per matching library, so 60 calls
// allow 30 refreshes a minute.
const JELLYFIN_RATE_LIMIT_CAPACITY: std::num::NonZeroU32 = match std::num::NonZeroU32::new(60) {
    Some(cap) => cap,
    None => unreachable!(),
};
const JELLYFIN_RATE_LIMIT_REFILL_SECS: u64 = 60;

/// Run the movie search/grab loop forever, a cycle at once whenever `wake` is
/// notified.
///
/// Each cycle re-reads its cadence and per-series re-search floor from the
/// `webhooks_settings` row (`rss_sync_secs` / `rss_min_recheck_secs`), so a
/// change applies without a restart.
pub async fn run_search_loop(collaborators: Arc<MovieCollaborators>, wake: Arc<Notify>) {
    let collaborators = &collaborators;
    crate::reload::every_or_woken(
        || crate::reload::webhooks(collaborators.storage()),
        |settings: &WebhooksSettings| settings.rss_sync_secs.duration(),
        &wake,
        (),
        move |settings: WebhooksSettings, ()| async move {
            let min_recheck = crate::reload::window(settings.rss_min_recheck_secs);
            movie_search_once(collaborators, min_recheck, Timestamp::now).await;
        },
    )
    .await;
}

// A binary crate has no `lib` target, so out-of-crate tests cannot reach it.
async fn movie_search_once<C>(
    collaborators: &Arc<MovieCollaborators>,
    min_recheck: SignedDuration,
    clock: C,
) -> TickMetrics
where
    C: Fn() -> Timestamp + Send + Sync,
{
    let strategy = MovieAcquisition::new(collaborators);
    engine::run_loop(&strategy, min_recheck, clock).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReleaseGate {
    Binding,
    ByHand,
}

struct MovieAcquisition<'a> {
    collaborators: &'a MovieCollaborators,
    clients: Arc<dyn ClientRouter>,
    gate: ReleaseGate,
    lengths: HeldLengths<'a>,
}

struct MovieSub {
    movie: Movie,
    owes_retry: bool,
    want: MovieWant,
}

enum MovieWant {
    File,
    // `grabbed` holds the release ids of every grab of the movie.
    BetterCopy {
        better: BetterCopy,
        grabbed: HashSet<String>,
    },
}

impl MovieWant {
    // A better-copy search keeps only the releases ranked above the held file.
    fn narrowed(&self, releases: Vec<ReleaseView>) -> PlanOutcome {
        match self {
            Self::File => PlanOutcome::Releases(releases),
            Self::BetterCopy { better, .. } => PlanOutcome::admitted_by(better, releases),
        }
    }
}

impl<'a> MovieAcquisition<'a> {
    fn new(collaborators: &'a MovieCollaborators) -> Self {
        Self::gated(collaborators, ReleaseGate::Binding)
    }

    fn by_hand(collaborators: &'a MovieCollaborators) -> Self {
        Self::gated(collaborators, ReleaseGate::ByHand)
    }

    fn gated(collaborators: &'a MovieCollaborators, gate: ReleaseGate) -> Self {
        Self {
            collaborators,
            clients: Arc::new(collaborators.clients()),
            gate,
            lengths: HeldLengths::new(collaborators.lengths.as_ref()),
        }
    }

    // The import holds a copy to the stored runtime where there is one, else to
    // the held files.
    async fn could_judge_a_better_copy(&self, sub: &MovieSub) -> Result<bool, ImportError> {
        if length::stored_runtime(&sub.movie).is_some() {
            return Ok(true);
        }
        let storage = &self.collaborators.storage;
        let held = storage.movie_files().by_movie(sub.movie.id).await?;
        let profile = reference::quality_profile(storage, sub.movie.quality_profile_id).await?;
        Ok(self
            .lengths
            .could_judge_a_better_copy(LOOP_KIND, &movie_target(&sub.movie), &profile, &held)
            .await)
    }

    async fn release_ids_grabbed(&self, movie_id: i64) -> Result<HashSet<String>, ImportError> {
        Ok(self
            .collaborators
            .storage
            .grab_history()
            .for_target(GrabTargetKind::Movie, movie_id)
            .await?
            .into_iter()
            .map(|grab| grab.release_id)
            .collect())
    }
}

#[async_trait]
impl MediaAcquisition for MovieAcquisition<'_> {
    type Scope = Movie;
    type SubScope = MovieSub;

    fn loop_kind(&self) -> &'static str {
        LOOP_KIND
    }

    fn tick_cap(&self) -> Option<NonZeroUsize> {
        None
    }

    async fn asks_a_source(&self) -> Result<bool, ImportError> {
        Ok(
            !query::search_sources(&self.collaborators.storage, &SearchCategories::MOVIES)
                .await?
                .is_empty(),
        )
    }

    fn storage(&self) -> &Storage {
        self.collaborators.storage()
    }

    // Missing movies come first, so a source's allowance goes to them before
    // any better copy.
    async fn scopes(&self, _now: Timestamp) -> Result<Vec<Movie>, ImportError> {
        let storage = &self.collaborators.storage;
        let mut movies = storage.movies().list_monitored().await?;
        let held: HashSet<i64> = storage
            .movies()
            .list(&MovieFilter {
                monitored: Some(true),
                ..MovieFilter::default()
            })
            .await?
            .into_iter()
            .filter(|tracked| tracked.last_imported_at.is_some())
            .map(|tracked| tracked.movie.id)
            .collect();
        movies.sort_by_key(|movie| held.contains(&movie.id));
        Ok(movies)
    }

    fn last_search_at(&self, scope: &Movie) -> Option<Timestamp> {
        scope.last_search_at
    }

    // A movie holding a file is sought only for a better copy, which waits
    // for its daily turn after a dead post.
    async fn owes_retry(&self, scope: &Movie, now: Timestamp) -> Result<bool, ImportError> {
        let storage = &self.collaborators.storage;
        let owed = !storage
            .grab_history()
            .retries_owed(RetryScope::Movie(scope.id), now)
            .await?
            .is_empty();
        Ok(owed && storage.movie_files().by_movie(scope.id).await?.is_empty())
    }

    // A movie is the one item of its scope, so a search out of turn is its own too.
    async fn mark_searched(
        &self,
        scope: &Movie,
        _turn: SearchTurn,
        now: Timestamp,
    ) -> Result<(), ImportError> {
        self.collaborators
            .storage
            .movies()
            .mark_searched(scope.id, now)
            .await?;
        Ok(())
    }

    fn searched_items(&self, sub: &MovieSub, now: Timestamp) -> Vec<SearchedItem> {
        let sought = match sub.want {
            MovieWant::File => Sought::Missing {
                since: sub.movie.missing_since(now),
            },
            MovieWant::BetterCopy { .. } => Sought::BetterCopy,
        };
        vec![SearchedItem {
            last_search_at: sub.movie.last_search_at,
            sought,
            owes_retry: sub.owes_retry,
        }]
    }

    async fn mark_sub_searched(&self, _sub: &MovieSub, _now: Timestamp) -> Result<(), ImportError> {
        // A movie is its own scope, so `mark_searched` stamps it.
        Ok(())
    }

    // A movie is a leaf: exactly one sub-scope, itself, planned for a file
    // unless it is sought for a better copy; the wanted gate refuses it when
    // nothing is. The operator's list shows every release, so it plans a file.
    async fn plan(&self, scope: &Movie, now: Timestamp) -> Result<Vec<MovieSub>, ImportError> {
        let sought = match self.gate {
            ReleaseGate::Binding => movie_want(&self.collaborators.storage, scope.id).await?,
            ReleaseGate::ByHand => None,
        };
        let want = match sought {
            Some(LeafWant::BetterCopy(better)) => MovieWant::BetterCopy {
                better,
                grabbed: self.release_ids_grabbed(scope.id).await?,
            },
            Some(LeafWant::File) | None => MovieWant::File,
        };
        Ok(vec![MovieSub {
            movie: scope.clone(),
            owes_retry: self.owes_retry(scope, now).await?,
            want,
        }])
    }

    fn covered(&self, sub: &MovieSub) -> Vec<i64> {
        vec![sub.movie.id]
    }

    fn target_label(&self, sub: &MovieSub) -> String {
        movie_target(&sub.movie)
    }

    fn match_policy(&self, _sub: &MovieSub) -> MatchPolicy {
        // The targeted `title (year)` query scopes the fan-out, but an indexer
        // answers it with everything whose name contains the title — including
        // companion content about the film. Post-filter.
        MatchPolicy::RetainByMatches
    }

    fn matches(&self, sub: &MovieSub, candidate: Candidate<'_>) -> bool {
        release_is_the_movie(
            TitledWork {
                title: &sub.movie.title,
                year: sub.movie.year,
            },
            sub.movie.imdb_id.as_ref(),
            candidate,
        )
    }

    fn already_judged(&self, sub: &MovieSub, release: &ReleaseView) -> bool {
        match &sub.want {
            MovieWant::File => false,
            MovieWant::BetterCopy { grabbed, .. } => grabbed.contains(&release.release_id),
        }
    }

    async fn accepts_any(&self, kind: ReleaseUrlKind) -> Result<bool, ImportError> {
        self.clients
            .accepts_any(kind)
            .await
            .map_err(acquire::map_search_error)
    }

    // Wanted only for what the sub-scope was planned for: a file that landed,
    // or a better copy of a file that changed, leaves it.
    async fn is_wanted(&self, sub: &MovieSub, _now: Timestamp) -> Result<bool, ImportError> {
        let sought = movie_want(&self.collaborators.storage, sub.movie.id).await?;
        Ok(match (&sub.want, sought) {
            (MovieWant::File, Some(LeafWant::File)) => true,
            (MovieWant::BetterCopy { better, .. }, Some(LeafWant::BetterCopy(now))) => {
                *better == now && self.could_judge_a_better_copy(sub).await?
            }
            (MovieWant::File | MovieWant::BetterCopy { .. }, _) => false,
        })
    }

    async fn failure_history(&self, sub: &MovieSub) -> Result<ConsecutiveFailures, ImportError> {
        // A movie is a leaf: its own consecutive-failure streak.
        self.collaborators
            .storage
            .movie_history()
            .consecutive_failures(sub.movie.id)
            .await
            .map_err(ImportError::from)
    }

    async fn search(
        &self,
        sub: &MovieSub,
        _deadline: Option<std::time::Duration>,
        now: Timestamp,
    ) -> Result<Diagnosed<PlanOutcome>, ImportError> {
        let found = self
            .collaborators
            .search_movie_diagnosed(&sub.movie, self.gate, now)
            .await
            .map_err(acquire::map_search_error)?;
        Ok(found.map(|value| match value {
            MovieSearchOutcome::Searched { releases } => sub.want.narrowed(releases),
            MovieSearchOutcome::Blocked => PlanOutcome::Blocked,
        }))
    }

    async fn record_grab(
        &self,
        sub: &MovieSub,
        release: &ReleaseView,
        now: Timestamp,
    ) -> Result<(), ImportError> {
        let collaborators = self.collaborators.clone();
        let clients = Arc::clone(&self.clients);
        let movie_id = sub.movie.id;
        let chosen = to_search_result(release);
        acquire::run_detached(async move {
            collaborators
                .grab_routed(clients.as_ref(), movie_id, &chosen, GrabbedBy::Cider, now)
                .await
                .map(|_external_id| ())
        })
        .await
    }

    async fn record_grab_failure(
        &self,
        sub: &MovieSub,
        _release: &ReleaseView,
        now: Timestamp,
    ) -> Result<(), ImportError> {
        // Mirror the reconciler's movie arm (`record_child_failures`): one `Failed`
        // movie_history row so `consecutive_failures` reads it and the backoff
        // damps the movie. A movie is a leaf, so this is the single-child
        // case.
        self.collaborators
            .storage
            .movie_history()
            .insert(&NewMovieHistory {
                movie_id: sub.movie.id,
                event: MovieHistoryKind::Failed,
                detail: Some(FailureReason::GrabUnrecorded.to_string()),
                created_at: now,
            })
            .await?;
        Ok(())
    }

    async fn record_copy_refusal(
        &self,
        sub: &MovieSub,
        release: &ReleaseView,
        reason: &str,
        now: Timestamp,
    ) -> Result<(), ImportError> {
        acquire::shared::refuse_copy(
            &self.collaborators.storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: sub.movie.id,
            },
            release,
            reason,
            now,
        )
        .await
    }

    async fn record_search_outcome(
        &self,
        sub: &MovieSub,
        end: &SearchEnd,
        at: Timestamp,
    ) -> Result<(), ImportError> {
        self.collaborators
            .storage
            .activity_events()
            .record_search_outcome(ActivitySubject::Movie(sub.movie.id), end, at)
            .await
            .map(|_written| ())
            .map_err(ImportError::from)
    }
}

fn movie_target(movie: &Movie) -> String {
    movie.year.map_or_else(
        || format!("{} (movie #{})", movie.title, movie.id),
        |year| format!("{} ({year}) (movie #{})", movie.title, movie.id),
    )
}

// Over-rejection stops legitimate acquisition, which is worse than the failure it guards against.
fn release_is_the_movie(
    library: TitledWork<'_>,
    library_imdb: Option<&ImdbId>,
    candidate: Candidate<'_>,
) -> bool {
    // The tag only ever rejects: a matching id does not excuse a failing name, since an uploader sets it.
    let tagged_as_another_film = library_imdb
        .zip(candidate.imdb_id)
        .is_some_and(|(library_imdb, release_imdb)| library_imdb != release_imdb);
    !tagged_as_another_film
        && !cider_core::is_promo_content_for_target(
            candidate.title,
            &cider_core::TargetTitles::new([library.title]),
        )
        && !disclaims_the_film(library.title, candidate)
        && !cider_core::title_carries_extra_tokens(
            library,
            TitledWork {
                title: &cider_parser::title_of(candidate.title, candidate.parsed),
                year: candidate.parsed.year,
            },
        )
}

// The word `not` standing alone, in any case, after the year is the disclaimer; the positional title rule never looks past the year, so nothing else sees it.
fn disclaims_the_film(library_title: &str, candidate: Candidate<'_>) -> bool {
    const GROUP_JOINER: char = '-';
    const DISCLAIMER_WORD: &str = "not";
    const RATED_CUT_WORD: &str = "rated";
    fn words_of(text: &str) -> Vec<&str> {
        text.split(|ch: char| !(ch.is_alphanumeric() || ch == GROUP_JOINER))
            .filter(|word| !word.is_empty())
            .collect()
    }
    let words = words_of(candidate.title);
    let title_words = words_of(library_title);
    candidate
        .parsed
        .year
        .map(|year| year.to_string())
        .and_then(|year| words.iter().position(|word| *word == year))
        .is_some_and(|at| {
            let past_year = &words[at + 1..];
            let mut owned = vec![false; past_year.len()];
            if !title_words.is_empty() {
                for (start, run) in past_year.windows(title_words.len()).enumerate() {
                    if run
                        .iter()
                        .zip(&title_words)
                        .all(|(word, title_word)| word.eq_ignore_ascii_case(title_word))
                    {
                        owned[start..start + title_words.len()].fill(true);
                    }
                }
            }
            past_year
                .iter()
                .zip(&owned)
                .enumerate()
                .any(|(index, (word, owned))| {
                    !owned
                        && word.eq_ignore_ascii_case(DISCLAIMER_WORD)
                        && !past_year
                            .get(index + 1)
                            .is_some_and(|next| next.eq_ignore_ascii_case(RATED_CUT_WORD))
                })
        })
}

// Read afresh at each ask, so a movie unmonitored, deleted, filed or grabbed
// during its search is not grabbed.
async fn movie_want(storage: &Storage, movie_id: i64) -> Result<Option<LeafWant>, ImportError> {
    let Some(tracked) = storage.movies().by_id(movie_id).await? else {
        return Ok(None);
    };
    if !tracked.movie.monitored {
        return Ok(None);
    }
    let files = storage.movie_files().by_movie(movie_id).await?;
    let is_downloading = storage
        .grab_history()
        .has_open_grab(GrabTargetKind::Movie, movie_id)
        .await?;
    // An open grab, a better copy's included, is never joined by another.
    let better = if files.is_empty() || is_downloading {
        None
    } else {
        let profile = reference::quality_profile(storage, tracked.movie.quality_profile_id).await?;
        settle::movie_better_copy(&profile, &files, &tracked.movie)
    };
    // The availability gate runs downstream in `search_movie`, so the wanted
    // check treats it as open (`gate_satisfied = true`): a file-less,
    // not-in-flight movie is wanted here and the gate decides at search time.
    Ok(cider_core::leaf_want(
        cider_core::movie_state(!files.is_empty(), is_downloading, true),
        better,
    ))
}

// A lookup failure is logged and skipped — the reconcile is best-effort and must not abort the import tick.
async fn imported_movie_tmdbs(
    storage: &Storage,
    outcomes: &[ImportOutcome],
) -> std::collections::BTreeSet<TmdbId> {
    let mut tmdbs = std::collections::BTreeSet::new();
    for movie_id in landed_movie_ids(outcomes) {
        match storage.movies().by_id(movie_id).await {
            Ok(Some(tracked)) => {
                tmdbs.insert(tracked.movie.tmdb_id);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(movie_id, error = %err, "resolve imported movie tmdb for reconcile");
            }
        }
    }
    tmdbs
}

#[async_trait]
impl import_loop::ImportLeg for Arc<MovieCollaborators> {
    const MEDIA: MediaType = MediaType::Movies;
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
        client: &dyn DownloadClient,
        _ticks: &mut (),
    ) -> Result<BTreeSet<i64>, ImportError> {
        import_completed_with_client(self, client_id, client).await
    }
}

// The client is a parameter so the loop-level tests can inject a fake and see its
// remove-on-import; `acquire::settled_queue` decides when the tick defers.
async fn import_completed_with_client(
    collaborators: &Arc<MovieCollaborators>,
    download_client_id: i64,
    download_client: &dyn DownloadClient,
) -> Result<BTreeSet<i64>, ImportError> {
    let mut changed = BTreeSet::new();
    let Some(items) =
        acquire::settled_queue("movie", &collaborators.storage, download_client).await?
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
    let mut imported_tmdbs = std::collections::BTreeSet::new();
    for external_id in completed {
        // Resolve the recorded grab target. A download grabbed for a series /
        // album belongs to the TV / music loop, so skip it here rather than
        // fail its movie title-match (the cross-loop noise). A movie target
        // pins the match by id (the torrent name need not match the library
        // title); an untargeted download (an external add, or a pre-link grab)
        // falls back to the title+year match.
        let claimed = match loop_claim(
            &collaborators.storage,
            download_client_id,
            &external_id,
            MediaType::Movies,
        )
        .await
        {
            LoopClaim::Claim(claimed) => Some(claimed),
            LoopClaim::Untargeted(_) => None,
            // Already imported or retired: the disposition is decided, and this
            // loop's only remaining work would be to take it again.
            LoopClaim::Terminal(_) | LoopClaim::Skip => continue,
        };
        let hint = MatchHint {
            movie_id: claimed.as_deref().map(|claimed| claimed.target_id),
            grab_id: claimed.as_deref().map(|claimed| claimed.record.id),
        };
        match pipeline
            .on_download_complete(download_client, &external_id, &hint, now)
            .await
        {
            Ok(outcomes) => {
                tracing::debug!(
                    external_id = %external_id,
                    imported = outcomes.len(),
                    "import loop processed completed download",
                );
                let landed = landed_movie_ids(&outcomes);
                changed.extend(landed.iter().copied());
                if !landed.is_empty() || (claimed.is_some() && already_held(&outcomes)) {
                    // A movie is its typed grab's one child, so the landed file,
                    // or the library's identical one, fully satisfies that grab;
                    // an untargeted download covers no library title, so nothing
                    // says what else it holds.
                    acquire::shared::finalize_imported(
                        &collaborators.storage,
                        LOOP_KIND,
                        download_client,
                        &external_id,
                        claimed
                            .as_deref()
                            .and_then(|claimed| claimed.record.media_target),
                        now,
                        std::future::ready(claimed.is_some()),
                    )
                    .await;
                    // Only a grab's import unmonitors at the cutoff, never a
                    // download cider did not grab.
                    if claimed.is_some() {
                        for movie_id in landed {
                            crate::acquire::auto_unmonitor::after_movie_import(
                                &collaborators.storage,
                                movie_id,
                                now,
                            )
                            .await;
                        }
                    }
                }
                imported_tmdbs
                    .extend(imported_movie_tmdbs(&collaborators.storage, &outcomes).await);
            }
            Err(err) => {
                handle_failed_import(
                    &collaborators.storage,
                    download_client,
                    claimed.as_deref(),
                    &external_id,
                    err,
                    now,
                )
                .await;
            }
        }
    }
    if !imported_tmdbs.is_empty() {
        crate::requests::reconcile_imports(
            &collaborators.request_collaborators(),
            &collaborators.events,
            imported_tmdbs
                .into_iter()
                .map(|tmdb_id| cider_requests::ImportedTarget::Movie { tmdb_id }),
        )
        .await;
    }
    Ok(changed)
}

fn already_held(outcomes: &[ImportOutcome]) -> bool {
    outcomes
        .iter()
        .any(|outcome| matches!(outcome, ImportOutcome::SkippedIdentical { .. }))
        && !outcomes
            .iter()
            .any(|outcome| matches!(outcome, ImportOutcome::Conflict { .. }))
}

fn landed_movie_ids(outcomes: &[ImportOutcome]) -> std::collections::BTreeSet<i64> {
    outcomes
        .iter()
        .filter_map(ImportOutcome::landed_movie_id)
        .collect()
}

// A claimed download no better than the movie's file brings the movie nothing,
// so its grab ends as imported and the download leaves its client, as TV's
// import does with a file its episode already holds.
async fn end_no_better_grab(
    storage: &Storage,
    client: &dyn DownloadClient,
    claimed: &ClaimedGrab,
    candidate: QualityTier,
    external_id: &str,
    now: Timestamp,
) {
    match storage.movie_files().by_movie(claimed.target_id).await {
        Ok(files) => tracing::info!(
            external_id = %external_id,
            grab_id = claimed.record.id,
            movie_id = claimed.target_id,
            release = %cider_common::redact::log_excerpt(&claimed.record.title),
            candidate = candidate.as_str(),
            held = ?settle::held_tiers(&files).map(QualityTier::as_str).collect::<Vec<_>>(),
            "movie import loop ended a grab whose download is no better than the movie's file; the download leaves its client",
        ),
        Err(err) => tracing::warn!(
            external_id = %external_id,
            grab_id = claimed.record.id,
            movie_id = claimed.target_id,
            release = %cider_common::redact::log_excerpt(&claimed.record.title),
            candidate = candidate.as_str(),
            error = %err,
            "movie import loop ended a grab whose download is no better than the movie's file, but could not read the files it holds",
        ),
    }
    acquire::shared::finalize_imported(
        storage,
        LOOP_KIND,
        client,
        external_id,
        claimed.record.media_target,
        now,
        std::future::ready(true),
    )
    .await;
}

// An untargeted download answering `NoMediaFile` or `NoMovieMatch` may be
// another loop's, so only a claimed one retires.
async fn handle_failed_import(
    storage: &Storage,
    client: &dyn DownloadClient,
    claimed: Option<&ClaimedGrab>,
    external_id: &str,
    err: ImportError,
    now: Timestamp,
) {
    match (err, claimed) {
        (
            ImportError::NotAnUpgrade { candidate, .. }
            | ImportError::CutoffSatisfied { candidate, .. },
            Some(claimed),
        ) => {
            end_no_better_grab(storage, client, claimed, candidate, external_id, now).await;
        }
        (err @ ImportError::NoMediaFile { .. }, Some(claimed)) => {
            let content = UnusableContent::NoVideoFile;
            retire_unusable_movie_grab(storage, claimed, content, &err, external_id, now).await;
        }
        (err @ ImportError::ImplausibleForRuntime { .. }, Some(claimed)) => {
            let content = UnusableContent::TooSmallForRuntime;
            retire_unusable_movie_grab(storage, claimed, content, &err, external_id, now).await;
        }
        (err @ ImportError::LengthRefused { refusal, .. }, Some(claimed)) => {
            let content = UnusableContent::Length(refusal);
            retire_unusable_movie_grab(storage, claimed, content, &err, external_id, now).await;
        }
        (err @ (ImportError::NoMediaFile { .. } | ImportError::NoMovieMatch { .. }), _) => {
            tracing::debug!(
                external_id = %external_id,
                error = %err,
                "movie import loop skipped a completed download it does not own",
            );
        }
        (ImportError::MovieNotFound { id }, Some(claimed)) if claimed.target_id == id => {
            // The movie's delete retired this grab in its own transaction.
            tracing::debug!(
                external_id = %external_id,
                grab_id = claimed.record.id,
                movie_id = id,
                "movie import loop skipped a completed download whose movie was deleted",
            );
        }
        (err @ ImportError::GrabEnded { .. }, _) => {
            tracing::debug!(
                external_id = %external_id,
                error = %err,
                "movie import loop skipped a completed download nothing waits for any more",
            );
        }
        (err, _) => {
            tracing::warn!(
                external_id = %external_id,
                error = %err,
                "import loop could not import a completed download",
            );
        }
    }
}

async fn retire_unusable_movie_grab(
    storage: &Storage,
    claimed: &ClaimedGrab,
    content: UnusableContent,
    err: &ImportError,
    external_id: &str,
    now: Timestamp,
) {
    match crate::reconcile::retire_refused_grab(
        storage,
        &claimed.record,
        Refused::Unusable(content),
        now,
    )
    .await
    {
        Ok(()) => {
            tracing::warn!(
                external_id = %external_id,
                grab_id = claimed.record.id,
                movie_id = claimed.target_id,
                release_id = %claimed.record.release_id,
                error = %err,
                "movie import loop retired a grab whose completed download it refused; the release is blocklisted and the reconciler removes the download with its files while failed downloads are removed from the client",
            );
        }
        Err(retire_err) => {
            tracing::warn!(external_id = %external_id, error = %retire_err, "movie import loop could not retire a grab whose download it refused");
        }
    }
}

#[cfg(test)]
mod acceptance_test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_core::{ImdbId, TitledWork};

    use super::release_is_the_movie;
    use crate::acquire::strategy::Candidate;

    const ODYSSEY_IMDB: &str = "tt33764258";

    fn accepts(library_title: &str, library_year: Option<u16>, release_title: &str) -> bool {
        accepts_tagged(library_title, library_year, None, release_title, None)
    }

    fn accepts_tagged(
        library_title: &str,
        library_year: Option<u16>,
        library_imdb: Option<&str>,
        release_title: &str,
        release_imdb: Option<&str>,
    ) -> bool {
        let imdb = |id: &str| ImdbId::try_from(id).expect("valid imdb id");
        let library_imdb = library_imdb.map(imdb);
        let release_imdb = release_imdb.map(imdb);
        let parsed = cider_parser::parse(release_title);
        release_is_the_movie(
            TitledWork {
                title: library_title,
                year: library_year,
            },
            library_imdb.as_ref(),
            Candidate {
                title: release_title,
                parsed: &parsed,
                imdb_id: release_imdb.as_ref(),
            },
        )
    }

    #[test]
    fn the_odyssey_making_of_is_rejected_for_the_odyssey() {
        // The incident release: grabbed three times, imported as a
        // 22-minute stand-in for a 173-minute film.
        assert!(!accepts(
            "The Odyssey",
            Some(2026),
            "The Odyssey The Making Of An Epic (2026) 1080p WEBRip 5.1-LAMA"
        ));
    }

    #[test]
    fn the_feature_itself_is_accepted() {
        assert!(accepts(
            "The Odyssey",
            Some(2026),
            "The Odyssey (2026) 1080p WEBRip 5.1-LAMA"
        ));
        assert!(accepts(
            "The Odyssey",
            Some(2026),
            "The.Odyssey.2026.2160p.WEB-DL.x265-FLUX"
        ));
    }

    #[test]
    fn a_localised_release_is_accepted_for_the_same_film() {
        // The language run sits between the title and the year.
        assert!(accepts(
            "Amelie",
            Some(2001),
            "Amelie.TRUEFRENCH.2001.1080p.BluRay.x264"
        ));
        assert!(accepts(
            "Downfall",
            Some(2004),
            "Downfall.German.DL.2004.1080p.BluRay"
        ));
        assert!(accepts(
            "Parasite",
            Some(2019),
            "Parasite.MULTi.VFF.2019.2160p.UHD.BluRay.x265"
        ));
        assert!(accepts("Roma", Some(2018), "Roma.VOSTFR.2018.1080p.WEB-DL"));
    }

    #[test]
    fn an_aka_release_is_accepted_for_the_film_it_renames() {
        assert!(accepts(
            "The Wages of Fear",
            Some(1953),
            "The.Wages.of.Fear.AKA.Le.Salaire.de.la.Peur.1953.1080p.BluRay.x264"
        ));
    }

    #[test]
    fn a_title_owning_a_marker_word_is_accepted() {
        assert!(accepts(
            "The Interview",
            Some(2014),
            "The.Interview.2014.1080p.BluRay.x264-SPARKS"
        ));
    }

    #[test]
    fn an_edition_release_is_still_accepted() {
        // The extra-token rule must not cost a legitimate acquisition.
        assert!(accepts(
            "The Lord of the Rings: The Fellowship of the Ring",
            Some(2001),
            "The.Lord.of.the.Rings.The.Fellowship.of.the.Ring.Extended.Edition.2001.1080p.BluRay.x264-GROUP"
        ));
        assert!(accepts(
            "Blade Runner",
            Some(1982),
            "Blade Runner The Final Cut 1982 1080p BluRay"
        ));
    }

    #[test]
    fn a_promo_marker_is_rejected_even_without_extra_title_tokens() {
        // `title_of` cuts at the year, so the marker sits outside the parsed
        // title — the marker set is what catches this one.
        assert!(!accepts(
            "Moana 2",
            Some(2026),
            "Moana 2 Official Trailer 2026 1080p WEB"
        ));
    }

    #[test]
    fn an_article_before_the_library_title_is_still_the_same_film() {
        // A library row titled `Odyssey` must still accept the scene form that
        // spells the article, which the positional rule alone rejected.
        assert!(accepts(
            "Odyssey",
            Some(2026),
            "The.Odyssey.2026.1080p.BluRay.x264"
        ));
    }

    #[test]
    fn an_aka_release_naming_a_sequel_is_rejected() {
        assert!(!accepts(
            "The Godfather",
            Some(1972),
            "The.Godfather.AKA.The.Godfather.Part.II.1972.1080p.BluRay"
        ));
    }

    #[test]
    fn a_film_that_merely_contains_the_library_title_is_rejected() {
        // Position is the rule: `greek`, `italian` and `russian` are all
        // legitimate trailing language tags, so a position-blind check read every
        // one of these as the tracked film.
        assert!(!accepts(
            "Wedding",
            Some(2004),
            "My.Big.Fat.Greek.Wedding.2002.1080p.BluRay"
        ));
        assert!(!accepts(
            "Job",
            Some(1969),
            "The.Italian.Job.2003.1080p.BluRay"
        ));
        assert!(!accepts(
            "Doll",
            Some(2019),
            "Russian.Doll.2019.1080p.WEB-DL"
        ));
    }

    #[test]
    fn an_uncorroborated_aka_release_is_rejected() {
        // Nothing in the words checks an `AKA` claim, so a sequel wears its
        // shape; the year is the independent evidence and there is none here.
        assert!(!accepts(
            "Alien",
            Some(1979),
            "Alien.AKA.Aliens.1080p.BluRay"
        ));
        assert!(!accepts(
            "The Godfather",
            Some(1972),
            "The.Godfather.AKA.The.Godfather.Part.II.1974.1080p.BluRay"
        ));
    }

    #[test]
    fn a_corroborated_aka_release_is_accepted() {
        assert!(accepts(
            "The Handmaiden",
            Some(2016),
            "The.Handmaiden.AKA.Ah-ga-ssi.2016.1080p.BluRay.x264"
        ));
    }

    #[test]
    fn an_unplaceable_title_is_accepted_rather_than_guessed_at() {
        // A localised or alternate title shares no contiguous run with the
        // library title; rejecting it would stop a legitimate acquisition.
        assert!(accepts(
            "The Odyssey",
            Some(2026),
            "Odyssee (2026) 1080p WEB-DL"
        ));
    }

    #[test]
    fn the_namesakes_that_disclaim_the_odyssey_are_rejected() {
        // The disclaimer sits after the year, where no other rule looks.
        for namesake in [
            "The Odyssey 2026 (NOT The Chris Nolan FILM) 1080p WEB-DL HEVC x265 5.1 BONE",
            "The Odyssey 2026 NOT The Chris Nolan FILM 1080p WEB-DL HEVC x265 5 1-BONE",
            "The.Odyssey.2026.720p.TUBI.WEB-DL.AAC2.0-NOtLAN (NOT The Chris Nolan FILM)",
            "the.odyssey.2026.not.the.nolan.film.1080p.web-dl",
        ] {
            assert!(
                !accepts("The Odyssey", Some(2026), namesake),
                "{namesake} disclaims the film past its year, so it is rejected",
            );
        }
    }

    #[test]
    fn a_release_the_indexer_tags_as_another_film_is_rejected() {
        // The Pirate Bay tagged grab 310's upload tt40188305. Its name, stripped
        // of the disclaimer, is a perfect match; the id is what says otherwise.
        assert!(
            !accepts_tagged(
                "The Odyssey",
                Some(2026),
                Some(ODYSSEY_IMDB),
                "The.Odyssey.2026.720p.TUBI.WEB-DL.AAC2.0-NOtLAN",
                Some("tt40188305"),
            ),
            "a release tagged as another film is rejected despite its name",
        );
    }

    #[test]
    fn a_matching_imdb_id_never_rescues_a_wrong_name() {
        // Acceptance is never widened: the id can only reject.
        assert!(
            !accepts_tagged(
                "The Odyssey",
                Some(2026),
                Some(ODYSSEY_IMDB),
                "The Odyssey The Making Of An Epic (2026) 1080p WEBRip 5.1-LAMA",
                Some(ODYSSEY_IMDB),
            ),
            "a making-of tagged with the film's own id is still a making-of",
        );
        assert!(
            !accepts_tagged(
                "The Odyssey",
                Some(2026),
                Some(ODYSSEY_IMDB),
                "The Odyssey 2026 NOT The Chris Nolan FILM 1080p WEB-DL",
                Some(ODYSSEY_IMDB),
            ),
            "a disclaimer tagged with the film's own id is still a disclaimer",
        );
    }

    #[test]
    fn a_matching_or_missing_imdb_id_leaves_the_name_rule_in_charge() {
        let feature = "The.Odyssey.2026.1080p.WEB-DL.x264-GROUP";
        for (library, release) in [
            (Some(ODYSSEY_IMDB), Some(ODYSSEY_IMDB)),
            (Some("tt0133093"), Some("tt133093")),
            (Some(ODYSSEY_IMDB), None),
            (None, Some("tt40188305")),
            (None, None),
        ] {
            assert!(
                accepts_tagged("The Odyssey", Some(2026), library, feature, release),
                "{library:?} / {release:?} is no mismatch, so the feature is accepted",
            );
        }
    }

    #[test]
    fn not_in_the_title_before_the_year_is_the_film_itself() {
        assert!(
            accepts(
                "Not Another Teen Movie",
                Some(2001),
                "Not.Another.Teen.Movie.2001.1080p.BluRay.x264-GROUP"
            ),
            "a title that opens with not is the film, not a disclaimer",
        );
    }

    #[test]
    fn a_scene_group_spelling_not_is_no_disclaimer() {
        // Glued on by a hyphen, the group is one token that merely contains the
        // letters, even when it spells the word outright.
        for release in [
            "The.Odyssey.2026.720p.TUBI.WEB-DL.AAC2.0-NOtLAN",
            "The.Odyssey.2026.1080p.WEB-DL.x264-NOT",
        ] {
            assert!(
                accepts("The Odyssey", Some(2026), release),
                "{release} ends in a group, not a disclaimer, so it is accepted",
            );
        }
    }

    #[test]
    fn a_not_rated_cut_is_no_disclaimer() {
        assert!(
            accepts(
                "Hostel",
                Some(2005),
                "Hostel.2005.NOT.RATED.1080p.BluRay.x264-GROUP"
            ),
            "a NOT RATED cut is the film, not a disclaimer",
        );
    }

    #[test]
    fn not_in_the_film_title_after_a_front_loaded_year_is_the_film_itself() {
        assert!(
            accepts(
                "Do Not Disturb",
                Some(2023),
                "2023.Do.Not.Disturb.1080p.WEB-DL.x264-GROUP"
            ),
            "a not inside the film's own title is the title, not a disclaimer",
        );
        assert!(
            !accepts(
                "Do Not Disturb",
                Some(2023),
                "Do.Not.Disturb.2023.NOT.The.Other.Film.1080p.WEB-DL.x264-GROUP"
            ),
            "a not past the film's own title still disclaims the film",
        );
    }
}

#[cfg(test)]
mod search_loop_test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::os::unix::fs::MetadataExt as _;

    use jiff::SignedDuration;
    use jiff::Timestamp;
    use jiff::fmt::rfc2822;
    use jiff::tz::TimeZone;

    // The import pipeline gates a candidate on whether it could hold the movie's known runtime at a plausible bitrate.
    const FIXTURE_MEDIA_BYTES: u64 = 700 * 1024 * 1024;

    fn stage_feature_sized_media(path: &std::path::Path) {
        let file = std::fs::File::create(path).expect("create media fixture");
        file.set_len(FIXTURE_MEDIA_BYTES)
            .expect("size media fixture");
    }

    use std::fs::OpenOptions;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use cider_api::SearchMissingSummary;
    use cider_common::base_url::BaseUrl;
    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{
        GrabStatus, GrabTargetKind, ImdbId, Language, LanguageCode, LeafWant, MediaType,
        MovieHistoryKind, ProfileLanguage, QualityProfile, QualityTier, TmdbId, TrackerKind,
    };
    use cider_download::{
        CIDER_CATEGORY, DownloadClientAuthKind, DownloadClientKind, DownloadHandle, ReleaseUrl,
    };
    use cider_events::{BusConfig, EventBus};
    use cider_import::{AddMovie, ImportError, SearchResult};
    use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
    use cider_search::AdapterCache;
    use cider_search::ReleaseSearchView;
    use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
    use cider_storage::{
        BlocklistKind, ConsecutiveFailures, GrabTarget, GrabbedBy, MovieFilter, NewDownloadClient,
        NewGrab, NewMovie, NewMovieFile, Storage,
    };
    use cider_test_support::FakeDownloadClient;
    use cider_test_support::file_grab_link::{FileTable, file_grab_links, forget_file_row};
    use cider_test_support::media_files::LengthAnswer::{self, Stated};
    use cider_test_support::mocks::{
        self, EMPTY_FEED, FeedItem, NzbgetEdit, QBIT_INFO_HASH, SabnzbdDelete,
        failing_newznab_mock, feed, mount_search, nzbget_capture, nzbget_client_row, nzbget_edits,
        nzbget_mock_serving, plex_mock, plex_refreshed_section_paths, sabnzbd_capture,
        sabnzbd_client_row, sabnzbd_deletes, sabnzbd_mock_serving, torznab_item, tv_newznab_mock,
    };
    use tempfile::TempDir;
    use url::Url;
    use wiremock::matchers;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{MovieCollaborators, movie_search_once, movie_want};
    use crate::acquire::engine::due_for_recheck;
    use crate::acquire::shared::test::{
        ALWAYS_BLOCKED_CLIENT_URL, Held, SOULSEEK_URL, held_response, qbit_adds, recorded_clients,
        seed_client,
    };
    use crate::acquire::strategy::TickMetrics;
    use crate::acquire::test_support::{dialling_cache, no_throttle};
    use crate::acquire::{ClientList, ClientRouter as _, StoredClients};
    use crate::reconcile::dead_post::{self, DeadPosts};

    // A feature-sized Matroska file whose header states a 100-minute length, so
    // two of them are the same content to an upgrade.
    fn stage_feature_sized_video(path: &Path) {
        let header =
            cider_test_support::media_files::mkv(Duration::from_mins(100)).expect("an mkv header");
        std::fs::write(path, header).expect("write media fixture");
        OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|file| file.set_len(FIXTURE_MEDIA_BYTES))
            .expect("size media fixture");
    }

    const QBIT_RELEASE: &str = "Test.Movie.2024.1080p.WEB-DL";

    #[derive(Debug, PartialEq, Eq)]
    struct MovieTake {
        grabbed: usize,
        adds: usize,
    }

    struct StoredMovieImport {
        storage: Storage,
        downloaded: PathBuf,
        // The inode of the job's file before the import, which a hardlinked landing keeps once the download's name is gone.
        downloaded_inode: u64,
        landed: PathBuf,
        _dirs: (TempDir, TempDir, TempDir),
    }

    impl StoredMovieImport {
        fn landed_as_a_hard_link(&self) -> bool {
            std::fs::metadata(&self.landed)
                .is_ok_and(|landed| landed.ino() == self.downloaded_inode)
        }
    }

    async fn seed_movie(storage: &Storage) -> i64 {
        seed_movie_with_imdb(storage, None).await
    }

    async fn seed_movie_with_imdb(storage: &Storage, imdb_id: Option<ImdbId>) -> i64 {
        seed_movie_in(storage, imdb_id, ProfileLanguage::Any, None).await
    }

    async fn seed_movie_in(
        storage: &Storage,
        imdb_id: Option<ImdbId>,
        language: ProfileLanguage,
        original_language: Option<LanguageCode>,
    ) -> i64 {
        let placement = Placement::seed(
            storage,
            "/data/movies",
            QualityProfile {
                language,
                ..test_util::quality_profile(
                    "Test",
                    MediaType::Movies,
                    &[QualityTier::WebDl1080p],
                    QualityTier::WebDl1080p,
                )
            },
        )
        .await;
        let movie = storage
            .movies()
            .create(&NewMovie {
                imdb_id,
                original_language,
                year: Some(2024),
                runtime_minutes: Some(128),
                digital_release_at: Some(at(1_000)),
                added_at: at(2_000),
                ..test_util::new_movie(533_535, "Deadpool & Wolverine", placement)
            })
            .await
            .expect("create movie");
        movie.id
    }

    fn quiet_collaborators(storage: &Storage) -> Arc<MovieCollaborators> {
        let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let metadata =
            TmdbProvider::create(TmdbConfig::new("test-key".to_owned()).expect("config"))
                .expect("provider");
        Arc::new(MovieCollaborators::from_parts(
            storage.clone(),
            metadata,
            Arc::new(bus),
            dialling_cache(),
        ))
    }

    #[tokio::test]
    async fn a_movie_search_outcome_is_recorded_on_the_movie() {
        use cider_storage::{ActivitySubject, TargetSearchOutcome};

        use crate::acquire::strategy::MediaAcquisition as _;

        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let collaborators = quiet_collaborators(&storage);
        let strategy = super::MovieAcquisition::new(&collaborators);
        let movie = strategy
            .scopes(at(10_000))
            .await
            .expect("the monitored movies list")
            .into_iter()
            .find(|movie| movie.id == movie_id)
            .expect("the seeded movie is monitored");
        let outcome = TargetSearchOutcome::Grabbed {
            candidates: 3,
            release_title: "Test.Movie.2020.1080p.WEB-DL".to_owned(),
        };

        let sub = super::MovieSub {
            movie,
            owes_retry: false,
            want: super::MovieWant::File,
        };

        strategy
            .record_search_outcome(&sub, &outcome.clone().into(), at(10_000))
            .await
            .expect("the outcome is recorded");

        let stored = storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Movie(movie_id)])
            .await
            .expect("the outcome reads back")
            .expect("the movie has an outcome");
        assert_eq!(
            (ActivitySubject::Movie(movie_id), at(10_000), outcome),
            (stored.subject, stored.at, stored.outcome),
            "the outcome is stored on the searched movie",
        );
        storage.close().await;
    }

    async fn seed_indexer(storage: &Storage, server: &MockServer) {
        seed_named_indexer(storage, "primary", server).await;
    }

    async fn seed_named_indexer(storage: &Storage, name: &str, server: &MockServer) {
        storage
            .indexers()
            .create(&test_util::new_indexer(
                name,
                TrackerKind::Torznab,
                &format!("{}/api", server.uri()),
                &[2040],
            ))
            .await
            .expect("indexer");
    }

    // A movie wanted for over 30 days is searched daily: five hours after a
    // search that found nothing it is not due, while the 4 h re-search interval
    // has passed.
    #[tokio::test]
    async fn a_movie_missing_for_over_thirty_days_is_not_searched_again_within_a_day() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_movie(&storage).await;
        let indexer = tv_newznab_mock(
            "Deadpool Wolverine bootleg no quality tokens",
            "magnet:?xt=urn:btih:dpwbootlegdeadbeefcafef00dba5eba11feedfa",
        )
        .await;
        seed_indexer(&storage, &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let day = 86_400;
        let four_hours = SignedDuration::from_hours(4);

        let first = movie_search_once(&collaborators, four_hours, || at(40 * day)).await;
        let second =
            movie_search_once(&collaborators, four_hours, || at(40 * day + 5 * 3_600)).await;

        assert_eq!(
            (1, 0),
            (first.considered, second.considered),
            "a movie missing since day 0 is searched on day 40, then not again five hours on",
        );
        storage.close().await;
    }

    const HD_COPY: &str = "Test.Movie.2024.1080p.WEB-DL.x264-GRP";
    const HD_720_COPY: &str = "Test.Movie.2024.720p.WEB-DL.x264-GRP";
    const UHD_COPY: &str = "Test.Movie.2024.2160p.WEB-DL.x265-GRP";
    const UHD_OTHER_COPY: &str = "Test.Movie.2024.2160p.WEB-DL.DDP5.1.x265-OTHER";

    // A torrent indexer offering each `(title, seeders)`, a 4K-sized copy on a
    // magnet of its own.
    async fn indexer_offering(storage: &Storage, releases: &[(&str, u32)]) -> MockServer {
        let links: Vec<String> = (0..releases.len())
            .map(|index| format!("magnet:?xt=urn:btih:testmovie{index}"))
            .collect();
        let items: Vec<FeedItem<'_>> = releases
            .iter()
            .zip(&links)
            .map(|((title, seeders), link)| FeedItem {
                length: 20_000_000_000,
                seeders: Some(*seeders),
                ..torznab_item(title, link, 2040)
            })
            .collect();
        let server = MockServer::start().await;
        mount_search(&server, None, &feed(&items), None).await;
        seed_indexer(storage, &server).await;
        server
    }

    // A qBittorrent taking a grab of `torrent`.
    async fn qbit_taking(storage: &Storage, torrent: &str) -> MockServer {
        let qbit = cider_test_support::mocks::qbittorrent_mock("cider", torrent, "/dl").await;
        seed_client(storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        qbit
    }

    async fn open_grab_titles(storage: &Storage) -> Vec<(String, Option<GrabTarget>)> {
        storage
            .grab_history()
            .list()
            .await
            .expect("grab history")
            .into_iter()
            .filter(|grab| grab.status == GrabStatus::Grabbed)
            .map(|grab| (grab.title, grab.media_target))
            .collect()
    }

    #[tokio::test]
    async fn a_held_movie_below_its_cutoff_grabs_a_copy_its_profile_ranks_higher() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
        let _indexer = indexer_offering(&storage, &[(HD_COPY, 80), (UHD_COPY, 80)]).await;
        let _qbit = qbit_taking(&storage, UHD_COPY).await;

        let metrics =
            movie_search_once(&quiet_collaborators(&storage), no_throttle(), || at(10_000)).await;

        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    grabbed: 1,
                    ..TickMetrics::default()
                },
                vec![(UHD_COPY.to_owned(), Some(movie_target(movie_id)))],
            ),
            (metrics, open_grab_titles(&storage).await),
            "a movie holding a Blu-ray 1080p under a 4K-cutoff profile grabs the 2160p copy, \
             not the 1080p web copy ranked below its file",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_held_movie_whose_releases_rank_no_higher_records_every_release_refused() {
        use cider_storage::{ActivitySubject, TargetSearchOutcome};

        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
        let _indexer = indexer_offering(&storage, &[(HD_COPY, 80), (HD_720_COPY, 80)]).await;
        let _qbit = qbit_taking(&storage, UHD_COPY).await;

        let metrics =
            movie_search_once(&quiet_collaborators(&storage), no_throttle(), || at(10_000)).await;

        let outcome = storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Movie(movie_id)])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome);
        assert_eq!(
            (
                (1, 0),
                Some(TargetSearchOutcome::AllRefused { candidates: 2 })
            ),
            ((metrics.considered, metrics.grabbed), outcome),
            "a search offering only copies ranked no higher than the held file grabs nothing \
             and records every release refused",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn no_better_copy_is_sought_of_a_movie_held_to_a_file_that_gives_no_length() {
        let unstated = LengthAnswer::Unstated;
        for (runtime, length, sought) in [
            (None, unstated, false),
            (None, LengthAnswer::Panics, false),
            (None, LengthAnswer::Fails, false),
            (None, TWO_HOURS, true),
            (Some(120), unstated, true),
            (Some(120), LengthAnswer::Fails, true),
        ] {
            let lib = TempDir::new().expect("library dir");
            let TestStorage { storage, dir: _db } = storage().await;
            let root_path = lib.path().to_string_lossy();
            let tiers = [QualityTier::WebDl1080p, QualityTier::WebDl720p];
            let movie_id = seed_movie_wanting(&storage, &root_path, &tiers, runtime).await;
            let held = hold_file(&storage, lib.path(), movie_id, QualityTier::WebDl720p).await;
            std::fs::write(held, length.file_end()).expect("write the held file");
            let indexer = indexer_offering(&storage, &[(HD_COPY, 80)]).await;
            let _qbit = qbit_taking(&storage, HD_COPY).await;

            let by_hand = search_missing_now(&storage, movie_id).await;
            let searches = indexer
                .received_requests()
                .await
                .expect("the mock records its requests")
                .len();

            assert_eq!(
                (u32::from(sought), sought),
                (by_hand.grabbed, 0 < searches),
                "{runtime:?}, {length:?}",
            );
            if !sought {
                let tick =
                    movie_search_once(&quiet_collaborators(&storage), no_throttle(), || at(20_000))
                        .await;
                assert_eq!((0, 0), (tick.considered, tick.grabbed), "{length:?}");
                assert_eq!(
                    None,
                    storage
                        .movies()
                        .by_id(movie_id)
                        .await
                        .expect("the movie reads")
                        .expect("the movie")
                        .movie
                        .last_search_at,
                    "{length:?}: nothing is stamped as searched",
                );
            }
            storage.close().await;
        }
    }

    #[tokio::test]
    async fn a_movie_held_in_a_container_that_states_no_length_is_neither_asked_nor_searched() {
        for (extension, runtime, sought, asked) in [
            ("avi", None, 0, false),
            ("mkv", None, 0, true),
            ("avi", Some(120), 1, false),
        ] {
            let lib = TempDir::new().expect("library dir");
            let TestStorage { storage, dir: _db } = storage().await;
            let root_path = lib.path().to_string_lossy();
            let tiers = [QualityTier::WebDl1080p, QualityTier::WebDl720p];
            let movie_id = seed_movie_wanting(&storage, &root_path, &tiers, runtime).await;
            let tier = QualityTier::WebDl720p;
            let held = hold_file_as(&storage, lib.path(), movie_id, tier, extension).await;
            std::fs::write(&held, LengthAnswer::Fails.file_end()).expect("write the held file");
            let _indexer = indexer_offering(&storage, &[(HD_COPY, 80)]).await;
            let _qbit = qbit_taking(&storage, HD_COPY).await;

            let tick =
                movie_search_once(&quiet_collaborators(&storage), no_throttle(), || at(10_000))
                    .await;

            assert_eq!(
                (sought, sought, asked),
                (tick.considered, tick.grabbed, 0 < times_asked(&held)),
                "{extension}, {runtime:?}",
            );
            storage.close().await;
        }
    }

    // One turn over two held movies, whose files answer `held` in the order they
    // are walked, and a missing one, every one of them on the indexer.
    #[derive(Debug, PartialEq, Eq)]
    struct HeldTurn {
        grabbed: usize,
        // Whether each movie was stamped as searched, the missing one last.
        stamped: Vec<bool>,
        warnings: usize,
    }

    async fn turn_over_held(held: [LengthAnswer; 2]) -> HeldTurn {
        const TITLES: [(u32, &str); 3] = [
            (601, "First Held"),
            (602, "Second Held"),
            (603, "Test Movie"),
        ];
        let capture = crate::acquire::shared::test::capture();
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let tiers = [QualityTier::WebDl1080p, QualityTier::WebDl720p];
        let placement = Placement::seed(
            &storage,
            &lib.path().to_string_lossy(),
            test_util::quality_profile("Test", MediaType::Movies, &tiers, tiers[0]),
        )
        .await;
        let mut movies = Vec::new();
        for (tmdb, title) in TITLES {
            let movie = NewMovie {
                year: Some(2024),
                digital_release_at: Some(at(1_000)),
                ..test_util::new_movie(tmdb, title, placement)
            };
            movies.push(storage.movies().create(&movie).await.expect("a movie").id);
        }
        let mut files = Vec::new();
        for (index, answer) in held.into_iter().enumerate() {
            let folder = lib.path().join(index.to_string());
            let file = hold_file(&storage, &folder, movies[index], tiers[1]).await;
            std::fs::write(&file, answer.file_end()).expect("write the held file");
            files.push(file);
        }
        let copies = TITLES.map(|(_tmdb, title)| {
            format!("{}.2024.1080p.WEB-DL.x264-GRP", title.replace(' ', "."))
        });
        let offers: Vec<(&str, u32)> = copies.iter().map(|copy| (copy.as_str(), 80)).collect();
        let _indexer = indexer_offering(&storage, &offers).await;
        let _qbit = qbit_taking(&storage, HD_COPY).await;
        let collaborators = quiet_collaborators(&storage);
        let turn = movie_search_once(&collaborators, no_throttle(), || at(10_000));

        let tick = if held.contains(&LengthAnswer::Hangs) {
            cider_test_support::past_a_hang(turn, &files, Duration::from_secs(31)).await
        } else {
            turn.await
        };

        let mut stamped = Vec::new();
        for movie_id in &movies {
            let tracked = storage.movies().by_id(*movie_id).await.expect("a read");
            stamped.push(tracked.expect("the movie").movie.last_search_at.is_some());
        }
        storage.close().await;
        let library = lib.path().display().to_string();
        HeldTurn {
            grabbed: tick.grabbed,
            stamped,
            warnings: capture
                .text()
                .lines()
                .filter(|line| line.contains("WARN") && line.contains(&library))
                .count(),
        }
    }

    #[tokio::test]
    async fn a_held_movie_cider_could_not_ask_at_once_is_put_off_alone() {
        assert_eq!(
            HeldTurn {
                grabbed: 2,
                stamped: vec![false, true, true],
                warnings: 1,
            },
            turn_over_held([LengthAnswer::Fails, TWO_HOURS]).await,
        );
    }

    #[tokio::test]
    async fn a_held_movie_that_never_answers_ends_the_asking_of_its_turn() {
        assert_eq!(
            HeldTurn {
                grabbed: 1,
                stamped: vec![false, false, true],
                warnings: 1,
            },
            turn_over_held([LengthAnswer::Hangs, TWO_HOURS]).await,
            "the other held movie is put off unasked, and the missing one is searched",
        );
    }

    #[tokio::test]
    async fn a_better_copy_is_sought_of_a_movie_whose_file_is_gone_from_the_disk() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let root_path = lib.path().to_string_lossy();
        let tiers = [QualityTier::WebDl1080p, QualityTier::WebDl720p];
        let movie_id = seed_movie_wanting(&storage, &root_path, &tiers, None).await;
        let held = hold_file(&storage, lib.path(), movie_id, QualityTier::WebDl720p).await;
        std::fs::remove_file(held).expect("the held file goes");
        let _indexer = indexer_offering(&storage, &[(HD_COPY, 80)]).await;
        let _qbit = qbit_taking(&storage, HD_COPY).await;

        let tick =
            movie_search_once(&quiet_collaborators(&storage), no_throttle(), || at(10_000)).await;

        assert_eq!((1, 1), (tick.considered, tick.grabbed));
        storage.close().await;
    }

    // How often the stand-in was asked for the length of a file it cannot read.
    fn times_asked(file: &Path) -> usize {
        std::fs::read_to_string(format!("{}.asked", file.display()))
            .map_or(0, |asked| asked.lines().count())
    }

    #[tokio::test]
    async fn the_better_copy_search_never_grabs_a_release_the_movie_was_grabbed_with_before() {
        use cider_api::MovieLibrary as _;

        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
        // The copy grabbed before ranks first on its seeders.
        let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80), (UHD_OTHER_COPY, 5)]).await;
        let _qbit = qbit_taking(&storage, UHD_OTHER_COPY).await;
        let collaborators = quiet_collaborators(&storage);
        let grabbed_before = collaborators
            .search(movie_id, at(9_000))
            .await
            .expect("the picker lists the copies")
            .releases
            .into_iter()
            .find(|release| release.title == UHD_COPY)
            .expect("the picker lists the copy grabbed before")
            .release_id;
        storage
            .grab_history()
            .insert(&NewGrab {
                status: GrabStatus::Failed,
                media_target: Some(movie_target(movie_id)),
                ..test_util::new_grab(&grabbed_before, UHD_COPY, 5_000)
            })
            .await
            .expect("the grab that failed");

        let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

        assert_eq!(
            (
                1,
                vec![(UHD_OTHER_COPY.to_owned(), Some(movie_target(movie_id)))]
            ),
            (metrics.grabbed, open_grab_titles(&storage).await),
            "the search passes over the release the movie was grabbed with before and takes \
             the other 2160p copy",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_held_movie_below_its_cutoff_is_searched_again_after_a_day_not_four_hours() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
        let _indexer = indexer_offering(&storage, &[(HD_COPY, 80)]).await;
        let collaborators = quiet_collaborators(&storage);
        let four_hours = SignedDuration::from_hours(4);
        let hour = 3_600;

        let mut considered = Vec::new();
        for second in [10_000, 10_000 + 5 * hour, 10_000 + 24 * hour] {
            let tick = movie_search_once(&collaborators, four_hours, || at(second)).await;
            considered.push(tick.considered);
        }

        assert_eq!(
            vec![1, 0, 1],
            considered,
            "a movie sought for a better copy is searched at once, then not five hours on, \
             then a day after its search",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_held_file_of_a_tier_the_profile_does_not_rank_is_never_searched_for_a_better_copy() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        hold_file(&storage, lib.path(), movie_id, QualityTier::Unknown).await;
        let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80)]).await;
        let _qbit = qbit_taking(&storage, UHD_COPY).await;

        let metrics =
            movie_search_once(&quiet_collaborators(&storage), no_throttle(), || at(10_000)).await;

        assert_eq!(
            (0, Vec::new()),
            (metrics.considered, open_grab_titles(&storage).await),
            "a held file whose quality the profile cannot place is not searched for a better copy",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_dead_post_on_a_better_copy_grab_waits_for_the_movie_s_daily_turn() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
        let _indexer = indexer_offering(&storage, &[(HD_COPY, 80)]).await;
        let posts = DeadPosts::serve(&storage).await;
        let collaborators = quiet_collaborators(&storage);
        let started = Timestamp::now();
        let minutes = |count| started + SignedDuration::from_mins(count);
        storage
            .movies()
            .mark_searched(movie_id, minutes(-1))
            .await
            .expect("stamp the search that grabbed the dead post");

        posts.retire(&storage, 0, movie_target(movie_id), &[]).await;
        let four_hours = SignedDuration::from_hours(4);
        let at_once = movie_search_once(&collaborators, four_hours, || minutes(5)).await;
        let next_day = movie_search_once(&collaborators, four_hours, || minutes(24 * 60 + 5)).await;

        assert_eq!(
            (0, 1),
            (at_once.considered, next_day.considered),
            "a dead post on a better copy's grab owes no search at once; the movie is searched \
             on its next daily turn",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_loop_takes_missing_movies_before_better_copy_ones() {
        use crate::acquire::strategy::MediaAcquisition as _;

        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let held = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        hold_file(&storage, lib.path(), held, QualityTier::BluRay1080p).await;
        let missing = seed_movie(&storage).await;
        let collaborators = quiet_collaborators(&storage);

        let walk: Vec<i64> = super::MovieAcquisition::new(&collaborators)
            .scopes(at(10_000))
            .await
            .expect("the monitored movies")
            .into_iter()
            .map(|movie| movie.id)
            .collect();

        assert_eq!(
            vec![missing, held],
            walk,
            "the missing movie is walked before the one sought for a better copy, though both \
             were never searched and the held one was added first",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn search_missing_grabs_a_better_copy_of_a_held_movie_at_once() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
        let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80)]).await;
        let _qbit = qbit_taking(&storage, UHD_COPY).await;

        let summary = search_missing_now(&storage, movie_id).await;

        assert_eq!(
            (
                (1, 1),
                vec![(UHD_COPY.to_owned(), Some(movie_target(movie_id)))]
            ),
            (
                (summary.considered, summary.grabbed),
                open_grab_titles(&storage).await
            ),
            "Search missing on a held movie below its cutoff grabs the copy its profile ranks \
             higher",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn search_missing_of_a_held_movie_leaves_its_daily_turn() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
        let _indexer = indexer_offering(&storage, &[(HD_COPY, 80)]).await;
        let an_hour_before = at(10_000 - 3_600);
        storage
            .movies()
            .mark_searched(movie_id, an_hour_before)
            .await
            .expect("stamp the loop's search");

        let summary = search_missing_now(&storage, movie_id).await;

        let stamp = storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("the movie reads")
            .expect("the movie exists")
            .movie
            .last_search_at;
        assert_eq!(
            (1, Some(an_hour_before)),
            (summary.considered, stamp),
            "a held movie the loop searched an hour ago is searched again on demand, and its \
             next daily search stays where the loop put it",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn search_missing_of_a_held_movie_never_grabs_a_release_it_was_grabbed_with_before() {
        use cider_storage::{ActivitySubject, TargetSearchOutcome};

        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
        let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80)]).await;
        let _qbit = qbit_taking(&storage, UHD_COPY).await;
        let first = search_missing_now(&storage, movie_id).await;
        let grab = storage
            .grab_history()
            .list()
            .await
            .expect("grab history")
            .into_iter()
            .next()
            .expect("the first search grabbed the copy");
        storage
            .grab_history()
            .fail_by_id(grab.id, "the copy is damaged", 10_500)
            .await
            .expect("the grab fails");

        let second = search_missing_now(&storage, movie_id).await;

        let outcome = storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Movie(movie_id)])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome);
        assert_eq!(
            (
                1,
                0,
                Some(TargetSearchOutcome::AllJudged { candidates: 1 }),
                Vec::new()
            ),
            (
                first.grabbed,
                second.grabbed,
                outcome,
                open_grab_titles(&storage).await
            ),
            "a better copy whose grab failed is not fetched a second time for that movie",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn search_missing_leaves_a_movie_at_its_cutoff_alone() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        hold_file(&storage, lib.path(), movie_id, QualityTier::WebDl2160p).await;
        let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80)]).await;
        let _qbit = qbit_taking(&storage, UHD_COPY).await;

        let summary = search_missing_now(&storage, movie_id).await;

        assert_eq!(
            ((0, 0), Vec::new()),
            (
                (summary.considered, summary.grabbed),
                open_grab_titles(&storage).await
            ),
            "a movie holding its profile's best wanted copy has nothing to search",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_picker_lists_copies_ranked_below_the_held_file() {
        use cider_api::MovieLibrary as _;

        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
        let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80), (HD_720_COPY, 80)]).await;

        let listed: Vec<String> = quiet_collaborators(&storage)
            .search(movie_id, at(10_000))
            .await
            .expect("the picker's search")
            .releases
            .into_iter()
            .map(|release| release.title)
            .collect();

        assert_eq!(
            vec![UHD_COPY.to_owned(), HD_720_COPY.to_owned()],
            listed,
            "the operator's list holds every copy of the movie, one ranked below its file too",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_release_list_grab_is_recorded_as_picked_and_a_loop_grab_is_not() {
        use cider_api::MovieLibrary as _;

        let mut chosen = Vec::new();
        for picked in [true, false] {
            let TestStorage { storage, dir: _db } = storage().await;
            let movie_id = seed_four_k_movie(&storage, "/data/movies").await;
            let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80)]).await;
            let _qbit = qbit_taking(&storage, UHD_COPY).await;
            let collaborators = quiet_collaborators(&storage);

            if picked {
                let listed = collaborators
                    .search(movie_id, at(10_000))
                    .await
                    .expect("the picker's search")
                    .releases;
                collaborators
                    .grab(
                        movie_id,
                        &super::to_search_result(listed.first().expect("the copy is listed")),
                        at(10_000),
                    )
                    .await
                    .expect("the pick is grabbed");
            } else {
                movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;
            }

            chosen.extend(
                storage
                    .grab_history()
                    .list()
                    .await
                    .expect("grab history")
                    .into_iter()
                    .map(|grab| grab.by),
            );
            storage.close().await;
        }

        assert_eq!(
            vec![GrabbedBy::Operator { episode_id: None }, GrabbedBy::Cider],
            chosen,
            "a pick from the movie's release list is the operator's, a grab of the loop is not",
        );
    }

    async fn search_missing_now(storage: &Storage, movie_id: i64) -> SearchMissingSummary {
        use cider_api::MovieLibrary as _;

        quiet_collaborators(storage)
            .search_missing(movie_id, at(10_000))
            .await
            .expect("search-missing")
            .expect("the movie exists")
    }

    async fn next_search_of_movie(storage: &Storage, id: i64) -> Timestamp {
        let axum::Json(status) = cider_api::acquisition_routes::movie::movie_acquisition(
            axum::extract::State(storage.clone()),
            axum::extract::State(cider_api::EventHub::new()),
            axum::extract::Path(id),
        )
        .await
        .expect("the acquisition status answers");
        status
            .next_search_at
            .expect("a missing movie has a next search")
            .parse()
            .expect("the next search is a timestamp")
    }

    #[tokio::test]
    async fn a_movie_whose_usenet_post_is_dead_is_searched_again_at_the_next_tick() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_movie(&storage).await;
        let indexer = tv_newznab_mock(
            "Deadpool Wolverine bootleg no quality tokens",
            "magnet:?xt=urn:btih:dpwbootlegdeadbeefcafef00dba5eba11feedfa",
        )
        .await;
        seed_indexer(&storage, &indexer).await;
        let posts = DeadPosts::serve(&storage).await;
        let collaborators = quiet_collaborators(&storage);
        let started = Timestamp::now();
        let minutes = |count| started + SignedDuration::from_mins(count);
        storage
            .movies()
            .mark_searched(id, minutes(-1))
            .await
            .expect("stamp the search that grabbed the dead post");

        posts.retire(&storage, 0, movie_target(id), &[]).await;
        let due_now = next_search_of_movie(&storage, id).await <= Timestamp::now();
        let four_hours = SignedDuration::from_hours(4);
        let next = movie_search_once(&collaborators, four_hours, || minutes(5)).await;
        let after = movie_search_once(&collaborators, four_hours, || minutes(10)).await;

        assert_eq!(
            (true, 1, 0, true, ConsecutiveFailures::none()),
            (
                due_now,
                next.considered,
                after.considered,
                storage
                    .blocklist()
                    .release_ids()
                    .await
                    .expect("the blocklist")
                    .contains(&dead_post::release_id(0)),
                storage
                    .movie_history()
                    .consecutive_failures(id)
                    .await
                    .expect("the failure streak"),
            ),
            "the dead post is blocklisted, backs nothing off and leaves the movie due once",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_eighth_dead_post_of_a_movie_in_a_day_backs_it_off() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_movie(&storage).await;
        let indexer = tv_newznab_mock(
            "Deadpool Wolverine bootleg no quality tokens",
            "magnet:?xt=urn:btih:dpwbootlegdeadbeefcafef00dba5eba11feedfa",
        )
        .await;
        seed_indexer(&storage, &indexer).await;
        let posts = DeadPosts::serve(&storage).await;
        let collaborators = quiet_collaborators(&storage);
        let mut searched = Vec::new();
        let mut failures = Vec::new();

        for job in 0..8 {
            posts.retire(&storage, job, movie_target(id), &[]).await;
            let now = Timestamp::now();
            let tick =
                movie_search_once(&collaborators, SignedDuration::from_hours(4), move || now).await;
            searched.push(tick.considered);
            let streak = storage
                .movie_history()
                .consecutive_failures(id)
                .await
                .expect("the failure streak");
            failures.push(streak.failure().map(|(count, _last)| count));
        }

        assert_eq!(
            (
                vec![1, 1, 1, 1, 1, 1, 1, 0],
                vec![None, None, None, None, None, None, None, Some(1)]
            ),
            (searched, failures),
            "seven dead posts are each followed by a search, the eighth by a backoff",
        );
        storage.close().await;
    }

    const fn movie_target(id: i64) -> GrabTarget {
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id,
        }
    }

    // Acceptance: a release seen on the indexer that parses to no quality
    // tier never becomes a grab candidate, but is reported as `unmatched` so a
    // parser gap is diagnosable.
    #[tokio::test]
    async fn tick_reports_an_unparseable_release_as_unmatched() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_movie(&storage).await;
        let indexer = tv_newznab_mock(
            "Deadpool Wolverine bootleg no quality tokens",
            "magnet:?xt=urn:btih:dpwbootlegdeadbeefcafef00dba5eba11feedfa",
        )
        .await;
        seed_indexer(&storage, &indexer).await;
        let collaborators = quiet_collaborators(&storage);

        let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

        assert_eq!(1, metrics.considered, "the wanted movie is considered");
        assert_eq!(0, metrics.grabbed, "the unparseable release is not grabbed");
        assert_eq!(1, metrics.unmatched, "it is surfaced as seen-but-unmatched");
        assert_eq!(1, metrics.rejected, "and counted as a rejected candidate");
        assert_eq!(0, metrics.errored, "no grab was even attempted");
        let history = storage.movie_history().by_movie(id).await.expect("history");
        assert!(
            history
                .iter()
                .all(|row| row.event != MovieHistoryKind::Grabbed),
            "nothing was sent to a download client",
        );
        storage.close().await;
    }

    // An Italian-only release is the only one an indexer offers
    // for an English-original movie under an English profile.
    #[tokio::test]
    async fn a_movie_whose_only_release_is_another_language_grabs_nothing() {
        use cider_storage::{ActivitySubject, TargetSearchOutcome};

        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_movie_in(
            &storage,
            None,
            ProfileLanguage::Only(Language::English),
            LanguageCode::parse("en"),
        )
        .await;
        let indexer = tv_newznab_mock(
            "Deadpool &amp; Wolverine (2024) WEBRip 1080p x264 EAC3 ITA-Lullozzo",
            "magnet:?xt=urn:btih:dpwitalianbeefcafef00dba5eba11feedfacade",
        )
        .await;
        seed_indexer(&storage, &indexer).await;
        let collaborators = quiet_collaborators(&storage);

        let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

        assert_eq!(
            TickMetrics {
                considered: 1,
                rejected: 1,
                unmatched: 1,
                ..TickMetrics::default()
            },
            metrics,
            "the release is refused and reported, never grabbed",
        );
        let outcome = storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Movie(id)])
            .await
            .expect("the outcome reads back")
            .expect("the search recorded an outcome");
        assert_eq!(
            TargetSearchOutcome::NoResults,
            outcome.outcome,
            "a search whose only release was refused ends as no_results",
        );
        storage.close().await;
    }

    // A search none of whose indexers answered found nothing because it never
    // got an answer: it is a search error, not "no results".
    #[tokio::test]
    async fn a_movie_search_no_indexer_answered_is_a_search_error() {
        use cider_storage::{ActivitySubject, TargetSearchOutcome};

        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_movie(&storage).await;
        let indexer = failing_newznab_mock().await;
        seed_indexer(&storage, &indexer).await;
        let collaborators = quiet_collaborators(&storage);

        let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

        let outcome = storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Movie(id)])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome);
        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    errored: 1,
                    ..TickMetrics::default()
                },
                Some(TargetSearchOutcome::SearchError),
            ),
            (metrics, outcome),
            "the search whose only indexer failed is errored and recorded as a search error",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_tick_with_no_enabled_indexer_does_nothing() {
        use cider_storage::{ActivitySubject, IndexerUpdate, TargetSearchOutcome};

        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_movie(&storage).await;
        let indexer = failing_newznab_mock().await;
        seed_indexer(&storage, &indexer).await;
        let row = storage
            .indexers()
            .list()
            .await
            .expect("the indexers read")
            .first()
            .expect("the seeded indexer")
            .id;
        let enable = |enabled| {
            let storage = storage.clone();
            async move {
                storage
                    .indexers()
                    .update(
                        row,
                        &IndexerUpdate {
                            enabled: Some(enabled),
                            ..IndexerUpdate::default()
                        },
                        1_000,
                    )
                    .await
                    .expect("the indexer updates")
                    .expect("the indexer");
            }
        };
        let read = || {
            let storage = storage.clone();
            async move {
                let outcome = storage
                    .activity_events()
                    .latest_search_outcome(&[ActivitySubject::Movie(id)])
                    .await
                    .expect("the outcome reads back")
                    .map(|stored| stored.outcome);
                let searched = storage
                    .movies()
                    .by_id(id)
                    .await
                    .expect("the movie reads")
                    .expect("the movie")
                    .movie
                    .last_search_at;
                (outcome, searched)
            }
        };
        let collaborators = quiet_collaborators(&storage);
        enable(false).await;

        let idle = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;
        let after_idle = read().await;
        enable(true).await;
        let searched = movie_search_once(&collaborators, no_throttle(), || at(20_000)).await;

        assert_eq!(
            (
                (TickMetrics::default(), (None, None)),
                (
                    1,
                    (Some(TargetSearchOutcome::SearchError), Some(at(20_000)))
                ),
            ),
            ((idle, after_idle), (searched.considered, read().await)),
            "with no enabled indexer the tick searches, stamps and records nothing; once one \
             is enabled it searches and records as before",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_searched_by_hand_lists_its_only_source_sitting_out() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_movie(&storage).await;
        let server = failing_newznab_mock().await;
        seed_indexer(&storage, &server).await;
        let row = storage
            .indexers()
            .list()
            .await
            .expect("the indexers read")
            .first()
            .expect("the seeded indexer")
            .id;
        storage
            .sit_outs()
            .note_blocked(row, Timestamp::now().as_second(), "egress refused")
            .await
            .expect("the run begins");

        let body = search_by_hand(quiet_collaborators(&storage), id).await;

        let skipped: Vec<serde_json::Value> = body["skipped"]
            .as_array()
            .map(|skipped| skipped.iter().map(|s| s["indexer"].clone()).collect())
            .unwrap_or_default();
        assert_eq!(
            vec![serde_json::json!("primary")],
            skipped,
            "the operator's search names the movie's only source, which sits out: {body}",
        );
        storage.close().await;
    }

    // An indexer's IMDb tag reaches the loop's acceptance step: a well-named
    // release tagged as another title is rejected before any grab is tried.
    #[tokio::test]
    async fn tick_rejects_a_release_the_indexer_tags_as_another_film() {
        assert_eq!(
            TickMetrics {
                considered: 1,
                rejected: 1,
                ..TickMetrics::default()
            },
            tick_over_one_release(r#"<torznab:attr name="imdb" value="9999999"/>"#).await,
            "the release tagged as another film is rejected, never grabbed",
        );
    }

    // The control for the test above: untagged, the same release passes
    // acceptance and is grabbed, so the rejection there is the id's doing and
    // not the name rule's.
    #[tokio::test]
    async fn tick_grabs_the_same_release_when_the_indexer_tags_no_film() {
        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 1,
                ..TickMetrics::default()
            },
            tick_over_one_release("").await,
            "the untagged release is accepted and grabbed",
        );
    }

    // Acceptance (Search missing): the on-demand movie auto-grab returns
    // `None` for an absent movie, and for a wanted movie whose indexer offers no
    // usable release it reports `considered=1, grabbed=0` — driving the movie
    // search-loop machinery, NOT the interactive fan-out that can hang.
    #[tokio::test]
    async fn search_missing_absent_movie_is_none() {
        use cider_api::MovieLibrary as _;
        let TestStorage { storage, dir: _dir } = storage().await;
        let collaborators = quiet_collaborators(&storage);
        let outcome = collaborators
            .search_missing(9_999, at(10_000))
            .await
            .expect("search-missing");
        assert!(outcome.is_none(), "an absent movie is a clean not-found");
        storage.close().await;
    }

    #[tokio::test]
    async fn search_missing_wanted_movie_with_no_usable_release_grabs_nothing() {
        use cider_api::MovieLibrary as _;
        let TestStorage { storage, dir: _dir } = storage().await;
        let _id = seed_movie(&storage).await;
        // An unparseable release: the movie is wanted (considered) but no release
        // qualifies, so nothing is grabbed and no download client is even reached.
        let indexer = tv_newznab_mock(
            "Deadpool Wolverine bootleg no quality tokens",
            "magnet:?xt=urn:btih:dpwbootlegdeadbeefcafef00dba5eba11feedfa",
        )
        .await;
        seed_indexer(&storage, &indexer).await;
        let collaborators = quiet_collaborators(&storage);

        let summary = collaborators
            .search_missing(1, at(10_000))
            .await
            .expect("search-missing")
            .expect("the movie exists");

        assert_eq!(1, summary.considered, "the wanted movie was considered");
        assert_eq!(0, summary.grabbed, "no usable release, nothing grabbed");
        storage.close().await;
    }

    const MAKING_OF_RELEASE_TITLE: &str =
        "Deadpool.Wolverine.Making.Of.2024.1080p.WEB-DL.x264-GROUP";

    async fn seed_unreleased_movie(storage: &Storage) -> i64 {
        let id = seed_movie(storage).await;
        let movie = storage
            .movies()
            .by_id(id)
            .await
            .expect("movie")
            .expect("seeded")
            .movie;
        let patch = cider_storage::MovieMetadataPatch {
            imdb_id: movie.imdb_id,
            title: movie.title,
            original_title: movie.original_title,
            original_language: movie.original_language,
            year: movie.year,
            runtime_minutes: movie.runtime_minutes,
            overview: movie.overview,
            genres: movie.genres,
            poster_url: movie.poster_url,
            backdrop_url: movie.backdrop_url,
            in_cinemas_at: movie.in_cinemas_at,
            digital_release_at: Some(Timestamp::now() + SignedDuration::from_hours(24 * 365)),
            physical_release_at: movie.physical_release_at,
        };
        storage
            .movies()
            .update_metadata(id, &patch, at(3_000))
            .await
            .expect("update")
            .expect("movie");
        id
    }

    async fn seed_one_release_indexer(storage: &Storage, name: &str, title: &str) -> MockServer {
        let server = MockServer::start().await;
        let body = feed(&[FeedItem {
            kind: None,
            ..torznab_item(
                title,
                "magnet:?xt=urn:btih:dpwbyhanddeadbeefcafef00dba5eba11feedfa",
                2040,
            )
        }]);
        mount_search(&server, None, &body, None).await;
        seed_named_indexer(storage, name, &server).await;
        server
    }

    async fn search_by_hand(collaborators: Arc<MovieCollaborators>, id: i64) -> serde_json::Value {
        let library: Arc<dyn cider_api::MovieLibrary> = collaborators;
        let axum::Json(body) = cider_api::movie_routes::handlers::search_movie(
            axum::extract::State(Some(library)),
            axum::extract::Path(id),
        )
        .await
        .expect("the search answers");
        serde_json::to_value(body).expect("json")
    }

    #[tokio::test]
    async fn a_movie_searched_by_hand_before_its_release_lists_releases_and_failures() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_unreleased_movie(&storage).await;
        let _found = seed_one_release_indexer(&storage, "primary", ROUTED_RELEASE_TITLE).await;
        let broken = failing_newznab_mock().await;
        seed_named_indexer(&storage, "broken", &broken).await;

        let body = search_by_hand(quiet_collaborators(&storage), id).await;

        assert_eq!(
            (
                serde_json::json!([ROUTED_RELEASE_TITLE]),
                serde_json::json!(["broken"]),
            ),
            (
                serde_json::Value::from(
                    body["releases"]
                        .as_array()
                        .map(|releases| releases
                            .iter()
                            .map(|r| r["title"].clone())
                            .collect::<Vec<_>>())
                        .unwrap_or_default(),
                ),
                serde_json::Value::from(
                    body["failures"]
                        .as_array()
                        .map(|failures| failures
                            .iter()
                            .map(|f| f["indexer"].clone())
                            .collect::<Vec<_>>())
                        .unwrap_or_default(),
                ),
            ),
            "the unreleased movie's release and the failed indexer are listed: {body}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_searched_by_hand_leaves_out_a_release_that_is_not_the_film() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_movie(&storage).await;
        let _found = seed_one_release_indexer(&storage, "primary", MAKING_OF_RELEASE_TITLE).await;

        let body = search_by_hand(quiet_collaborators(&storage), id).await;

        assert_eq!(
            Some(0),
            body["releases"].as_array().map(Vec::len),
            "only releases naming the movie are offered: {body}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_loop_still_holds_an_unreleased_movie_at_its_release_gate() {
        use cider_storage::{ActivitySubject, TargetSearchOutcome};

        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_unreleased_movie(&storage).await;
        let _found = seed_one_release_indexer(&storage, "primary", ROUTED_RELEASE_TITLE).await;
        let collaborators = quiet_collaborators(&storage);

        let metrics = movie_search_once(&collaborators, no_throttle(), Timestamp::now).await;

        let outcome = storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Movie(id)])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome);
        assert_eq!(
            (0, Some(TargetSearchOutcome::AvailabilityBlocked)),
            (metrics.grabbed, outcome),
            "the loop grabs nothing and records the release gate",
        );
        storage.close().await;
    }

    #[test]
    fn never_searched_movie_is_always_due() {
        let now = Timestamp::now();
        assert!(due_for_recheck(None, SignedDuration::from_hours(6), now));
    }

    #[test]
    fn recently_searched_movie_is_throttled_then_due() {
        let now = Timestamp::now();
        let recent = now - SignedDuration::from_hours(1);
        assert!(
            !due_for_recheck(Some(recent), SignedDuration::from_hours(6), now),
            "searched 1h ago with a 6h recheck window is not due",
        );
        let stale = now - SignedDuration::from_hours(7);
        assert!(
            due_for_recheck(Some(stale), SignedDuration::from_hours(6), now),
            "searched 7h ago with a 6h recheck window is due again",
        );
    }

    #[tokio::test]
    async fn fresh_monitored_movie_is_wanted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_movie(&storage).await;
        assert_eq!(
            Some(LeafWant::File),
            movie_want(&storage, id).await.expect("wanted check"),
            "a monitored movie with no file and no grab is wanted",
        );
    }

    #[tokio::test]
    async fn imported_movie_is_not_wanted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_movie(&storage).await;
        storage
            .movie_files()
            .insert(&cider_storage::test_util::movie_file(
                id,
                "/data/movies/Deadpool & Wolverine (2024).mkv".to_owned(),
                22_000_000_000,
                QualityTier::WebDl1080p,
                at(3_000),
            ))
            .await
            .expect("insert file");
        assert_eq!(
            None,
            movie_want(&storage, id).await.expect("wanted check"),
            "a movie with a landed file at its cutoff is satisfied",
        );
    }

    #[tokio::test]
    async fn a_held_movie_whose_better_copy_downloads_is_not_wanted_again() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        hold_file(&storage, lib.path(), id, QualityTier::BluRay1080p).await;
        let sought = movie_want(&storage, id).await.expect("wanted check");
        insert_open_movie_grab(&storage, id, "hash-open").await;

        assert_eq!(
            (true, None),
            (
                matches!(sought, Some(LeafWant::BetterCopy(_))),
                movie_want(&storage, id).await.expect("wanted check"),
            ),
            "a movie below its cutoff is sought for a better copy until a grab of one is open",
        );
    }

    async fn insert_open_movie_grab(storage: &Storage, id: i64, external_id: &str) {
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(external_id.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id,
                }),
                ..test_util::new_grab("rid-open", "some.release.1080p", at(3_000).as_second())
            })
            .await
            .expect("insert open grab");
    }

    #[tokio::test]
    async fn grabbed_but_not_imported_movie_is_not_wanted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_movie(&storage).await;
        insert_open_movie_grab(&storage, id, "hash-open").await;
        assert_eq!(
            None,
            movie_want(&storage, id).await.expect("wanted check"),
            "a movie with an open grab awaiting import must not be re-grabbed",
        );
    }

    #[tokio::test]
    async fn imported_grab_with_no_file_is_wanted_again() {
        // A grab flipped to `imported` (the file since gone — no movie_files row)
        // no longer freezes the movie: with no open grab it is wanted again so the
        // loop re-acquires it.
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_movie(&storage).await;
        insert_open_movie_grab(&storage, id, "hash-open").await;
        storage
            .grab_history()
            .mark_imported_by_client_handle(1, "hash-open", None, 300)
            .await
            .expect("flip imported");
        assert_eq!(
            Some(LeafWant::File),
            movie_want(&storage, id).await.expect("wanted check"),
            "an imported grab with the file since gone is wanted again",
        );
    }

    #[tokio::test]
    async fn failed_grab_with_no_file_is_wanted_again() {
        // A grab the reconciler retired as `failed` re-opens the movie: no open
        // grab remains and no file landed, so it is wanted for a fresh attempt.
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_movie(&storage).await;
        insert_open_movie_grab(&storage, id, "hash-open").await;
        storage
            .grab_history()
            .fail_by_client_handle(1, "hash-open", "stalled", 300)
            .await
            .expect("flip failed");
        assert_eq!(
            Some(LeafWant::File),
            movie_want(&storage, id).await.expect("wanted check"),
            "a failed grab must re-open the movie for another attempt",
        );
    }

    // The temp root lets the import pipeline hardlink the fixture file.
    async fn seed_movie_rooted(storage: &Storage, root_path: &str) -> i64 {
        seed_movie_wanting(storage, root_path, &[QualityTier::WebDl1080p], Some(120)).await
    }

    async fn seed_movie_wanting(
        storage: &Storage,
        root_path: &str,
        tiers: &[QualityTier],
        runtime_minutes: Option<u16>,
    ) -> i64 {
        let placement = Placement::seed(
            storage,
            root_path,
            test_util::quality_profile("Test", MediaType::Movies, tiers, QualityTier::WebDl1080p),
        )
        .await;
        storage
            .movies()
            .create(&NewMovie {
                year: Some(2024),
                runtime_minutes,
                digital_release_at: Some(at(1_000)),
                added_at: at(2_000),
                ..test_util::new_movie(603, "Test Movie", placement)
            })
            .await
            .expect("create movie")
            .id
    }

    fn removal_collaborators(storage: &Storage) -> Arc<MovieCollaborators> {
        let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let metadata =
            TmdbProvider::create(TmdbConfig::new("test-key".to_owned()).expect("config"))
                .expect("provider");
        let collaborators = MovieCollaborators::from_parts(
            storage.clone(),
            metadata,
            Arc::new(bus),
            dialling_cache(),
        );
        Arc::new(collaborators)
    }

    // The grab pins the match by id, so a dummy `.mkv` named for no title imports.
    async fn import_movie() -> (
        cider_test_support::FakeDownloadClient,
        Storage,
        (TempDir, TempDir, TempDir),
    ) {
        let (client, storage, dirs) = stage_completed_movie().await;
        let collaborators = removal_collaborators(&storage);
        super::import_completed_with_client(&collaborators, 1, &client)
            .await
            .expect("import tick");
        (client, storage, dirs)
    }

    async fn removal_grab_status(storage: &Storage, external_id: &str) -> GrabStatus {
        storage
            .grab_history()
            .by_external_id(external_id)
            .await
            .expect("grab lookup")
            .expect("grab row")
            .status
    }

    #[tokio::test]
    async fn a_tick_imports_while_another_import_loop_reads_its_queue() {
        let (client, storage, _dirs) = stage_completed_movie().await;
        let other_loop = storage.try_settled_grabs().expect("no grab is registering");

        super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
            .await
            .expect("import tick");
        drop(other_loop);

        assert_eq!(
            GrabStatus::Imported,
            removal_grab_status(&storage, "hash-movie").await,
            "the movie loop imports on the tick the TV or music loop is also snapshotting",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_tick_imports_nothing_while_a_grab_is_registering() {
        let (client, storage, dirs) = stage_completed_movie().await;
        let registering = storage.grab_registration();

        super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
            .await
            .expect("import tick");
        drop(registering);

        assert_eq!(
            (GrabStatus::Grabbed, 0, 0),
            (
                removal_grab_status(&storage, "hash-movie").await,
                client.removed().len(),
                std::fs::read_dir(dirs.0.path())
                    .expect("library dir")
                    .count(),
            ),
            "a tick that starts while a grab is registering defers: the grab stays open and nothing lands",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_tick_imports_nothing_when_a_grab_registers_during_its_queue_read() {
        let (client, storage, dirs) = stage_completed_movie().await;
        client.during_queue({
            let storage = storage.clone();
            move || async move { drop(storage.grab_registration()) }
        });

        super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
            .await
            .expect("import tick");

        assert_eq!(
            (GrabStatus::Grabbed, 0, 0),
            (
                removal_grab_status(&storage, "hash-movie").await,
                client.removed().len(),
                std::fs::read_dir(dirs.0.path())
                    .expect("library dir")
                    .count(),
            ),
            "a grab that registers during the queue read voids it: the grab stays open and nothing lands",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_download_goes_to_its_open_grab_once_a_newer_one_was_taken_back() {
        let (client, storage, _dirs) = stage_completed_movie().await;
        let other = GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 900,
        };
        test_util::seed_title(&storage, other).await;
        let newer = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-movie".to_owned()),
                media_target: Some(other),
                ..test_util::new_grab("rid-other", "Test Movie 2024", 200)
            })
            .await
            .expect("the newer grab");
        storage
            .grab_history()
            .fail_by_id(newer.id, "its request was taken back", 300)
            .await
            .expect("the newer grab ends");

        super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
            .await
            .expect("import tick");

        let older = storage
            .grab_history()
            .list()
            .await
            .expect("the grabs")
            .into_iter()
            .find(|grab| grab.id != newer.id)
            .expect("the older grab");
        assert_eq!(
            (GrabStatus::Imported, 1),
            (older.status, client.removed().len()),
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_imported_movie_is_removed_from_its_client_with_its_files() {
        let (client, storage, _dirs) = import_movie().await;
        let removed = client.removed();
        assert_eq!(
            1,
            removed.len(),
            "exactly one removal for the imported movie"
        );
        assert_eq!("hash-movie", removed[0].0.external_id);
        assert!(
            removed[0].1,
            "removal must delete the files (delete_files=true)"
        );
        assert_eq!(
            GrabStatus::Imported,
            removal_grab_status(&storage, "hash-movie").await,
            "the grab flips to imported",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_whose_flip_fails_stays_on_its_client() {
        let (client, storage, _dirs) = stage_completed_movie().await;
        cider_test_support::fault::fail_updates(&storage, "grab_history").await;

        super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
            .await
            .expect("import tick");

        assert_eq!(
            (Vec::new(), GrabStatus::Grabbed),
            (
                client.removed(),
                removal_grab_status(&storage, "hash-movie").await
            ),
            "a flip that did not commit removes nothing, so the reconciler never reads a \
             grabbed row whose download is gone",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_grab_over_a_file_other_than_the_librarys_stays_grabbed_and_on_its_client() {
        // A second typed grab completes after the library's file of the movie
        // was replaced by other bytes: the pass conflicts, so the loop never
        // finalizes it.
        let (_first, storage, (_lib, _db, dl)) = import_movie().await;
        let movie_id = storage
            .movies()
            .by_tmdb_id(TmdbId::try_from(603_u32).expect("tmdb id"))
            .await
            .expect("read movie")
            .expect("movie row")
            .id;
        let held = storage
            .movie_files()
            .by_movie(movie_id)
            .await
            .expect("read files")
            .pop()
            .expect("the imported file")
            .path;
        std::fs::remove_file(&held).expect("unlink the library's hard link");
        std::fs::write(&held, b"other bytes").expect("the library holds other bytes");
        record_movie_grab(&storage, Some(movie_id), "hash-again").await;
        let client = FakeDownloadClient::new();
        client.add_completed(
            "hash-again",
            "Test Movie",
            dl.path().join("Test.Movie.2024.1080p.WEB-DL"),
        );

        super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
            .await
            .expect("second import tick");

        assert_eq!(
            (Vec::new(), GrabStatus::Grabbed),
            (
                client.removed(),
                removal_grab_status(&storage, "hash-again").await
            ),
            "a pass that conflicts with the library's file is not finalized: the download \
             stays on its client and its grab stays open",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_grab_landing_a_movie_at_its_cutoff_unmonitors_it_once() {
        // The 1080p WEB-DL lands at the profile's 1080p cutoff, so the import
        // unmonitors the movie. The operator monitors it again, and the next
        // tick, which sees the completed download again (as when its removal
        // failed), leaves that choice alone: the grab is imported, so nothing
        // lands again.
        let (client, storage, (_lib, _db, dl)) = import_movie().await;
        client.add_completed(
            "hash-movie",
            "Test Movie",
            dl.path().join("Test.Movie.2024.1080p.WEB-DL"),
        );
        let movie_id = storage
            .movies()
            .by_tmdb_id(TmdbId::try_from(603_u32).expect("tmdb id"))
            .await
            .expect("read movie")
            .expect("movie row")
            .id;
        let monitored = async |storage: &Storage| {
            storage
                .movies()
                .by_id(movie_id)
                .await
                .expect("read movie")
                .expect("movie row")
                .movie
                .monitored
        };
        let after_import = monitored(&storage).await;
        storage
            .movies()
            .update(
                movie_id,
                &cider_storage::MovieUpdate {
                    monitored: Some(true),
                    ..cider_storage::MovieUpdate::default()
                },
            )
            .await
            .expect("the operator monitors it again");

        super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
            .await
            .expect("second import tick");

        assert_eq!(
            (false, true),
            (after_import, monitored(&storage).await),
            "the landing import unmonitors the movie; a later tick does not undo the \
             operator's monitor",
        );
        storage.close().await;
    }

    // Distinct `tmdb`/`handle`/`title` per call so two ticks over one storage don't collide.
    async fn import_movie_tick(
        storage: &Storage,
        collaborators: &Arc<MovieCollaborators>,
        root_id: i64,
        profile_id: i64,
        tmdb: u32,
        handle: &str,
        title: &str,
    ) -> (cider_test_support::FakeDownloadClient, TempDir) {
        let movie_id = storage
            .movies()
            .create(&NewMovie {
                year: Some(2024),
                runtime_minutes: Some(120),
                digital_release_at: Some(at(1_000)),
                added_at: at(2_000),
                ..test_util::new_movie(
                    tmdb,
                    title,
                    Placement {
                        root_folder_id: root_id,
                        quality_profile_id: profile_id,
                    },
                )
            })
            .await
            .expect("create movie")
            .id;
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(handle.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: movie_id,
                }),
                ..test_util::new_grab(&format!("rid-{handle}"), &format!("{title} 2024"), 100)
            })
            .await
            .expect("grab");
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join(format!("{title}.2024.1080p.WEB-DL"));
        std::fs::create_dir_all(&release).expect("mkdir release");
        stage_feature_sized_media(&release.join(format!("{title}.2024.1080p.WEB-DL.mkv")));
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(handle, title, release);
        super::import_completed_with_client(collaborators, 1, &client)
            .await
            .expect("import tick");
        (client, dl)
    }

    // The live one-file SABnzbd job `history-one-file.json` reports completed.
    const SAB_ONE_FILE_JOB: &str = "c56be3b3-99a4-4e63-8c5d-fe6737978b06";
    // That job's file below SABnzbd's completed-downloads directory, as its `storage` names it.
    const SAB_ONE_FILE: &str = "cider/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP/\
                                Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.mkv";
    // The handle of the job `history-success.json` reports a post-processing script moved (NZBID 20).
    // An NZBGet handle is the job id and the first 16 hex characters of the
    // SHA-256 of its `NZBFilename`.
    const NZBGET_MOVED_JOB: &str = "20:f79a866b5ed3bf12";
    // That job's file below NZBGet's `DestDir`, in the folder its `FinalDir` names.
    const NZBGET_MOVED_FILE: &str = "cider-moved/Cider.Moved.Movie.2024.1080p.WEB-DL.x264-GRP/\
                                     Cider.Moved.Movie.2024.1080p.WEB-DL.x264-GRP.mkv";
    const LANDED_TEST_MOVIE: &str = "Test Movie (2024)/Test Movie (2024) WEBDL-1080p.mkv";

    async fn import_usenet_movie(
        server: &MockServer,
        row: fn(&MockServer, &Path) -> NewDownloadClient,
        handle: &str,
        staged: &str,
    ) -> StoredMovieImport {
        let downloads = TempDir::new().expect("download dir");
        let nzb = ReleaseUrl::NzbFile {
            url: Url::parse("https://indexer.example/getnzb/1.nzb").expect("nzb url"),
            content: None,
        };
        import_stored_movie(
            &row(server, downloads.path()),
            &nzb,
            handle,
            staged,
            downloads,
        )
        .await
    }

    async fn import_stored_movie(
        client: &NewDownloadClient,
        release: &ReleaseUrl,
        handle: &str,
        staged: &str,
        downloads: TempDir,
    ) -> StoredMovieImport {
        let lib = TempDir::new().expect("library dir");
        let TestStorage {
            storage,
            dir: db_dir,
        } = storage().await;
        let movie_id = seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
        storage
            .download_clients()
            .create(client)
            .await
            .expect("store the download client");
        let routed = StoredClients::new(
            storage.clone(),
            cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
        )
        .route(release)
        .await
        .expect("the release routes to the stored client");
        storage
            .grab_history()
            .insert(&NewGrab {
                download_client: routed.id,
                external_id: Some(handle.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: movie_id,
                }),
                ..test_util::new_grab("rid-stored", "Test Movie 2024", 100)
            })
            .await
            .expect("grab");
        let downloaded = downloads.path().join(staged);
        std::fs::create_dir_all(downloaded.parent().expect("a job folder"))
            .expect("mkdir job folder");
        stage_feature_sized_media(&downloaded);
        let downloaded_inode = std::fs::metadata(&downloaded)
            .expect("the job's file is staged")
            .ino();

        super::import_completed_with_client(
            &removal_collaborators(&storage),
            routed.id,
            routed.client.as_ref(),
        )
        .await
        .expect("import tick");
        StoredMovieImport {
            storage,
            downloaded,
            downloaded_inode,
            landed: lib.path().join(LANDED_TEST_MOVIE),
            _dirs: (lib, db_dir, downloads),
        }
    }

    #[tokio::test]
    async fn a_completed_one_file_sabnzbd_job_imports_its_movie() {
        // The live one-file job names its file itself as `storage`, in
        // SABnzbd's container; the stored path mapping finds it on the host.
        let sab = sabnzbd_mock_serving(
            sabnzbd_capture("queue-empty.json"),
            sabnzbd_capture("history-one-file.json"),
        )
        .await;

        let import =
            import_usenet_movie(&sab, sabnzbd_client_row, SAB_ONE_FILE_JOB, SAB_ONE_FILE).await;

        assert_eq!(
            (GrabStatus::Imported, true),
            (
                removal_grab_status(&import.storage, SAB_ONE_FILE_JOB).await,
                import.landed_as_a_hard_link(),
            ),
            "the grab is imported and the movie's file is a hard link of the job's file",
        );
        import.storage.close().await;
    }

    #[tokio::test]
    async fn a_completed_nzbget_job_imports_its_movie() {
        // The captured job's post-processing script moved it out of its
        // `DestDir`; the import reads it where its `FinalDir` says it went.
        let nzbget = nzbget_mock_serving(
            nzbget_capture("status-downloading.json"),
            nzbget_capture("listgroups-downloading.json"),
            nzbget_capture("history-success.json"),
        )
        .await;

        let import = import_usenet_movie(
            &nzbget,
            nzbget_client_row,
            NZBGET_MOVED_JOB,
            NZBGET_MOVED_FILE,
        )
        .await;

        assert_eq!(
            (GrabStatus::Imported, true),
            (
                removal_grab_status(&import.storage, NZBGET_MOVED_JOB).await,
                import.landed_as_a_hard_link(),
            ),
            "the grab is imported and the movie's file is a hard link of the job's file",
        );
        import.storage.close().await;
    }

    #[tokio::test]
    async fn an_imported_sabnzbd_job_leaves_its_client_with_its_completed_output() {
        // SABnzbd's history delete with `del_files=1` drops only its record and
        // the incomplete folder, so cider deletes the completed output itself;
        // the movie's file is a hard link, so the library keeps its bytes.
        let sab = sabnzbd_mock_serving(
            sabnzbd_capture("queue-empty.json"),
            sabnzbd_capture("history-one-file.json"),
        )
        .await;

        let import =
            import_usenet_movie(&sab, sabnzbd_client_row, SAB_ONE_FILE_JOB, SAB_ONE_FILE).await;

        let delete = |list: &str| SabnzbdDelete {
            list: list.to_owned(),
            job: SAB_ONE_FILE_JOB.to_owned(),
            delete_files: true,
        };
        assert_eq!(
            (vec![delete("queue"), delete("history")], false, true),
            (
                sabnzbd_deletes(&sab).await,
                import.downloaded.exists(),
                import.landed_as_a_hard_link(),
            ),
            "a queue delete that removes nothing, then a history delete of the imported job; \
             the job's file is gone from the downloads folder and the library's file stays",
        );
        import.storage.close().await;
    }

    #[tokio::test]
    async fn a_removal_sabnzbd_refuses_leaves_the_movie_imported() {
        // The mock keeps listing the job after its history delete, as SABnzbd
        // does for a job it goes on post-processing; the adapter reads both
        // lists for the job and refuses the removal. The import stands.
        let sab = sabnzbd_mock_serving(
            sabnzbd_capture("queue-empty.json"),
            sabnzbd_capture("history-one-file.json"),
        )
        .await;

        let import =
            import_usenet_movie(&sab, sabnzbd_client_row, SAB_ONE_FILE_JOB, SAB_ONE_FILE).await;

        let delete = |list: &str| SabnzbdDelete {
            list: list.to_owned(),
            job: SAB_ONE_FILE_JOB.to_owned(),
            delete_files: true,
        };
        assert_eq!(
            (
                vec![delete("queue"), delete("history")],
                vec!["queue".to_owned(), "history".to_owned()],
                GrabStatus::Imported,
                true,
            ),
            (
                sabnzbd_deletes(&sab).await,
                sabnzbd_reads_of(&sab, SAB_ONE_FILE_JOB).await,
                removal_grab_status(&import.storage, SAB_ONE_FILE_JOB).await,
                import.landed_as_a_hard_link(),
            ),
            "both deletes are sent, both lists are read for the job and the history \
             still lists it, and the grab stays imported with the movie's file in place",
        );
        import.storage.close().await;
    }

    #[tokio::test]
    async fn an_imported_nzbget_job_leaves_its_client_with_its_completed_output() {
        // NZBGet's `HistoryDelete` keeps a finished job's files, so cider
        // deletes the folder its script moved the job to; the movie's file is a
        // hard link, so the library keeps its bytes.
        let nzbget = nzbget_mock_serving(
            nzbget_capture("status-downloading.json"),
            nzbget_capture("listgroups-downloading.json"),
            nzbget_capture("history-success.json"),
        )
        .await;

        let import = import_usenet_movie(
            &nzbget,
            nzbget_client_row,
            NZBGET_MOVED_JOB,
            NZBGET_MOVED_FILE,
        )
        .await;

        assert_eq!(
            (
                vec![NzbgetEdit {
                    command: "HistoryDelete".to_owned(),
                    jobs: vec![20],
                }],
                GrabStatus::Imported,
                false,
                true,
            ),
            (
                nzbget_edits(&nzbget).await,
                removal_grab_status(&import.storage, NZBGET_MOVED_JOB).await,
                import.downloaded.exists(),
                import.landed_as_a_hard_link(),
            ),
            "the imported job's history row is deleted with its completed folder, the grab \
             stays imported and the movie's file stays in the library",
        );
        import.storage.close().await;
    }

    fn qbittorrent_row(server: &MockServer) -> NewDownloadClient {
        test_util::new_download_client("qbit", DownloadClientKind::Qbittorrent, &server.uri())
    }

    async fn qbit_deletes(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .expect("request recording is on for a qBittorrent mock")
            .iter()
            .filter(|request| request.url.path() == "/api/v2/torrents/delete")
            .map(|request| String::from_utf8_lossy(&request.body).into_owned())
            .collect()
    }

    #[tokio::test]
    async fn an_imported_movie_leaves_qbittorrent_with_its_files() {
        let downloads = TempDir::new().expect("download dir");
        let qbit = mocks::qbittorrent_mock_preloaded(
            CIDER_CATEGORY,
            QBIT_RELEASE,
            &downloads.path().join(QBIT_RELEASE).to_string_lossy(),
        )
        .await;
        Mock::given(matchers::method("POST"))
            .and(matchers::path("/api/v2/torrents/delete"))
            .and(matchers::body_string_contains("hashes="))
            .and(matchers::body_string_contains("deleteFiles="))
            .respond_with(ResponseTemplate::new(200))
            .mount(&qbit)
            .await;

        let import = import_stored_movie(
            &qbittorrent_row(&qbit),
            &ReleaseUrl::Magnet(format!("magnet:?xt=urn:btih:{QBIT_INFO_HASH}")),
            QBIT_INFO_HASH,
            &format!("{QBIT_RELEASE}/{QBIT_RELEASE}.mkv"),
            downloads,
        )
        .await;

        assert_eq!(
            (
                vec![format!("hashes={QBIT_INFO_HASH}&deleteFiles=true")],
                GrabStatus::Imported,
                true,
            ),
            (
                qbit_deletes(&qbit).await,
                removal_grab_status(&import.storage, QBIT_INFO_HASH).await,
                import.landed.exists(),
            ),
            "the imported torrent is deleted from qBittorrent with its files, and the movie \
             keeps its library file",
        );
        import.storage.close().await;
    }

    async fn sabnzbd_reads_of(server: &MockServer, nzo_id: &str) -> Vec<String> {
        server
            .received_requests()
            .await
            .expect("request recording is on for a SABnzbd mock")
            .iter()
            .filter(|request| {
                request
                    .url
                    .query_pairs()
                    .any(|(name, value)| name == "nzo_ids" && value == nzo_id)
            })
            .filter_map(|request| {
                request
                    .url
                    .query_pairs()
                    .find(|(name, _value)| name == "mode")
                    .map(|(_name, mode)| mode.into_owned())
            })
            .collect()
    }

    #[tokio::test]
    async fn a_movie_download_links_its_file_to_the_landing_grab() {
        let from = Timestamp::now().as_second();
        let (_client, storage, _dirs) = import_movie().await;
        let to = Timestamp::now().as_second();
        let grab = grab_id_of(&storage, "hash-movie").await;

        assert_eq!(
            vec![(Some(grab), true)],
            movie_file_links(&storage, from, to).await,
            "the imported file's row records the grab it landed from, stamped at the tick",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_upgrade_links_the_new_file_to_the_upgrade_grab() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let movie_id = seed_upgradable_movie(&storage, &lib.path().to_string_lossy()).await;
        let collaborators = removal_collaborators(&storage);
        let (_first, _dl_720p) = land_movie_download(
            &storage,
            &collaborators,
            Some(movie_id),
            "hash-720p",
            "Test.Movie.2024.720p.WEB-DL",
        )
        .await;

        let from = Timestamp::now().as_second();
        let (_second, _dl_1080p) = land_movie_download(
            &storage,
            &collaborators,
            Some(movie_id),
            "hash-1080p",
            "Test.Movie.2024.1080p.WEB-DL",
        )
        .await;
        let to = Timestamp::now().as_second();
        let upgrade = grab_id_of(&storage, "hash-1080p").await;

        assert_eq!(
            vec![(Some(upgrade), true)],
            movie_file_links(&storage, from, to).await,
            "the upgrade replaces the 720p row with one linked to the grab that landed \
             the 1080p file",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_download_adopting_an_orphaned_file_links_it_to_that_grab() {
        // The landed file is still in the library but its row is gone; a second
        // grab of the same release finds it byte-identical and adopts it.
        let (_client, storage, (_lib, _db, dl)) = import_movie().await;
        let movie_id = storage
            .grab_history()
            .by_external_id("hash-movie")
            .await
            .expect("grab lookup")
            .and_then(|grab| grab.media_target)
            .expect("the movie-targeted grab")
            .id;
        for link in file_grab_links(&storage, FileTable::Movie).await {
            forget_file_row(&storage, FileTable::Movie, link.file_id).await;
        }
        let collaborators = removal_collaborators(&storage);
        record_movie_grab(&storage, Some(movie_id), "hash-again").await;
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(
            "hash-again",
            "Test Movie",
            dl.path().join("Test.Movie.2024.1080p.WEB-DL"),
        );

        let from = Timestamp::now().as_second();
        super::import_completed_with_client(&collaborators, 1, &client)
            .await
            .expect("adoption tick");
        let to = Timestamp::now().as_second();
        let adopting = grab_id_of(&storage, "hash-again").await;

        assert_eq!(
            vec![(Some(adopting), true)],
            movie_file_links(&storage, from, to).await,
            "the adopted orphan's new row records the grab whose download adopted it",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_download_cider_never_grabbed_is_not_removed_after_its_import() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Test.Movie.2024.1080p.WEB-DL");
        std::fs::create_dir_all(&release).expect("mkdir release");
        stage_feature_sized_media(&release.join("Test.Movie.2024.1080p.WEB-DL.mkv"));
        let client = FakeDownloadClient::new();
        client.add_completed("hash-external", "Test Movie", release);
        let collaborators = removal_collaborators(&storage);
        super::import_completed_with_client(&collaborators, 1, &client)
            .await
            .expect("import tick");
        assert!(
            storage
                .grab_history()
                .by_external_id("hash-external")
                .await
                .expect("grab lookup")
                .is_none(),
            "no grab row backs this download",
        );
        assert!(
            lib.path().join(LANDED_TEST_MOVIE).exists(),
            "the untargeted download imported by title match",
        );
        assert_eq!(
            Vec::<(String, bool)>::new(),
            client
                .removed()
                .into_iter()
                .map(|(handle, delete_files)| (handle.external_id, delete_files))
                .collect::<Vec<_>>(),
            "a download no grab was taken for must not be removed from its client",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_untargeted_movie_download_lands_unlinked_and_stays_on_its_client() {
        // A raw grab with no library target is not linked: the row
        // lands with no grab id even though a grab row exists for the handle.
        let lib = TempDir::new().expect("library dir");
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
        let collaborators = removal_collaborators(&storage);

        let from = Timestamp::now().as_second();
        let (client, _dl) = land_movie_download(
            &storage,
            &collaborators,
            None,
            "hash-raw",
            "Test.Movie.2024.1080p.WEB-DL",
        )
        .await;
        let to = Timestamp::now().as_second();

        assert_eq!(
            (vec![(None, true)], Vec::new()),
            (movie_file_links(&storage, from, to).await, client.removed()),
            "a file landed from an untargeted grab is stored unlinked, and the download \
             stays on its client",
        );
        storage.close().await;
    }

    // Runs one movie import tick after the download client took the release and before the grab returns to record it.
    struct TickAfterEnqueue<'a> {
        port: super::SearchPortAdapter<'a>,
        collaborators: &'a Arc<MovieCollaborators>,
        client: &'a cider_test_support::FakeDownloadClient,
        client_id: i64,
    }

    #[async_trait]
    impl cider_import::MovieSearchPort for TickAfterEnqueue<'_> {
        async fn grab(
            &self,
            request: &cider_import::GrabRequest,
            now_unix: i64,
        ) -> Result<Option<String>, ImportError> {
            let handle = self.port.grab(request, now_unix).await?;
            super::import_completed_with_client(self.collaborators, self.client_id, self.client)
                .await
                .expect("import tick inside the grab");
            Ok(handle)
        }
    }

    #[tokio::test]
    async fn a_download_completing_before_its_grab_is_recorded_still_lands_linked_to_it() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let movie_id = seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
        let client_id = storage
            .download_clients()
            .create(&test_util::new_download_client(
                "qbit",
                DownloadClientKind::Qbittorrent,
                "http://192.168.1.10:8080",
            ))
            .await
            .expect("seed the enabled download client")
            .id;
        // The fake hands its first enqueue the handle `hash-1`.
        let (client, _dl) = stage_completed_download("hash-1");
        let collaborators = removal_collaborators(&storage);
        let adapter_cache = dialling_cache();
        let router = ClientList::qbittorrent(client_id, client.clone());
        let port = TickAfterEnqueue {
            port: super::SearchPortAdapter::new(&storage, &adapter_cache, &router),
            collaborators: &collaborators,
            client: &client,
            client_id,
        };
        let metadata =
            TmdbProvider::create(TmdbConfig::new("test-key".to_owned()).expect("config"))
                .expect("provider");
        let service = cider_import::MovieService::new(&metadata, &storage, &port);
        let release = cider_import::SearchResult {
            release_id: "rid-fast".to_owned(),
            title: "Test.Movie.2024.1080p.WEB-DL".to_owned(),
            download_url: "magnet:?xt=urn:btih:fastfinish".to_owned(),
            size_bytes: 700 * 1024 * 1024,
            seeders: Some(10),
            score_total: 100,
            quality: "WEBDL-1080p".to_owned(),
            published_at: 1,
            tracker: None,
        };

        service
            .grab(movie_id, &release, GrabbedBy::Cider, Timestamp::now())
            .await
            .expect("grab");
        super::import_completed_with_client(&collaborators, client_id, &client)
            .await
            .expect("the next import tick");
        let grab = grab_id_of(&storage, "hash-1").await;

        assert_eq!(
            (vec![Some(grab)], GrabStatus::Imported),
            (
                file_grab_links(&storage, FileTable::Movie)
                    .await
                    .into_iter()
                    .map(|link| link.grab_id)
                    .collect::<Vec<_>>(),
                removal_grab_status(&storage, "hash-1").await,
            ),
            "the file lands linked to its grab, and the grab closes as imported",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_hand_picked_better_copy_replaces_the_held_file_whatever_its_content() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let movie_id = seed_upgradable_movie(&storage, &lib.path().to_string_lossy()).await;
        // Plain bytes state no length, so the held file is never the same content.
        let held = lib
            .path()
            .join("Test Movie (2024)/Test Movie (2024) WEBDL-720p.mkv");
        std::fs::create_dir_all(held.parent().expect("a folder")).expect("mkdir");
        std::fs::write(&held, b"the held 720p copy").expect("write the held file");
        storage
            .movie_files()
            .insert(&NewMovieFile {
                movie_id,
                path: held.display().to_string(),
                size_bytes: 18,
                quality: QualityTier::WebDl720p,
                added_at: at(3_000),
                grab_id: None,
            })
            .await
            .expect("the held row");
        let client_id = storage
            .download_clients()
            .create(&test_util::new_download_client(
                "qbit",
                DownloadClientKind::Qbittorrent,
                "http://192.168.1.10:8080",
            ))
            .await
            .expect("seed the enabled download client")
            .id;
        // The fake hands its first enqueue the handle `hash-1`.
        let (client, _dl) = stage_completed_download("hash-1");
        let collaborators = removal_collaborators(&storage);
        let adapter_cache = dialling_cache();
        let router = ClientList::qbittorrent(client_id, client.clone());
        let port = super::SearchPortAdapter::new(&storage, &adapter_cache, &router);
        let metadata =
            TmdbProvider::create(TmdbConfig::new("test-key".to_owned()).expect("config"))
                .expect("provider");
        let service = cider_import::MovieService::new(&metadata, &storage, &port);
        let release = SearchResult {
            release_id: "rid-picked".to_owned(),
            title: "Test.Movie.2024.1080p.WEB-DL".to_owned(),
            download_url: "magnet:?xt=urn:btih:pickedbyhand".to_owned(),
            size_bytes: 700 * 1024 * 1024,
            seeders: Some(10),
            score_total: 100,
            quality: "WEBDL-1080p".to_owned(),
            published_at: 1,
            tracker: None,
        };

        service
            .grab(
                movie_id,
                &release,
                GrabbedBy::Operator { episode_id: None },
                Timestamp::now(),
            )
            .await
            .expect("the operator's pick is grabbed");
        super::import_completed_with_client(&collaborators, client_id, &client)
            .await
            .expect("the import tick");
        let picked = grab_id_of(&storage, "hash-1").await;
        let history = storage
            .movie_history()
            .by_movie(movie_id)
            .await
            .expect("history");

        assert_eq!(
            (
                vec![(QualityTier::WebDl1080p, Some(picked))],
                false,
                Some(MovieHistoryKind::Upgraded),
                GrabStatus::Imported,
            ),
            (
                storage
                    .movie_files()
                    .by_movie(movie_id)
                    .await
                    .expect("files")
                    .into_iter()
                    .map(|file| (file.quality, file.grab_id))
                    .collect::<Vec<_>>(),
                held.exists(),
                history
                    .iter()
                    .max_by_key(|row| (row.created_at, row.id))
                    .map(|row| row.event),
                removal_grab_status(&storage, "hash-1").await,
            ),
            "a hand-picked better copy replaces the held file it holds other content than, \
             and the grab closes as imported",
        );
        storage.close().await;
    }

    const FOUR_K_ORDER: [QualityTier; 4] = [
        QualityTier::WebDl2160p,
        QualityTier::BluRay1080p,
        QualityTier::WebDl1080p,
        QualityTier::WebDl720p,
    ];

    // Production's movie profile: upgrades on, up to its 4K cutoff.
    async fn seed_four_k_movie(storage: &Storage, root_path: &str) -> i64 {
        let placement = Placement::seed(
            storage,
            root_path,
            test_util::quality_profile(
                "4K",
                MediaType::Movies,
                &FOUR_K_ORDER,
                QualityTier::WebDl2160p,
            ),
        )
        .await;
        storage
            .movies()
            .create(&NewMovie {
                year: Some(2024),
                digital_release_at: Some(at(1_000)),
                added_at: at(2_000),
                ..test_util::new_movie(603, "Test Movie", placement)
            })
            .await
            .expect("create movie")
            .id
    }

    // A file of `tier` the movie holds on disk, named as the import names it.
    async fn hold_file(storage: &Storage, lib: &Path, movie_id: i64, tier: QualityTier) -> PathBuf {
        hold_file_as(storage, lib, movie_id, tier, "mkv").await
    }

    async fn hold_file_as(
        storage: &Storage,
        lib: &Path,
        movie_id: i64,
        tier: QualityTier,
        extension: &str,
    ) -> PathBuf {
        let held = lib.join(format!(
            "Test Movie (2024)/Test Movie (2024) {tier:?}.{extension}"
        ));
        std::fs::create_dir_all(held.parent().expect("a folder")).expect("mkdir");
        std::fs::write(&held, b"the held copy").expect("write the held file");
        storage
            .movie_files()
            .insert(&NewMovieFile {
                movie_id,
                path: held.display().to_string(),
                size_bytes: 13,
                quality: tier,
                added_at: at(3_000),
                grab_id: None,
            })
            .await
            .expect("the held row");
        held
    }

    async fn held_tiers(storage: &Storage, movie_id: i64) -> Vec<QualityTier> {
        storage
            .movie_files()
            .by_movie(movie_id)
            .await
            .expect("files")
            .into_iter()
            .map(|file| file.quality)
            .collect()
    }

    fn removed_handles(client: &FakeDownloadClient) -> Vec<(String, bool)> {
        client
            .removed()
            .into_iter()
            .map(|(handle, delete_files)| (handle.external_id, delete_files))
            .collect()
    }

    #[tokio::test]
    async fn a_claimed_movie_download_no_better_than_its_file_ends_imported_and_leaves_its_client()
    {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        let held = hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
        record_movie_grab(&storage, Some(movie_id), "hash-hd").await;
        let (client, _dl) = stage_completed_download("hash-hd");

        super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
            .await
            .expect("the import tick");

        assert_eq!(
            (
                GrabStatus::Imported,
                vec![("hash-hd".to_owned(), true)],
                vec![QualityTier::BluRay1080p],
                true,
            ),
            (
                removal_grab_status(&storage, "hash-hd").await,
                removed_handles(&client),
                held_tiers(&storage, movie_id).await,
                held.exists(),
            ),
            "a WEB-DL 1080p download over a held Blu-ray 1080p ends its grab as imported and \
             leaves its client, the held file and row as they were",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_hand_picked_copy_replaces_a_better_file_at_the_cutoff() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
        let held = hold_file(&storage, lib.path(), movie_id, QualityTier::WebDl2160p).await;
        let client_id = storage
            .download_clients()
            .create(&test_util::new_download_client(
                "qbit",
                DownloadClientKind::Qbittorrent,
                "http://192.168.1.10:8080",
            ))
            .await
            .expect("seed the enabled download client")
            .id;
        // The fake hands its first enqueue the handle `hash-1`.
        let (client, _dl) = stage_completed_download("hash-1");
        let adapter_cache = dialling_cache();
        let router = ClientList::qbittorrent(client_id, client.clone());
        let port = super::SearchPortAdapter::new(&storage, &adapter_cache, &router);
        let metadata =
            TmdbProvider::create(TmdbConfig::new("test-key".to_owned()).expect("config"))
                .expect("provider");
        let release = SearchResult {
            release_id: "rid-picked".to_owned(),
            title: "Test.Movie.2024.1080p.WEB-DL".to_owned(),
            download_url: "magnet:?xt=urn:btih:pickedbyhand".to_owned(),
            size_bytes: 700 * 1024 * 1024,
            seeders: Some(10),
            score_total: 100,
            quality: "WEBDL-1080p".to_owned(),
            published_at: 1,
            tracker: None,
        };

        cider_import::MovieService::new(&metadata, &storage, &port)
            .grab(
                movie_id,
                &release,
                GrabbedBy::Operator { episode_id: None },
                Timestamp::now(),
            )
            .await
            .expect("the operator's pick is grabbed");
        super::import_completed_with_client(&removal_collaborators(&storage), client_id, &client)
            .await
            .expect("the import tick");

        assert_eq!(
            (
                GrabStatus::Imported,
                vec![("hash-1".to_owned(), true)],
                vec![QualityTier::WebDl1080p],
                false,
            ),
            (
                removal_grab_status(&storage, "hash-1").await,
                removed_handles(&client),
                held_tiers(&storage, movie_id).await,
                held.exists(),
            ),
            "a hand-picked 1080p copy replaces the movie's 2160p file at its cutoff, its grab \
             ends as imported and its download leaves the client",
        );
        storage.close().await;
    }

    fn stage_completed_download(handle: &str) -> (cider_test_support::FakeDownloadClient, TempDir) {
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Test.Movie.2024.1080p.WEB-DL");
        std::fs::create_dir_all(&release).expect("mkdir release");
        stage_feature_sized_media(&release.join("Test.Movie.2024.1080p.WEB-DL.mkv"));
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(handle, "Test Movie", release);
        (client, dl)
    }

    async fn skip_over_a_deleted_movie() -> (Storage, cider_storage::GrabRecord, TempDir) {
        let TestStorage {
            storage,
            dir: db_dir,
        } = storage().await;
        let movie_id = seed_movie_rooted(&storage, "/data/movies-a").await;
        record_movie_grab(&storage, Some(movie_id), "hash-gone").await;
        let claimed = crate::acquire::ClaimedGrab {
            target_id: movie_id,
            record: storage
                .grab_history()
                .by_external_id("hash-gone")
                .await
                .expect("grab lookup")
                .expect("grab row"),
        };
        storage
            .movies()
            .delete(movie_id)
            .await
            .expect("delete movie");

        super::handle_failed_import(
            &storage,
            &FakeDownloadClient::new(),
            Some(&claimed),
            "hash-gone",
            cider_import::ImportError::MovieNotFound { id: movie_id },
            Timestamp::now(),
        )
        .await;
        let grab = storage
            .grab_history()
            .by_external_id("hash-gone")
            .await
            .expect("grab lookup")
            .expect("grab row");
        (storage, grab, db_dir)
    }

    #[tokio::test]
    async fn a_claimed_grab_whose_movie_was_deleted_stays_retired_without_blocklisting() {
        // The claim pins the movie by id; with the movie deleted the import
        // answers MovieNotFound. The delete already retired the grab, so the
        // loop leaves it failed, naming no title, with nothing blocklisted.
        let (storage, grab, _dir) = skip_over_a_deleted_movie().await;
        let blocklist = storage.blocklist().list().await.expect("blocklist");

        assert_eq!(
            (GrabStatus::Failed, None, true),
            (grab.status, grab.media_target, blocklist.is_empty(),),
            "the grab stays failed and names no title, and nothing is blocklisted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_deleted_movie_skip_keeps_the_title_delete_reason() {
        // The loop writes nothing over the delete's retirement.
        let (storage, grab, _dir) = skip_over_a_deleted_movie().await;

        assert_eq!(
            Some("its library title was deleted"),
            grab.failure_reason.as_deref(),
            "the grab keeps the title delete's reason",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_stale_deleted_movie_claim_writes_nothing_against_the_movie_that_took_the_id() {
        // The loop's claim was read before the import. A movie delete landing
        // after that read retires the grab itself, and the next movie added
        // takes the freed id: nothing the loop does with the stale claim may
        // land on that newcomer.
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let movie_id = seed_movie_rooted(&storage, "/data/movies-a").await;
        record_movie_grab(&storage, Some(movie_id), "hash-stale").await;
        let claimed = crate::acquire::ClaimedGrab {
            target_id: movie_id,
            record: storage
                .grab_history()
                .by_external_id("hash-stale")
                .await
                .expect("grab lookup")
                .expect("grab row"),
        };
        storage
            .movies()
            .delete(movie_id)
            .await
            .expect("delete movie");
        let newcomer = seed_movie_rooted(&storage, "/data/movies-b").await;
        assert_eq!(movie_id, newcomer, "the freed id is reused");

        super::handle_failed_import(
            &storage,
            &FakeDownloadClient::new(),
            Some(&claimed),
            "hash-stale",
            cider_import::ImportError::MovieNotFound { id: movie_id },
            Timestamp::now(),
        )
        .await;

        assert!(
            storage
                .movie_history()
                .by_movie(newcomer)
                .await
                .expect("history")
                .is_empty(),
            "the stale claim writes no Failed row against the newcomer",
        );
        storage.close().await;
    }

    async fn import_with_a_dangling(
        table: &'static str,
    ) -> (
        Option<&'static str>,
        GrabStatus,
        Vec<(DownloadHandle, bool)>,
    ) {
        let lib = TempDir::new().expect("library dir");
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let movie_id = seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
        let movie = storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("movie lookup")
            .expect("the seeded movie")
            .movie;
        let referenced = if table == "quality_profiles" {
            movie.quality_profile_id
        } else {
            movie.root_folder_id
        };
        record_movie_grab(&storage, Some(movie_id), "hash-dangling").await;
        cider_test_support::delete_ignoring_foreign_keys(&storage, table, referenced).await;
        let (client, _dl) = stage_completed_download("hash-dangling");
        let collaborators = removal_collaborators(&storage);

        let err = cider_import::pipeline::ImportPipeline::new(
            &storage,
            &collaborators.events,
            &[],
            collaborators.adoptions.clone(),
        )
        .on_download_complete(
            &client,
            "hash-dangling",
            &cider_import::pipeline::MatchHint {
                movie_id: Some(movie_id),
                grab_id: None,
            },
            Timestamp::now(),
        )
        .await
        .expect_err("an import with a dangling reference fails");
        let kind = match err {
            cider_import::ImportError::InvalidReference { kind, .. } => Some(kind),
            _ => None,
        };
        super::import_completed_with_client(&collaborators, 1, &client)
            .await
            .expect("import tick");
        let status = storage
            .grab_history()
            .by_external_id("hash-dangling")
            .await
            .expect("grab lookup")
            .expect("grab row")
            .status;
        storage.close().await;
        (kind, status, client.removed())
    }

    #[tokio::test]
    async fn a_movie_whose_quality_profile_is_gone_is_an_invalid_reference_left_open() {
        // MovieNotFound also named a missing quality profile, so "the movie is
        // gone" could not be read off it. A missing profile is an operator-fixable
        // reference: the grab stays open until it is fixed.
        assert_eq!(
            (Some("quality_profile"), GrabStatus::Grabbed, Vec::new()),
            import_with_a_dangling("quality_profiles").await,
            "a movie whose quality profile is gone fails as an invalid quality_profile \
             reference, its grab stays open and its download stays on the client",
        );
    }

    #[tokio::test]
    async fn a_movie_whose_root_folder_is_gone_is_an_invalid_reference_left_open() {
        assert_eq!(
            (Some("root_folder"), GrabStatus::Grabbed, Vec::new()),
            import_with_a_dangling("root_folders").await,
            "a movie whose root folder is gone fails as an invalid root_folder reference, its \
             grab stays open and its download stays on the client",
        );
    }

    // No runtime, so any fixture size is plausible.
    async fn seed_upgradable_movie(storage: &Storage, root_path: &str) -> i64 {
        let placement = Placement::seed(
            storage,
            root_path,
            test_util::quality_profile(
                "Upgradable",
                MediaType::Movies,
                &[QualityTier::WebDl1080p, QualityTier::WebDl720p],
                QualityTier::WebDl1080p,
            ),
        )
        .await;
        storage
            .movies()
            .create(&NewMovie {
                year: Some(2024),
                digital_release_at: Some(at(1_000)),
                added_at: at(2_000),
                ..test_util::new_movie(603, "Test Movie", placement)
            })
            .await
            .expect("create movie")
            .id
    }

    async fn record_movie_grab(storage: &Storage, movie_id: Option<i64>, handle: &str) {
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(handle.to_owned()),
                media_target: movie_id.map(|id| GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id,
                }),
                ..test_util::new_grab(&format!("rid-{handle}"), "Test Movie 2024", 100)
            })
            .await
            .expect("grab");
    }

    async fn land_movie_download(
        storage: &Storage,
        collaborators: &Arc<MovieCollaborators>,
        movie_id: Option<i64>,
        handle: &str,
        release: &str,
    ) -> (cider_test_support::FakeDownloadClient, TempDir) {
        record_movie_grab(storage, movie_id, handle).await;
        let dl = TempDir::new().expect("download dir");
        let release_dir = dl.path().join(release);
        std::fs::create_dir_all(&release_dir).expect("mkdir release");
        stage_feature_sized_video(&release_dir.join(format!("{release}.mkv")));
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed(handle, "Test Movie", release_dir);
        super::import_completed_with_client(collaborators, 1, &client)
            .await
            .expect("import tick");
        (client, dl)
    }

    async fn grab_id_of(storage: &Storage, handle: &str) -> i64 {
        storage
            .grab_history()
            .by_external_id(handle)
            .await
            .expect("grab lookup")
            .expect("grab row")
            .id
    }

    async fn movie_file_links(storage: &Storage, from: i64, to: i64) -> Vec<(Option<i64>, bool)> {
        file_grab_links(storage, FileTable::Movie)
            .await
            .into_iter()
            .map(|link| (link.grab_id, (from..=to).contains(&link.stamped_at)))
            .collect()
    }

    // The movies section the test Plex client carries.
    const MOVIES_SECTION: &str = "7";

    // The bundle refreshes the movies section of the Plex client it was built
    // with, the one boot builds from the settings row.
    #[tokio::test]
    async fn an_import_refreshes_the_movies_section_its_plex_client_carries() {
        let server = plex_mock().await;
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let collaborators =
            plex_wired_collaborators(&storage, &plex_block(&server, Some(MOVIES_SECTION)));

        let (_lib, _dl) = import_one_movie(&storage, &collaborators, "hash-plex").await;

        assert_eq!(
            vec![format!("/library/sections/{MOVIES_SECTION}/refresh")],
            plex_refreshed_section_paths(&server).await,
            "the import refreshes the movies section of the bundle's Plex client",
        );
        storage.close().await;
    }

    fn plex_block(server: &MockServer, movies_section: Option<&str>) -> crate::config::PlexBlock {
        crate::config::PlexBlock {
            url: Some(server.uri()),
            token: Some(cider_common::config::SecretString::new(
                "boot-token".to_owned(),
            )),
            movies_section: movies_section.map(str::to_owned),
            series_section: None,
            music_section: None,
        }
    }

    // Movie collaborators built the way the composition root builds them at
    // boot, from a config carrying a TMDB key (never called by an import) and
    // the Plex client of the given Plex block.
    fn plex_wired_collaborators(
        storage: &Storage,
        plex: &crate::config::PlexBlock,
    ) -> Arc<MovieCollaborators> {
        let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let mut config = crate::config::CiderdConfig::default();
        config.metadata.tmdb.api_key = Some(cider_common::config::SecretString::new(
            "test-key".to_owned(),
        ));
        let live_plex = super::build_plex(plex, super::EgressPolicy::new(true))
            .expect("the boot Plex block builds")
            .map(Arc::new);
        let collaborators = MovieCollaborators::build(
            storage.clone(),
            crate::movies::build_tmdb(&config.metadata.tmdb)
                .expect("the TMDB block builds")
                .map(Arc::new)
                .expect("a TMDB key builds the provider"),
            Arc::new(bus),
            dialling_cache(),
            live_plex,
            None,
            cider_import::AdoptionLock::default(),
        );
        Arc::new(collaborators.measured_by_the_stand_in())
    }

    // The bundle's Jellyfin client reaches the import, so a landed movie asks
    // Jellyfin to rescan its movies library and nothing else.
    #[tokio::test]
    async fn an_import_with_a_live_jellyfin_client_refreshes_its_movies_library() {
        let server = cider_test_support::mocks::jellyfin_mock().await;
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let mut config = crate::config::CiderdConfig::default();
        config.metadata.tmdb.api_key = Some(cider_common::config::SecretString::new(
            "test-key".to_owned(),
        ));
        let collaborators = MovieCollaborators::build(
            storage.clone(),
            crate::movies::build_tmdb(&config.metadata.tmdb)
                .expect("the TMDB block builds")
                .map(Arc::new)
                .expect("a TMDB key builds the provider"),
            Arc::new(bus),
            dialling_cache(),
            None,
            live_jellyfin(&server),
            cider_import::AdoptionLock::default(),
        );
        let collaborators = Arc::new(collaborators.measured_by_the_stand_in());

        let (_lib, _dl) = import_one_movie(&storage, &collaborators, "hash-jellyfin").await;
        assert_eq!(
            GrabStatus::Imported,
            removal_grab_status(&storage, "hash-jellyfin").await,
            "precondition: the import landed the movie, so a refresh was due",
        );

        assert_eq!(
            vec![format!(
                "/Items/{}/Refresh",
                cider_test_support::mocks::JELLYFIN_MOVIES_ITEM_ID
            )],
            cider_test_support::mocks::jellyfin_refreshed_item_paths(&server).await,
            "the import refreshes the Jellyfin movies library once",
        );
        storage.close().await;
    }

    fn live_jellyfin(server: &MockServer) -> Option<Arc<cider_mediaserver::JellyfinClient>> {
        super::build_jellyfin(
            &crate::config::JellyfinBlock {
                url: Some(server.uri()),
                api_key: Some(cider_common::config::SecretString::new(
                    cider_test_support::mocks::JELLYFIN_API_KEY.to_owned(),
                )),
            },
            super::EgressPolicy::new(true),
        )
        .expect("the Jellyfin block builds")
        .map(Arc::new)
    }

    async fn import_one_movie(
        storage: &Storage,
        collaborators: &Arc<MovieCollaborators>,
        handle: &str,
    ) -> (TempDir, TempDir) {
        let lib = TempDir::new().expect("library dir");
        let placement = Placement::seed(
            storage,
            &lib.path().to_string_lossy(),
            test_util::quality_profile(
                "Test",
                MediaType::Movies,
                &[QualityTier::WebDl1080p],
                QualityTier::WebDl1080p,
            ),
        )
        .await;
        let (_client, dl) = import_movie_tick(
            storage,
            collaborators,
            placement.root_folder_id,
            placement.quality_profile_id,
            603,
            handle,
            "Relocated",
        )
        .await;
        (lib, dl)
    }

    // A minimal subscriber recording each event's level + message, so a test can assert the level an import-loop skip logs at without a tracing-capture dependency.
    #[derive(Clone, Default)]
    struct EventRecorder {
        events: Arc<std::sync::Mutex<Vec<(tracing::Level, String)>>>,
    }

    impl EventRecorder {
        fn messages_at(&self, level: tracing::Level) -> Vec<String> {
            self.events
                .lock()
                .expect("recorder lock")
                .iter()
                .filter(|(lvl, _)| *lvl == level)
                .map(|(_, msg)| msg.clone())
                .collect()
        }
    }

    struct MessageVisitor {
        message: String,
    }

    impl tracing::field::Visit for MessageVisitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.message = format!("{value:?}");
            }
        }
    }

    impl tracing::Subscriber for EventRecorder {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut visitor = MessageVisitor {
                message: String::new(),
            };
            event.record(&mut visitor);
            self.events
                .lock()
                .expect("recorder lock")
                .push((*event.metadata().level(), visitor.message));
        }
        fn enter(&self, _span: &tracing::span::Id) {}
        fn exit(&self, _span: &tracing::span::Id) {}
    }

    // Serialized via `cargo xtask test:serial`: it installs a thread-local subscriber while tracing caches callsite interest globally.
    #[ignore = "installs a thread-local subscriber: tracing's callsite-interest cache is global, so a sibling test hitting the same import-loop callsite with no subscriber gets it cached as uninteresting and the event is never emitted. Runs serialized via `cargo xtask test:serial`."]
    #[tokio::test]
    async fn untargeted_download_matching_no_movie_logs_a_debug_skip_not_a_warn() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let collaborators = removal_collaborators(&storage);

        // No grab-history row means loop_claim yields an untargeted claim, so
        // the movie loop processes it via its own title match. The download
        // carries a real video file, so it is not a NoMediaFile skip: the
        // pipeline finds no matching library movie and returns NoMovieMatch.
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Breaking.Bad.S03E07.1080p.WEB-DL");
        std::fs::create_dir_all(&release).expect("mkdir release");
        stage_feature_sized_media(&release.join("Breaking.Bad.S03E07.1080p.WEB-DL.mkv"));
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-tv", "Breaking Bad S03E07", release);

        let recorder = EventRecorder::default();
        {
            let _guard = tracing::subscriber::set_default(recorder.clone());
            super::import_completed_with_client(&collaborators, 1, &client)
                .await
                .expect("import tick");
        }

        assert!(
            recorder
                .messages_at(tracing::Level::WARN)
                .iter()
                .all(|msg| !msg.contains("could not import a completed download")),
            "an expected cross-type skip must not WARN; got warnings: {:?}",
            recorder.messages_at(tracing::Level::WARN),
        );
        assert!(
            recorder
                .messages_at(tracing::Level::DEBUG)
                .iter()
                .any(|msg| msg.contains("skipped a completed download it does not own")),
            "the skip must be logged at debug; got debug events: {:?}",
            recorder.messages_at(tracing::Level::DEBUG),
        );

        storage.close().await;
    }

    const ROUTED_RELEASE_TITLE: &str = "Deadpool.Wolverine.2024.1080p.WEB-DL.x264-GROUP";
    // Its `btih` is no info-hash, so the grab adds it without asking qBittorrent for it first.
    const ROUTED_MAGNET: &str = "magnet:?xt=urn:btih:fightclubdeadbeef";

    fn routed_release(download_url: &str) -> SearchResult {
        SearchResult {
            release_id: "rid-routed".to_owned(),
            title: ROUTED_RELEASE_TITLE.to_owned(),
            download_url: download_url.to_owned(),
            size_bytes: 900_000_000,
            seeders: Some(80),
            score_total: 0,
            quality: "WebDl1080p".to_owned(),
            published_at: 0,
            tracker: Some("primary".to_owned()),
        }
    }

    async fn manual_grab(
        collaborators: &MovieCollaborators,
        movie_id: i64,
        download_url: &str,
    ) -> Result<Option<String>, ImportError> {
        cider_api::MovieLibrary::grab(
            collaborators,
            movie_id,
            &routed_release(download_url),
            at(10_000),
        )
        .await
    }

    #[tokio::test]
    async fn a_movie_grab_routes_past_a_lower_id_soulseek_client_to_qbittorrent() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);

        let handle = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
            .await
            .expect("the magnet routes to the qBittorrent client");

        assert_eq!(
            Some(QBIT_INFO_HASH.to_owned()),
            handle,
            "the grab returns the handle qBittorrent reported",
        );
        assert_eq!(1, qbit_adds(&qbit).await, "qBittorrent received the push");
        assert_eq!(
            vec![qbit_id],
            recorded_clients(&storage).await,
            "the grab row names the client that took the release",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_grab_with_only_a_soulseek_client_is_a_400_and_records_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;
        let collaborators = quiet_collaborators(&storage);

        let err = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
            .await
            .expect_err("no enabled client accepts a magnet");

        assert!(
            matches!(&err, ImportError::NoCapableClient { detail }
                if detail == "no enabled download client can service this release: a magnet / \
                              .torrent release needs an enabled qBittorrent download client"),
            "the grab names the client it needs, got {err:?}",
        );
        assert_eq!(
            Vec::<i64>::new(),
            recorded_clients(&storage).await,
            "no grab row is recorded",
        );
        let history = storage
            .movie_history()
            .by_movie(movie_id)
            .await
            .expect("history");
        assert!(
            history
                .iter()
                .all(|row| row.event != MovieHistoryKind::Grabbed),
            "nothing was recorded as grabbed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_copy_already_downloading_for_its_movie_is_refused_at_a_second_grab() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);
        manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
            .await
            .expect("the first grab goes to qBittorrent");

        let err = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
            .await
            .expect_err("the copy is already downloading for the movie");

        assert!(
            matches!(err, ImportError::AlreadyDownloading),
            "the second grab is refused as already downloading, got {err:?}",
        );
        assert_eq!(
            (1, vec![qbit_id]),
            (qbit_adds(&qbit).await, recorded_clients(&storage).await),
            "qBittorrent got one push and one grab row is recorded",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_grab_for_a_missing_movie_is_not_found_not_already_downloading() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);
        manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
            .await
            .expect("the copy is open for the seeded movie");
        let missing = movie_id + 999;

        let err = manual_grab(&collaborators, missing, ROUTED_MAGNET)
            .await
            .expect_err("no movie has that id");

        assert!(
            matches!(err, ImportError::MovieNotFound { id } if id == missing),
            "a grab for a missing movie answers not found, got {err:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_loop_grab_records_the_routed_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_movie(&storage).await;
        let indexer = tv_newznab_mock(ROUTED_RELEASE_TITLE, ROUTED_MAGNET).await;
        seed_indexer(&storage, &indexer).await;
        seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);

        let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 1,
                ..TickMetrics::default()
            },
            metrics,
            "the loop grabbed the release",
        );
        assert_eq!(
            vec![qbit_id],
            recorded_clients(&storage).await,
            "the grab row names the client that took the release",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_grab_whose_lowest_capable_client_is_egress_blocked_lands_on_the_next() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            ALWAYS_BLOCKED_CLIENT_URL,
        )
        .await;
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);

        let handle = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
            .await
            .map_err(|err| err.to_string());

        assert_eq!(
            (Ok(Some(QBIT_INFO_HASH.to_owned())), vec![qbit_id]),
            (handle, recorded_clients(&storage).await),
            "the grab passes over the blocked client and lands on the next qBittorrent",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_loop_grab_whose_lowest_capable_client_is_egress_blocked_lands_on_the_next() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_movie(&storage).await;
        let indexer = tv_newznab_mock(ROUTED_RELEASE_TITLE, ROUTED_MAGNET).await;
        seed_indexer(&storage, &indexer).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            ALWAYS_BLOCKED_CLIENT_URL,
        )
        .await;
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);

        let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    grabbed: 1,
                    ..TickMetrics::default()
                },
                vec![qbit_id],
            ),
            (metrics, recorded_clients(&storage).await),
            "the loop grab passes over the blocked client and lands on the next qBittorrent",
        );
        storage.close().await;
    }

    // The only stored client is blocked, so a grab that built a router of its
    // own would be refused; the tick's router takes the release.
    #[tokio::test]
    async fn a_movie_loop_grab_routes_through_the_tick_s_router() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_movie(&storage).await;
        let indexer = tv_newznab_mock(ROUTED_RELEASE_TITLE, ROUTED_MAGNET).await;
        seed_indexer(&storage, &indexer).await;
        let stored = seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            ALWAYS_BLOCKED_CLIENT_URL,
        )
        .await;
        let client = FakeDownloadClient::new();
        let collaborators = quiet_collaborators(&storage);
        let strategy = super::MovieAcquisition {
            clients: Arc::new(ClientList::qbittorrent(stored, client.clone())),
            ..super::MovieAcquisition::new(&collaborators)
        };

        let metrics =
            crate::acquire::engine::run_loop(&strategy, no_throttle(), || at(10_000)).await;

        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    grabbed: 1,
                    ..TickMetrics::default()
                },
                1,
                vec![stored],
            ),
            (
                metrics,
                client.enqueued_count(),
                recorded_clients(&storage).await
            ),
            "the loop grab goes to the client the tick's router took",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_grab_whose_lowest_capable_client_cannot_be_built_lands_on_the_next() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        storage
            .download_clients()
            .create(&NewDownloadClient {
                // Password mode with no username or password does not build.
                auth_kind: DownloadClientAuthKind::Password,
                ..test_util::new_download_client(
                    "qbit with no login",
                    DownloadClientKind::Qbittorrent,
                    "http://127.0.0.1:8090",
                )
            })
            .await
            .expect("store the client that does not build");
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);

        let handle = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
            .await
            .map_err(|err| err.to_string());

        assert_eq!(
            (Ok(Some(QBIT_INFO_HASH.to_owned())), vec![qbit_id]),
            (handle, recorded_clients(&storage).await),
            "the grab passes over the client that does not build",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_loop_passes_over_a_release_only_a_blocked_client_takes() {
        use cider_storage::{ActivitySubject, TargetSearchOutcome};

        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let indexer = tv_newznab_mock(ROUTED_RELEASE_TITLE, ROUTED_MAGNET).await;
        seed_indexer(&storage, &indexer).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            ALWAYS_BLOCKED_CLIENT_URL,
        )
        .await;
        seed_client(
            &storage,
            DownloadClientKind::Sabnzbd,
            "http://127.0.0.1:8085",
        )
        .await;
        let collaborators = quiet_collaborators(&storage);

        let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    rejected: 1,
                    ..TickMetrics::default()
                },
                Some(TargetSearchOutcome::NoCapableClient { candidates: 1 }),
                Vec::new(),
            ),
            (
                metrics,
                storage
                    .activity_events()
                    .latest_search_outcome(&[ActivitySubject::Movie(movie_id)])
                    .await
                    .expect("the outcome reads back")
                    .map(|stored| stored.outcome),
                storage
                    .movie_history()
                    .by_movie(movie_id)
                    .await
                    .expect("history"),
            ),
            "the magnet only the blocked client takes is passed over: no grab, no history",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_unmonitored_while_its_search_runs_is_not_grabbed() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let taken = search_with_the_search_held(&storage, async |movie_id| {
            assert!(
                storage
                    .movies()
                    .set_monitored(movie_id, false)
                    .await
                    .expect("the unmonitor is stored"),
                "the seeded movie is unmonitored",
            );
        })
        .await;

        assert_eq!(
            MovieTake {
                grabbed: 0,
                adds: 0
            },
            taken,
            "the movie stopped being wanted before its release was grabbed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_deleted_while_its_search_runs_is_not_grabbed() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let taken = search_with_the_search_held(&storage, async |movie_id| {
            storage
                .movies()
                .delete(movie_id)
                .await
                .expect("the movie row is deleted");
        })
        .await;

        assert_eq!(
            MovieTake {
                grabbed: 0,
                adds: 0
            },
            taken,
            "a movie deleted during its search is not grabbed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_search_does_not_dial_a_music_only_indexer() {
        use wiremock::matchers::{method, path};

        let TestStorage { storage, dir: _dir } = storage().await;
        seed_movie(&storage).await;
        let movies_indexer =
            one_movie_release_indexer(ROUTED_MAGNET, 4_000_000_000, Timestamp::now(), Some(40))
                .await;
        seed_indexer(&storage, &movies_indexer).await;
        let music_indexer = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(ResponseTemplate::new(200).set_body_string(EMPTY_FEED))
            .mount(&music_indexer)
            .await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "music only",
                TrackerKind::Torznab,
                &format!("{}/api", music_indexer.uri()),
                &[3040],
            ))
            .await
            .expect("the music-only indexer is stored");
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);

        movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

        let requests = async |server: &MockServer| {
            server
                .received_requests()
                .await
                .expect("the mock records its requests")
                .len()
        };
        assert_eq!(
            (true, 0),
            (
                0 < requests(&movies_indexer).await,
                requests(&music_indexer).await
            ),
            "the movie indexer is asked and the indexer serving only music categories is not",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_movie_import_loop_does_not_poll_a_soulseek_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let slskd = MockServer::start().await;
        seed_client(&storage, DownloadClientKind::Soulseek, &slskd.uri()).await;
        let collaborators = quiet_collaborators(&storage);

        let mut carry = ();
        for client in crate::acquire::import_loop::ImportLeg::clients(&collaborators)
            .await
            .expect("the enabled clients")
        {
            crate::acquire::import_loop::ImportLeg::import_client(
                &collaborators,
                client.id,
                client.client.as_ref(),
                &mut carry,
            )
            .await
            .expect("import tick");
        }

        assert_eq!(
            0,
            slskd.received_requests().await.unwrap_or_default().len(),
            "Soulseek carries no movie download, so the movie import tick never asks slskd",
        );
        storage.close().await;
    }

    async fn search_with_the_search_held<F>(storage: &Storage, meanwhile: F) -> MovieTake
    where
        F: AsyncFnOnce(i64),
    {
        use wiremock::matchers::{method, path, query_param};

        let movie_id = seed_movie(storage).await;
        let Held {
            response,
            arrived,
            release,
        } = held_response(ResponseTemplate::new(200).set_body_string(feed(&[FeedItem {
            length: 4_000_000_000,
            kind: None,
            seeders: Some(40),
            ..torznab_item(ROUTED_RELEASE_TITLE, ROUTED_MAGNET, 2040)
        }])));
        let indexer = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .respond_with(response)
            .mount(&indexer)
            .await;
        seed_indexer(storage, &indexer).await;
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        seed_client(storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(storage);

        let interrupt = async {
            arrived.await.expect("the movie search reaches the indexer");
            meanwhile(movie_id).await;
            release
                .send(())
                .expect("the movie search is still held at the indexer");
        };
        let (metrics, ()) = tokio::join!(
            movie_search_once(&collaborators, no_throttle(), || at(10_000)),
            interrupt,
        );
        MovieTake {
            grabbed: metrics.grabbed,
            adds: qbit_adds(&qbit).await,
        }
    }

    #[tokio::test]
    async fn a_claimed_movie_download_holding_only_an_archive_retires_its_grab() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
        record_movie_grab(&storage, Some(movie_id), "hash-rar").await;

        let _dl =
            tick_over_one_file(&storage, "hash-rar", "test.movie.2024.1080p.web-dl.rar").await;

        assert_eq!(
            (GrabStatus::Failed, Some(BlocklistKind::Permanent)),
            grab_verdict(&storage, "hash-rar").await,
            "a download the import can never use is retired and its release blocklisted, not left open forever",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_claimed_movie_download_too_small_for_its_runtime_retires_its_grab() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
        record_movie_grab(&storage, Some(movie_id), "hash-tiny").await;

        let _dl =
            tick_over_one_file(&storage, "hash-tiny", "Test.Movie.2024.1080p.WEB-DL.mkv").await;

        assert_eq!(
            (GrabStatus::Failed, Some(BlocklistKind::Permanent)),
            grab_verdict(&storage, "hash-tiny").await,
            "a 1080p file far below the movie's two hours is not the movie: its grab retires and the release is blocklisted",
        );
        storage.close().await;
    }

    const COPY_HANDLE: &str = "hash-copy";
    const TWO_HOURS: LengthAnswer = Stated(Duration::from_hours(2));

    // A movie holding a 720p file, and the completed download of a
    // 1080p copy that would replace it.
    struct StagedCopy {
        storage: Storage,
        movie_id: i64,
        held: PathBuf,
        copy: PathBuf,
        client: FakeDownloadClient,
        _dirs: [TempDir; 3],
    }

    #[derive(Debug, PartialEq, Eq)]
    struct CopyVerdict {
        grab: (GrabStatus, Option<BlocklistKind>),
        reason: Option<String>,
        holds: Vec<QualityTier>,
    }

    impl StagedCopy {
        async fn stage(
            runtime_minutes: Option<u16>,
            held_answers: LengthAnswer,
            copy_answers: LengthAnswer,
        ) -> Self {
            let lib = TempDir::new().expect("library dir");
            let TestStorage { storage, dir: db } = storage().await;
            let root_path = lib.path().to_string_lossy();
            let tiers = [QualityTier::WebDl1080p, QualityTier::WebDl720p];
            let movie_id = seed_movie_wanting(&storage, &root_path, &tiers, runtime_minutes).await;
            let held = hold_file(&storage, lib.path(), movie_id, QualityTier::WebDl720p).await;
            std::fs::write(&held, held_answers.file_end()).expect("write the held file");
            record_movie_grab(&storage, Some(movie_id), COPY_HANDLE).await;
            let (client, dl) = stage_completed_download(COPY_HANDLE);
            let staged = Self {
                storage,
                movie_id,
                held,
                copy: dl
                    .path()
                    .join("Test.Movie.2024.1080p.WEB-DL/Test.Movie.2024.1080p.WEB-DL.mkv"),
                client,
                _dirs: [lib, db, dl],
            };
            staged.copy_answers(copy_answers);
            staged
        }

        fn copy_answers(&self, answer: LengthAnswer) {
            OpenOptions::new()
                .append(true)
                .open(&self.copy)
                .and_then(|mut file| {
                    std::io::Write::write_all(&mut file, answer.file_end().as_bytes())
                })
                .expect("end the copy with its answer");
        }

        async fn tick(&self) -> CopyVerdict {
            super::import_completed_with_client(
                &removal_collaborators(&self.storage),
                1,
                &self.client,
            )
            .await
            .expect("import tick");
            let holds = held_tiers(&self.storage, self.movie_id).await;
            assert_eq!(
                holds.contains(&QualityTier::WebDl720p),
                self.held.exists(),
                "the held file is on disk for as long as it is recorded",
            );
            let reason = self
                .storage
                .grab_history()
                .by_external_id(COPY_HANDLE)
                .await
                .expect("grab lookup")
                .expect("grab row")
                .failure_reason;
            CopyVerdict {
                grab: grab_verdict(&self.storage, COPY_HANDLE).await,
                reason,
                holds,
            }
        }
    }

    #[tokio::test]
    async fn a_claimed_movie_download_far_shorter_than_its_runtime_retires_its_grab() {
        let staged = StagedCopy::stage(Some(120), TWO_HOURS, Stated(Duration::from_mins(6))).await;

        let verdict = staged.tick().await;

        assert_eq!(
            CopyVerdict {
                grab: (GrabStatus::Failed, Some(BlocklistKind::Permanent)),
                reason: Some("completed download's video is only 6 of 120 minutes long".to_owned()),
                holds: vec![QualityTier::WebDl720p],
            },
            verdict,
            "the grab retires with its reason, its release is blocklisted, the held file stays",
        );
        staged.storage.close().await;
    }

    #[tokio::test]
    async fn a_copy_refused_for_the_held_movie_file_blocklists_its_release_for_a_while() {
        let staged = StagedCopy::stage(None, LengthAnswer::Unstated, TWO_HOURS).await;

        let verdict = staged.tick().await;

        assert_eq!(
            CopyVerdict {
                grab: (GrabStatus::Failed, Some(BlocklistKind::Temporary)),
                reason: Some(
                    "the file in the library states no length cider can read, so it was not \
                     replaced"
                        .to_owned()
                ),
                holds: vec![QualityTier::WebDl720p],
            },
            verdict,
            "the release is not at fault for a held file of unknown length",
        );
        staged.storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_download_cider_could_not_ask_for_its_length_waits_for_the_next_tick() {
        let staged = StagedCopy::stage(Some(120), TWO_HOURS, LengthAnswer::Fails).await;

        let failed = staged.tick().await;
        staged.copy_answers(TWO_HOURS);
        let asked_again = staged.tick().await;

        assert_eq!(
            [
                CopyVerdict {
                    grab: (GrabStatus::Grabbed, None),
                    reason: None,
                    holds: vec![QualityTier::WebDl720p],
                },
                CopyVerdict {
                    grab: (GrabStatus::Imported, None),
                    reason: None,
                    holds: vec![QualityTier::WebDl1080p],
                },
            ],
            [failed, asked_again],
            "nothing is decided until the file answers",
        );
        staged.storage.close().await;
    }

    // A 700 MiB file holds two hours of 1080p but not of 2160p.
    #[tokio::test]
    async fn a_claimed_file_naming_no_tier_is_held_to_its_grab_title_s_runtime_floor() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        let placement = Placement::seed(
            &storage,
            &lib.path().to_string_lossy(),
            test_util::quality_profile(
                "4K",
                MediaType::Movies,
                &FOUR_K_ORDER,
                QualityTier::WebDl2160p,
            ),
        )
        .await;
        let movie_id = storage
            .movies()
            .create(&NewMovie {
                year: Some(2024),
                runtime_minutes: Some(120),
                digital_release_at: Some(at(1_000)),
                added_at: at(2_000),
                ..test_util::new_movie(603, "Test Movie", placement)
            })
            .await
            .expect("create movie")
            .id;
        let held = hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-small".to_owned()),
                media_target: Some(movie_target(movie_id)),
                ..test_util::new_grab("rid-hash-small", UHD_COPY, 100)
            })
            .await
            .expect("grab");
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("a1b2c3d4");
        std::fs::create_dir_all(&release).expect("mkdir release");
        stage_feature_sized_media(&release.join("a1b2c3d4.mkv"));
        let client = FakeDownloadClient::new();
        client.add_completed("hash-small", "a1b2c3d4", release);

        super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
            .await
            .expect("import tick");

        assert_eq!(
            (
                (GrabStatus::Failed, Some(BlocklistKind::Permanent)),
                vec![QualityTier::BluRay1080p],
                true,
            ),
            (
                grab_verdict(&storage, "hash-small").await,
                held_tiers(&storage, movie_id).await,
                held.exists(),
            ),
            "a file too small for two hours of the 2160p its grab's title names is no copy of the \
             movie: its grab retires as unusable and the held Blu-ray stays",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_untargeted_movie_download_holding_only_an_archive_is_left_alone() {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: _db } = storage().await;
        seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
        record_movie_grab(&storage, None, "hash-raw-rar").await;

        let _dl =
            tick_over_one_file(&storage, "hash-raw-rar", "test.movie.2024.1080p.web-dl.rar").await;

        assert_eq!(
            (GrabStatus::Grabbed, None),
            grab_verdict(&storage, "hash-raw-rar").await,
            "a download no movie grab is behind may belong to another loop, so the movie loop never retires it",
        );
        storage.close().await;
    }

    async fn tick_over_one_file(storage: &Storage, handle: &str, file_name: &str) -> TempDir {
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Test.Movie.2024.1080p.WEB-DL");
        std::fs::create_dir_all(&release).expect("mkdir release");
        std::fs::write(release.join(file_name), b"a few bytes").expect("download file");
        let client = FakeDownloadClient::new();
        client.add_completed(handle, "Test Movie", release);
        super::import_completed_with_client(&removal_collaborators(storage), 1, &client)
            .await
            .expect("import tick");
        dl
    }

    async fn grab_verdict(storage: &Storage, handle: &str) -> (GrabStatus, Option<BlocklistKind>) {
        let grab = storage
            .grab_history()
            .by_external_id(handle)
            .await
            .expect("grab lookup")
            .expect("grab row");
        let kind = storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .into_iter()
            .find(|entry| entry.release_id == grab.release_id)
            .map(|entry| entry.kind);
        (grab.status, kind)
    }

    async fn one_movie_release_indexer(
        link: &str,
        size: u64,
        published: Timestamp,
        seeders: Option<u32>,
    ) -> MockServer {
        let body = feed(&[FeedItem {
            length: size,
            kind: None,
            pub_date: rfc2822::to_string(&published.to_zoned(TimeZone::UTC))
                .expect("an rfc 2822 date"),
            seeders,
            ..torznab_item(ROUTED_RELEASE_TITLE, link, 2040)
        }]);
        let server = MockServer::start().await;
        mount_search(&server, None, &body, None).await;
        server
    }

    async fn sabnzbd_accepting_one_upload() -> MockServer {
        use wiremock::matchers::{method, query_param};
        use wiremock::{Mock, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("mode", "get_cats"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"categories": ["*", "cider"]})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(query_param("mode", "addfile"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"status": true, "nzo_ids": ["979103e1-9d17-4126-8b44-743df2d49cf7"]}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        server
    }

    // A torrent indexer and a Usenet indexer offering the movie at an equal
    // score: the loop grabs the Usenet copy on SABnzbd.
    #[tokio::test]
    async fn the_movie_loop_grabs_the_usenet_copy_on_a_tie() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        let TestStorage { storage, dir: _dir } = storage().await;
        seed_movie(&storage).await;
        let torrents =
            one_movie_release_indexer(ROUTED_MAGNET, 900_000_000, Timestamp::now(), Some(150))
                .await;
        seed_indexer(&storage, &torrents).await;
        let usenet = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/getnzb/1.nzb"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                br#"<?xml version="1.0" encoding="UTF-8"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"></nzb>"#
                    .as_slice(),
                "application/x-nzb",
            ))
            .mount(&usenet)
            .await;
        let usenet_feed = one_movie_release_indexer(
            &format!("{}/getnzb/1.nzb", usenet.uri()),
            950_000_000,
            at(1_700_000_000),
            None,
        )
        .await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "usenet",
                TrackerKind::Newznab,
                &format!("{}/api", usenet_feed.uri()),
                &[2040],
            ))
            .await
            .expect("indexer");
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let sab = sabnzbd_accepting_one_upload().await;
        let sab_id = storage
            .download_clients()
            .create(&cider_storage::NewDownloadClient {
                auth_kind: DownloadClientAuthKind::ApiKey,
                password: Some("sab-key".to_owned()),
                ..test_util::new_download_client("sab", DownloadClientKind::Sabnzbd, &sab.uri())
            })
            .await
            .expect("create the SABnzbd client")
            .id;
        let collaborators = quiet_collaborators(&storage);

        movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

        assert_eq!(
            (vec![sab_id], 0),
            (recorded_clients(&storage).await, qbit_adds(&qbit).await),
            "the Usenet copy is grabbed on SABnzbd, the torrent copy is not",
        );
        storage.close().await;
    }

    fn usenet_client(
        kind: DownloadClientKind,
        server: &MockServer,
        login: Option<(Option<&str>, &str)>,
    ) -> NewDownloadClient {
        NewDownloadClient {
            auth_kind: if matches!(kind, DownloadClientKind::Nzbget) {
                DownloadClientAuthKind::Password
            } else {
                DownloadClientAuthKind::ApiKey
            },
            username: login.and_then(|(username, _secret)| username.map(str::to_owned)),
            password: login.map(|(_username, secret)| secret.to_owned()),
            ..test_util::new_download_client(kind.as_str(), kind, &server.uri())
        }
    }

    async fn sabnzbd_answering_uploads(reply: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(matchers::method("GET"))
            .and(matchers::query_param("mode", "get_cats"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"categories": ["*", "cider"]})),
            )
            .mount(&server)
            .await;
        Mock::given(matchers::method("POST"))
            .and(matchers::query_param("mode", "addfile"))
            .respond_with(reply)
            .mount(&server)
            .await;
        server
    }

    async fn nzbget_appending_as(nzbid: i64) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(matchers::method("POST"))
            .and(matchers::path("/jsonrpc"))
            .and(matchers::body_partial_json(
                serde_json::json!({"method": "append"}),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"result": nzbid})),
            )
            .mount(&server)
            .await;
        server
    }

    const AN_NZB: &[u8] =
        br#"<?xml version="1.0" encoding="UTF-8"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"></nzb>"#;

    fn nzb_served() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_raw(AN_NZB, "application/x-nzb")
    }

    async fn blocklisted_after_two_usenet_grabs(
        nzb: ResponseTemplate,
        client: NewDownloadClient,
    ) -> bool {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_movie(&storage).await;
        let usenet = MockServer::start().await;
        Mock::given(matchers::method("GET"))
            .and(matchers::path("/getnzb/1.nzb"))
            .respond_with(nzb)
            .mount(&usenet)
            .await;
        let feed = one_movie_release_indexer(
            &format!("{}/getnzb/1.nzb", usenet.uri()),
            950_000_000,
            at(1_700_000_000),
            None,
        )
        .await;
        seed_usenet_indexer(&storage, &feed).await;
        storage
            .download_clients()
            .create(&client)
            .await
            .expect("create the Usenet client");
        let collaborators = quiet_collaborators(&storage);

        movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;
        // Five hours on: past the 4 h backoff a failed grab may start.
        movie_search_once(&collaborators, no_throttle(), || at(28_000)).await;

        let blocklisted = !storage
            .blocklist()
            .list()
            .await
            .expect("the blocklist reads")
            .is_empty();
        storage.close().await;
        blocklisted
    }

    #[tokio::test]
    async fn a_release_whose_nzb_link_is_gone_is_blocklisted_after_two_grabs() {
        let mut blocklisted = Vec::new();
        for status in [404, 410] {
            let sab = sabnzbd_answering_uploads(nzb_served()).await;
            blocklisted.push(
                blocklisted_after_two_usenet_grabs(
                    ResponseTemplate::new(status),
                    usenet_client(DownloadClientKind::Sabnzbd, &sab, Some((None, "sab-key"))),
                )
                .await,
            );
        }
        assert_eq!(
            vec![true, true],
            blocklisted,
            "an NZB link answered 404 or 410 twice blocklists the release",
        );
    }

    #[tokio::test]
    async fn an_nzb_fetch_the_indexer_failed_never_blocklists_the_release() {
        let answers = [
            ResponseTemplate::new(500),
            ResponseTemplate::new(429),
            ResponseTemplate::new(200).set_body_raw(
                br#"<?xml version="1.0" encoding="UTF-8"?><error code="500" description="Request limit reached"/>"#
                    .as_slice(),
                "text/xml",
            ),
            ResponseTemplate::new(200).set_body_raw(
                b"<!DOCTYPE html><html><head><title>Just a moment...</title></head></html>"
                    .as_slice(),
                "text/html",
            ),
        ];
        let mut blocklisted = Vec::new();
        for answer in answers {
            let sab = sabnzbd_answering_uploads(nzb_served()).await;
            blocklisted.push(
                blocklisted_after_two_usenet_grabs(
                    answer,
                    usenet_client(DownloadClientKind::Sabnzbd, &sab, Some((None, "sab-key"))),
                )
                .await,
            );
        }
        assert_eq!(
            vec![false; 4],
            blocklisted,
            "a 500, a 429, a request-limit reply or a challenge page blocklists nothing",
        );
    }

    // SABnzbd refusing the NZB without a reason is its verdict on the file
    // (empty, not an NZB, or a duplicate); a refusal in its own words, such as a
    // key error, or its host-name check is the operator's setup.
    #[tokio::test]
    async fn sabnzbd_refusing_the_nzb_itself_blocklists_it_and_its_own_refusals_never() {
        let replies = [
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"status": false})),
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"status": false, "error": "API Key Incorrect"})),
            ResponseTemplate::new(403).set_body_string(
                "Access denied - Hostname verification failed: https://sabnzbd.org/hostname-check",
            ),
        ];
        let mut blocklisted = Vec::new();
        for reply in replies {
            let sab = sabnzbd_answering_uploads(reply).await;
            blocklisted.push(
                blocklisted_after_two_usenet_grabs(
                    nzb_served(),
                    usenet_client(DownloadClientKind::Sabnzbd, &sab, Some((None, "sab-key"))),
                )
                .await,
            );
        }
        assert_eq!(
            vec![true, false, false],
            blocklisted,
            "only SABnzbd's refusal of the NZB itself blocklists the release",
        );
    }

    // NZBGet answering an append with no job refuses the NZB itself; an NZBGet
    // client stored with no login is the operator's setup.
    #[tokio::test]
    async fn nzbget_refusing_the_nzb_blocklists_it_and_a_client_with_no_login_never() {
        let refusing = nzbget_appending_as(0).await;
        let refused = blocklisted_after_two_usenet_grabs(
            nzb_served(),
            usenet_client(
                DownloadClientKind::Nzbget,
                &refusing,
                Some((Some("nzbget"), "secret")),
            ),
        )
        .await;
        let unconfigured = nzbget_appending_as(7).await;
        let no_login = blocklisted_after_two_usenet_grabs(
            nzb_served(),
            usenet_client(DownloadClientKind::Nzbget, &unconfigured, None),
        )
        .await;
        assert_eq!(
            (true, false),
            (refused, no_login),
            "NZBGet's refusal of the NZB blocklists it; a client with no login never does",
        );
    }

    #[tokio::test]
    async fn a_broken_nzb_refused_twice_is_blocklisted_and_the_next_copy_is_grabbed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_movie(&storage).await;
        let links = MockServer::start().await;
        Mock::given(matchers::method("GET"))
            .and(matchers::path("/getnzb/broken.nzb"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                br#"<?xml version="1.0" encoding="UTF-8"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file subject="&quot;movie.mkv&quot;"><segments>"#
                    .as_slice(),
                "application/x-nzb",
            ))
            .mount(&links)
            .await;
        Mock::given(matchers::method("GET"))
            .and(matchers::path("/getnzb/good.nzb"))
            .respond_with(nzb_served())
            .mount(&links)
            .await;
        // The two copies score alike, so the smaller, broken one ranks first.
        let broken = one_movie_release_indexer(
            &format!("{}/getnzb/broken.nzb", links.uri()),
            900_000_000,
            at(1_700_000_000),
            None,
        )
        .await;
        let good = one_movie_release_indexer(
            &format!("{}/getnzb/good.nzb", links.uri()),
            950_000_000,
            at(1_700_000_000),
            None,
        )
        .await;
        for (name, feed) in [("broken", &broken), ("good", &good)] {
            storage
                .indexers()
                .create(&test_util::new_indexer(
                    name,
                    TrackerKind::Newznab,
                    &format!("{}/api", feed.uri()),
                    &[2040],
                ))
                .await
                .expect("indexer");
        }
        let sab = sabnzbd_answering_uploads(ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"status": true, "nzo_ids": ["979103e1-9d17-4126-8b44-743df2d49cf7"]}),
        ))
        .await;
        storage
            .download_clients()
            .create(&usenet_client(
                DownloadClientKind::Sabnzbd,
                &sab,
                Some((None, "sab-key")),
            ))
            .await
            .expect("create the SABnzbd client");
        let collaborators = quiet_collaborators(&storage);

        movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;
        // Five hours on: past the 4 h backoff the first refusal starts.
        movie_search_once(&collaborators, no_throttle(), || at(28_000)).await;
        // Eight hours on: past the backoff the second refusal doubles.
        movie_search_once(&collaborators, no_throttle(), || at(58_000)).await;

        let blocklisted: Vec<bool> = storage
            .blocklist()
            .list()
            .await
            .expect("the blocklist reads")
            .into_iter()
            .map(|entry| entry.reason.ends_with("it ends before </nzb>"))
            .collect();
        let uploads: Vec<bool> = sab
            .received_requests()
            .await
            .expect("requests are recorded")
            .into_iter()
            .filter(|request| request.method.as_str() == "POST")
            .map(|upload| {
                upload
                    .body
                    .windows(AN_NZB.len())
                    .any(|window| window == AN_NZB)
            })
            .collect();
        assert_eq!(
            (vec![true], vec![true]),
            (blocklisted, uploads),
            "the broken copy is blocklisted for its markup, and SABnzbd receives the good copy alone",
        );
        storage.close().await;
    }

    const NEEDS_A_USENET_CLIENT: &str = "no enabled download client can service this release: \
                                         an .nzb release needs an enabled SABnzbd or NZBGet \
                                         download client";

    async fn seed_usenet_indexer(storage: &Storage, server: &MockServer) {
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "primary",
                TrackerKind::Newznab,
                &format!("{}/api", server.uri()),
                &[2040],
            ))
            .await
            .expect("indexer");
    }

    async fn unfetched_nzb_host() -> MockServer {
        use wiremock::{Mock, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                b"<?xml version=\"1.0\"?><nzb></nzb>".as_slice(),
                "application/x-nzb",
            ))
            .expect(0)
            .mount(&server)
            .await;
        server
    }

    // The loop's release names its indexer, so a Usenet release whose link sits
    // on another host than the indexer is still told from a torrent: without the
    // label the link's host matches no indexer and it would be fetched as a
    // `.torrent` and pushed to qBittorrent.
    #[tokio::test]
    async fn a_movie_loop_passes_over_a_usenet_release_whose_link_host_differs_from_its_indexer() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let link_host = unfetched_nzb_host().await;
        let link = format!(
            "http://localhost:{}/getnzb/1.nzb",
            link_host.address().port()
        );
        let indexer = tv_newznab_mock(ROUTED_RELEASE_TITLE, &link).await;
        seed_usenet_indexer(&storage, &indexer).await;
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);

        let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

        assert_eq!(
            TickMetrics {
                considered: 1,
                rejected: 1,
                ..TickMetrics::default()
            },
            metrics,
            "the Usenet release no client takes is passed over, not grabbed",
        );
        assert_eq!(
            0,
            qbit_adds(&qbit).await,
            "qBittorrent is never handed the NZB"
        );
        assert_eq!(Vec::<i64>::new(), recorded_clients(&storage).await);
        assert_eq!(
            Some(cider_storage::TargetSearchOutcome::NoCapableClient { candidates: 1 }),
            storage
                .activity_events()
                .latest_search_outcome(&[cider_storage::ActivitySubject::Movie(movie_id)])
                .await
                .expect("the outcome reads back")
                .map(|stored| stored.outcome),
            "the search records that no client could take what it found",
        );
        // `link_host`'s `expect(0)` verifies on drop: the NZB was never fetched.
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_grab_of_a_newznab_release_needs_a_usenet_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let indexer = unfetched_nzb_host().await;
        seed_usenet_indexer(&storage, &indexer).await;
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);

        let err = manual_grab(
            &collaborators,
            movie_id,
            &format!("{}/getnzb/1.nzb?apikey=k", indexer.uri()),
        )
        .await
        .expect_err("no enabled client takes an NZB");

        assert!(
            matches!(&err, cider_import::ImportError::NoCapableClient { detail }
                if detail == NEEDS_A_USENET_CLIENT),
            "the grab names the clients an NZB needs, got {err:?}",
        );
        assert_eq!(
            0,
            qbit_adds(&qbit).await,
            "qBittorrent is never handed the NZB"
        );
        assert_eq!(Vec::<i64>::new(), recorded_clients(&storage).await);
        let history = storage
            .movie_history()
            .by_movie(movie_id)
            .await
            .expect("history");
        assert!(
            history
                .iter()
                .all(|row| row.event != MovieHistoryKind::Grabbed),
            "nothing was recorded as grabbed",
        );
        storage.close().await;
    }

    // The REST movie grab names the indexer its release came from, so a Usenet
    // release whose `.nzb` link sits on another host than its indexer is told
    // from a torrent by that label: by host alone it would be fetched as a
    // `.torrent` and pushed to qBittorrent.
    #[tokio::test]
    async fn a_rest_movie_grab_classifies_a_usenet_release_by_its_indexer_label() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let indexer = unfetched_nzb_host().await;
        seed_usenet_indexer(&storage, &indexer).await;
        let link_host = unfetched_nzb_host().await;
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);
        let body = serde_json::json!({
            "release_id": "rid-rest",
            "title": ROUTED_RELEASE_TITLE,
            "download_url": format!(
                "http://localhost:{}/getnzb/1.nzb?apikey=k",
                link_host.address().port()
            ),
            "indexer": "primary",
        });
        let request: cider_api::movie_routes::request::GrabReleaseRequest =
            serde_json::from_value(body).expect("the REST movie grab body carries the indexer");
        let release = SearchResult::from(request);

        let err =
            cider_api::MovieLibrary::grab(collaborators.as_ref(), movie_id, &release, at(10_000))
                .await
                .expect_err("no enabled client takes an NZB");

        assert!(
            matches!(&err, cider_import::ImportError::NoCapableClient { detail }
                if detail == NEEDS_A_USENET_CLIENT),
            "the grab is the 400 naming the clients an NZB needs, got {err:?}",
        );
        assert_eq!(
            0,
            qbit_adds(&qbit).await,
            "qBittorrent is never handed the NZB"
        );
        assert_eq!(Vec::<i64>::new(), recorded_clients(&storage).await);
        // `link_host`'s `expect(0)` verifies on drop: the link was never fetched.
        storage.close().await;
    }

    async fn production_shaped_grab<F>(download_url: F) -> Vec<i64>
    where
        F: FnOnce(&MockServer) -> String,
    {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
        assert_eq!(
            1,
            seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await,
            "qBittorrent is client 1",
        );
        assert_eq!(
            2,
            seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await,
            "Soulseek is client 2",
        );
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/dl/movie.torrent"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(b"d8:announce4:test4:infod4:name5:Movieee".to_vec()),
            )
            .mount(&tracker)
            .await;
        let collaborators = quiet_collaborators(&storage);

        manual_grab(&collaborators, movie_id, &download_url(&tracker))
            .await
            .expect("the production-shaped grab succeeds");

        assert_eq!(1, qbit_adds(&qbit).await, "qBittorrent received the push");
        let recorded = recorded_clients(&storage).await;
        storage.close().await;
        recorded
    }

    // A download-client URL the fail-closed default egress policy refuses.
    const BLOCKED_CLIENT_URL: &str = "http://192.168.1.10:8080";

    fn fail_closed_collaborators(
        storage: &Storage,
        tmdb: Option<&MockServer>,
    ) -> Arc<MovieCollaborators> {
        let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let mut config = TmdbConfig::new("test-key".to_owned()).expect("config");
        if let Some(tmdb) = tmdb {
            config = config.with_base_urls(
                BaseUrl::parse(&format!("{}/3/", tmdb.uri())).expect("tmdb base"),
                Url::parse(&format!("{}/images/", tmdb.uri())).expect("tmdb images"),
            );
        }
        let metadata = TmdbProvider::create(config).expect("provider");
        Arc::new(MovieCollaborators::from_parts(
            storage.clone(),
            metadata,
            Arc::new(bus),
            AdapterCache::default(),
        ))
    }

    #[tokio::test]
    async fn a_movie_refresh_after_a_cached_read_fetches_tmdb_again() {
        use cider_api::MovieLibrary as _;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        let tmdb = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/movie/533535"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(cider_test_support::mocks::tmdb_movie_body()),
            )
            .expect(2)
            .mount(&tmdb)
            .await;
        let collaborators = fail_closed_collaborators(&storage, Some(&tmdb));

        collaborators
            .refresh_movie(movie_id, at(9_000))
            .await
            .expect("the first refresh");
        collaborators
            .refresh_movie(movie_id, at(9_001))
            .await
            .expect("the second refresh");
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_grab_with_an_egress_blocked_client_is_egress_blocked_and_records_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            BLOCKED_CLIENT_URL,
        )
        .await;
        let collaborators = fail_closed_collaborators(&storage, None);

        let err = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
            .await
            .expect_err("the chosen client is egress-blocked");

        assert!(
            matches!(&err, ImportError::EgressBlocked { detail }
                if detail.starts_with("download-client url")),
            "the grab rejects with the egress guard's wording, got {err:?}",
        );
        assert_eq!(
            Vec::<i64>::new(),
            recorded_clients(&storage).await,
            "no grab row is recorded",
        );
        let history = storage
            .movie_history()
            .by_movie(movie_id)
            .await
            .expect("history");
        assert!(history.is_empty(), "nothing was recorded: {history:?}");
        storage.close().await;
    }

    // A manual movie search reads indexers only: an egress-blocked download
    // client no longer turns it into a 400, nor any other non-grab verb.
    #[tokio::test]
    async fn manual_movie_search_builds_no_download_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            BLOCKED_CLIENT_URL,
        )
        .await;
        let tmdb = cider_test_support::mocks::tmdb_mock().await;
        let collaborators = fail_closed_collaborators(&storage, Some(&tmdb));
        let movie = storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("movie")
            .expect("the seeded movie")
            .movie;

        let searched =
            cider_api::MovieLibrary::search(collaborators.as_ref(), movie_id, at(10_000))
                .await
                .expect("the manual search runs with an egress-blocked client");
        assert_eq!(
            ReleaseSearchView::default(),
            searched,
            "the search runs over the (empty) indexer set",
        );
        cider_api::MovieLibrary::list(collaborators.as_ref(), &MovieFilter::default())
            .await
            .expect("the list serves");
        cider_api::MovieLibrary::history(collaborators.as_ref(), movie_id)
            .await
            .expect("the history serves");
        cider_api::MovieLibrary::add(
            collaborators.as_ref(),
            &AddMovie {
                tmdb_id: TmdbId::try_from(cider_test_support::mocks::FIXTURE_TMDB_ID)
                    .expect("tmdb id"),
                root_folder_id: movie.root_folder_id,
                quality_profile_id: movie.quality_profile_id,
                monitored: true,
            },
            at(10_000),
        )
        .await
        .expect("the add serves");
        storage.close().await;
    }

    #[tokio::test]
    async fn movie_search_missing_rejects_when_the_only_client_is_egress_blocked() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            BLOCKED_CLIENT_URL,
        )
        .await;
        let collaborators = fail_closed_collaborators(&storage, None);

        let err =
            cider_api::MovieLibrary::search_missing(collaborators.as_ref(), movie_id, at(10_000))
                .await
                .expect_err("nothing is left to route to");

        assert!(
            matches!(&err, ImportError::EgressBlocked { detail }
                if detail.starts_with("download-client url")),
            "the verb rejects with the egress guard's wording, got {err:?}",
        );
        storage.close().await;
    }

    // A permitted Soulseek client takes no movie release, so a blocked
    // qBittorrent beside it leaves the verb nowhere to send one.
    #[tokio::test]
    async fn movie_search_missing_rejects_when_no_permitted_client_takes_a_movie_release() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            BLOCKED_CLIENT_URL,
        )
        .await;
        seed_client(
            &storage,
            DownloadClientKind::Soulseek,
            "https://slskd.example",
        )
        .await;
        let collaborators = fail_closed_collaborators(&storage, None);

        let err =
            cider_api::MovieLibrary::search_missing(collaborators.as_ref(), movie_id, at(10_000))
                .await
                .expect_err("no permitted client takes a movie release");

        assert!(
            matches!(&err, ImportError::EgressBlocked { detail }
                if detail.starts_with("download-client url")),
            "the verb rejects with the blocked qBittorrent's refusal, got {err:?}",
        );
        storage.close().await;
    }

    // The music leg's shape: a blocked row rejects the verb only when it leaves
    // no client to route to.
    #[tokio::test]
    async fn movie_search_missing_runs_while_another_client_is_permitted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            BLOCKED_CLIENT_URL,
        )
        .await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            "https://qbit.example",
        )
        .await;
        let collaborators = fail_closed_collaborators(&storage, None);

        let summary =
            cider_api::MovieLibrary::search_missing(collaborators.as_ref(), movie_id, at(10_000))
                .await
                .expect("a permitted client is still routable")
                .expect("the movie exists");

        assert_eq!(
            SearchMissingSummary {
                considered: 1,
                rejected: 1,
                ..SearchMissingSummary::default()
            },
            summary,
            "the wanted movie was searched",
        );
        storage.close().await;
    }

    // Production runs qBittorrent id 1 beside Soulseek id 2, and every movie
    // release is a magnet or a `.torrent`: routing must keep each grab on id 1.
    #[tokio::test]
    async fn a_qbittorrent_only_install_grabs_exactly_as_before() {
        assert_eq!(
            vec![1],
            production_shaped_grab(|_tracker| ROUTED_MAGNET.to_owned()).await,
            "a magnet grab records qBittorrent, client 1",
        );
        assert_eq!(
            vec![1],
            production_shaped_grab(|tracker| format!("{}/dl/movie.torrent", tracker.uri())).await,
            "a .torrent grab records qBittorrent, client 1",
        );
    }

    async fn tick_over_one_release(imdb_attr: &str) -> TickMetrics {
        let TestStorage { storage, dir: _dir } = storage().await;
        let stored = ImdbId::try_from("tt6263850").expect("imdb id");
        seed_movie_with_imdb(&storage, Some(stored)).await;
        let indexer = MockServer::start().await;
        let body = feed(&[FeedItem {
            extra: imdb_attr.to_owned(),
            ..torznab_item(
                "Deadpool.Wolverine.2024.1080p.WEB-DL.x264-GROUP",
                "magnet:?xt=urn:btih:dpwnamesakedeadbeefcafef00dba5eba11feedfa",
                2040,
            )
        }]);
        mount_search(&indexer, None, &body, None).await;
        seed_indexer(&storage, &indexer).await;
        let qbit = cider_test_support::mocks::qbittorrent_mock(
            "cider",
            "Deadpool.Wolverine.2024.1080p.WEB-DL.x264-GROUP",
            "/dl",
        )
        .await;
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);

        let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;
        storage.close().await;
        metrics
    }

    async fn stage_completed_movie() -> (
        cider_test_support::FakeDownloadClient,
        Storage,
        (TempDir, TempDir, TempDir),
    ) {
        let lib = TempDir::new().expect("library dir");
        let TestStorage {
            storage,
            dir: db_dir,
        } = storage().await;
        let root_path = lib.path().to_string_lossy().into_owned();
        let movie_id = seed_movie_rooted(&storage, &root_path).await;
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-movie".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: movie_id,
                }),
                ..test_util::new_grab("rid-movie", "Test Movie 2024", 100)
            })
            .await
            .expect("grab");

        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Test.Movie.2024.1080p.WEB-DL");
        std::fs::create_dir_all(&release).expect("mkdir release");
        stage_feature_sized_media(&release.join("Test.Movie.2024.1080p.WEB-DL.mkv"));

        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-movie", "Test Movie", release);
        (client, storage, (lib, db_dir, dl))
    }

    mod already_held {
        use cider_core::GrabStatus;

        use super::{
            FakeDownloadClient, TmdbId, import_movie, record_movie_grab, removal_collaborators,
            removal_grab_status,
        };

        #[tokio::test]
        async fn a_movie_grab_over_the_file_the_library_holds_is_imported_and_leaves_its_client() {
            let (_first, storage, (_lib, _db, dl)) = import_movie().await;
            let movie_id = storage
                .movies()
                .by_tmdb_id(TmdbId::try_from(603_u32).expect("tmdb id"))
                .await
                .expect("read movie")
                .expect("movie row")
                .id;
            record_movie_grab(&storage, Some(movie_id), "hash-again").await;
            let client = FakeDownloadClient::new();
            client.add_completed(
                "hash-again",
                "Test Movie",
                dl.path().join("Test.Movie.2024.1080p.WEB-DL"),
            );

            super::super::import_completed_with_client(
                &removal_collaborators(&storage),
                1,
                &client,
            )
            .await
            .expect("second import tick");

            let removed: Vec<(String, bool)> = client
                .removed()
                .into_iter()
                .map(|(handle, delete_files)| (handle.external_id, delete_files))
                .collect();
            assert_eq!(
                (vec![("hash-again".to_owned(), true)], GrabStatus::Imported),
                (removed, removal_grab_status(&storage, "hash-again").await),
                "a typed grab whose file the library already holds byte for byte is \
                 finalized as the TV loop does: grab imported, download removed with its files",
            );
            storage.close().await;
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_storage::test_util::{self, TestStorage, seed_title, storage};
    use cider_storage::{NewSubscriber, Storage};
    use jiff::Timestamp;
    use tempfile::TempDir;

    use cider_common::settings_validation::EgressPolicy;

    use crate::acquire::test_support::dialling_cache;

    use super::build_event_bus;

    use cider_api::MovieLibrary;
    use cider_download::DownloadClientKind;
    use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
    use std::sync::Arc;

    use super::MovieCollaborators;

    fn new_subscriber(name: &str, url: &str, enabled: bool) -> NewSubscriber {
        NewSubscriber {
            name: name.to_owned(),
            url: url.to_owned(),
            event_filter: "cider.media.*".to_owned(),
            bearer: None,
            enabled,
            created_at: Timestamp::now(),
        }
    }

    #[tokio::test]
    async fn build_event_bus_keeps_only_enabled_valid_subscribers() {
        let TestStorage { storage, dir: _dir } = storage().await;
        // One enabled valid public subscriber, one enabled-but-loopback (invalid,
        // skipped), one valid-but-disabled (filtered before validation).
        storage
            .subscribers()
            .create(&new_subscriber("good", "https://hooks.example.com/a", true))
            .await
            .expect("create good");
        storage
            .subscribers()
            .create(&new_subscriber("loopback", "http://127.0.0.1:8/b", true))
            .await
            .expect("create loopback");
        storage
            .subscribers()
            .create(&new_subscriber("off", "https://hooks.example.com/c", false))
            .await
            .expect("create disabled");

        let (bus, dispatcher) = build_event_bus(&storage, 1, &EgressPolicy::new(false))
            .await
            .expect("build event bus");

        // The bus keys health by subscriber name: only `good` was registered.
        assert!(
            bus.subscriber_health("good").is_some(),
            "the enabled valid subscriber is registered",
        );
        assert!(
            bus.subscriber_health("loopback").is_none(),
            "the loopback subscriber was skipped by the SSRF re-validation",
        );
        assert!(
            bus.subscriber_health("off").is_none(),
            "the disabled subscriber was filtered before the bus was built",
        );

        drop(bus);
        dispatcher.await.expect("dispatcher winds down");
        storage.close().await;
    }

    #[tokio::test]
    async fn build_event_bus_allow_private_registers_a_lan_subscriber() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .subscribers()
            .create(&new_subscriber("lan", "http://10.0.0.5/hook", true))
            .await
            .expect("create lan");

        // Default-deny: the private target is skipped, so the bus has no
        // subscriber to key health by.
        let (deny_bus, deny_dispatcher) = build_event_bus(&storage, 1, &EgressPolicy::new(false))
            .await
            .expect("build deny bus");
        assert!(
            deny_bus.subscriber_health("lan").is_none(),
            "private target skipped under default-deny",
        );
        drop(deny_bus);
        deny_dispatcher.await.expect("deny dispatcher winds down");

        // allow_private: the same row is now registered.
        let (allow_bus, allow_dispatcher) = build_event_bus(&storage, 1, &EgressPolicy::new(true))
            .await
            .expect("build allow bus");
        assert!(
            allow_bus.subscriber_health("lan").is_some(),
            "private target registered when allow_private is true",
        );
        drop(allow_bus);
        allow_dispatcher.await.expect("allow dispatcher winds down");
        storage.close().await;
    }

    // Acceptance: the movie auto-grab must fetch a `.torrent`
    // URL's bytes and enqueue them inline (the synchronous qBittorrent
    // file-part path), not hand qBit the URL to fetch asynchronously.
    #[tokio::test]
    async fn movie_grab_fetches_torrent_bytes_for_a_torrent_url() {
        use cider_import::{GrabRequest, MovieSearchPort};
        use cider_storage::GrabbedBy;
        use cider_test_support::FakeDownloadClient;

        use crate::acquire::ClientList;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        const TORRENT_BYTES: &[u8] = b"d8:announce4:test4:infod4:name5:Movieee";
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/dl/movie.torrent"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES.to_vec()))
            .expect(1)
            .mount(&server)
            .await;

        let client = FakeDownloadClient::new();
        let adapter_cache = dialling_cache();
        let router = ClientList::qbittorrent(1, client.clone());
        let adapter = super::SearchPortAdapter::new(&storage, &adapter_cache, &router);
        let movie = cider_storage::GrabTarget {
            kind: cider_core::GrabTargetKind::Movie,
            id: 1,
        };
        seed_title(&storage, movie).await;
        let request = GrabRequest {
            movie_id: movie.id,
            release_id: "rid".to_owned(),
            title: "Some.Movie.2024.1080p.WEB-DL".to_owned(),
            download_url: format!("{}/dl/movie.torrent", server.uri()),
            indexer: Some("primary".to_owned()),
            by: GrabbedBy::Cider,
        };

        let handle = adapter.grab(&request, 100).await.expect("grab");

        let grab = storage
            .grab_history()
            .by_external_id("hash-1")
            .await
            .expect("grab history")
            .expect("the grab is recorded");
        assert_eq!(
            (Some("hash-1".to_owned()), 1, Some("primary".to_owned())),
            (handle, grab.download_client, grab.indexer),
            "the grab reports the routed client's handle and records that client",
        );
        assert_eq!(1, client.enqueued_count(), "exactly one enqueue");
        assert_eq!(
            Some(bytes::Bytes::from_static(TORRENT_BYTES)),
            client.last_enqueued_content(),
            "the movie auto-grab must enqueue the fetched torrent bytes, not a bare URL",
        );
        assert_eq!(
            Some(request.title.clone()),
            client.last_enqueued_title(),
            "the movie auto-grab carries the release title to the client",
        );
        storage.close().await;
    }

    #[test]
    fn build_musicbrainz_without_user_agent_is_none() {
        let block = crate::config::MusicBrainzBlock::default();
        // `MusicBrainzProvider` is not `Debug`, so match rather than `.expect`.
        match super::build_musicbrainz(&block) {
            Ok(None) => {}
            Ok(Some(_)) => panic!("no user_agent must fail closed (Ok(None))"),
            Err(err) => panic!("absent UA must not error: {err}"),
        }
    }

    #[tokio::test]
    async fn build_musicbrainz_with_user_agent_builds() {
        // Async: `MusicBrainzProvider::create` spawns the rate-limiter refill
        // task, which needs a tokio runtime.
        let block = crate::config::MusicBrainzBlock {
            user_agent: Some("cider/0.1.0 (you@example.com)".to_owned()),
            base_url: None,
        };
        match super::build_musicbrainz(&block) {
            Ok(Some(_)) => {}
            Ok(None) => panic!("a configured user_agent must build a provider"),
            Err(err) => panic!("configured UA must build: {err}"),
        }
    }

    #[test]
    fn build_musicbrainz_rejects_non_https_non_loopback_base_url() {
        let block = crate::config::MusicBrainzBlock {
            user_agent: Some("cider/0.1.0 (you@example.com)".to_owned()),
            base_url: Some("http://evil.example.com/ws/2/".to_owned()),
        };
        match super::build_musicbrainz(&block) {
            Err(err) => assert!(err.contains("must be https"), "got {err}"),
            Ok(_) => panic!("http non-loopback base must be rejected"),
        }
    }

    #[test]
    fn require_secure_base_url_accepts_https_and_loopback_http() {
        let https = url::Url::parse("https://musicbrainz.org/ws/2/").expect("url");
        assert!(super::require_secure_base_url(&https).is_ok());
        let loopback = url::Url::parse("http://127.0.0.1:1234/ws/2/").expect("url");
        assert!(super::require_secure_base_url(&loopback).is_ok());
        let localhost = url::Url::parse("http://localhost:1234/ws/2/").expect("url");
        assert!(super::require_secure_base_url(&localhost).is_ok());
        let cleartext = url::Url::parse("http://mirror.example.com/ws/2/").expect("url");
        assert!(super::require_secure_base_url(&cleartext).is_err());
    }

    #[tokio::test]
    async fn loop_claim_treats_missing_grab_row_as_untargeted() {
        use cider_core::MediaType;

        use crate::acquire::{LoopClaim, loop_claim};

        let TestStorage { storage, dir: _dir } = storage().await;
        // No grab history row for this handle: a genuinely untargeted download is
        // claimed by every loop for its own title match.
        assert!(
            matches!(
                loop_claim(&storage, 1, "unknown-handle", MediaType::Movies).await,
                LoopClaim::Untargeted(None)
            ),
            "a successful read with no row is untargeted, not skipped",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn loop_claim_skips_on_a_grab_history_read_error() {
        use cider_core::MediaType;

        use crate::acquire::{LoopClaim, loop_claim};

        let TestStorage { storage, dir: _dir } = storage().await;
        // Closing the pool turns every subsequent query into an Err — a transient
        // DB read failure. The loop must skip this download (retry next tick),
        // not fall through to the untargeted title-match path and cross-process it.
        storage.close().await;
        assert!(
            matches!(
                loop_claim(&storage, 1, "any-handle", MediaType::Movies).await,
                LoopClaim::Skip
            ),
            "a grab-history read error must skip, not be treated as untargeted",
        );
    }

    #[tokio::test]
    async fn loop_claim_resolves_the_grab_of_the_completing_client_not_a_shared_handle() {
        use cider_core::{GrabTargetKind, MediaType};
        use cider_storage::{GrabTarget, NewGrab};

        use crate::acquire::{LoopClaim, loop_claim};

        // Two clients hold the same info-hash, each grabbed for a different
        // movie. The import loop that completed a download on client 1 must claim
        // client 1's movie, and client 2's must claim client 2's — resolving by the
        // handle alone would hand both loops whichever grab was recorded most
        // recently.
        let TestStorage { storage, dir: _dir } = storage().await;
        let insert = |client: i64, release: &str, movie_id: i64, at_secs: i64| {
            let storage = &storage;
            let release = release.to_owned();
            async move {
                let movie = GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: movie_id,
                };
                seed_title(storage, movie).await;
                storage
                    .grab_history()
                    .insert(&NewGrab {
                        download_client: client,
                        external_id: Some("hash-shared".to_owned()),
                        media_target: Some(movie),
                        ..test_util::new_grab(&release, "Shared.Hash.1080p", at_secs)
                    })
                    .await
                    .expect("insert grab");
            }
        };
        // Client 2's grab is the newer one — a handle-only lookup would return it
        // for both clients.
        insert(1, "rid-c1", 100, 1_000).await;
        insert(2, "rid-c2", 200, 2_000).await;

        assert!(
            matches!(
                loop_claim(&storage, 1, "hash-shared", MediaType::Movies).await,
                LoopClaim::Claim(claimed) if claimed.target_id == 100,
            ),
            "client 1's completed download claims client 1's movie",
        );
        assert!(
            matches!(
                loop_claim(&storage, 2, "hash-shared", MediaType::Movies).await,
                LoopClaim::Claim(claimed) if claimed.target_id == 200,
            ),
            "client 2's completed download claims client 2's movie",
        );
        storage.close().await;
    }

    // The metadata provider is never reached by the library read surface, so it needs no live server.
    async fn collaborators_with_blocked_client() -> (Arc<MovieCollaborators>, Storage, TempDir) {
        let TestStorage { storage, dir } = storage().await;
        storage
            .download_clients()
            .create(&test_util::new_download_client(
                "local qbit",
                DownloadClientKind::Qbittorrent,
                "http://192.168.1.10:8080",
            ))
            .await
            .expect("seed a private-url download client");
        let (bus, dispatcher) =
            cider_events::EventBus::start(cider_events::BusConfig::default(), Vec::new())
                .expect("event bus");
        // Keep the dispatcher alive for the bus handle's lifetime — the test
        // process is short-lived and this avoids threading the guard through
        // every caller (the `requests.rs` tempdir precedent).
        std::mem::forget(dispatcher);
        let provider = || {
            TmdbProvider::create(TmdbConfig::new("test-key".to_owned()).expect("config"))
                .expect("provider")
        };
        let collaborators = Arc::new(MovieCollaborators::from_parts(
            storage.clone(),
            provider(),
            Arc::new(bus),
            cider_search::AdapterCache::default(),
        ));
        (collaborators, storage, dir)
    }

    #[tokio::test]
    async fn the_library_read_surface_still_serves_with_an_egress_blocked_client() {
        // `get` / `list` / `history` never build a download
        // client, so a blocked stored row must not turn `GET /api/movies` into a
        // 400. A library list must never fail because the download client is
        // unusable.
        let (collaborators, storage, _dir) = collaborators_with_blocked_client().await;

        let listed = MovieLibrary::list(
            collaborators.as_ref(),
            &cider_storage::MovieFilter::default(),
        )
        .await
        .expect("the movie list still serves with an egress-blocked download client");
        assert_eq!(
            Vec::<cider_storage::TrackedMovie>::new(),
            listed,
            "an empty library lists empty, not an error",
        );
        MovieLibrary::get(collaborators.as_ref(), 1)
            .await
            .expect("a movie read still serves with an egress-blocked download client");
        // No movie 1 exists, so history answers MovieNotFound from storage — the
        // answer this regression guards is that it is never an egress error.
        let history = MovieLibrary::history(collaborators.as_ref(), 1).await;
        assert!(
            matches!(
                history,
                Err(cider_import::ImportError::MovieNotFound { id: 1 })
            ),
            "movie history answers from storage with an egress-blocked download client, got {history:?}",
        );
        storage.close().await;
    }
}
