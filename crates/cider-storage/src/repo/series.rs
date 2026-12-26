//! Series persistence — the TV library records cider tracks.
//!
//! A row that cannot be decoded back into
//! its validated domain type yields [`StorageError::MalformedData`].

use jiff::Timestamp;
use std::collections::{HashMap, HashSet};

use cider_core::{
    GrabTargetKind, LanguageCode, RequestTargetKind, SPECIALS_SEASON_NUMBER, Series, SeriesAlias,
    SeriesStatus, SeriesTitleKey,
};
use sqlx::{Executor, FromRow, QueryBuilder, Sqlite, SqliteConnection, Transaction};

use super::convert::{
    datetime_to_unix, i64_to_tmdb_opt, i64_to_tvdb, i64_to_u16, i64_to_u16_opt, i64_to_u64,
    str_to_imdb_opt, str_to_language_opt, str_to_url_opt, tmdb_to_i64_opt, tvdb_to_i64, u16_to_i64,
    u16_to_i64_opt, unix_to_datetime, unix_to_datetime_opt, url_to_string_opt, write_error,
};
use super::episode::{self, NewEpisode};
use super::grab_target::GrabTarget;
use super::request;
use super::season::{self, NewSeason};
use super::title_delete::{self, DeletedTitle, RetiredOpenGrabs};
use crate::error::StorageError;
use crate::pool::Pool;
use crate::where_builder::SeriesFilter;

// The `episode_files` rows backing an episode of series ?1 and no episode of any
// other series: the files a series delete takes with it.
macro_rules! owned_episode_files_sql {
    ($verb:literal) => {
        concat!(
            $verb,
            " FROM episode_files
              WHERE id IN (
                  SELECT efe.episode_file_id
                    FROM episode_file_episodes efe
                    JOIN episodes e ON e.id = efe.episode_id
                   WHERE e.series_id = ?1
              )
              AND id NOT IN (
                  SELECT efe.episode_file_id
                    FROM episode_file_episodes efe
                    JOIN episodes e ON e.id = efe.episode_id
                   WHERE e.series_id <> ?1
              )"
        )
    };
}

const DELETE_OWNED_EPISODE_FILES: &str = owned_episode_files_sql!("DELETE");
const OWNED_EPISODE_FILE_PATHS: &str = owned_episode_files_sql!("SELECT path");
const OWNED_EPISODE_FILE_TOTALS: &str =
    owned_episode_files_sql!("SELECT COUNT(*), COALESCE(SUM(size_bytes), 0)");

// The correlated subqueries read the outer `series.id`, so this list is only valid in a read whose outer table is `series` (the dynamic list and the `RETURNING` clauses both are).
const SERIES_COLUMNS: &str = super::with_sql!(concat {
    "series.id, series.tvdb_id, series.tmdb_id, series.imdb_id, \
     series.title, series.original_title, series.original_language, series.year, \
     series.status, series.overview, series.network, series.poster_url, series.backdrop_url, ",
    SERIES_MONITORED,
    " AS monitored, \
     series.quality_profile_id, series.root_folder_id, series.path, series.added_at, \
     series.last_search_at, \
     (SELECT json_group_array(json_object('title', series_aliases.title, 'year', series_aliases.year) \
             ORDER BY series_aliases.id) \
        FROM series_aliases WHERE series_aliases.series_id = series.id) AS aliases"
});

const STATUS_CONTINUING: &str = "continuing";
const STATUS_ENDED: &str = "ended";
const STATUS_UPCOMING: &str = "upcoming";

// The storage-contract string for a `SeriesStatus` — the enum's snake-case serde discriminant, stored bare (not JSON-quoted) in `series.status`.
pub const fn status_to_str(status: SeriesStatus) -> &'static str {
    match status {
        SeriesStatus::Continuing => STATUS_CONTINUING,
        SeriesStatus::Ended => STATUS_ENDED,
        SeriesStatus::Upcoming => STATUS_UPCOMING,
    }
}

fn str_to_status(value: &str) -> Result<SeriesStatus, StorageError> {
    match value {
        STATUS_CONTINUING => Ok(SeriesStatus::Continuing),
        STATUS_ENDED => Ok(SeriesStatus::Ended),
        STATUS_UPCOMING => Ok(SeriesStatus::Upcoming),
        other => Err(StorageError::MalformedData(format!(
            "unknown series status {other:?}"
        ))),
    }
}

/// Input to [`SeriesRepo::create`]. Carries everything but the surrogate key,
/// which the database assigns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSeries {
    /// TVDB identifier — the natural key, unique across the library.
    pub tvdb_id: cider_core::TvdbId,
    /// TMDB identifier, when cross-referenced.
    pub tmdb_id: Option<cider_core::TmdbId>,
    /// IMDb identifier, when linked.
    pub imdb_id: Option<cider_core::ImdbId>,
    /// Display title.
    pub title: String,
    /// Original-language title, when it differs.
    pub original_title: Option<String>,
    /// The language the series was made in, when known.
    pub original_language: Option<LanguageCode>,
    /// First-air year, when known.
    pub year: Option<u16>,
    /// Broadcast lifecycle status.
    pub status: SeriesStatus,
    /// Synopsis, when present.
    pub overview: Option<String>,
    /// Originating network / broadcaster, when known.
    pub network: Option<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<url::Url>,
    /// Backdrop artwork URL, when present.
    pub backdrop_url: Option<url::Url>,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Root folder the series' files live under.
    pub root_folder_id: i64,
    /// Absolute path of the series' library folder, when laid down.
    pub path: Option<String>,
    /// When the series was added to the library.
    pub added_at: Timestamp,
}

