//! Movie persistence — the library records cider tracks.
//!
//! All narrowing goes through `try_from` (no
//! `as` casts); a row that cannot be decoded back into its validated domain
//! type yields [`StorageError::MalformedData`].

use jiff::Timestamp;
use std::collections::HashMap;

use cider_core::{GrabTargetKind, LanguageCode, Movie, QualityTier};
use sqlx::{Executor, FromRow, QueryBuilder, Sqlite, SqliteConnection};

use super::convert::{
    datetime_to_unix, i64_to_tmdb, i64_to_u16_opt, i64_to_u64, str_to_imdb_opt,
    str_to_language_opt, str_to_quality_opt, str_to_url_opt, tmdb_to_i64, u16_to_i64_opt,
    unix_to_datetime, unix_to_datetime_opt, url_to_string_opt, write_error,
};
use super::grab_history::GrabTarget;
use super::title_delete::{self, DeletedTitle, RetiredOpenGrabs};
use crate::error::StorageError;
use crate::pool::Pool;
use crate::where_builder::MovieFilter;

// Ordered to match the leading fields of [`MovieRow`]; `last_imported_at` is the trailing derived column the reads append separately.
const MOVIE_COLUMNS: &str = "movies.id, movies.tmdb_id, movies.imdb_id, movies.title, \
     movies.original_title, movies.original_language, movies.year, movies.runtime_minutes, \
     movies.overview, movies.genres, movies.poster_url, movies.backdrop_url, movies.monitored, \
     movies.root_folder_id, movies.quality_profile_id, movies.in_cinemas_at, \
     movies.digital_release_at, movies.physical_release_at, \
     movies.added_at, movies.last_search_at";

/// Input to [`MovieRepo::create`]. Carries everything but the surrogate key,
/// which the database assigns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMovie {
    /// TMDB identifier — unique across the library.
    pub tmdb_id: cider_core::TmdbId,
    /// IMDb identifier, when linked.
    pub imdb_id: Option<cider_core::ImdbId>,
    /// Display title.
    pub title: String,
    /// Original-language title, when it differs.
    pub original_title: Option<String>,
    /// The language the movie was made in, when known.
    pub original_language: Option<LanguageCode>,
    /// Release year, when known.
    pub year: Option<u16>,
    /// Runtime in whole minutes, when known.
    pub runtime_minutes: Option<u16>,
    /// Synopsis, when present.
    pub overview: Option<String>,
    /// TMDB genre names.
    pub genres: Vec<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<url::Url>,
    /// Backdrop artwork URL, when present.
    pub backdrop_url: Option<url::Url>,
    /// Whether the search loop includes this movie.
    pub monitored: bool,
    /// Root folder the movie's files live under.
    pub root_folder_id: i64,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Theatrical release date, when known.
    pub in_cinemas_at: Option<Timestamp>,
    /// Digital release date, when known.
    pub digital_release_at: Option<Timestamp>,
    /// Physical (disc) release date, when known.
    pub physical_release_at: Option<Timestamp>,
    /// When the movie was added to the library.
    pub added_at: Timestamp,
}

/// Partial update for [`MovieRepo::update`] (PATCH semantics).
///
/// A `None` field leaves the column unchanged; a `Some` replaces it. Identity
/// fields (`tmdb_id`, `added_at`) and the file-derived state are not editable
/// here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MovieUpdate {
    /// New monitored flag, or `None` to leave unchanged.
    pub monitored: Option<bool>,
    /// New quality profile, or `None` to leave unchanged.
    pub quality_profile_id: Option<i64>,
    /// New root folder, or `None` to leave unchanged.
    pub root_folder_id: Option<i64>,
}

/// The metadata-derived fields a metadata refresh overwrites on a tracked movie.
///
/// It deliberately omits the operator-owned placement
/// (`monitored`, `root_folder_id`, `quality_profile_id`) and
/// the identity (`tmdb_id`, `added_at`): a refresh must never move a movie's
/// library placement or identity. Unlike [`MovieUpdate`], this is a full
/// overwrite of the metadata columns, not PATCH semantics — a `None` here means
/// "the fresh metadata has no value", i.e. the column is set NULL, not left
/// unchanged. The one exception is `original_language`: a `None` there keeps
/// the stored value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovieMetadataPatch {
    /// IMDb identifier, when linked.
    pub imdb_id: Option<cider_core::ImdbId>,
    /// Display title.
    pub title: String,
    /// Original-language title, when it differs.
    pub original_title: Option<String>,
    /// The language the movie was made in, or `None` to keep the stored one.
    pub original_language: Option<LanguageCode>,
    /// Release year, when known.
    pub year: Option<u16>,
    /// Runtime in whole minutes, when known.
    pub runtime_minutes: Option<u16>,
    /// Synopsis, when present.
    pub overview: Option<String>,
    /// TMDB genre names.
    pub genres: Vec<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<url::Url>,
    /// Backdrop artwork URL, when present.
    pub backdrop_url: Option<url::Url>,
    /// Theatrical release date, when known.
    pub in_cinemas_at: Option<Timestamp>,
    /// Digital release date, when known.
    pub digital_release_at: Option<Timestamp>,
    /// Physical (disc) release date, when known.
    pub physical_release_at: Option<Timestamp>,
}

impl From<cider_core::MovieDetail> for MovieMetadataPatch {
    /// Project a provider [`MovieDetail`](cider_core::MovieDetail) onto the patch
    /// — the pure-metadata subset the add path also fills into `NewMovie`. Every
    /// patch field comes from the detail; a `language` that is not two ASCII
    /// letters becomes an unknown `original_language`.
    fn from(detail: cider_core::MovieDetail) -> Self {
        Self {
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
            in_cinemas_at: detail.in_cinemas_at,
            digital_release_at: detail.digital_release_at,
            physical_release_at: detail.physical_release_at,
        }
    }
}

/// A tracked movie paired with its file-derived last-import time.
///
/// The reads return this rather than a bare [`Movie`] so the API can surface
/// when a movie last gained a file without the domain record carrying a column
/// that is not persisted on `movies`. `last_imported_at` is the most recent
/// `movie_files.added_at` for the movie, or `None` when it has no files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedMovie {
    /// The persisted movie record.
    pub movie: Movie,
    /// Most recent `movie_files.added_at`, or `None` when the movie has no
    /// files.
    pub last_imported_at: Option<Timestamp>,
    /// Total on-disk size of the movie's files in bytes (`SUM(size_bytes)`), or
    /// `None` when the movie has no files.
    pub total_size_bytes: Option<u64>,
    /// Quality tier of the movie's largest file, or `None` when the movie has
    /// no files.
    pub quality: Option<QualityTier>,
}

/// A movie reduced to the three columns a title match needs.
///
/// [`MovieRepo::title_keys`] returns these instead of [`TrackedMovie`] for the
/// import matcher, which reads nothing else and runs over an unnarrowed set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovieTitleKey {
    /// Row id, to load the full record once the match is decided.
    pub id: i64,
    /// Display title, as stored.
    pub title: String,
    /// Release year, when known.
    pub year: Option<u16>,
}

#[derive(FromRow)]
struct MovieRow {
    id: i64,
    tmdb_id: i64,
    imdb_id: Option<String>,
    title: String,
    original_title: Option<String>,
    original_language: Option<String>,
    year: Option<i64>,
    runtime_minutes: Option<i64>,
    overview: Option<String>,
    genres: String,
    poster_url: Option<String>,
    backdrop_url: Option<String>,
    monitored: bool,
    root_folder_id: i64,
    quality_profile_id: i64,
    in_cinemas_at: Option<i64>,
    digital_release_at: Option<i64>,
    physical_release_at: Option<i64>,
    added_at: i64,
    last_search_at: Option<i64>,
    last_imported_at: Option<i64>,
    total_size_bytes: Option<i64>,
    quality: Option<String>,
}

