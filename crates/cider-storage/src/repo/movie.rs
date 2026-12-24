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
use super::grab_target::GrabTarget;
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
    /// [`StorageError::Json`] if the filter's ids cannot be encoded or a movie's
    /// stored genres cannot be decoded, [`StorageError::MalformedData`] on another
    /// decode failure, or [`StorageError::Query`] on a query failure.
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
        filter.push_where(&mut builder)?;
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
    /// [`StorageError::Json`] if the filter's ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a year that does not fit `u16`, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn title_keys(
        &self,
        filter: &MovieFilter,
    ) -> Result<Vec<MovieTitleKey>, StorageError> {
        let mut builder =
            QueryBuilder::new("SELECT movies.id, movies.title, movies.year FROM movies");
        filter.push_where(&mut builder)?;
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
    /// [`StorageError::Json`] if the ids cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn titles_for(&self, ids: &[i64]) -> Result<HashMap<i64, String>, StorageError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids = serde_json::to_string(ids)?;
        let rows = sqlx::query!(
            r#"SELECT id AS "id!: i64", title
               FROM movies
               WHERE id IN (SELECT value FROM json_each(?1))"#,
            ids,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows.into_iter().map(|row| (row.id, row.title)).collect())
    }

    /// The poster URL of each movie in `ids` that has one, keyed by movie id.
    /// A movie absent from the table, or one with no stored poster, has no
    /// entry — the caller leaves the poster unresolved. An empty slice returns
    /// an empty map without touching the database.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn posters_for(&self, ids: &[i64]) -> Result<HashMap<i64, String>, StorageError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids = serde_json::to_string(ids)?;
        let rows = sqlx::query!(
            r#"SELECT id AS "id!: i64", poster_url AS "poster_url!: String"
               FROM movies
               WHERE poster_url IS NOT NULL
                 AND id IN (SELECT value FROM json_each(?1))"#,
            ids,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.id, row.poster_url))
            .collect())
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
mod test;
