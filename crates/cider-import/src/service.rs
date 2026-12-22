//! `MovieService` — the movies-library orchestrator.
//!
//! It depends on the `MovieMetadataProviderCore` trait and
//! the [`MovieSearchPort`] trait, never on the concrete TMDB adapter or on the
//! sibling `cider-search` crate — both are wired in `apps/ciderd`.

use std::path::PathBuf;

use jiff::Timestamp;

use cider_core::{LanguageCode, MediaType, Movie, MovieHistory, TmdbId};
use cider_metadata::{Freshness, MovieMetadataProviderCore};
use cider_storage::{GrabbedBy, MovieMetadataPatch, MovieUpdate, NewMovie, Storage};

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
    /// in a movies root folder.
    ///
    /// # Errors
    /// - [`ImportError::MovieNotFound`] when no movie has `id`.
    /// - [`ImportError::File`] when a file lies in no movies root folder (nothing
    ///   is removed) or cannot be removed (files already removed stay gone). The
    ///   rows are kept either way; a retry finishes the delete once every file
    ///   is in a reachable root folder and can be removed.
    /// - [`ImportError::Storage`] on a persistence failure.
    pub async fn delete(&self, id: i64, delete_from_disk: bool) -> Result<(), ImportError> {
        if self.storage.movies().by_id(id).await?.is_none() {
            return Err(ImportError::MovieNotFound { id });
        }
        if delete_from_disk {
            self.remove_movie_files_from_disk(id).await?;
        }
        self.storage.movies().delete(id).await?;
        Ok(())
    }

    /// Grab the release `by` chose for movie `id`: push it to the download
    /// client that takes it, which records the grab, then record a `Grabbed`
    /// movie history row, and return the client handle id when reported.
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;
    use std::path::Path;

    use async_trait::async_trait;
    use tempfile::TempDir;

    use cider_core::{
        ImdbId, LanguageCode, MediaType, Movie, MovieDetail, ProfileLanguage, QualityProfile,
        QualityTier, TmdbId,
    };
    use cider_metadata::MetadataError;
    use cider_storage::test_util::{TestStorage, at, movie_file, storage};
    use cider_storage::{NewMovie, NewQualityProfile, NewRootFolder, Storage};
    use cider_test_support::fake_metadata::MovieCall;
    use cider_test_support::{FakeFailure, FakeMetadataProvider};

    use super::{AddMovie, MovieMetadataService, MoviePatch, MovieService};
    use crate::error::ImportError;
    use crate::fs::FileOpError;
    use crate::ports::{GrabRequest, MovieSearchPort};

    // The update and delete paths never read metadata.
    fn unused_metadata() -> FakeMetadataProvider {
        [MovieCall::Search, MovieCall::Movie, MovieCall::MovieByImdb]
            .into_iter()
            .fold(FakeMetadataProvider::new(), |fake, call| {
                fake.failing(
                    call,
                    FakeFailure::AuthFailed("metadata not used in this test".to_owned()),
                )
            })
    }

    // A search port that errors on every call — the update/delete paths never search or grab.
    struct UnusedSearch;

    #[async_trait]
    impl MovieSearchPort for UnusedSearch {
        async fn grab(
            &self,
            _request: &GrabRequest,
            _now_unix: i64,
        ) -> Result<Option<String>, ImportError> {
            Err(ImportError::MovieNotFound { id: -1 })
        }
    }

    struct Fixture {
        storage: Storage,
        metadata: FakeMetadataProvider,
        search: UnusedSearch,
        _dir: TempDir,
    }

    impl Fixture {
        async fn new() -> Self {
            let TestStorage { storage, dir } = storage().await;
            Self {
                storage,
                metadata: unused_metadata(),
                search: UnusedSearch,
                _dir: dir,
            }
        }

        fn service(&self) -> MovieService<'_> {
            MovieService::new(&self.metadata, &self.storage, &self.search)
        }
    }

    async fn movie_fixtures(storage: &Storage) -> (i64, i64) {
        movie_fixtures_at(storage, "/data/movies").await
    }

    async fn movie_fixtures_at(storage: &Storage, root_path: &str) -> (i64, i64) {
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: root_path.to_owned(),
                media_type: MediaType::Movies,
                created_at: at(1),
            })
            .await
            .expect("root folder");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: "HD".to_owned(),
                    media_type: MediaType::Movies,
                    allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                    preferred_order: vec![QualityTier::WebDl1080p],
                    upgrade_allowed: true,
                    cutoff: QualityTier::WebDl1080p,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("quality profile");
        (root.id, profile.id)
    }

    async fn seed_movie(storage: &Storage, root_folder_id: i64, quality_profile_id: i64) -> Movie {
        storage
            .movies()
            .create(&NewMovie {
                tmdb_id: TmdbId::try_from(550_u32).expect("tmdb"),
                imdb_id: None,
                title: "Fight Club".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(1999),
                runtime_minutes: None,
                overview: None,
                genres: Vec::new(),
                poster_url: None,
                backdrop_url: None,
                monitored: true,
                root_folder_id,
                quality_profile_id,
                in_cinemas_at: None,
                digital_release_at: None,
                physical_release_at: None,
                added_at: at(2),
            })
            .await
            .expect("movie")
    }

    // A TMDB detail that differs from `seed_movie`'s stored record in every metadata field.
    fn refreshed_detail() -> MovieDetail {
        MovieDetail {
            title: "Fight Club (Director's Cut)".to_owned(),
            original_title: Some("Der Fight Club".to_owned()),
            year: Some(2000),
            runtime_minutes: Some(151),
            imdb_id: Some(ImdbId::try_from("tt0137523").expect("valid imdb id")),
            overview: Some("A refreshed synopsis.".to_owned()),
            genres: vec!["Drama".to_owned()],
            in_cinemas_at: Some(at(1_500)),
            digital_release_at: Some(at(1_600)),
            physical_release_at: Some(at(1_700)),
            poster_url: url::Url::parse("https://image.tmdb.org/new-p.jpg").ok(),
            backdrop_url: url::Url::parse("https://image.tmdb.org/new-b.jpg").ok(),
            language: Some("en".to_owned()),
            trailer_key: None,
            cast: Vec::new(),
            certification: None,
        }
    }

    // Refresh re-fetches the stored tmdb_id, overwrites the metadata
    // columns from the fresh detail, and preserves the operator-owned placement.
    // The whole-value assertion proves both halves: every metadata field is the
    // detail's, every placement / identity field is the seeded movie's.
    #[tokio::test]
    async fn refresh_overwrites_metadata_and_preserves_placement() {
        let fx = Fixture::new().await;
        let (root, profile) = movie_fixtures(&fx.storage).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        let metadata = FakeMetadataProvider::new().with_movie(movie.tmdb_id, refreshed_detail());
        let service = MovieMetadataService::new(&metadata, &fx.storage);
        let refreshed = service
            .refresh(movie.id, at(9_000))
            .await
            .expect("refresh a movie whose provider knows it");
        let detail = refreshed_detail();
        let expected = Movie {
            imdb_id: detail.imdb_id,
            title: detail.title,
            original_title: detail.original_title,
            original_language: LanguageCode::parse("en"),
            year: detail.year,
            runtime_minutes: detail.runtime_minutes,
            overview: detail.overview,
            genres: detail.genres,
            poster_url: detail.poster_url,
            backdrop_url: detail.backdrop_url,
            in_cinemas_at: detail.in_cinemas_at,
            digital_release_at: detail.digital_release_at,
            physical_release_at: detail.physical_release_at,
            ..movie
        };
        assert_eq!(expected, refreshed);
    }

    #[tokio::test]
    async fn add_stores_the_tmdb_original_language() {
        let fx = Fixture::new().await;
        let (root, profile) = movie_fixtures(&fx.storage).await;
        let metadata = FakeMetadataProvider::new().with_movie(
            TmdbId::try_from(550_u32).expect("tmdb"),
            MovieDetail {
                language: Some("ko".to_owned()),
                ..refreshed_detail()
            },
        );
        let service = MovieService::new(&metadata, &fx.storage, &fx.search);

        let added = service
            .add(
                &AddMovie {
                    tmdb_id: TmdbId::try_from(550_u32).expect("tmdb"),
                    root_folder_id: root,
                    quality_profile_id: profile,
                    monitored: true,
                },
                at(9_000),
            )
            .await
            .expect("add a movie its provider knows");
        let stored = fx
            .storage
            .movies()
            .by_id(added.id)
            .await
            .expect("read the movie")
            .expect("the added movie");

        assert_eq!(
            (LanguageCode::parse("ko"), LanguageCode::parse("ko")),
            (added.original_language, stored.movie.original_language),
            "the add stores the TMDB detail's original language",
        );
    }

    // Refresh is metadata-only — it runs through a
    // `MovieMetadataService` that carries no download client (nor search / events
    // / plex) at all, proving the refresh path is decoupled from the grab/import
    // collaborators and needs no enabled download client.
    #[tokio::test]
    async fn refresh_via_metadata_service_needs_no_download_client() {
        let fx = Fixture::new().await;
        let (root, profile) = movie_fixtures(&fx.storage).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        let metadata = FakeMetadataProvider::new().with_movie(movie.tmdb_id, refreshed_detail());
        // Only the provider + storage — the metadata-only service takes no
        // download client, so this cannot compile if refresh regained the coupling.
        let refreshed = MovieMetadataService::new(&metadata, &fx.storage)
            .refresh(movie.id, at(9_000))
            .await
            .expect("metadata-only refresh succeeds with no download client");
        assert_eq!(refreshed_detail().title, refreshed.title);
        assert_eq!(
            movie.tmdb_id, refreshed.tmdb_id,
            "identity is preserved by a metadata-only refresh",
        );
    }

    // A provider that no longer knows the stored tmdb_id surfaces as a
    // typed metadata error (which the API maps to 502), never a panic.
    #[tokio::test]
    async fn refresh_provider_not_found_is_a_typed_metadata_error() {
        let fx = Fixture::new().await;
        let (root, profile) = movie_fixtures(&fx.storage).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        let metadata = FakeMetadataProvider::new();
        let service = MovieMetadataService::new(&metadata, &fx.storage);
        let err = service
            .refresh(movie.id, at(9_000))
            .await
            .expect_err("a provider not-found must surface, not panic");
        assert!(
            matches!(err, ImportError::Metadata(MetadataError::NotFound)),
            "a provider not-found is a typed metadata error, got {err:?}",
        );
    }

    // Refreshing a movie id that is not in the library is MovieNotFound
    // (which the API maps to 404), distinct from the provider not-found case.
    #[tokio::test]
    async fn refresh_unknown_movie_is_movie_not_found() {
        let fx = Fixture::new().await;
        let metadata = FakeMetadataProvider::new();
        let service = MovieMetadataService::new(&metadata, &fx.storage);
        let err = service
            .refresh(9_999, at(9_000))
            .await
            .expect_err("an unknown movie id must be MovieNotFound");
        assert!(matches!(err, ImportError::MovieNotFound { id: 9_999 }));
    }

    #[tokio::test]
    async fn update_rejects_unknown_root_folder() {
        let fx = Fixture::new().await;
        let (root, profile) = movie_fixtures(&fx.storage).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        let err = fx
            .service()
            .update(
                movie.id,
                &MoviePatch {
                    root_folder_id: Some(9_999),
                    ..MoviePatch::default()
                },
            )
            .await
            .expect_err("unknown root folder must be rejected");
        assert!(
            matches!(
                err,
                ImportError::InvalidReference {
                    kind: "root_folder",
                    ..
                }
            ),
            "an absent root folder is an InvalidReference, got {err:?}",
        );
    }

    #[tokio::test]
    async fn update_rejects_wrong_media_type_root_folder() {
        let fx = Fixture::new().await;
        let (root, profile) = movie_fixtures(&fx.storage).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        let tv_root = fx
            .storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/tv".to_owned(),
                media_type: MediaType::Tv,
                created_at: at(1),
            })
            .await
            .expect("tv root");
        let err = fx
            .service()
            .update(
                movie.id,
                &MoviePatch {
                    root_folder_id: Some(tv_root.id),
                    ..MoviePatch::default()
                },
            )
            .await
            .expect_err("a tv root folder must be rejected for a movie");
        assert!(
            matches!(
                err,
                ImportError::InvalidReference {
                    kind: "root_folder",
                    ..
                }
            ),
            "a wrong-media-type root folder is an InvalidReference, got {err:?}",
        );
    }

    #[tokio::test]
    async fn update_rejects_unknown_quality_profile() {
        let fx = Fixture::new().await;
        let (root, profile) = movie_fixtures(&fx.storage).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        let err = fx
            .service()
            .update(
                movie.id,
                &MoviePatch {
                    quality_profile_id: Some(9_999),
                    ..MoviePatch::default()
                },
            )
            .await
            .expect_err("unknown quality profile must be rejected");
        assert!(
            matches!(
                err,
                ImportError::InvalidReference {
                    kind: "quality_profile",
                    ..
                }
            ),
            "an absent profile is an InvalidReference, got {err:?}",
        );
    }

    #[tokio::test]
    async fn update_rejects_wrong_media_type_quality_profile() {
        let fx = Fixture::new().await;
        let (root, profile) = movie_fixtures(&fx.storage).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        let tv_profile = fx
            .storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: "TV".to_owned(),
                    media_type: MediaType::Tv,
                    allowed: BTreeSet::from([QualityTier::WebDl720p]),
                    preferred_order: vec![QualityTier::WebDl720p],
                    upgrade_allowed: false,
                    cutoff: QualityTier::WebDl720p,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("tv profile");
        let err = fx
            .service()
            .update(
                movie.id,
                &MoviePatch {
                    quality_profile_id: Some(tv_profile.id),
                    ..MoviePatch::default()
                },
            )
            .await
            .expect_err("a tv profile must be rejected for a movie");
        assert!(
            matches!(
                err,
                ImportError::InvalidReference {
                    kind: "quality_profile",
                    ..
                }
            ),
            "a wrong-media-type profile is an InvalidReference, got {err:?}",
        );
    }

    #[tokio::test]
    async fn update_applies_valid_references_and_preserves_untouched_fields() {
        let fx = Fixture::new().await;
        let (root, profile) = movie_fixtures(&fx.storage).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        let other_root = fx
            .storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/movies2".to_owned(),
                media_type: MediaType::Movies,
                created_at: at(1),
            })
            .await
            .expect("other root");
        let updated = fx
            .service()
            .update(
                movie.id,
                &MoviePatch {
                    root_folder_id: Some(other_root.id),
                    ..MoviePatch::default()
                },
            )
            .await
            .expect("update")
            .expect("movie present");
        assert_eq!(other_root.id, updated.root_folder_id);
        // Untouched fields stay identical to the seeded movie.
        assert_eq!(movie.monitored, updated.monitored);
        assert_eq!(movie.quality_profile_id, updated.quality_profile_id);
        assert_eq!(movie.tmdb_id, updated.tmdb_id);
        assert_eq!(movie.title, updated.title);
    }

    #[tokio::test]
    async fn update_unknown_movie_returns_none() {
        let fx = Fixture::new().await;
        let result = fx
            .service()
            .update(
                9_999,
                &MoviePatch {
                    monitored: Some(false),
                    ..MoviePatch::default()
                },
            )
            .await
            .expect("update");
        assert_eq!(None, result, "a patch against an absent movie is None");
    }

    #[tokio::test]
    async fn history_of_unknown_movie_is_not_found() {
        let fx = Fixture::new().await;
        let err = fx
            .service()
            .history(9_999)
            .await
            .expect_err("absent movie must be MovieNotFound");
        assert!(matches!(err, ImportError::MovieNotFound { id: 9_999 }));
    }

    #[tokio::test]
    async fn delete_unknown_movie_is_not_found() {
        let fx = Fixture::new().await;
        let err = fx
            .service()
            .delete(9_999, false)
            .await
            .expect_err("absent movie must be MovieNotFound");
        assert!(matches!(err, ImportError::MovieNotFound { id: 9_999 }));
    }

    #[tokio::test]
    async fn delete_without_disk_leaves_files_and_removes_rows() {
        let dir = TempDir::new().expect("file tempdir");
        let on_disk = dir.path().join("movie.mkv");
        std::fs::write(&on_disk, b"bytes").expect("write file");
        let fx = Fixture::new().await;
        let (root, profile) = movie_fixtures(&fx.storage).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        let file = fx
            .storage
            .movie_files()
            .insert(&movie_file(
                movie.id,
                on_disk.to_string_lossy().into_owned(),
                5,
                QualityTier::WebDl1080p,
                at(3),
            ))
            .await
            .expect("file row");

        fx.service().delete(movie.id, false).await.expect("delete");

        assert!(on_disk.exists(), "default delete leaves the on-disk file");
        assert_eq!(
            None,
            fx.storage.movies().by_id(movie.id).await.expect("by_id")
        );
        assert_eq!(
            None,
            fx.storage
                .movie_files()
                .by_id(file.id)
                .await
                .expect("file by_id"),
            "the file row cascades away with the movie",
        );
    }

    #[tokio::test]
    async fn delete_with_disk_removes_files_and_rows() {
        let dir = TempDir::new().expect("file tempdir");
        let a = dir.path().join("a.mkv");
        let b = dir.path().join("b.mkv");
        std::fs::write(&a, b"a").expect("write a");
        std::fs::write(&b, b"b").expect("write b");
        let fx = Fixture::new().await;
        let (root, profile) = movie_fixtures_at(&fx.storage, &dir.path().to_string_lossy()).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        for path in [&a, &b] {
            fx.storage
                .movie_files()
                .insert(&movie_file(
                    movie.id,
                    path.to_string_lossy().into_owned(),
                    1,
                    QualityTier::WebDl1080p,
                    at(3),
                ))
                .await
                .expect("file row");
        }

        fx.service().delete(movie.id, true).await.expect("delete");

        assert!(
            !a.exists(),
            "delete_from_disk removes the first on-disk file"
        );
        assert!(
            !b.exists(),
            "delete_from_disk removes the second on-disk file"
        );
        assert_eq!(
            None,
            fx.storage.movies().by_id(movie.id).await.expect("by_id")
        );
    }

    #[tokio::test]
    async fn delete_with_disk_removes_no_file_while_another_lies_outside_every_movies_root() {
        let library = TempDir::new().expect("library root");
        let outside = TempDir::new().expect("outside dir");
        let inside = library.path().join("movie.mkv");
        let elsewhere = outside.path().join("movie.part2.mkv");
        std::fs::write(&inside, b"bytes").expect("write inside");
        std::fs::write(&elsewhere, b"bytes").expect("write outside");
        let fx = Fixture::new().await;
        let (root, profile) =
            movie_fixtures_at(&fx.storage, &library.path().to_string_lossy()).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        record_movie_file(&fx.storage, movie.id, &inside).await;
        record_movie_file(&fx.storage, movie.id, &elsewhere).await;

        let refused = fx.service().delete(movie.id, true).await.is_err();

        assert_eq!(
            (true, true, true),
            (refused, inside.exists(), elsewhere.exists()),
            "one file outside every movies root refuses the whole delete before any file goes",
        );
    }

    #[tokio::test]
    async fn delete_with_disk_refuses_a_file_outside_every_movies_root() {
        let library = TempDir::new().expect("library root");
        let outside = TempDir::new().expect("outside dir");
        let elsewhere = outside.path().join("movie.mkv");
        std::fs::write(&elsewhere, b"bytes").expect("write file");
        let fx = Fixture::new().await;
        let (root, profile) =
            movie_fixtures_at(&fx.storage, &library.path().to_string_lossy()).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        record_movie_file(&fx.storage, movie.id, &elsewhere).await;

        let err = fx
            .service()
            .delete(movie.id, true)
            .await
            .expect_err("a file outside every movies root refuses the delete");

        assert_eq!(
            (true, true),
            (
                matches!(err, ImportError::File(FileOpError::OutsideLibrary { .. })),
                elsewhere.exists()
                    && fx
                        .storage
                        .movies()
                        .by_id(movie.id)
                        .await
                        .expect("by_id")
                        .is_some(),
            ),
            "the refusal is typed, the file stays and so do the rows",
        );
    }

    #[tokio::test]
    async fn delete_with_disk_refuses_a_symlinked_folder_out_of_the_movies_root() {
        let library = TempDir::new().expect("library root");
        let outside = TempDir::new().expect("outside dir");
        let target = outside.path().join("movie.mkv");
        std::fs::write(&target, b"bytes").expect("write file");
        let link = library.path().join("Movie (2024)");
        std::os::unix::fs::symlink(outside.path(), &link).expect("symlinked folder");
        let fx = Fixture::new().await;
        let (root, profile) =
            movie_fixtures_at(&fx.storage, &library.path().to_string_lossy()).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        record_movie_file(&fx.storage, movie.id, &link.join("movie.mkv")).await;

        let err =
            fx.service().delete(movie.id, true).await.expect_err(
                "a path leaving the root through a symlinked folder refuses the delete",
            );

        assert_eq!(
            (true, true),
            (
                matches!(err, ImportError::File(FileOpError::OutsideLibrary { .. })),
                target.exists(),
            ),
            "the refusal is typed and the file the link leads to stays",
        );
    }

    async fn record_movie_file(storage: &Storage, movie_id: i64, path: &Path) {
        storage
            .movie_files()
            .insert(&movie_file(
                movie_id,
                path.to_string_lossy().into_owned(),
                5,
                QualityTier::WebDl1080p,
                at(3),
            ))
            .await
            .expect("file row");
    }

    #[tokio::test]
    async fn delete_with_disk_succeeds_when_file_already_gone() {
        let library = TempDir::new().expect("library root");
        let fx = Fixture::new().await;
        let (root, profile) =
            movie_fixtures_at(&fx.storage, &library.path().to_string_lossy()).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        fx.storage
            .movie_files()
            .insert(&movie_file(
                movie.id,
                library
                    .path()
                    .join("already-gone.mkv")
                    .to_string_lossy()
                    .into_owned(),
                1,
                QualityTier::WebDl1080p,
                at(3),
            ))
            .await
            .expect("file row");

        fx.service()
            .delete(movie.id, true)
            .await
            .expect("delete is idempotent on an already-missing file");
        assert_eq!(
            None,
            fx.storage.movies().by_id(movie.id).await.expect("by_id")
        );
    }

    #[tokio::test]
    async fn delete_with_disk_no_files_succeeds() {
        let fx = Fixture::new().await;
        let (root, profile) = movie_fixtures(&fx.storage).await;
        let movie = seed_movie(&fx.storage, root, profile).await;

        fx.service()
            .delete(movie.id, true)
            .await
            .expect("delete with zero files succeeds");
        assert_eq!(
            None,
            fx.storage.movies().by_id(movie.id).await.expect("by_id")
        );
    }

    #[tokio::test]
    async fn delete_with_disk_io_failure_leaves_rows_intact() {
        let dir = TempDir::new().expect("file tempdir");
        let dir_as_file = dir.path().join("a-directory");
        std::fs::create_dir(&dir_as_file).expect("create dir");
        let fx = Fixture::new().await;
        let (root, profile) = movie_fixtures_at(&fx.storage, &dir.path().to_string_lossy()).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        fx.storage
            .movie_files()
            .insert(&movie_file(
                movie.id,
                dir_as_file.to_string_lossy().into_owned(),
                1,
                QualityTier::WebDl1080p,
                at(3),
            ))
            .await
            .expect("file row");

        let err = fx
            .service()
            .delete(movie.id, true)
            .await
            .expect_err("a non-NotFound disk removal error must surface");
        assert!(
            matches!(err, ImportError::File(_)),
            "a disk removal failure is an ImportError::File, got {err:?}",
        );
        assert!(
            fx.storage
                .movies()
                .by_id(movie.id)
                .await
                .expect("by_id")
                .is_some(),
            "the movie row is left intact when disk cleanup fails before the DB delete",
        );
    }

    #[tokio::test]
    async fn delete_with_disk_removes_a_recorded_file_under_another_movies_root() {
        let library = TempDir::new().expect("library root");
        let second = TempDir::new().expect("second movies root");
        let fx = Fixture::new().await;
        let (root, profile) =
            movie_fixtures_at(&fx.storage, &library.path().to_string_lossy()).await;
        fx.storage
            .root_folders()
            .create(&NewRootFolder {
                path: second.path().to_string_lossy().into_owned(),
                media_type: MediaType::Movies,
                created_at: at(1),
            })
            .await
            .expect("second movies root");
        let movie = seed_movie(&fx.storage, root, profile).await;
        let folder = second.path().join("Movie (2024)");
        std::fs::create_dir_all(&folder).expect("movie folder");
        let file = folder.join("Movie.2024.1080p.WEB-DL.mkv");
        std::fs::write(&file, b"bytes").expect("write file");
        record_movie_file(&fx.storage, movie.id, &file).await;

        fx.service().delete(movie.id, true).await.expect("delete");

        assert_eq!(
            (false, None),
            (
                file.exists(),
                fx.storage.movies().by_id(movie.id).await.expect("by_id"),
            ),
            "a file the library records for the movie under another configured movies root is removed with it",
        );
    }

    #[tokio::test]
    async fn delete_with_disk_removes_the_movie_folder_it_emptied() {
        let library = TempDir::new().expect("library root");
        let fx = Fixture::new().await;
        let (root, profile) =
            movie_fixtures_at(&fx.storage, &library.path().to_string_lossy()).await;
        let movie = seed_movie(&fx.storage, root, profile).await;
        let folder = library.path().join("Movie (2024)");
        std::fs::create_dir_all(&folder).expect("movie folder");
        let file = folder.join("Movie.2024.1080p.WEB-DL.mkv");
        std::fs::write(&file, b"bytes").expect("write file");
        record_movie_file(&fx.storage, movie.id, &file).await;

        fx.service().delete(movie.id, true).await.expect("delete");

        assert_eq!(
            (false, true),
            (folder.exists(), library.path().is_dir()),
            "the movie folder the delete emptied goes, and the movies root stays",
        );
    }
}
