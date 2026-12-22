//! The [`MovieLibrary`] port — the object-safe seam the movie routes drive.
//!
//! The API crate is forbidden from naming
//! `cider-metadata`, the adapter crate the metadata provider comes from, by the
//! `xtask deps:check` allowlist — the API layer sees orchestrators, storage,
//! and events only.
//!
//! So the API depends on this trait, not on `MovieService` directly.

use async_trait::async_trait;
use jiff::Timestamp;

use cider_core::{ImdbId, Movie, MovieCandidate, MovieDetail, MovieHistory, TmdbId};
use cider_import::{AddMovie, ImportError, MoviePatch, SearchResult};
use cider_search::ReleaseSearchView;
use cider_storage::{MovieFilter, TrackedMovie};

/// The movie-library operations the REST surface drives.
#[async_trait]
pub trait MovieLibrary: Send + Sync {
    /// Search the metadata provider for movies matching `query`.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a provider failure.
    async fn lookup(
        &self,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<MovieCandidate>, ImportError>;

    /// Fetch the full metadata record for a TMDB id.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a provider failure (including not-found).
    async fn detail(&self, tmdb_id: TmdbId) -> Result<MovieDetail, ImportError>;

    /// Resolve a movie by its IMDb id, `None` when the provider has no link.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a provider failure.
    async fn detail_by_imdb(&self, imdb_id: &ImdbId) -> Result<Option<MovieDetail>, ImportError>;

    /// Add a movie from a TMDB id under the requested library placement.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a provider or persistence failure.
    async fn add(&self, request: &AddMovie, now: Timestamp) -> Result<Movie, ImportError>;

    /// Fetch a tracked movie by id, paired with its last-import time, or `None`
    /// when absent.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn get(&self, id: i64) -> Result<Option<TrackedMovie>, ImportError>;

    /// List tracked movies matching `filter`, each paired with its last-import
    /// time.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn list(&self, filter: &MovieFilter) -> Result<Vec<TrackedMovie>, ImportError>;

    /// Apply a partial update to a movie's editable placement, `None` when no
    /// movie has `id`. A `None` field in the patch is left unchanged.
    ///
    /// # Errors
    /// Returns [`ImportError::InvalidReference`] when the patch names a root
    /// folder / quality profile that is absent or of the wrong media type, or
    /// [`ImportError`] on a persistence failure.
    async fn update(&self, id: i64, patch: &MoviePatch) -> Result<Option<Movie>, ImportError>;

    /// Read a movie's history, newest first.
    ///
    /// # Errors
    /// Returns [`ImportError::MovieNotFound`] when absent, or [`ImportError`] on
    /// a persistence failure.
    async fn history(&self, movie_id: i64) -> Result<Vec<MovieHistory>, ImportError>;

    /// Delete a movie and its files / history rows (FKs cascade). With
    /// `delete_from_disk` its files are removed first, only when every one lies
    /// in a movies root folder.
    ///
    /// # Errors
    /// Returns [`ImportError::MovieNotFound`] when absent,
    /// [`ImportError::File`] when a file lies outside them or cannot be removed
    /// (the rows are kept), or [`ImportError`] on a persistence failure.
    async fn delete(&self, id: i64, delete_from_disk: bool) -> Result<(), ImportError>;

    /// The operator's search for movie `id`: its ranked releases and the
    /// indexers that failed, whatever its release dates say.
    ///
    /// # Errors
    /// Returns [`ImportError::MovieNotFound`] when absent, or a search failure.
    async fn search(&self, id: i64, now: Timestamp) -> Result<ReleaseSearchView, ImportError>;

    /// Grab a chosen release for movie `id`.
    ///
    /// # Errors
    /// Returns [`ImportError::MovieNotFound`] when absent, or a grab failure.
    async fn grab(
        &self,
        id: i64,
        release: &SearchResult,
        now: Timestamp,
    ) -> Result<Option<String>, ImportError>;

    /// Refresh movie `id`'s metadata from its provider,
    /// returning the refreshed movie.
    ///
    /// # Errors
    /// Returns [`ImportError::MovieNotFound`] when no movie has `id`,
    /// [`ImportError::Metadata`] on a provider failure (including the provider no
    /// longer knowing the `tmdb_id`), or [`ImportError`] on a persistence
    /// failure.
    async fn refresh_movie(&self, id: i64, now: Timestamp) -> Result<Movie, ImportError>;

    /// Auto-grab movie `id` right now if it is wanted: monitored, out by its
    /// first release, and either file-less or below its profile's cutoff with a
    /// better copy to look for. Returns the run tally (`considered` is `1` when
    /// the movie was wanted, `0` when it was already satisfied), or `None` when
    /// no movie has `id`.
    ///
    /// # Errors
    /// Returns [`ImportError::Download`] when no download client is enabled, or
    /// [`ImportError`] on a persistence / search failure.
    async fn search_missing(
        &self,
        id: i64,
        now: Timestamp,
    ) -> Result<Option<crate::search_missing::SearchMissingSummary>, ImportError>;
}