/// Partial update for [`SeriesRepo::update`] (PATCH semantics).
///
/// A `None` field leaves the column unchanged; a `Some` replaces it. Identity
/// fields (`tvdb_id`, `added_at`) are not editable here, and neither is whether
/// the series is monitored: that is read from its seasons, its episodes and,
/// until it has ended, its New seasons switch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeriesUpdate {
    /// New broadcast status, or `None` to leave unchanged.
    pub status: Option<SeriesStatus>,
    /// New quality profile, or `None` to leave unchanged.
    pub quality_profile_id: Option<i64>,
    /// New root folder, or `None` to leave unchanged.
    pub root_folder_id: Option<i64>,
    /// New library path, or `None` to leave unchanged.
    pub path: Option<String>,
}

/// The metadata-derived fields a metadata refresh overwrites on a tracked
/// series.
///
/// The pinned metadata set is `{title, original_title, year, status, overview,
/// network, imdb_id, poster_url, backdrop_url}` — `status` and `network` are
/// provider-derived and DO move on a refresh. It deliberately omits the
/// operator-owned placement (`monitored`, `quality_profile_id`,
/// `root_folder_id`, `path`) and the identity (`tvdb_id`, `tmdb_id`,
/// `added_at`): a refresh must never move a series' placement or identity.
/// Unlike [`SeriesUpdate`], this is a full overwrite of the metadata columns,
/// not PATCH semantics — a `None` sets the column NULL, it does not leave it
/// unchanged. The one exception is `original_language`: a `None` there keeps
/// the stored value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesMetadataPatch {
    /// IMDb identifier, when linked.
    pub imdb_id: Option<cider_core::ImdbId>,
    /// Display title.
    pub title: String,
    /// Original-language title, when it differs.
    pub original_title: Option<String>,
    /// The language the series was made in, or `None` to keep the stored one.
    pub original_language: Option<LanguageCode>,
    /// First-air year, when known.
    pub year: Option<u16>,
    /// Broadcast lifecycle status.
    pub status: SeriesStatus,
    /// Synopsis, when present.
    pub overview: Option<String>,
    /// Originating network / broadcaster, when known.
    pub network: Option<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<url::Url>,
    /// Backdrop artwork URL, when present.
    pub backdrop_url: Option<url::Url>,
}

impl From<&cider_core::SeriesDetail> for SeriesMetadataPatch {
    /// Project a provider [`SeriesDetail`](cider_core::SeriesDetail) onto the
    /// patch — the pinned provider-derived metadata set (`status` and `network`
    /// included). Identity
    /// (`tvdb_id` / `tmdb_id`) and genres are not part of the patch and are
    /// dropped. An `original_language` that is not two ASCII letters becomes
    /// unknown.
    fn from(detail: &cider_core::SeriesDetail) -> Self {
        Self {
            imdb_id: detail.imdb_id.clone(),
            title: detail.title.clone(),
            original_title: detail.original_title.clone(),
            original_language: detail
                .original_language
                .as_deref()
                .and_then(LanguageCode::parse),
            year: detail.year,
            status: detail.status,
            overview: detail.overview.clone(),
            network: detail.network.clone(),
            poster_url: detail.poster_url.clone(),
            backdrop_url: detail.backdrop_url.clone(),
        }
    }
}

/// A refreshed series, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshedSeries {
    pub series: Series,
    /// Seasons it did not list before.
    pub new_seasons: usize,
    /// Episodes it did not list before.
    pub new_episodes: usize,
}

#[derive(Default)]
struct Inserted {
    seasons: Vec<i64>,
    episodes: Vec<i64>,
}

/// A season together with the episodes that belong to it — the per-season
/// grouping [`SeriesRepo::create_with_children`] persists in one transaction.
///
/// The caller groups the metadata's flat episode list by season *before*
/// calling. The season's
/// [`NewSeason::series_id`] and each episode's [`NewEpisode::series_id`] /
/// [`NewEpisode::season_id`] are ignored and replaced with the ids the series
/// and season inserts return.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSeasonWithEpisodes {
    /// The season to insert. Its `series_id` is ignored (the inserted series id
    /// is used).
    pub season: NewSeason,
    /// The episodes of that season. Each is inserted keyed to the inserted
    /// series id and the inserted season id, so its `series_id` / `season_id`
    /// are ignored.
    pub episodes: Vec<NewEpisode>,
}

/// The episode files a series delete would take with it, counted and summed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnedFiles {
    pub count: u64,
    pub size_bytes: u64,
}

/// The outcome of replacing a series' aliases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AliasWrite {
    /// The list replaced the stored one; `widened` when it holds an alias,
    /// with its year, that the stored list lacked.
    Saved { series: Box<Series>, widened: bool },
    /// No series has the id.
    NoSeries,
    /// Nothing was stored.
    Refused(AliasRefusal),
}

