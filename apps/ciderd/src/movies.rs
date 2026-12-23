//! Movie-library composition: the seams the `cider-import` `MovieService` needs,
//! wired from owned adapters.
//!
//! The API may not name the adapter crates (`cider-metadata`, `cider-download`,
//! `cider-mediaserver`) the movie collaborators come from, so the composition
//! root holds them.

mod acquisition;
mod import;

use acquisition::MovieAcquisition;
pub use acquisition::run_search_loop;

use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;

use cider_core::{
    GrabTargetKind, ImdbId, Movie, MovieCandidate, MovieDetail, MovieHistory, TargetSummary, TmdbId,
};
use cider_download::FileSelection;
use cider_events::{Event, EventBus, MediaGrabbed};
use cider_import::settle::fingerprint::Program;
use cider_import::{
    AddMovie, AdoptionLock, GrabRequest, ImportError, MovieMetadataService, MoviePatch,
    MovieSearchPort, MovieService, SearchResult,
};
use cider_mediaserver::{JellyfinClient, LibraryNotifier, PlexClient};
use cider_metadata::tmdb::TmdbProvider;
use cider_metadata::{Freshness, MovieMetadataProviderCore};
use cider_search::{
    AdapterCache, GrabRelease, PushRequest, PushTarget, ReleaseSearchView, SearchService,
};
use cider_storage::{GrabTarget, GrabbedBy, MovieFilter, Storage, TrackedMovie};

use crate::acquire::{self, ClientRouter, StoredClients, VIDEO_TRANSPORTS, engine};
use crate::adapters;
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
            notifiers: adapters::media_servers(plex, jellyfin),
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

#[cfg(test)]
mod test;

#[cfg(test)]
mod test_support;