// `MovieRow`'s typed column list, spliced into its queries by `with_sql!`.
macro_rules! movie_row {
    (@splice [$($callee:ident)::+] [$($done:tt)*] $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)* r#"id AS "id!: i64",
                   tmdb_id AS "tmdb_id!: i64",
                   imdb_id AS "imdb_id?: String",
                   title,
                   original_title AS "original_title?: String",
                   original_language AS "original_language?: String",
                   year AS "year?: i64",
                   runtime_minutes AS "runtime_minutes?: i64",
                   overview AS "overview?: String",
                   genres,
                   poster_url AS "poster_url?: String",
                   backdrop_url AS "backdrop_url?: String",
                   monitored AS "monitored!: bool",
                   root_folder_id AS "root_folder_id!: i64",
                   quality_profile_id AS "quality_profile_id!: i64",
                   in_cinemas_at AS "in_cinemas_at?: i64",
                   digital_release_at AS "digital_release_at?: i64",
                   physical_release_at AS "physical_release_at?: i64",
                   added_at AS "added_at!: i64",
                   last_search_at AS "last_search_at?: i64",
                   (SELECT MAX(added_at) FROM movie_files
                        WHERE movie_files.movie_id = movies.id)
                        AS "last_imported_at?: i64",
                   (SELECT SUM(size_bytes) FROM movie_files
                        WHERE movie_files.movie_id = movies.id)
                        AS "total_size_bytes?: i64",
                   (SELECT quality FROM movie_files
                        WHERE movie_files.movie_id = movies.id
                        ORDER BY size_bytes DESC LIMIT 1)
                        AS "quality?: String""#
        ] $($rest)*)
    };
}

/// Persistence for the `movies` table.
pub struct MovieRepo<'a> {
    pool: &'a Pool,
}

