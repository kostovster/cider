//! `MovieService` — the movies-library orchestrator.
//!
//! It depends on the `MovieMetadataProviderCore` trait and
//! the [`MovieSearchPort`] trait, never on the concrete TMDB adapter or on the
//! sibling `cider-search` crate — both are wired in `apps/ciderd`.

use std::path::PathBuf;

use jiff::Timestamp;

use cider_core::{LanguageCode, MediaType, Movie, MovieHistory, TmdbId};
use cider_metadata::{Freshness, MovieMetadataProviderCore};
use cider_storage::{GrabbedBy, LeftDownloads, MovieMetadataPatch, MovieUpdate, NewMovie, Storage};

use crate::error::ImportError;
use crate::place::{self, TitleLevel};
use crate::ports::{GrabRequest, MovieSearchPort, SearchResult};
use crate::reference;

/// What an add request must supply beyond the TMDB id.
///
/// Which root and profile the movie lands under and whether it starts
/// monitored; the library record's metadata fields come from the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddMovie {
    /// TMDB id to fetch and persist.
    pub tmdb_id: TmdbId,
    /// Root folder the movie's files live under.
    pub root_folder_id: i64,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Whether the movie starts in the search loop.
    pub monitored: bool,
}

/// A partial update to a tracked movie's editable placement fields.
///
/// Mirrors [`AddMovie`] on the write path: a `None` field is left unchanged, a
/// `Some` replaces it. Identity (`tmdb_id`), metadata, and file-derived state
/// are not editable here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MoviePatch {
    /// New monitored flag, or `None` to leave unchanged.
    pub monitored: Option<bool>,
    /// New root folder, or `None` to leave unchanged.
    pub root_folder_id: Option<i64>,
    /// New quality profile, or `None` to leave unchanged.
    pub quality_profile_id: Option<i64>,
}

/// The movies-library orchestrator. Cheap to construct (borrows its
/// collaborators); built per request by the API layer or held for the
/// import loop.
pub struct MovieService<'a> {
    metadata: &'a dyn MovieMetadataProviderCore,
    storage: &'a Storage,
    search: &'a dyn MovieSearchPort,
}

impl<'a> MovieService<'a> {
    #[must_use]
    pub const fn new(
        metadata: &'a dyn MovieMetadataProviderCore,
        storage: &'a Storage,
        search: &'a dyn MovieSearchPort,
    ) -> Self {
        Self {
            metadata,
            storage,
            search,
        }
    }

    /// Add a movie: fetch its TMDB detail, then persist a library record under the
    /// requested root and profile. The metadata fields come from the
    /// provider; the operator chooses the library placement.
    ///
    /// # Errors
    /// - [`ImportError::Metadata`] when the TMDB fetch fails.
    /// - [`ImportError::Storage`] when the insert fails (e.g. a duplicate
    ///   `tmdb_id`, or an unknown root/profile FK).
    pub async fn add(&self, request: &AddMovie, now: Timestamp) -> Result<Movie, ImportError> {
        let detail = self
            .metadata
            .get_movie(request.tmdb_id, Freshness::Cached)
            .await?;
        let new_movie = NewMovie {
            tmdb_id: request.tmdb_id,
            imdb_id: detail.imdb_id,
            title: detail.title,
            original_title: detail.original_title,
            original_language: detail.language.as_deref().and_then(LanguageCode::parse),
            year: detail.year,
            runtime_minutes: detail.runtime_minutes,
            overview: detail.overview,
            genres: detail.genres,
            poster_url: detail.poster_url,
            backdrop_url: detail.backdrop_url,
            monitored: request.monitored,
            root_folder_id: request.root_folder_id,
            quality_profile_id: request.quality_profile_id,
            in_cinemas_at: detail.in_cinemas_at,
            digital_release_at: detail.digital_release_at,
            physical_release_at: detail.physical_release_at,
            added_at: now,
        };
        Ok(self.storage.movies().create(&new_movie).await?)
    }

    /// Apply a partial update to a movie's editable placement and return the
    /// updated record, or `None` when no movie has `id`. A `None` field in the
    /// patch is left unchanged.
    ///
    /// # Errors
    /// - [`ImportError::InvalidReference`] when a named root folder or quality
    ///   profile is absent or belongs to a different media type.
    /// - [`ImportError::Storage`] on a persistence failure.
    pub async fn update(&self, id: i64, patch: &MoviePatch) -> Result<Option<Movie>, ImportError> {
        if let Some(root_folder_id) = patch.root_folder_id {
            reference::require_root_folder(self.storage, root_folder_id, MediaType::Movies).await?;
        }
        if let Some(quality_profile_id) = patch.quality_profile_id {
            reference::require_quality_profile(self.storage, quality_profile_id, MediaType::Movies)
                .await?;
        }
        Ok(self
            .storage
            .movies()
            .update(
                id,
                &MovieUpdate {
                    monitored: patch.monitored,
                    quality_profile_id: patch.quality_profile_id,
                    root_folder_id: patch.root_folder_id,
                },
            )
            .await?)
    }