/// Why an alias list was refused; nothing is stored.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AliasRefusal {
    /// Two aliases of the list fold to one title.
    #[error("{:?} is in the list twice", .alias.title())]
    DuplicateInList { alias: SeriesAlias },
    /// An alias is the series' own title or original title.
    #[error("{:?} is the series' own title", .alias.title())]
    OwnTitle { alias: SeriesAlias },
    /// A release the alias names could name another series, or one another
    /// series' name names could name the alias.
    #[error("{:?} names the same releases as series {series_id}, {series_title:?}", .alias.title())]
    Taken {
        alias: SeriesAlias,
        series_id: i64,
        series_title: String,
    },
}

#[derive(FromRow)]
struct SeriesRow {
    id: i64,
    tvdb_id: i64,
    tmdb_id: Option<i64>,
    imdb_id: Option<String>,
    title: String,
    original_title: Option<String>,
    original_language: Option<String>,
    year: Option<i64>,
    status: String,
    overview: Option<String>,
    network: Option<String>,
    poster_url: Option<String>,
    backdrop_url: Option<String>,
    monitored: bool,
    quality_profile_id: i64,
    root_folder_id: i64,
    path: Option<String>,
    added_at: i64,
    last_search_at: Option<i64>,
    aliases: String,
}

// `SeriesRow`'s typed column list, spliced into its queries by `with_sql!`; it
// goes back onto the macro's input, so its monitored rule is spliced in turn.
macro_rules! series_row {
    (@splice [$($callee:ident)::+] [$($done:tt)*] $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)*] r#"id AS "id!: i64",
                   tvdb_id AS "tvdb_id!: i64",
                   tmdb_id AS "tmdb_id?: i64",
                   imdb_id AS "imdb_id?: String",
                   title,
                   original_title AS "original_title?: String",
                   original_language AS "original_language?: String",
                   year AS "year?: i64",
                   status,
                   overview AS "overview?: String",
                   network AS "network?: String",
                   poster_url AS "poster_url?: String",
                   backdrop_url AS "backdrop_url?: String",
                   "# + SERIES_MONITORED + r#" AS "monitored!: bool",
                   quality_profile_id AS "quality_profile_id!: i64",
                   root_folder_id AS "root_folder_id!: i64",
                   path AS "path?: String",
                   added_at AS "added_at!: i64",
                   last_search_at AS "last_search_at?: i64",
                   (SELECT json_group_array(json_object('title', series_aliases.title, 'year', series_aliases.year)
                           ORDER BY series_aliases.id)
                      FROM series_aliases WHERE series_aliases.series_id = series.id) AS "aliases!: String""#
            $($rest)*)
    };
}

#[derive(serde::Deserialize)]
struct StoredAlias {
    title: String,
    year: Option<i64>,
}

impl StoredAlias {
    fn decode(self, series_id: i64) -> Result<SeriesAlias, StorageError> {
        i64_to_u16_opt(self.year, "series_aliases.year").and_then(|year| {
            SeriesAlias::new(&self.title, year).map_err(|source| StorageError::DecodeSeriesAlias {
                series_id,
                title: self.title,
                source,
            })
        })
    }
}

/// Persistence for the `series` table.
pub struct SeriesRepo<'a> {
    pool: &'a Pool,
}