impl<'a> MovieRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a movie and return the stored row.
    ///
    /// # Errors
    /// [`StorageError::Json`] if `genres` cannot be serialised,
    /// [`StorageError::AlreadyExists`] if the `tmdb_id` is already tracked (the
    /// UNIQUE constraint), [`StorageError::MalformedData`] if a read-back row is
    /// inconsistent, or [`StorageError::Query`] on any other query failure (e.g.
    /// a `root_folder_id` / `quality_profile_id` that does not exist).
    pub async fn create(&self, movie: &NewMovie) -> Result<Movie, StorageError> {
        let tmdb_id = tmdb_to_i64(movie.tmdb_id);
        let imdb_id = movie.imdb_id.as_ref().map(|id| id.as_str().to_owned());
        let year = u16_to_i64_opt(movie.year);
        let runtime = u16_to_i64_opt(movie.runtime_minutes);
        let genres = serde_json::to_string(&movie.genres)?;
        let poster_url = url_to_string_opt(movie.poster_url.as_ref());
        let backdrop_url = url_to_string_opt(movie.backdrop_url.as_ref());
        let in_cinemas_at = movie.in_cinemas_at.map(datetime_to_unix);
        let digital_release_at = movie.digital_release_at.map(datetime_to_unix);
        let physical_release_at = movie.physical_release_at.map(datetime_to_unix);
        let added_at = datetime_to_unix(movie.added_at);
        let original_language = movie.original_language.as_ref().map(LanguageCode::as_str);
        let row = super::with_sql!(sqlx::query_as {
            MovieRow,
            r#"INSERT INTO movies
                   (tmdb_id, imdb_id, title, original_title, year, runtime_minutes,
                    overview, genres, poster_url, backdrop_url, monitored,
                    root_folder_id, quality_profile_id,
                    in_cinemas_at, digital_release_at, physical_release_at,
                    added_at, original_language)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                       ?14, ?15, ?16, ?17, ?18)
               RETURNING
                   "# + movie_row!(),
            tmdb_id,
            imdb_id,
            movie.title,
            movie.original_title,
            year,
            runtime,
            movie.overview,
            genres,
            poster_url,
            backdrop_url,
            movie.monitored,
            movie.root_folder_id,
            movie.quality_profile_id,
            in_cinemas_at,
            digital_release_at,
            physical_release_at,
            added_at,
            original_language,
        })
        .fetch_one(self.pool.write())
        .await
        .map_err(|err| write_error(err, &format!("movie tmdb_id {tmdb_id}")))?;
        Ok(Self::decode_row(row)?.movie)
    }

    /// Fetch a movie by surrogate id, paired with its last-import time, or
    /// `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<TrackedMovie>, StorageError> {
        let row = super::with_sql!(sqlx::query_as {
            MovieRow,
            r#"SELECT
                   "# + movie_row!() + r#"
               FROM movies WHERE id = ?1"#,
            id,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// Fetch a movie by its TMDB id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn by_tmdb_id(
        &self,
        tmdb_id: cider_core::TmdbId,
    ) -> Result<Option<Movie>, StorageError> {
        self.tracked_by_tmdb_id(tmdb_id)
            .await
            .map(|tracked| tracked.map(|t| t.movie))
    }

    /// Fetch a movie by its TMDB id as a [`TrackedMovie`] — the domain
    /// [`Movie`] plus its `last_imported_at` (the most recent
    /// `movie_files.added_at`, `None` when no file has been imported).
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn tracked_by_tmdb_id(
        &self,
        tmdb_id: cider_core::TmdbId,
    ) -> Result<Option<TrackedMovie>, StorageError> {
        let tmdb = tmdb_to_i64(tmdb_id);
        let row = super::with_sql!(sqlx::query_as {
            MovieRow,
            r#"SELECT
                   "# + movie_row!() + r#"
               FROM movies WHERE tmdb_id = ?1"#,
            tmdb,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// List movies matching `filter`, each paired with its last-import time,
    /// title then id. An empty filter lists the whole library.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn list(&self, filter: &MovieFilter) -> Result<Vec<TrackedMovie>, StorageError> {
        let mut builder = QueryBuilder::new("SELECT ");
        builder
            .push(MOVIE_COLUMNS)
            .push(
                ", (SELECT MAX(added_at) FROM movie_files \
                 WHERE movie_files.movie_id = movies.id) AS last_imported_at, \
                 (SELECT SUM(size_bytes) FROM movie_files \
                 WHERE movie_files.movie_id = movies.id) AS total_size_bytes, \
                 (SELECT quality FROM movie_files \
                 WHERE movie_files.movie_id = movies.id \
                 ORDER BY size_bytes DESC LIMIT 1) AS quality",
            )
            .push(" FROM movies");
        filter.push_where(&mut builder);
        builder.push(" ORDER BY movies.title, movies.id");
        let rows = builder
            .build_query_as::<MovieRow>()
            .fetch_all(self.pool.read())
            .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// List `id`/`title`/`year` for the movies matching `filter`, title then id.
    /// An empty filter lists the whole library.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a year that does not fit `u16`, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn title_keys(
        &self,
        filter: &MovieFilter,
    ) -> Result<Vec<MovieTitleKey>, StorageError> {
        let mut builder =
            QueryBuilder::new("SELECT movies.id, movies.title, movies.year FROM movies");
        filter.push_where(&mut builder);
        builder.push(" ORDER BY movies.title, movies.id");
        let rows = builder
            .build_query_as::<(i64, String, Option<i64>)>()
            .fetch_all(self.pool.read())
            .await?;
        rows.into_iter()
            .map(|(id, title, year)| {
                Ok(MovieTitleKey {
                    id,
                    title,
                    year: i64_to_u16_opt(year, "year")?,
                })
            })
            .collect()
    }

    /// List every monitored movie, least-recently-searched first (NULL
    /// `last_search_at` — never searched — sorts first; `id` breaks ties).
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn list_monitored(&self) -> Result<Vec<Movie>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            MovieRow,
            r#"SELECT
                   "# + movie_row!() + r#"
               FROM movies
               WHERE monitored = TRUE
               ORDER BY last_search_at IS NOT NULL, last_search_at, id"#,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| Self::decode_row(row).map(|t| t.movie))
            .collect()
    }

    /// Apply a partial update, writing only the fields it names, and return the
    /// stored row, or `None` if no row has `id`.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure (an unknown
    /// `root_folder_id` / `quality_profile_id` violates the FK).
    pub async fn update(
        &self,
        id: i64,
        update: &MovieUpdate,
    ) -> Result<Option<Movie>, StorageError> {
        let row = super::with_sql!(sqlx::query_as {
            MovieRow,
            r#"UPDATE movies
                   SET monitored = COALESCE(?2, monitored),
                       quality_profile_id = COALESCE(?3, quality_profile_id),
                       root_folder_id = COALESCE(?4, root_folder_id)
                 WHERE id = ?1
               RETURNING
                   "# + movie_row!(),
            id,
            update.monitored,
            update.quality_profile_id,
            update.root_folder_id,
        })
        .fetch_optional(self.pool.write())
        .await?;
        row.map(Self::decode_row)
            .transpose()
            .map(|tracked| tracked.map(|t| t.movie))
    }

    /// Set movie `id`'s `monitored` flag, leaving every other column as stored,
    /// so a concurrent edit of the movie's placement is never written over.
    /// Returns whether the flag changed: `false` when no row has `id` or the
    /// row already held `monitored`.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn set_monitored(&self, id: i64, monitored: bool) -> Result<bool, StorageError> {
        set_monitored_with(self.pool.write(), id, monitored).await
    }

    /// Overwrite a movie's metadata-derived columns from `patch` and stamp
    /// `metadata_refreshed_at = now`, returning the stored row, or `None` if no
    /// row has `id`.
    ///
    /// The operator-owned placement (`monitored`, `root_folder_id`,
    /// `quality_profile_id`) and the identity (`tmdb_id`,
    /// `added_at`) are never touched — only the metadata columns move.
    ///
    /// # Errors
    /// [`StorageError::Json`] if `genres` cannot be serialised,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn update_metadata(
        &self,
        id: i64,
        patch: &MovieMetadataPatch,
        now: Timestamp,
    ) -> Result<Option<Movie>, StorageError> {
        let imdb_id = patch.imdb_id.as_ref().map(|id| id.as_str().to_owned());
        let year = u16_to_i64_opt(patch.year);
        let runtime = u16_to_i64_opt(patch.runtime_minutes);
        let genres = serde_json::to_string(&patch.genres)?;
        let poster_url = url_to_string_opt(patch.poster_url.as_ref());
        let backdrop_url = url_to_string_opt(patch.backdrop_url.as_ref());
        let in_cinemas_at = patch.in_cinemas_at.map(datetime_to_unix);
        let digital_release_at = patch.digital_release_at.map(datetime_to_unix);
        let physical_release_at = patch.physical_release_at.map(datetime_to_unix);
        let refreshed_at = datetime_to_unix(now);
        let original_language = patch.original_language.as_ref().map(LanguageCode::as_str);
        let row = super::with_sql!(sqlx::query_as {
            MovieRow,
            r#"UPDATE movies
                   SET imdb_id = ?2, title = ?3, original_title = ?4, year = ?5,
                       runtime_minutes = ?6, overview = ?7, genres = ?8,
                       poster_url = ?9, backdrop_url = ?10, in_cinemas_at = ?11,
                       digital_release_at = ?12, physical_release_at = ?13,
                       metadata_refreshed_at = ?14,
                       original_language = COALESCE(?15, original_language)
                 WHERE id = ?1
               RETURNING
                   "# + movie_row!(),
            id,
            imdb_id,
            patch.title,
            patch.original_title,
            year,
            runtime,
            patch.overview,
            genres,
            poster_url,
            backdrop_url,
            in_cinemas_at,
            digital_release_at,
            physical_release_at,
            refreshed_at,
            original_language,
        })
        .fetch_optional(self.pool.write())
        .await?;
        row.map(Self::decode_row)
            .transpose()
            .map(|tracked| tracked.map(|t| t.movie))
    }

    /// Stamp a movie's `metadata_refreshed_at` with `now` without touching any
    /// other column. A no-op when no row has `id`.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn mark_metadata_refreshed(
        &self,
        id: i64,
        now: Timestamp,
    ) -> Result<(), StorageError> {
        let at = datetime_to_unix(now);
        sqlx::query!(
            "UPDATE movies SET metadata_refreshed_at = ?2 WHERE id = ?1",
            id,
            at,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// The movies eligible for the art-backfill loop: those with no poster and
    /// no prior metadata refresh (`poster_url IS NULL AND metadata_refreshed_at
    /// IS NULL`), monitored and unmonitored alike. A row that has a
    /// poster, or that has already been refreshed / terminally stamped, is not a
    /// candidate.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn list_art_backfill_candidates(&self) -> Result<Vec<Movie>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            MovieRow,
            r#"SELECT
                   "# + movie_row!() + r#"
               FROM movies
               WHERE poster_url IS NULL AND metadata_refreshed_at IS NULL
               ORDER BY id"#,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| Self::decode_row(row).map(|t| t.movie))
            .collect()
    }

    /// The movies whose stored release dates are due a refresh: monitored and
    /// file-less (the ones the search loop may still hunt, so the dates decide
    /// their availability gate) whose metadata was last refreshed, or last
    /// attempted, at or before `stale_before`, or never refreshed at all.
    /// Never-refreshed rows come first, then the stalest; at most `limit` rows.
    /// A poster-less, never-refreshed row is left out: it belongs to
    /// [`Self::list_art_backfill_candidates`], which already covers it every
    /// tick.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn list_release_refresh_candidates(
        &self,
        stale_before: Timestamp,
        limit: u32,
    ) -> Result<Vec<Movie>, StorageError> {
        let stale_before = datetime_to_unix(stale_before);
        let limit = i64::from(limit);
        let rows = super::with_sql!(sqlx::query_as {
            MovieRow,
            r#"SELECT
                   "# + movie_row!() + r#"
               FROM movies
               WHERE monitored = TRUE
                 AND NOT EXISTS (SELECT 1 FROM movie_files
                                  WHERE movie_files.movie_id = movies.id)
                 AND (metadata_refreshed_at <= ?1
                      OR (metadata_refreshed_at IS NULL AND poster_url IS NOT NULL))
               ORDER BY metadata_refreshed_at IS NOT NULL, metadata_refreshed_at, id
               LIMIT ?2"#,
            stale_before,
            limit,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| Self::decode_row(row).map(|t| t.movie))
            .collect()
    }

    /// Stamp a movie's `last_search_at` with `searched_at`. A no-op when no
    /// row has `id`.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn mark_searched(&self, id: i64, searched_at: Timestamp) -> Result<(), StorageError> {
        let at = datetime_to_unix(searched_at);
        sqlx::query!(
            "UPDATE movies SET last_search_at = ?2 WHERE id = ?1",
            id,
            at,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Delete a movie by id. Its files and history cascade away (their FKs are
    /// `ON DELETE CASCADE`). In the same transaction, each open grab of the
    /// movie is retired as failed with the reason "its library title was
    /// deleted", and the delete clears the movie from every grab, blocklist and
    /// refusal row naming it. A retired grab's download stays on its client and
    /// is logged at WARN once the delete commits.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn delete(&self, id: i64) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let retired = delete_with(&mut tx, id).await?;
        tx.commit().await?;
        retired.log_left_on_client();
        Ok(())
    }

    /// The titles of the movies among `ids`, by id; an absent id is left out.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn titles_for(&self, ids: &[i64]) -> Result<HashMap<i64, String>, StorageError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut builder = QueryBuilder::new("SELECT id, title FROM movies WHERE id IN (");
        let mut separated = builder.separated(", ");
        for id in ids {
            separated.push_bind(*id);
        }
        builder.push(")");
        let rows = builder
            .build_query_as::<(i64, String)>()
            .fetch_all(self.pool.read())
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// The poster URL of each movie in `ids` that has one, keyed by movie id.
    /// A movie absent from the table, or one with no stored poster, has no
    /// entry — the caller leaves the poster unresolved. An empty slice returns
    /// an empty map without touching the database.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn posters_for(&self, ids: &[i64]) -> Result<HashMap<i64, String>, StorageError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut builder = QueryBuilder::new(
            "SELECT id, poster_url FROM movies WHERE poster_url IS NOT NULL AND id IN (",
        );
        let mut separated = builder.separated(", ");
        for id in ids {
            separated.push_bind(*id);
        }
        builder.push(")");
        let rows = builder
            .build_query_as::<(i64, String)>()
            .fetch_all(self.pool.read())
            .await?;
        Ok(rows.into_iter().collect())
    }

    fn decode_row(row: MovieRow) -> Result<TrackedMovie, StorageError> {
        let genres: Vec<String> = serde_json::from_str(&row.genres)?;
        let last_imported_at = unix_to_datetime_opt(row.last_imported_at, "last_imported_at")?;
        let total_size_bytes = row.total_size_bytes.map(i64_to_u64).transpose()?;
        let quality = str_to_quality_opt(row.quality, "movie_files")?;
        let movie = Movie {
            id: row.id,
            tmdb_id: i64_to_tmdb(row.tmdb_id)?,
            imdb_id: str_to_imdb_opt(row.imdb_id)?,
            title: row.title,
            original_title: row.original_title,
            original_language: str_to_language_opt(row.original_language)?,
            year: i64_to_u16_opt(row.year, "year")?,
            runtime_minutes: i64_to_u16_opt(row.runtime_minutes, "runtime_minutes")?,
            overview: row.overview,
            genres,
            poster_url: str_to_url_opt(row.poster_url, "poster_url")?,
            backdrop_url: str_to_url_opt(row.backdrop_url, "backdrop_url")?,
            monitored: row.monitored,
            root_folder_id: row.root_folder_id,
            quality_profile_id: row.quality_profile_id,
            in_cinemas_at: unix_to_datetime_opt(row.in_cinemas_at, "in_cinemas_at")?,
            digital_release_at: unix_to_datetime_opt(row.digital_release_at, "digital_release_at")?,
            physical_release_at: unix_to_datetime_opt(
                row.physical_release_at,
                "physical_release_at",
            )?,
            added_at: unix_to_datetime(row.added_at, "added_at")?,
            last_search_at: unix_to_datetime_opt(row.last_search_at, "last_search_at")?,
        };
        Ok(TrackedMovie {
            movie,
            last_imported_at,
            total_size_bytes,
            quality,
        })
    }
}