    async fn remove_movie_files_from_disk(&self, movie_id: i64) -> Result<(), ImportError> {
        let roots = self
            .storage
            .root_folders()
            .paths_for(MediaType::Movies)
            .await?;
        let paths: Vec<PathBuf> = self
            .storage
            .movie_files()
            .by_movie(movie_id)
            .await?
            .into_iter()
            .map(|file| PathBuf::from(file.path))
            .collect();
        place::delete_from_library(TitleLevel::Movie, roots, paths)
            .await
            .map_err(ImportError::from)
    }

    /// Read a movie's history, newest first.
    ///
    /// # Errors
    /// - [`ImportError::MovieNotFound`] when no movie has `movie_id`.
    /// - [`ImportError::Storage`] on a persistence failure.
    pub async fn history(&self, movie_id: i64) -> Result<Vec<MovieHistory>, ImportError> {
        if self.storage.movies().by_id(movie_id).await?.is_none() {
            return Err(ImportError::MovieNotFound { id: movie_id });
        }
        Ok(self.storage.movie_history().by_movie(movie_id).await?)
    }

    /// Delete a movie and its `movie_files` / history rows. With
    /// `delete_from_disk` its files are removed first, only when every one lies
    /// in a movies root folder. Answers the downloads its open grabs left, for
    /// the caller to remove.
    ///
    /// # Errors
    /// - [`ImportError::MovieNotFound`] when no movie has `id`.
    /// - [`ImportError::File`] when a file lies in no movies root folder (nothing
    ///   is removed) or cannot be removed (files already removed stay gone). The
    ///   rows are kept either way; a retry finishes the delete once every file
    ///   is in a reachable root folder and can be removed.
    /// - [`ImportError::Storage`] on a persistence failure.
    pub async fn delete(
        &self,
        id: i64,
        delete_from_disk: bool,
    ) -> Result<LeftDownloads, ImportError> {
        if self.storage.movies().by_id(id).await?.is_none() {
            return Err(ImportError::MovieNotFound { id });
        }
        if delete_from_disk {
            self.remove_movie_files_from_disk(id).await?;
        }
        self.storage
            .movies()
            .delete(id)
            .await
            .map_err(ImportError::from)
    }

    /// Grab the release `by` chose for movie `id`, recorded in the movie's
    /// history, and return the client handle id when reported.
    ///
    /// # Errors
    /// - [`ImportError::MovieNotFound`] when no movie has `id`.
    /// - [`ImportError`] from the grab seam or the history write.
    pub async fn grab(
        &self,
        id: i64,
        release: &SearchResult,
        by: GrabbedBy,
        now: Timestamp,
    ) -> Result<Option<String>, ImportError> {
        let movie = self
            .storage
            .movies()
            .by_id(id)
            .await?
            .ok_or(ImportError::MovieNotFound { id })?
            .movie;
        let external_id = self
            .search
            .grab(
                &GrabRequest {
                    movie_id: movie.id,
                    release_id: release.release_id.clone(),
                    title: release.title.clone(),
                    download_url: release.download_url.clone(),
                    indexer: release.tracker.clone(),
                    by,
                },
                now.as_second(),
            )
            .await?;
        self.storage
            .movie_history()
            .insert(&cider_storage::NewMovieHistory {
                movie_id: movie.id,
                event: cider_core::MovieHistoryKind::Grabbed,
                detail: Some(release.title.clone()),
                created_at: now,
            })
            .await?;
        Ok(external_id)
    }
}

/// Metadata-only movie operations — a borrowing orchestrator over just the
/// metadata provider and storage.
///
/// Splitting it out of [`MovieService`] keeps the refresh path constructible
/// without a download client.
pub struct MovieMetadataService<'a> {
    metadata: &'a dyn MovieMetadataProviderCore,
    storage: &'a Storage,
}

impl<'a> MovieMetadataService<'a> {
    #[must_use]
    pub const fn new(metadata: &'a dyn MovieMetadataProviderCore, storage: &'a Storage) -> Self {
        Self { metadata, storage }
    }

    /// Refresh a tracked movie's metadata from its provider: load
    /// the movie by `id`, re-fetch its TMDB detail by the stored `tmdb_id`,
    /// overwrite the metadata columns, stamp `metadata_refreshed_at`, and return
    /// the refreshed movie.
    ///
    /// The operator-owned placement (`monitored`, root and profile) and
    /// the identity (`tmdb_id`) are never touched.
    ///
    /// # Errors
    /// - [`ImportError::MovieNotFound`] when no movie has `id`.
    /// - [`ImportError::Metadata`] when the TMDB re-fetch fails (including a
    ///   [`MetadataError::NotFound`](cider_metadata::MetadataError::NotFound) for
    ///   a `tmdb_id` the provider no longer knows).
    /// - [`ImportError::Storage`] when the update fails.
    pub async fn refresh(&self, id: i64, now: Timestamp) -> Result<Movie, ImportError> {
        let movie = self
            .storage
            .movies()
            .by_id(id)
            .await?
            .ok_or(ImportError::MovieNotFound { id })?
            .movie;
        let detail = self
            .metadata
            .get_movie(movie.tmdb_id, Freshness::Fresh)
            .await?;
        let patch = MovieMetadataPatch::from(detail);
        self.storage
            .movies()
            .update_metadata(id, &patch, now)
            .await?
            .ok_or(ImportError::MovieNotFound { id })
    }
}

#[cfg(test)]
mod test;