impl<'a> SeriesRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a series and return the stored row.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] if the `tvdb_id` (or `tmdb_id`) is
    /// already tracked, [`StorageError::MalformedData`] if a read-back row is
    /// inconsistent, or [`StorageError::Query`] on any other query failure
    /// (e.g. a `root_folder_id` / `quality_profile_id` that does not exist).
    pub async fn create(&self, series: &NewSeries) -> Result<Series, StorageError> {
        insert_with(self.pool.write(), series).await
    }

    /// Insert a series together with all of its seasons and episodes in one
    /// transaction, returning the stored series row.
    ///
    /// The whole add is atomic: the series row, every season, and every episode
    /// commit together or not at all. No orphan `series` row is left to block a retry on the unique
    /// `tvdb_id` constraint. The seasons it gains later arrive unmonitored.
    ///
    /// The
    /// `season_id` carried on every [`NewEpisode`] is ignored and replaced with
    /// the freshly-inserted season's id.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] on a UNIQUE violation (a duplicate
    /// `tvdb_id`, season number, or episode number),
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on any other query failure (e.g. an unknown
    /// `root_folder_id` / `quality_profile_id`).
    pub async fn create_with_children(
        &self,
        series: &NewSeries,
        seasons: &[NewSeasonWithEpisodes],
    ) -> Result<Series, StorageError> {
        self.create_tree(series, seasons, false).await
    }

    /// Insert a series with its seasons and episodes in one transaction, its New
    /// seasons switch on: each regular one of `seasons` yet to start at its
    /// `added_at` is monitored, whatever that season's own flag says, and so are
    /// the regular seasons it gains until it has ended.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] on a duplicate `tvdb_id`, season or episode
    /// number, else [`StorageError::MalformedData`] or [`StorageError::Query`].
    pub async fn create_with_new_seasons(
        &self,
        series: &NewSeries,
        seasons: &[NewSeasonWithEpisodes],
    ) -> Result<Series, StorageError> {
        self.create_tree(series, seasons, true).await
    }

    async fn create_tree(
        &self,
        series: &NewSeries,
        seasons: &[NewSeasonWithEpisodes],
        new_seasons_monitored: bool,
    ) -> Result<Series, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;

        let natural_id = tvdb_to_i64(series.tvdb_id);
        let series_id = insert_with(&mut *tx, series).await?.id;

        // The surrogate ids the seasons and episodes hang off are not known until
        // their parents are inserted, so the caller's placeholder `series_id` /
        // `season_id` fields are ignored and replaced here: every season keys to
        // the inserted series id, every episode to its inserted season's id.
        for group in seasons {
            let new_season = NewSeason {
                series_id,
                ..group.season
            };
            let season_id = season::insert_with(&mut *tx, &new_season).await?.id;
            for episode in &group.episodes {
                let new_episode = NewEpisode {
                    series_id,
                    season_id,
                    ..episode.clone()
                };
                episode::insert_with(&mut *tx, &new_episode).await?;
            }
        }
        if new_seasons_monitored {
            set_new_seasons_switch_tx(&mut tx, series_id, true).await?;
            season::set_yet_to_start_monitored(&mut tx, series_id, true, series.added_at).await?;
        }

        tx.commit()
            .await
            .map_err(|err| write_error(err, &format!("series tvdb_id {natural_id}")))?;
        // Re-read after the commit so the derived `monitored` reflects the
        // children just inserted: the series INSERT's own `RETURNING` ran before
        // any season or episode existed, so its `monitored` is always `false`.
        self.by_id(series_id).await?.ok_or_else(|| {
            StorageError::MalformedData(format!("series {series_id} vanished after insert"))
        })
    }

    /// Fetch a series by surrogate id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<Series>, StorageError> {
        let row = super::with_sql!(sqlx::query_as {
            SeriesRow,
            r#"SELECT
                   "# + series_row!() + r#"
               FROM series WHERE id = ?1"#,
            id,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// Fetch a series by its TVDB id, or `None` if absent. Backs the
    /// add-by-tvdb dedupe and the import pipeline's id-first match.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_tvdb_id(
        &self,
        tvdb_id: cider_core::TvdbId,
    ) -> Result<Option<Series>, StorageError> {
        let tvdb = tvdb_to_i64(tvdb_id);
        let row = super::with_sql!(sqlx::query_as {
            SeriesRow,
            r#"SELECT
                   "# + series_row!() + r#"
               FROM series WHERE tvdb_id = ?1"#,
            tvdb,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// List series matching `filter`, title then id. An empty filter lists the
    /// whole library.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the filter's ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list(&self, filter: &SeriesFilter) -> Result<Vec<Series>, StorageError> {
        let mut builder = QueryBuilder::new("SELECT ");
        builder.push(SERIES_COLUMNS).push(" FROM series");
        filter.push_where(&mut builder)?;
        builder.push(" ORDER BY series.title, series.id");
        let rows = builder
            .build_query_as::<SeriesRow>()
            .fetch_all(self.pool.read())
            .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The number of series in the library.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn count(&self) -> Result<u64, StorageError> {
        sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!: u32" FROM series"#)
            .fetch_one(self.pool.read())
            .await
            .map(u64::from)
            .map_err(StorageError::from)
    }

    /// List every monitored series (one with at least one monitored season or
    /// episode, or one not ended whose new seasons are monitored),
    /// least-recently-searched first (NULL `last_search_at` — never
    /// searched — sorts first; `id` breaks ties).
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list_monitored(&self) -> Result<Vec<Series>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            SeriesRow,
            r#"SELECT
                   "# + series_row!() + r#"
               FROM series
               WHERE "# + SERIES_MONITORED + r#"
               ORDER BY last_search_at IS NOT NULL, last_search_at, id"#,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// Apply a partial update, writing only the fields it names, and return the
    /// stored row, or `None` if no row has `id`.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure (an unknown `root_folder_id`
    /// / `quality_profile_id` violates the FK).
    pub async fn update(
        &self,
        id: i64,
        update: &SeriesUpdate,
    ) -> Result<Option<Series>, StorageError> {
        let status = update.status.map(status_to_str);
        let row = super::with_sql!(sqlx::query_as {
            SeriesRow,
            r#"UPDATE series
                   SET status = COALESCE(?2, status),
                       quality_profile_id = COALESCE(?3, quality_profile_id),
                       root_folder_id = COALESCE(?4, root_folder_id),
                       path = COALESCE(?5, path)
                 WHERE id = ?1
               RETURNING
                   "# + series_row!(),
            id,
            status,
            update.quality_profile_id,
            update.root_folder_id,
            update.path,
        })
        .fetch_optional(self.pool.write())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// Set `monitored` on every season and episode of the series, and on the
    /// seasons it gains later, in one transaction. Returns the refreshed series
    /// with its now-derived `monitored`, or `None` when no row has `id`.
    ///
    /// An ended series with no seasons stays `false` after a `true` request
    /// (there is nothing to monitor).
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn set_series_monitored(
        &self,
        id: i64,
        monitored: bool,
    ) -> Result<Option<Series>, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        if !set_new_seasons_switch_tx(&mut tx, id, monitored).await? {
            return Ok(None);
        }
        sqlx::query("UPDATE seasons SET monitored = ?2 WHERE series_id = ?1")
            .bind(id)
            .bind(monitored)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE episodes SET monitored = ?2 WHERE series_id = ?1")
            .bind(id)
            .bind(monitored)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.by_id(id).await
    }

    /// Series `id`'s New seasons switch: whether the regular seasons it gains
    /// until it has ended arrive monitored. `None` if no row has `id`.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn monitors_new_seasons(&self, id: i64) -> Result<Option<bool>, StorageError> {
        sqlx::query_scalar!(
            r#"SELECT monitors_new_seasons AS "monitors_new_seasons!: bool"
               FROM series WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// Set series `id`'s New seasons switch, whether the regular seasons it gains
    /// until it has ended arrive monitored, and with it `monitored` on each listed
    /// season yet to start at `now` and on its episodes. A season that has started
    /// and the specials keep theirs. A no-op when no row has `id`.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn set_new_seasons_monitored(
        &self,
        id: i64,
        monitored: bool,
        now: Timestamp,
    ) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        set_new_seasons_switch_tx(&mut tx, id, monitored).await?;
        season::set_yet_to_start_monitored(&mut tx, id, monitored, now).await?;
        tx.commit().await.map_err(StorageError::from)
    }

    /// Take over the provider's `patch` and `children` of series `id`; `None` if no
    /// row has it. None is deleted, and `children`'s `monitored` is ignored: a new
    /// regular season follows the New seasons switch, with it on an ended series
    /// that goes on has each season yet to start monitored, the rest stays.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn refresh(
        &self,
        id: i64,
        patch: &SeriesMetadataPatch,
        children: &[NewSeasonWithEpisodes],
        now: Timestamp,
    ) -> Result<Option<RefreshedSeries>, StorageError> {
        let ended = status_to_str(SeriesStatus::Ended);
        let mut tx = self.pool.begin_immediate().await?;
        let Some(before) = sqlx::query!(
            r#"SELECT status = ?2 AS "ended!: bool",
                      monitors_new_seasons AS "monitors_new_seasons!: bool"
               FROM series WHERE id = ?1"#,
            id,
            ended,
        )
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(None);
        };
        overwrite_metadata(&mut tx, id, patch, now).await?;
        let since = request::newest_event(&mut tx).await?;
        let inserted = upsert_children(
            &mut tx,
            id,
            children,
            before.monitors_new_seasons && !before.ended,
        )
        .await?;
        let goes_on = before.ended && !matches!(patch.status, SeriesStatus::Ended);
        if goes_on && before.monitors_new_seasons {
            season::set_yet_to_start_monitored(&mut tx, id, true, now).await?;
        }
        request::record_gained(&mut tx, id, &inserted.seasons, &inserted.episodes, since).await?;
        tx.commit().await?;
        Ok(self.by_id(id).await?.map(|series| RefreshedSeries {
            series,
            new_seasons: inserted.seasons.len(),
            new_episodes: inserted.episodes.len(),
        }))
    }

    /// Stamp a series' `metadata_refreshed_at` with `now` without touching any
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
            "UPDATE series SET metadata_refreshed_at = ?2 WHERE id = ?1",
            id,
            at,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// The series eligible for the art-backfill loop: those with no poster and
    /// no prior metadata refresh (`poster_url IS NULL AND metadata_refreshed_at
    /// IS NULL`), monitored and unmonitored alike.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list_art_backfill_candidates(&self) -> Result<Vec<Series>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            SeriesRow,
            r#"SELECT
                   "# + series_row!() + r#"
               FROM series
               WHERE poster_url IS NULL AND metadata_refreshed_at IS NULL
               ORDER BY id"#,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The monitored series whose metadata the provider can still change —
    /// continuing or upcoming, never ended — due a scheduled episode-list sync as
    /// of `cutoff`: never refreshed, or last refreshed at/before the cutoff.
    /// Least-recently-refreshed first — never-refreshed rows lead
    /// (SQLite orders `NULL` first ascending) — capped at `limit` so one tick
    /// never hammers the provider across a large library.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list_episode_sync_candidates(
        &self,
        cutoff: Timestamp,
        limit: i64,
    ) -> Result<Vec<Series>, StorageError> {
        let cutoff = datetime_to_unix(cutoff);
        let continuing = status_to_str(SeriesStatus::Continuing);
        let upcoming = status_to_str(SeriesStatus::Upcoming);
        let rows = super::with_sql!(sqlx::query_as {
            SeriesRow,
            r#"SELECT
                   "# + series_row!() + r#"
               FROM series
               WHERE "# + SERIES_MONITORED + r#"
                 AND status IN (?1, ?2)
                 AND (metadata_refreshed_at IS NULL OR metadata_refreshed_at <= ?3)
               ORDER BY metadata_refreshed_at ASC, id ASC
               LIMIT ?4"#,
            continuing,
            upcoming,
            cutoff,
            limit,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// Stamp a series' `last_search_at` with `searched_at`. A no-op when no row
    /// has `id`.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn mark_searched(&self, id: i64, searched_at: Timestamp) -> Result<(), StorageError> {
        let at = datetime_to_unix(searched_at);
        sqlx::query!(
            "UPDATE series SET last_search_at = ?2 WHERE id = ?1",
            id,
            at
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// The paths of the episode files a delete of series `id` takes with it:
    /// each backing one of its episodes and no other series' episode.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn owned_file_paths(&self, id: i64) -> Result<Vec<String>, StorageError> {
        sqlx::query_scalar(OWNED_EPISODE_FILE_PATHS)
            .bind(id)
            .fetch_all(self.pool.read())
            .await
            .map_err(StorageError::from)
    }

    /// The number and total size of the episode files a delete of series `id` takes with it.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; [`StorageError::MalformedData`]
    /// on a negative count or size.
    pub async fn owned_files(&self, id: i64) -> Result<OwnedFiles, StorageError> {
        let (count, size_bytes): (i64, i64) = sqlx::query_as(OWNED_EPISODE_FILE_TOTALS)
            .bind(id)
            .fetch_one(self.pool.read())
            .await?;
        Ok(OwnedFiles {
            count: i64_to_u64(count)?,
            size_bytes: i64_to_u64(size_bytes)?,
        })
    }

    /// Delete a series by id, sweeping away the episode files it exclusively
    /// owned in the same transaction.
    ///
    /// The series' seasons, episodes, episode-file links, and history cascade
    /// away. A file also backing another series' episode
    /// is kept.
    ///
    /// In the same transaction, each open grab of the series is retired as
    /// failed with the reason "its library title was deleted", and the delete
    /// clears the series from every grab, blocklist and refusal row naming it. A
    /// retired grab's download stays on its client and is logged at WARN once
    /// the delete commits.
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

    /// The titles of the series among `ids`, by id; an absent id is left out.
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
               FROM series
               WHERE id IN (SELECT value FROM json_each(?1))"#,
            ids,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows.into_iter().map(|row| (row.id, row.title)).collect())
    }

    /// The poster URL of each series in `ids` that has one, keyed by series id.
    /// A series absent from the table, or one with no stored poster, has no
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
               FROM series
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

    fn decode_row(row: SeriesRow) -> Result<Series, StorageError> {
        let aliases = serde_json::from_str::<Vec<StoredAlias>>(&row.aliases)?
            .into_iter()
            .map(|stored| stored.decode(row.id))
            .collect::<Result<_, _>>()?;
        Ok(Series {
            id: row.id,
            tvdb_id: i64_to_tvdb(row.tvdb_id)?,
            tmdb_id: i64_to_tmdb_opt(row.tmdb_id)?,
            imdb_id: str_to_imdb_opt(row.imdb_id)?,
            title: row.title,
            original_title: row.original_title,
            original_language: str_to_language_opt(row.original_language)?,
            year: i64_to_u16_opt(row.year, "year")?,
            status: str_to_status(&row.status)?,
            overview: row.overview,
            network: row.network,
            poster_url: str_to_url_opt(row.poster_url, "poster_url")?,
            backdrop_url: str_to_url_opt(row.backdrop_url, "backdrop_url")?,
            monitored: row.monitored,
            quality_profile_id: row.quality_profile_id,
            root_folder_id: row.root_folder_id,
            path: row.path,
            added_at: unix_to_datetime(row.added_at, "added_at")?,
            last_search_at: unix_to_datetime_opt(row.last_search_at, "last_search_at")?,
            aliases,
        })
    }

    /// Replace the aliases of series `series_id` with `aliases`, in their
    /// order, unless the list is refused; `[]` clears them.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn set_aliases(
        &self,
        series_id: i64,
        aliases: &[SeriesAlias],
    ) -> Result<AliasWrite, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let library = library_tx(&mut tx).await?;
        let write = match library.iter().find(|series| series.id == series_id) {
            None => AliasWrite::NoSeries,
            Some(series) => {
                if let Some(refusal) = alias_refusal(series, aliases, &library) {
                    AliasWrite::Refused(refusal)
                } else {
                    replace_aliases_tx(&mut tx, series_id, aliases).await?;
                    AliasWrite::Saved {
                        series: Box::new(series_by_id_tx(&mut tx, series_id).await?),
                        widened: aliases.iter().any(|alias| !series.aliases.contains(alias)),
                    }
                }
            }
        };
        tx.commit().await?;
        Ok(write)
    }
}