/// Delete movie `id` with all it owns, once its open grabs, which it returns, are
/// retired. The caller commits.
///
/// # Errors
/// [`StorageError::Query`] on a query failure.
pub(super) async fn delete_with(
    conn: &mut SqliteConnection,
    id: i64,
) -> Result<RetiredOpenGrabs, StorageError> {
    let deleted = DeletedTitle::One(GrabTarget {
        kind: GrabTargetKind::Movie,
        id,
    });
    let retired = title_delete::retire_open(&mut *conn, deleted).await?;
    sqlx::query!("DELETE FROM movies WHERE id = ?1", id)
        .execute(&mut *conn)
        .await?;
    Ok(retired)
}

/// Monitor movie `id` while it holds no file; one holding a file keeps its flag.
///
/// # Errors
/// [`StorageError::Query`] on a query failure.
pub(super) async fn monitor_fileless(
    conn: &mut SqliteConnection,
    id: i64,
) -> Result<(), StorageError> {
    sqlx::query!(
        "UPDATE movies SET monitored = 1
          WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM movie_files WHERE movie_id = ?1)",
        id,
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Set movie `id`'s monitored flag through `executor`; returns whether it
/// changed.
///
/// # Errors
/// [`StorageError::Query`] on a query failure.
pub(super) async fn set_monitored_with<'executor, E>(
    executor: E,
    id: i64,
    monitored: bool,
) -> Result<bool, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let result = sqlx::query!(
        "UPDATE movies SET monitored = ?2 WHERE id = ?1 AND monitored <> ?2",
        id,
        monitored,
    )
    .execute(executor)
    .await?;
    Ok(result.rows_affected() == 1)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{MovieMetadataPatch, MovieUpdate, NewMovie, StorageError};
    use crate::pool::contention::hold_write_lock;
    use crate::storage::Storage;
    use crate::test_util::{self, Placement, TestStorage, at, grab_rows, storage};
    use crate::where_builder::MovieFilter;
    use cider_core::{
        GrabTargetKind, ImdbId, LanguageCode, MediaType, Movie, MovieDetail, QualityProfile,
        QualityTier, TmdbId,
    };
    use jiff::Timestamp;
    use url::Url;

    // Every movie needs both to satisfy its foreign keys.
    async fn fixtures(storage: &Storage) -> (i64, i64) {
        let placement = Placement::seed(
            storage,
            "/data/movies",
            test_util::quality_profile(
                "Test",
                MediaType::Movies,
                &[QualityTier::WebDl1080p],
                QualityTier::WebDl1080p,
            ),
        )
        .await;
        (placement.root_folder_id, placement.quality_profile_id)
    }

    fn sample(tmdb: u32, title: &str, root_folder_id: i64, quality_profile_id: i64) -> NewMovie {
        NewMovie {
            tmdb_id: TmdbId::try_from(tmdb).expect("valid tmdb id"),
            imdb_id: Some(ImdbId::try_from("tt0137523").expect("valid imdb id")),
            title: title.to_owned(),
            original_title: Some(title.to_owned()),
            original_language: None,
            year: Some(1999),
            runtime_minutes: Some(139),
            overview: Some("An insomniac office worker...".to_owned()),
            genres: vec!["Drama".to_owned(), "Thriller".to_owned()],
            poster_url: Some(Url::parse("https://image.tmdb.org/p.jpg").expect("url")),
            backdrop_url: Some(Url::parse("https://image.tmdb.org/b.jpg").expect("url")),
            monitored: true,
            root_folder_id,
            quality_profile_id,
            in_cinemas_at: Some(at(900)),
            digital_release_at: Some(at(1_000)),
            physical_release_at: None,
            added_at: at(2_000),
        }
    }

    #[tokio::test]
    async fn create_round_trips_every_field_by_id() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let created = repo
            .create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("create");
        let tracked = repo.by_id(created.id).await.expect("by_id").expect("some");
        let loaded = tracked.movie;
        assert_eq!(created, loaded);
        assert_eq!(550, loaded.tmdb_id.get());
        assert_eq!(
            Some("tt0137523"),
            loaded.imdb_id.as_ref().map(ImdbId::as_str)
        );
        assert_eq!(Some(1999), loaded.year);
        assert_eq!(Some(139), loaded.runtime_minutes);
        assert_eq!(
            vec!["Drama".to_owned(), "Thriller".to_owned()],
            loaded.genres
        );
        assert_eq!(Some(at(900)), loaded.in_cinemas_at);
        assert_eq!(Some(at(1_000)), loaded.digital_release_at);
        assert_eq!(None, loaded.physical_release_at);
        assert_eq!(at(2_000), loaded.added_at);
        assert_eq!(None, loaded.last_search_at);
        // A movie with no imported files reports no last-import time.
        assert_eq!(None, tracked.last_imported_at);
    }

    #[tokio::test]
    async fn by_tmdb_id_finds_the_movie() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let created = repo
            .create(&sample(603, "The Matrix", root, profile))
            .await
            .expect("create");
        let id = TmdbId::try_from(603_u32).expect("tmdb");
        let loaded = repo.by_tmdb_id(id).await.expect("by_tmdb").expect("some");
        assert_eq!(created.id, loaded.id);
        assert_eq!(
            None,
            repo.by_tmdb_id(TmdbId::try_from(1_u32).expect("tmdb"))
                .await
                .expect("absent"),
        );
    }

    #[tokio::test]
    async fn duplicate_tmdb_id_is_rejected() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        repo.create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("first");
        let err = repo
            .create(&sample(550, "Dup", root, profile))
            .await
            .expect_err("UNIQUE tmdb_id must reject a duplicate");
        assert!(
            matches!(err, StorageError::AlreadyExists(_)),
            "a duplicate tmdb_id must surface as AlreadyExists, got {err:?}",
        );
    }

    #[tokio::test]
    async fn create_with_unknown_root_folder_violates_fk() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_root, profile) = fixtures(&storage).await;
        let err = storage
            .movies()
            .create(&sample(550, "Orphan", 9_999, profile))
            .await;
        assert!(err.is_err(), "unknown root_folder_id must violate the FK");
    }

    #[tokio::test]
    async fn list_filters_by_monitored_and_title() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let mut watched = sample(1, "The Matrix", root, profile);
        watched.monitored = true;
        repo.create(&watched).await.expect("matrix");
        let mut unwatched = sample(2, "Matrix Reloaded", root, profile);
        unwatched.monitored = false;
        repo.create(&unwatched).await.expect("reloaded");
        let mut other = sample(3, "Inception", root, profile);
        other.monitored = true;
        repo.create(&other).await.expect("inception");

        let monitored = repo
            .list(&MovieFilter {
                monitored: Some(true),
                ..MovieFilter::default()
            })
            .await
            .expect("list monitored");
        assert_eq!(2, monitored.len());

        let titled = repo
            .list(&MovieFilter {
                title_contains: Some("Matrix".to_owned()),
                ..MovieFilter::default()
            })
            .await
            .expect("list titled");
        assert_eq!(2, titled.len());
        // ORDER BY title: "Matrix Reloaded" < "The Matrix".
        assert_eq!("Matrix Reloaded", titled[0].movie.title);
        assert_eq!("The Matrix", titled[1].movie.title);

        let lowercase = repo
            .list(&MovieFilter {
                title_contains: Some("matrix".to_owned()),
                ..MovieFilter::default()
            })
            .await
            .expect("list titled lowercase");
        assert_eq!(2, lowercase.len(), "the title filter ignores ASCII case");
    }

    #[tokio::test]
    async fn list_filters_by_year_range_and_empty_filter_lists_all() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let mut old = sample(1, "Old", root, profile);
        old.year = Some(1990);
        repo.create(&old).await.expect("old");
        let mut mid = sample(2, "Mid", root, profile);
        mid.year = Some(2000);
        repo.create(&mid).await.expect("mid");
        let mut new = sample(3, "New", root, profile);
        new.year = Some(2010);
        repo.create(&new).await.expect("new");

        let ranged = repo
            .list(&MovieFilter {
                year_min: Some(1995),
                year_max: Some(2005),
                ..MovieFilter::default()
            })
            .await
            .expect("list ranged");
        assert_eq!(1, ranged.len());
        assert_eq!("Mid", ranged[0].movie.title);

        let all = repo.list(&MovieFilter::default()).await.expect("list all");
        assert_eq!(3, all.len());
    }

    #[tokio::test]
    async fn list_title_filter_treats_wildcards_literally() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        repo.create(&sample(1, "100% Wolf", root, profile))
            .await
            .expect("wolf");
        repo.create(&sample(2, "Inception", root, profile))
            .await
            .expect("inception");
        // A bare `%` would match everything if unescaped; escaped, it matches
        // only the literal `%`.
        let hit = repo
            .list(&MovieFilter {
                title_contains: Some("100%".to_owned()),
                ..MovieFilter::default()
            })
            .await
            .expect("list");
        assert_eq!(1, hit.len());
        assert_eq!("100% Wolf", hit[0].movie.title);
    }

    #[tokio::test]
    async fn list_released_within_keeps_movies_with_any_release_in_the_window() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let dated = |tmdb, title, dates: [Option<i64>; 3]| {
            let mut movie = sample(tmdb, title, root, profile);
            movie.in_cinemas_at = dates[0].map(at);
            movie.digital_release_at = dates[1].map(at);
            movie.physical_release_at = dates[2].map(at);
            movie
        };
        for movie in [
            dated(1, "Cinema", [Some(100), None, None]),
            dated(2, "Digital", [None, Some(150), Some(900)]),
            dated(3, "Physical", [Some(10), None, Some(199)]),
            dated(4, "Window end", [Some(200), Some(300), None]),
            dated(5, "Undated", [None, None, None]),
        ] {
            repo.create(&movie).await.expect("movie");
        }

        let listed = repo
            .list(&MovieFilter {
                released_within: Some(at(100)..at(200)),
                ..MovieFilter::default()
            })
            .await
            .expect("list");

        assert_eq!(
            vec!["Cinema", "Digital", "Physical"],
            listed
                .iter()
                .map(|tracked| tracked.movie.title.as_str())
                .collect::<Vec<_>>(),
        );
    }

    #[tokio::test]
    async fn list_monitored_orders_never_searched_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let searched = repo
            .create(&sample(1, "Searched", root, profile))
            .await
            .expect("searched");
        repo.mark_searched(searched.id, at(5_000))
            .await
            .expect("mark");
        let never = repo
            .create(&sample(2, "Never", root, profile))
            .await
            .expect("never");
        let mut unmonitored = sample(3, "Unmonitored", root, profile);
        unmonitored.monitored = false;
        repo.create(&unmonitored).await.expect("unmonitored");

        let candidates = repo.list_monitored().await.expect("list monitored");
        assert_eq!(2, candidates.len(), "unmonitored excluded");
        assert_eq!(never.id, candidates[0].id, "never-searched sorts first");
        assert_eq!(searched.id, candidates[1].id);
    }

    #[tokio::test]
    async fn update_patches_monitored_and_profile() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let other_profile = test_util::seed_quality_profile(
            &storage,
            QualityProfile {
                upgrade_allowed: false,
                ..test_util::quality_profile(
                    "Other",
                    MediaType::Movies,
                    &[QualityTier::WebDl720p],
                    QualityTier::WebDl720p,
                )
            },
        )
        .await;
        let repo = storage.movies();
        let created = repo
            .create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("create");
        let updated = repo
            .update(
                created.id,
                &MovieUpdate {
                    monitored: Some(false),
                    quality_profile_id: Some(other_profile),
                    ..MovieUpdate::default()
                },
            )
            .await
            .expect("update")
            .expect("some");
        assert!(!updated.monitored);
        assert_eq!(other_profile, updated.quality_profile_id);
        assert_eq!(created.tmdb_id, updated.tmdb_id);
        assert_eq!(created.root_folder_id, updated.root_folder_id);
    }

    #[tokio::test]
    async fn update_single_field_leaves_the_rest_unchanged() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let other_root =
            test_util::seed_root_folder(&storage, "/data/movies2", MediaType::Movies).await;
        let repo = storage.movies();
        let created = repo
            .create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("create");
        let updated = repo
            .update(
                created.id,
                &MovieUpdate {
                    root_folder_id: Some(other_root),
                    ..MovieUpdate::default()
                },
            )
            .await
            .expect("update")
            .expect("some");
        // Only root_folder_id changed; the whole record is otherwise identical
        // to the created movie.
        let expected = Movie {
            root_folder_id: other_root,
            ..created
        };
        assert_eq!(expected, updated);
    }

    #[tokio::test]
    async fn set_monitored_flips_only_the_flag() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let created = repo
            .create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("create");

        let found = repo.set_monitored(created.id, false).await.expect("set");

        let expected = Movie {
            monitored: false,
            ..created.clone()
        };
        assert_eq!(
            (true, Some(expected)),
            (
                found,
                repo.by_id(created.id)
                    .await
                    .expect("by_id")
                    .map(|tracked| tracked.movie),
            ),
        );
    }

    #[tokio::test]
    async fn set_monitored_to_the_stored_value_reports_no_flip() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let created = repo
            .create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("create");

        assert!(
            !repo
                .set_monitored(created.id, created.monitored)
                .await
                .expect("set"),
            "writing the flag the movie already holds is not a flip",
        );
    }

    #[tokio::test]
    async fn set_monitored_on_a_missing_row_reports_no_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        assert!(
            !storage
                .movies()
                .set_monitored(9_999, false)
                .await
                .expect("set"),
        );
    }

    #[tokio::test]
    async fn a_placement_edit_racing_an_unmonitor_keeps_it_and_records_no_remonitor() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let other_profile = test_util::seed_quality_profile(
            &storage,
            QualityProfile {
                upgrade_allowed: false,
                ..test_util::quality_profile(
                    "Other",
                    MediaType::Movies,
                    &[QualityTier::WebDl720p],
                    QualityTier::WebDl720p,
                )
            },
        )
        .await;
        let movie_id = storage
            .movies()
            .create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("create")
            .id;

        let mut unmonitor = hold_write_lock(storage.pool()).await;
        sqlx::query("UPDATE movies SET monitored = 0 WHERE id = ?1")
            .bind(movie_id)
            .execute(&mut *unmonitor.holder)
            .await
            .expect("unmonitor inside the held transaction");
        let edit = MovieUpdate {
            quality_profile_id: Some(other_profile),
            ..MovieUpdate::default()
        };
        let edited = unmonitor
            .run(storage.movies().update(movie_id, &edit))
            .await
            .expect("the movie row exists");

        let remonitored: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM activity_event
              WHERE subject_kind = 'movie' AND subject_id = ?1 AND kind = 'remonitored'",
        )
        .bind(movie_id)
        .fetch_one(storage.pool().read())
        .await
        .expect("count remonitored events");
        // The race touches only these: every other column is the edit's own,
        // covered by the single-field update test.
        assert_eq!(
            (false, other_profile, 0),
            (edited.monitored, edited.quality_profile_id, remonitored),
            "the edit lands its profile and leaves the concurrent unmonitor alone",
        );
    }

    #[tokio::test]
    async fn update_missing_row_returns_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let result = storage
            .movies()
            .update(9_999, &MovieUpdate::default())
            .await
            .expect("update");
        assert_eq!(None, result);
    }

    fn refreshed_patch() -> MovieMetadataPatch {
        MovieMetadataPatch {
            imdb_id: Some(ImdbId::try_from("tt9999999").expect("valid imdb id")),
            title: "Fight Club (Director's Cut)".to_owned(),
            original_title: Some("Der Fight Club".to_owned()),
            original_language: None,
            year: Some(2000),
            runtime_minutes: Some(151),
            overview: Some("A refreshed synopsis.".to_owned()),
            genres: vec!["Drama".to_owned()],
            poster_url: Some(Url::parse("https://image.tmdb.org/new-p.jpg").expect("url")),
            backdrop_url: Some(Url::parse("https://image.tmdb.org/new-b.jpg").expect("url")),
            in_cinemas_at: Some(at(1_500)),
            digital_release_at: Some(at(1_600)),
            physical_release_at: Some(at(1_700)),
        }
    }

    // `update_metadata` overwrites exactly the metadata columns from the
    // patch and preserves the operator-owned placement + identity. The
    // whole-value assertion is one check that proves both halves at once — every
    // metadata field equals the patch, every other field equals the created
    // movie (monitored / root_folder_id / quality_profile_id /
    // tmdb_id / added_at are all in the `..created` remainder).
    #[tokio::test]
    async fn update_metadata_refreshes_metadata_fields_and_preserves_placement() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let created = repo
            .create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("create");
        let patch = refreshed_patch();
        let updated = repo
            .update_metadata(created.id, &patch, at(9_000))
            .await
            .expect("update_metadata")
            .expect("some");
        let expected = Movie {
            imdb_id: patch.imdb_id.clone(),
            title: patch.title.clone(),
            original_title: patch.original_title.clone(),
            year: patch.year,
            runtime_minutes: patch.runtime_minutes,
            overview: patch.overview.clone(),
            genres: patch.genres.clone(),
            poster_url: patch.poster_url.clone(),
            backdrop_url: patch.backdrop_url.clone(),
            in_cinemas_at: patch.in_cinemas_at,
            digital_release_at: patch.digital_release_at,
            physical_release_at: patch.physical_release_at,
            ..created
        };
        assert_eq!(expected, updated);
    }

    fn code(raw: &str) -> LanguageCode {
        LanguageCode::parse(raw).expect("valid language code")
    }

    async fn movie_in(storage: &Storage, original_language: Option<&str>) -> i64 {
        let (root, profile) = fixtures(storage).await;
        let mut movie = sample(550, "Fight Club", root, profile);
        movie.original_language = original_language.map(code);
        storage
            .movies()
            .create(&movie)
            .await
            .expect("create the movie")
            .id
    }

    async fn stored_language(storage: &Storage, id: i64) -> Option<LanguageCode> {
        storage
            .movies()
            .by_id(id)
            .await
            .expect("read the movie")
            .expect("the movie exists")
            .movie
            .original_language
    }

    #[tokio::test]
    async fn create_round_trips_the_original_language() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let id = movie_in(&storage, Some("ko")).await;

        // Only `original_language` is compared; every other column is pinned by
        // `create_round_trips_every_field_by_id` and
        // `update_metadata_refreshes_metadata_fields_and_preserves_placement`.
        assert_eq!(
            Some(code("ko")),
            stored_language(&storage, id).await,
            "create stores the original language and a read returns it",
        );
    }

    #[tokio::test]
    async fn list_returns_the_original_language() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie_in(&storage, Some("it")).await;

        let listed = storage
            .movies()
            .list(&MovieFilter::default())
            .await
            .expect("list the movies");

        // Only `original_language` is compared; every other column is pinned by
        // `create_round_trips_every_field_by_id` and
        // `update_metadata_refreshes_metadata_fields_and_preserves_placement`.
        assert_eq!(
            vec![(id, Some(code("it")))],
            listed
                .into_iter()
                .map(|tracked| (tracked.movie.id, tracked.movie.original_language))
                .collect::<Vec<_>>(),
            "the dynamic list read returns the stored original language",
        );
    }

    #[tokio::test]
    async fn update_metadata_writes_a_supplied_original_language() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie_in(&storage, Some("it")).await;
        let patch = MovieMetadataPatch {
            original_language: Some(code("en")),
            ..refreshed_patch()
        };

        let updated = storage
            .movies()
            .update_metadata(id, &patch, at(9_000))
            .await
            .expect("refresh the movie metadata")
            .expect("the refreshed movie exists");

        // Only `original_language` is compared; every other column is pinned by
        // `create_round_trips_every_field_by_id` and
        // `update_metadata_refreshes_metadata_fields_and_preserves_placement`.
        assert_eq!(
            (Some(code("en")), Some(code("en"))),
            (
                updated.original_language,
                stored_language(&storage, id).await
            ),
            "a refresh whose provider supplies an original language overwrites the stored one",
        );
    }

    #[tokio::test]
    async fn update_metadata_keeps_the_stored_language_when_the_provider_has_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie_in(&storage, Some("en")).await;
        let patch = MovieMetadataPatch {
            original_language: None,
            ..refreshed_patch()
        };

        let updated = storage
            .movies()
            .update_metadata(id, &patch, at(9_000))
            .await
            .expect("refresh the movie metadata")
            .expect("the refreshed movie exists");

        // Only `original_language` is compared; every other column is pinned by
        // `create_round_trips_every_field_by_id` and
        // `update_metadata_refreshes_metadata_fields_and_preserves_placement`.
        assert_eq!(
            (Some(code("en")), Some(code("en"))),
            (
                updated.original_language,
                stored_language(&storage, id).await
            ),
            "a refresh whose provider has no original language keeps the stored one",
        );
    }

    #[tokio::test]
    async fn an_unreadable_stored_original_language_is_malformed_data() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie_in(&storage, None).await;
        sqlx::query("UPDATE movies SET original_language = 'eng' WHERE id = ?1")
            .bind(id)
            .execute(storage.pool().write())
            .await
            .expect("store an unreadable original language");

        let read = storage.movies().by_id(id).await;

        assert!(
            matches!(read, Err(StorageError::MalformedData(ref message)) if message.contains("eng")),
            "a stored original language that is not two letters is malformed data, got {read:?}",
        );
    }

    #[tokio::test]
    async fn a_title_that_is_not_utf8_fails_the_list_not_the_task() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = movie_in(&storage, None).await;
        sqlx::query("UPDATE movies SET title = CAST(X'FF' AS TEXT) WHERE id = ?1")
            .bind(id)
            .execute(storage.pool().write())
            .await
            .expect("store a title that is not UTF-8");

        let read = storage.movies().list(&MovieFilter::default()).await;

        assert!(
            matches!(
                read,
                Err(StorageError::Query {
                    source: sqlx::Error::ColumnDecode { .. }
                })
            ),
            "a stored title that is not UTF-8 fails the list with a decode error, got {read:?}",
        );
    }

    fn detail_in(language: &str) -> MovieDetail {
        MovieDetail {
            title: "Parasite".to_owned(),
            original_title: Some("기생충".to_owned()),
            year: Some(2019),
            runtime_minutes: Some(132),
            imdb_id: None,
            overview: None,
            genres: Vec::new(),
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            poster_url: None,
            backdrop_url: None,
            language: Some(language.to_owned()),
            trailer_key: None,
            cast: Vec::new(),
            certification: None,
        }
    }

    #[test]
    fn the_metadata_patch_parses_the_detail_language() {
        // Only `original_language` is compared; the other patch fields are copied
        // from the detail unchanged.
        assert_eq!(
            (Some(code("ko")), None),
            (
                MovieMetadataPatch::from(detail_in("ko")).original_language,
                MovieMetadataPatch::from(detail_in("eng")).original_language,
            ),
            "the patch carries a two-letter detail language as a code and an unreadable one \
             as unknown",
        );
    }

    // `update_metadata` stamps `metadata_refreshed_at`, which is the sole
    // signal that removes a poster-less movie from the art-backfill candidate
    // set. The patch keeps `poster_url` NULL, so nothing but the stamp can drop
    // the movie from the set — isolating the stamp.
    #[tokio::test]
    async fn update_metadata_stamp_removes_the_backfill_candidate() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let mut bare = sample(550, "Fight Club", root, profile);
        bare.poster_url = None;
        let created = repo.create(&bare).await.expect("create");
        assert!(
            repo.list_art_backfill_candidates()
                .await
                .expect("candidates")
                .iter()
                .any(|movie| movie.id == created.id),
            "a poster-less, never-refreshed movie starts as a backfill candidate",
        );

        let mut patch = refreshed_patch();
        patch.poster_url = None;
        repo.update_metadata(created.id, &patch, at(9_000))
            .await
            .expect("update_metadata")
            .expect("some");

        assert!(
            !repo
                .list_art_backfill_candidates()
                .await
                .expect("candidates")
                .iter()
                .any(|movie| movie.id == created.id),
            "the metadata_refreshed_at stamp removes the movie from the candidate set",
        );
    }

    #[tokio::test]
    async fn release_refresh_candidates_are_stale_wanted_movies_never_refreshed_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let never = repo
            .create(&sample(1, "Never", root, profile))
            .await
            .expect("never");
        let stale = repo
            .create(&sample(2, "Stale", root, profile))
            .await
            .expect("stale");
        repo.mark_metadata_refreshed(stale.id, at(100))
            .await
            .expect("stamp stale");
        let boundary = repo
            .create(&sample(3, "Boundary", root, profile))
            .await
            .expect("boundary");
        repo.mark_metadata_refreshed(boundary.id, at(500))
            .await
            .expect("stamp boundary");
        let fresh = repo
            .create(&sample(4, "Fresh", root, profile))
            .await
            .expect("fresh");
        repo.mark_metadata_refreshed(fresh.id, at(501))
            .await
            .expect("stamp fresh");
        let filed = repo
            .create(&sample(5, "Filed", root, profile))
            .await
            .expect("filed");
        storage
            .movie_files()
            .insert(&test_util::movie_file(
                filed.id,
                "/data/movies/filed.mkv".to_owned(),
                1,
                QualityTier::WebDl1080p,
                at(5),
            ))
            .await
            .expect("movie file");
        let mut unmonitored = sample(6, "Unmonitored", root, profile);
        unmonitored.monitored = false;
        repo.create(&unmonitored).await.expect("unmonitored");
        let mut art_owned = sample(7, "Poster-less", root, profile);
        art_owned.poster_url = None;
        repo.create(&art_owned).await.expect("poster-less");
        let ids = |movies: Vec<Movie>| movies.into_iter().map(|movie| movie.id).collect::<Vec<_>>();

        assert_eq!(
            vec![never.id, stale.id, boundary.id],
            ids(repo
                .list_release_refresh_candidates(at(500), 10)
                .await
                .expect("candidates")),
            "monitored, file-less movies refreshed at or before the cutoff, never-refreshed \
             first; a poster-less never-refreshed row is left to the art-backfill set",
        );
        assert_eq!(
            vec![never.id, stale.id],
            ids(repo
                .list_release_refresh_candidates(at(500), 2)
                .await
                .expect("candidates")),
            "the limit keeps the never-refreshed and stalest rows",
        );
    }

    #[tokio::test]
    async fn update_metadata_missing_row_returns_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let result = storage
            .movies()
            .update_metadata(9_999, &refreshed_patch(), at(9_000))
            .await
            .expect("update_metadata");
        assert_eq!(None, result);
    }

    #[tokio::test]
    async fn mark_searched_stamps_last_search_at() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let created = repo
            .create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("create");
        repo.mark_searched(created.id, at(4_242))
            .await
            .expect("mark");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(Some(at(4_242)), loaded.movie.last_search_at);
    }

    #[tokio::test]
    async fn last_imported_at_reports_the_most_recent_file_added_at() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let with_files = repo
            .create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("with files");
        let without_files = repo
            .create(&sample(603, "The Matrix", root, profile))
            .await
            .expect("without files");
        // Two files at different times — the later one wins.
        for (path, secs) in [("/lib/fc-720.mkv", 3_000), ("/lib/fc-1080.mkv", 5_000)] {
            storage
                .movie_files()
                .insert(&test_util::movie_file(
                    with_files.id,
                    path.to_owned(),
                    1_024,
                    QualityTier::WebDl1080p,
                    at(secs),
                ))
                .await
                .expect("insert file");
        }

        let tracked = repo
            .by_id(with_files.id)
            .await
            .expect("by_id")
            .expect("some");
        assert_eq!(
            Some(at(5_000)),
            tracked.last_imported_at,
            "by_id must report the max file added_at",
        );
        let none = repo
            .by_id(without_files.id)
            .await
            .expect("by_id")
            .expect("some");
        assert_eq!(
            None, none.last_imported_at,
            "a movie with no files reports no last-import time",
        );

        // The list read computes the same derived column.
        let listed = repo.list(&MovieFilter::default()).await.expect("list");
        let by_id: std::collections::HashMap<i64, Option<Timestamp>> = listed
            .into_iter()
            .map(|t| (t.movie.id, t.last_imported_at))
            .collect();
        assert_eq!(Some(&Some(at(5_000))), by_id.get(&with_files.id));
        assert_eq!(Some(&None), by_id.get(&without_files.id));
    }

    #[tokio::test]
    async fn aggregates_report_total_size_and_largest_file_quality() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let with_files = repo
            .create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("with files");
        let without_files = repo
            .create(&sample(603, "The Matrix", root, profile))
            .await
            .expect("without files");
        // A smaller 720p file and a larger 1080p file: the total is their sum,
        // and the reported quality is the largest file's (ORDER BY size DESC).
        for (path, size, quality) in [
            ("/lib/fc-720.mkv", 1_000_000_000_u64, QualityTier::WebDl720p),
            (
                "/lib/fc-1080.mkv",
                3_000_000_000_u64,
                QualityTier::WebDl1080p,
            ),
        ] {
            storage
                .movie_files()
                .insert(&test_util::movie_file(
                    with_files.id,
                    path.to_owned(),
                    size,
                    quality,
                    at(100),
                ))
                .await
                .expect("insert file");
        }

        let tracked = repo
            .by_id(with_files.id)
            .await
            .expect("by_id")
            .expect("some");
        assert_eq!(Some(4_000_000_000), tracked.total_size_bytes);
        assert_eq!(
            Some(QualityTier::WebDl1080p),
            tracked.quality,
            "quality is the largest file's tier",
        );

        let none = repo
            .by_id(without_files.id)
            .await
            .expect("by_id")
            .expect("some");
        assert_eq!(None, none.total_size_bytes);
        assert_eq!(None, none.quality);

        // The list read computes the same aggregates.
        let listed = repo.list(&MovieFilter::default()).await.expect("list");
        let by_id: std::collections::HashMap<i64, (Option<u64>, Option<QualityTier>)> = listed
            .into_iter()
            .map(|t| (t.movie.id, (t.total_size_bytes, t.quality)))
            .collect();
        assert_eq!(
            Some(&(Some(4_000_000_000), Some(QualityTier::WebDl1080p))),
            by_id.get(&with_files.id),
        );
        assert_eq!(Some(&(None, None)), by_id.get(&without_files.id));
    }

    #[tokio::test]
    async fn delete_removes_the_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let created = repo
            .create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("create");
        repo.delete(created.id).await.expect("delete");
        assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
    }

    async fn movie_with_grabs(storage: &Storage) -> (i64, grab_rows::GrabRows) {
        let (root, profile) = fixtures(storage).await;
        let repo = storage.movies();
        let doomed = repo
            .create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("create the deleted movie")
            .id;
        let bystander = repo
            .create(&sample(603, "The Matrix", root, profile))
            .await
            .expect("create the bystander movie")
            .id;
        let rows = grab_rows::seed(
            storage,
            &[
                grab_rows::target(GrabTargetKind::Movie, doomed),
                grab_rows::target(GrabTargetKind::Movie, bystander),
                grab_rows::target(GrabTargetKind::Series, doomed),
            ],
        )
        .await;
        (doomed, rows)
    }

    #[tokio::test]
    async fn a_movie_delete_that_fails_leaves_its_grabs_and_blocklist_rows_as_they_were() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (doomed, seeded) = movie_with_grabs(&storage).await;
        grab_rows::arm_delete_fault(&storage, "movies").await;
        let failed = storage.movies().delete(doomed).await.is_err();
        let after_failure = grab_rows::read_back(&storage).await;
        grab_rows::clear_delete_fault(&storage, "movies").await;

        storage
            .movies()
            .delete(doomed)
            .await
            .expect("the retried delete");

        assert_eq!(
            (
                true,
                seeded.clone(),
                grab_rows::after_delete(
                    seeded,
                    &[grab_rows::target(GrabTargetKind::Movie, doomed)]
                ),
            ),
            (failed, after_failure, grab_rows::read_back(&storage).await),
            "a movie delete whose row delete fails retires and detaches nothing, in one \
             transaction with the delete; the retry does both",
        );
    }

    #[tokio::test]
    async fn posters_for_returns_posters_only_for_movies_that_have_one() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (root, profile) = fixtures(&storage).await;
        let repo = storage.movies();
        let with_poster = repo
            .create(&sample(550, "Fight Club", root, profile))
            .await
            .expect("with poster");
        let mut bare = sample(603, "The Matrix", root, profile);
        bare.poster_url = None;
        let bare = repo.create(&bare).await.expect("no poster");

        let posters = repo
            .posters_for(&[with_poster.id, bare.id, 9_999])
            .await
            .expect("posters_for");
        assert_eq!(
            Some(&"https://image.tmdb.org/p.jpg".to_owned()),
            posters.get(&with_poster.id),
        );
        assert!(
            !posters.contains_key(&bare.id),
            "a movie with no stored poster is absent from the map",
        );
        assert!(
            !posters.contains_key(&9_999),
            "an absent movie id is absent from the map",
        );
        assert_eq!(1, posters.len());
    }

    #[tokio::test]
    async fn posters_for_empty_slice_touches_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        assert!(
            storage
                .movies()
                .posters_for(&[])
                .await
                .expect("posters_for")
                .is_empty()
        );
    }
}
