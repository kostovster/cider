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
    MovieMetadataService, MoviePatch, MovieSearchPort, MovieService, SearchResult, reference,
    settle,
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
use crate::acquire::strategy::{
    Candidate, GrabFailure, MatchPolicy, MediaAcquisition, PlanOutcome, TickMetrics,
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
        }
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
    type LeftToOthers = ();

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
                *better == now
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
    ) -> Result<(), GrabFailure<()>> {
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
        .map_err(GrabFailure::from)
    }

    async fn record_grab_failure(
        &self,
        sub: &MovieSub,
        _release: &ReleaseView,
        _left_to_others: (),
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
mod acceptance_test;

#[cfg(test)]
mod search_loop_test;

#[cfg(test)]
mod test;