fn alias_refusal(
    series: &Series,
    aliases: &[SeriesAlias],
    library: &[Series],
) -> Option<AliasRefusal> {
    let own: Vec<SeriesTitleKey> = std::iter::once(series.title.as_str())
        .chain(series.original_title.as_deref())
        .map(SeriesTitleKey::of)
        .collect();
    aliases.iter().enumerate().find_map(|(index, alias)| {
        let key = SeriesTitleKey::of(alias.title());
        if aliases[..index]
            .iter()
            .any(|earlier| SeriesTitleKey::of(earlier.title()) == key)
        {
            Some(AliasRefusal::DuplicateInList {
                alias: alias.clone(),
            })
        } else if own.contains(&key) {
            Some(AliasRefusal::OwnTitle {
                alias: alias.clone(),
            })
        } else {
            library
                .iter()
                .filter(|other| other.id != series.id)
                .find(|other| alias.collides_with(other.titled()))
                .map(|other| AliasRefusal::Taken {
                    alias: alias.clone(),
                    series_id: other.id,
                    series_title: other.title.clone(),
                })
        }
    })
}

async fn library_tx(tx: &mut Transaction<'_, Sqlite>) -> Result<Vec<Series>, StorageError> {
    sqlx::query_as::<_, SeriesRow>(sqlx::AssertSqlSafe(format!(
        "SELECT {SERIES_COLUMNS} FROM series"
    )))
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(SeriesRepo::decode_row)
    .collect()
}

async fn series_by_id_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: i64,
) -> Result<Series, StorageError> {
    let row = sqlx::query_as::<_, SeriesRow>(sqlx::AssertSqlSafe(format!(
        "SELECT {SERIES_COLUMNS} FROM series WHERE series.id = ?1"
    )))
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    SeriesRepo::decode_row(row)
}

async fn replace_aliases_tx(
    tx: &mut Transaction<'_, Sqlite>,
    series_id: i64,
    aliases: &[SeriesAlias],
) -> Result<(), StorageError> {
    sqlx::query("DELETE FROM series_aliases WHERE series_id = ?1")
        .bind(series_id)
        .execute(&mut **tx)
        .await?;
    for alias in aliases {
        sqlx::query("INSERT INTO series_aliases (series_id, title, year) VALUES (?1, ?2, ?3)")
            .bind(series_id)
            .bind(alias.title())
            .bind(u16_to_i64_opt(alias.year()))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

async fn overwrite_metadata(
    tx: &mut Transaction<'_, Sqlite>,
    id: i64,
    patch: &SeriesMetadataPatch,
    now: Timestamp,
) -> Result<(), StorageError> {
    let imdb = patch.imdb_id.as_ref().map(|id| id.as_str().to_owned());
    let year = u16_to_i64_opt(patch.year);
    let status = status_to_str(patch.status);
    let poster_url = url_to_string_opt(patch.poster_url.as_ref());
    let backdrop_url = url_to_string_opt(patch.backdrop_url.as_ref());
    let refreshed_at = datetime_to_unix(now);
    let original_language = patch.original_language.as_ref().map(LanguageCode::as_str);
    sqlx::query!(
        "UPDATE series
            SET imdb_id = ?2, title = ?3, original_title = ?4, year = ?5,
                status = ?6, overview = ?7, network = ?8, poster_url = ?9,
                backdrop_url = ?10, metadata_refreshed_at = ?11,
                original_language = COALESCE(?12, original_language)
          WHERE id = ?1",
        id,
        imdb,
        patch.title,
        patch.original_title,
        year,
        status,
        patch.overview,
        patch.network,
        poster_url,
        backdrop_url,
        refreshed_at,
        original_language,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn upsert_children(
    tx: &mut Transaction<'_, Sqlite>,
    series_id: i64,
    children: &[NewSeasonWithEpisodes],
    new_seasons_monitored: bool,
) -> Result<Inserted, StorageError> {
    let mut seasons: HashMap<u16, (i64, bool)> = HashMap::new();
    for (id, number, monitored) in sqlx::query_as::<_, (i64, i64, bool)>(
        "SELECT id, number, monitored FROM seasons WHERE series_id = ?1",
    )
    .bind(series_id)
    .fetch_all(&mut **tx)
    .await?
    {
        let number = i64_to_u16(number, "season number")?;
        seasons.insert(number, (id, monitored));
    }
    let mut present: HashSet<(i64, i64)> = HashSet::new();
    for pair in sqlx::query_as::<_, (i64, i64)>(
        "SELECT season_id, number FROM episodes WHERE series_id = ?1",
    )
    .bind(series_id)
    .fetch_all(&mut **tx)
    .await?
    {
        present.insert(pair);
    }

    let mut added = Inserted::default();
    for group in children {
        let (season_id, season_monitored) =
            if let Some(&resolved) = seasons.get(&group.season.number) {
                resolved
            } else {
                let resolved = insert_season_absent(
                    tx,
                    series_id,
                    group.season.number,
                    new_seasons_monitored && group.season.number != SPECIALS_SEASON_NUMBER,
                )
                .await?;
                if resolved.inserted {
                    added.seasons.push(resolved.id);
                }
                let pair = (resolved.id, resolved.monitored);
                seasons.insert(group.season.number, pair);
                pair
            };

        for episode in &group.episodes {
            let number = u16_to_i64(episode.number);
            let absolute_number = u16_to_i64_opt(episode.absolute_number);
            let aired_at = episode.aired_at.map(datetime_to_unix);
            if present.contains(&(season_id, number)) {
                sqlx::query(
                    "UPDATE episodes SET title = ?3, aired_at = ?4, absolute_number = ?5 \
                     WHERE season_id = ?1 AND number = ?2",
                )
                .bind(season_id)
                .bind(number)
                .bind(&episode.title)
                .bind(aired_at)
                .bind(absolute_number)
                .execute(&mut **tx)
                .await?;
            } else {
                // A duplicate within `children` conflicts on the second insert and
                // is absorbed (ON CONFLICT DO NOTHING) rather than aborting.
                let inserted: Option<i64> = sqlx::query_scalar(
                    "INSERT INTO episodes \
                         (series_id, season_id, number, absolute_number, title, aired_at, monitored) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                     ON CONFLICT (season_id, number) DO NOTHING RETURNING id",
                )
                .bind(series_id)
                .bind(season_id)
                .bind(number)
                .bind(absolute_number)
                .bind(&episode.title)
                .bind(aired_at)
                .bind(season_monitored)
                .fetch_optional(&mut **tx)
                .await?;
                added.episodes.extend(inserted);
                present.insert((season_id, number));
            }
        }
    }
    Ok(added)
}

/// Delete series `id` with all it owns, once its open grabs, which it returns,
/// are retired. The caller commits.
///
/// # Errors
/// [`StorageError::Query`] on a query failure.
pub(super) async fn delete_with(
    conn: &mut SqliteConnection,
    id: i64,
) -> Result<RetiredOpenGrabs, StorageError> {
    let deleted = DeletedTitle::One(GrabTarget {
        kind: GrabTargetKind::Series,
        id,
    });
    let retired = title_delete::retire_open(&mut *conn, deleted).await?;
    // `episode_files` rows carry no FK (one file may back several episodes), so the sweep runs first, while the link rows still exist.
    sqlx::query(DELETE_OWNED_EPISODE_FILES)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM series WHERE id = ?1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(retired)
}

// Set by hand, the switch is no request's any more, so taking one back leaves it.
async fn set_new_seasons_switch_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: i64,
    monitored: bool,
) -> Result<bool, StorageError> {
    let series = RequestTargetKind::Series.as_str();
    sqlx::query!(
        "UPDATE requests SET turned_on_new_seasons = 0
          WHERE turned_on_new_seasons = 1 AND target_kind = ?2
            AND target_tvdb_id = (SELECT tvdb_id FROM series WHERE id = ?1)",
        id,
        series,
    )
    .execute(&mut **tx)
    .await?;
    sqlx::query!(
        "UPDATE series SET monitors_new_seasons = ?2 WHERE id = ?1",
        id,
        monitored,
    )
    .execute(&mut **tx)
    .await
    .map(|written| written.rows_affected() == 1)
    .map_err(StorageError::from)
}

async fn insert_with<'executor, E>(executor: E, series: &NewSeries) -> Result<Series, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let natural_id = tvdb_to_i64(series.tvdb_id);
    let cross_ref = tmdb_to_i64_opt(series.tmdb_id);
    let imdb = series.imdb_id.as_ref().map(|id| id.as_str().to_owned());
    let year = u16_to_i64_opt(series.year);
    let status = status_to_str(series.status);
    let poster_url = url_to_string_opt(series.poster_url.as_ref());
    let backdrop_url = url_to_string_opt(series.backdrop_url.as_ref());
    let added_at = datetime_to_unix(series.added_at);
    let original_language = series.original_language.as_ref().map(LanguageCode::as_str);
    let row = super::with_sql!(sqlx::query_as {
        SeriesRow,
        r#"INSERT INTO series
                   (tvdb_id, tmdb_id, imdb_id, title, original_title, year, status,
                    overview, network, poster_url, backdrop_url,
                    quality_profile_id, root_folder_id, path, added_at, original_language)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
               RETURNING
                   "# + series_row!(),
        natural_id,
        cross_ref,
        imdb,
        series.title,
        series.original_title,
        year,
        status,
        series.overview,
        series.network,
        poster_url,
        backdrop_url,
        series.quality_profile_id,
        series.root_folder_id,
        series.path,
        added_at,
        original_language,
    })
    .fetch_one(executor)
    .await
    .map_err(|err| write_error(err, &format!("series tvdb_id {natural_id}")))?;
    SeriesRepo::decode_row(row)
}

// Whether this call actually inserted the row (so only genuinely-new seasons are counted).
struct AbsentSeason {
    id: i64,
    monitored: bool,
    inserted: bool,
}

// `ON CONFLICT DO NOTHING` so a concurrent tick's identical insert never aborts the run.
async fn insert_season_absent(
    tx: &mut Transaction<'_, Sqlite>,
    series_id: i64,
    number: u16,
    monitored: bool,
) -> Result<AbsentSeason, StorageError> {
    let number = u16_to_i64(number);
    let inserted: Option<(i64,)> = sqlx::query_as(
        "INSERT INTO seasons (series_id, number, monitored) VALUES (?1, ?2, ?3) \
         ON CONFLICT (series_id, number) DO NOTHING RETURNING id",
    )
    .bind(series_id)
    .bind(number)
    .bind(monitored)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((id,)) = inserted {
        return Ok(AbsentSeason {
            id,
            monitored,
            inserted: true,
        });
    }
    let (id, monitored) = sqlx::query_as::<_, (i64, bool)>(
        "SELECT id, monitored FROM seasons WHERE series_id = ?1 AND number = ?2",
    )
    .bind(series_id)
    .bind(number)
    .fetch_one(&mut **tx)
    .await?;
    Ok(AbsentSeason {
        id,
        monitored,
        inserted: false,
    })
}

#[cfg(test)]
mod test;
