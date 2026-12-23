//! Episode persistence: the episodes of a season. An episode's `series_id` and
//! `season_id` are both `ON DELETE CASCADE`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use cider_core::{Episode, QualityTier, SPECIALS_SEASON_NUMBER, SeasonAirDates, SeasonDelivery};
use jiff::Timestamp;
use sqlx::{Executor, QueryBuilder, Sqlite, SqliteConnection};

use super::convert::{
    datetime_to_unix, i64_to_u16, i64_to_u16_opt, i64_to_u32, str_to_quality_opt, u16_to_i64,
    u16_to_i64_opt, unix_to_datetime, unix_to_datetime_opt, write_error,
};
use crate::error::StorageError;
use crate::pool::Pool;

/// Input to [`EpisodeRepo::create`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEpisode {
    /// Owning series (denormalised from the season for direct per-series reads).
    pub series_id: i64,
    /// Owning season.
    pub season_id: i64,
    /// Episode number within its season. Unique within that season.
    pub number: u16,
    /// Series-absolute episode number, when the provider tracks one.
    pub absolute_number: Option<u16>,
    /// Episode title, when present.
    pub title: Option<String>,
    /// First-aired timestamp, when known.
    pub aired_at: Option<Timestamp>,
    /// Whether the search loop includes this episode.
    pub monitored: bool,
}

/// Partial update for [`EpisodeRepo::update`] (PATCH semantics).
///
/// A `None` field leaves the column unchanged; a `Some` replaces it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EpisodeUpdate {
    /// New title, or `None` to leave unchanged.
    pub title: Option<String>,
    /// New air date, or `None` to leave unchanged.
    pub aired_at: Option<Timestamp>,
    /// New monitored flag, or `None` to leave unchanged.
    pub monitored: Option<bool>,
}

/// Per-season episode counts for a series (returned by
/// [`EpisodeRepo::season_counts`]).
///
/// Carries the season's total episode count and how many of those have at least
/// one attached file, keyed by `season_id` so the caller pairs each row back to
/// its season.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeasonEpisodeCounts {
    /// The season these counts belong to.
    pub season_id: i64,
    /// Total episodes in the season.
    pub total: u32,
    /// Episodes with at least one attached file.
    pub downloaded: u32,
}

/// Series-wide episode counts (returned by [`EpisodeRepo::counts_for_series`]).
///
/// Carries a series' total episode count across its regular seasons (the
/// specials season, [`SPECIALS_SEASON_NUMBER`], is left out) and how many of
/// those have at least one attached file, keyed by `series_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeriesEpisodeCounts {
    /// Total episodes across the series' seasons.
    pub total: u32,
    /// Episodes with at least one attached file.
    pub downloaded: u32,
}

/// Series-wide monitored-scoped status inputs (returned by
/// [`EpisodeRepo::monitored_counts_for_series`]).
///
/// Every count is **monitored-scoped**
/// (unmonitored episodes are excluded, per the derived-monitored rollup).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeriesMonitoredCounts {
    /// Monitored episodes across the series' seasons.
    pub monitored_total: u32,
    /// Monitored episodes with at least one attached file.
    pub monitored_with_file: u32,
    /// Monitored, aired, file-less episodes nothing is downloading — the
    /// wanted-right-now count that makes the series `missing`. An undated
    /// episode has aired once an episode of its season has.
    pub aired_missing_count: u32,
    /// Monitored, not yet aired, file-less episodes nothing is downloading —
    /// the count that makes the series `upcoming`.
    pub future_monitored_count: u32,
}

/// Series facets, returned by [`EpisodeRepo::list_facets_for_series`].
///
/// A series' season count (distinct regular seasons that have any episode; the
/// specials season is not counted), the episode airing next across every season
/// and the season announced with no date, keyed by `series_id`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeriesListFacets {
    /// Distinct regular seasons (specials excluded) that carry at least one
    /// episode.
    pub season_count: u32,
    /// The episode airing next across every season (specials included), or
    /// `None` when no episode is yet to air.
    pub next_airing: Option<NextAiring>,
    /// The number of the lowest regular season that lists episodes and a date
    /// for none of them.
    pub announced_season: Option<u16>,
}

/// The episode of a series that airs next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NextAiring {
    /// Its air date, strictly in the future.
    pub at: Timestamp,
    /// Its season's number.
    pub season_number: u16,
    /// Its number within the season.
    pub episode_number: u16,
}

/// An episode paired with whether any file is attached to it (returned by
/// [`EpisodeRepo::by_series_with_file_presence`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeWithFile {
    pub episode: Episode,
    /// Whether at least one file is attached to the episode.
    pub has_file: bool,
    /// Total size in bytes of the files backing the episode — the `SUM` over its
    /// joined files, so a multi-file episode reports the combined size. `None`
    /// when the episode has no attached file.
    pub size_bytes: Option<i64>,
    /// The quality tier of the newest file backing the episode, `None` when it
    /// has no file or that file's quality is unknown.
    pub quality: Option<QualityTier>,
}

/// A calendar episode enriched with its season number and file presence
/// (returned by [`EpisodeRepo::for_calendar`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarEpisode {
    /// The episode airing in the window.
    pub episode: Episode,
    /// The number of the season the episode belongs to (`0` for specials).
    pub season_number: u16,
    /// Whether at least one file is attached to the episode.
    pub has_file: bool,
    /// Total size in bytes of the files backing the episode — the `SUM` over its
    /// joined files, `None` when the episode has no attached file.
    pub size_bytes: Option<i64>,
    /// How many episodes its season lists, aired or not, monitored or not.
    pub season_episode_count: u32,
    /// When the automatic search last searched the episode; `None` when it never did.
    pub last_search_at: Option<Timestamp>,
}

// `EpisodeAiring::has_aired` over an `episodes` row at `now_unix`: its own air
// date has passed, or it has none and an episode of its season has aired.
fn push_has_aired(builder: &mut QueryBuilder<sqlx::Sqlite>, now_unix: i64) {
    builder.push("((episodes.aired_at IS NOT NULL AND episodes.aired_at <= ");
    builder.push_bind(now_unix);
    builder.push(
        ") OR (episodes.aired_at IS NULL AND EXISTS ( \
             SELECT 1 FROM episodes AS dated \
             WHERE dated.season_id = episodes.season_id AND dated.aired_at <= ",
    );
    builder.push_bind(now_unix);
    builder.push(")))");
}

fn push_not_downloading(builder: &mut QueryBuilder<sqlx::Sqlite>, downloading: &HashSet<i64>) {
    if downloading.is_empty() {
        return;
    }
    builder.push(" AND episodes.id NOT IN (");
    let mut separated = builder.separated(", ");
    for id in downloading {
        separated.push_bind(*id);
    }
    builder.push(")");
}

struct EpisodeRow {
    id: i64,
    series_id: i64,
    season_id: i64,
    number: i64,
    absolute_number: Option<i64>,
    title: Option<String>,
    aired_at: Option<i64>,
    monitored: bool,
}

/// Persistence for the `episodes` table.
pub struct EpisodeRepo<'a> {
    pool: &'a Pool,
}

impl<'a> EpisodeRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert an episode and return the stored row.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] if `(season_id, number)` already exists,
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure (an unknown `series_id` /
    /// `season_id` violates the FK).
    pub async fn create(&self, episode: &NewEpisode) -> Result<Episode, StorageError> {
        insert_with(self.pool.write(), episode).await
    }

    /// Fetch an episode by surrogate id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<Episode>, StorageError> {
        let row = sqlx::query_as!(
            EpisodeRow,
            r#"SELECT
                   id AS "id!: i64",
                   series_id AS "series_id!: i64",
                   season_id AS "season_id!: i64",
                   number AS "number!: i64",
                   absolute_number AS "absolute_number?: i64",
                   title AS "title?: String",
                   aired_at AS "aired_at?: i64",
                   monitored AS "monitored!: bool"
               FROM episodes WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// List every episode of `series_id`, by season then episode number then id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_series(&self, series_id: i64) -> Result<Vec<Episode>, StorageError> {
        let rows = sqlx::query_as!(
            EpisodeRow,
            r#"SELECT
                   id AS "id!: i64",
                   series_id AS "series_id!: i64",
                   season_id AS "season_id!: i64",
                   number AS "number!: i64",
                   absolute_number AS "absolute_number?: i64",
                   title AS "title?: String",
                   aired_at AS "aired_at?: i64",
                   monitored AS "monitored!: bool"
               FROM episodes
               WHERE series_id = ?1
               ORDER BY season_id, number, id"#,
            series_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// Every episode of `series_id`, each paired with whether any file is
    /// attached, by season then episode number then id.
    ///
    /// A multi-episode file counts for every episode it backs.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_series_with_file_presence(
        &self,
        series_id: i64,
    ) -> Result<Vec<EpisodeWithFile>, StorageError> {
        let rows = sqlx::query!(
            r#"SELECT
                   id AS "id!: i64",
                   series_id AS "series_id!: i64",
                   season_id AS "season_id!: i64",
                   number AS "number!: i64",
                   absolute_number AS "absolute_number?: i64",
                   title AS "title?: String",
                   aired_at AS "aired_at?: i64",
                   monitored AS "monitored!: bool",
                   EXISTS (
                       SELECT 1 FROM episode_file_episodes
                       WHERE episode_file_episodes.episode_id = episodes.id
                   ) AS "has_file!: bool",
                   (
                       SELECT SUM(ef.size_bytes)
                       FROM episode_file_episodes efe
                       JOIN episode_files ef ON ef.id = efe.episode_file_id
                       WHERE efe.episode_id = episodes.id
                   ) AS "size_bytes?: i64",
                   (
                       SELECT ef.quality
                       FROM episode_file_episodes efe
                       JOIN episode_files ef ON ef.id = efe.episode_file_id
                       WHERE efe.episode_id = episodes.id
                       ORDER BY ef.id DESC
                       LIMIT 1
                   ) AS "quality?: String"
               FROM episodes
               WHERE series_id = ?1
               ORDER BY season_id, number, id"#,
            series_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| {
                let episode = Self::decode_row(EpisodeRow {
                    id: row.id,
                    series_id: row.series_id,
                    season_id: row.season_id,
                    number: row.number,
                    absolute_number: row.absolute_number,
                    title: row.title,
                    aired_at: row.aired_at,
                    monitored: row.monitored,
                })?;
                Ok(EpisodeWithFile {
                    episode,
                    has_file: row.has_file,
                    size_bytes: row.size_bytes,
                    quality: str_to_quality_opt(row.quality, "episode_files")?,
                })
            })
            .collect()
    }

    /// Fetch the episode of `season_id` with episode `number`, or `None` if
    /// absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_season_and_number(
        &self,
        season_id: i64,
        number: u16,
    ) -> Result<Option<Episode>, StorageError> {
        let number = u16_to_i64(number);
        let row = sqlx::query_as!(
            EpisodeRow,
            r#"SELECT
                   id AS "id!: i64",
                   series_id AS "series_id!: i64",
                   season_id AS "season_id!: i64",
                   number AS "number!: i64",
                   absolute_number AS "absolute_number?: i64",
                   title AS "title?: String",
                   aired_at AS "aired_at?: i64",
                   monitored AS "monitored!: bool"
               FROM episodes WHERE season_id = ?1 AND number = ?2"#,
            season_id,
            number,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// Episodes that aired in the half-open window `[start, end)`, ordered by
    /// air date then id; with `monitored_only`, only the monitored ones and those
    /// holding a file. An episode with no air date is in no window.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn for_calendar(
        &self,
        start: Timestamp,
        end: Timestamp,
        monitored_only: bool,
    ) -> Result<Vec<CalendarEpisode>, StorageError> {
        let start = datetime_to_unix(start);
        let end = datetime_to_unix(end);
        // A single statement with a `(?3 = FALSE OR monitored OR has a file)`
        // guard keeps the read as one compile-time-checked `query!`,
        // parameterised, and still index-served on `aired_at`: when
        // `monitored_only` is false the disjunct short-circuits true and every
        // windowed row is returned. An auto-unmonitored episode holds its file,
        // so the calendar still lists what arrived. The `seasons` join and the file-presence
        // subqueries enrich each row with the calendar subtitle's season number
        // and the download marker in the same pass, and a COUNT subquery served
        // by `UNIQUE(season_id, number)` adds the season's episode total. Every episode column is
        // qualified because `seasons` also carries `id`, `series_id`, `number`,
        // and `monitored`.
        let rows = sqlx::query!(
            r#"SELECT
                   episodes.id AS "id!: i64",
                   episodes.series_id AS "series_id!: i64",
                   episodes.season_id AS "season_id!: i64",
                   episodes.number AS "number!: i64",
                   episodes.absolute_number AS "absolute_number?: i64",
                   episodes.title AS "title?: String",
                   episodes.aired_at AS "aired_at?: i64",
                   episodes.monitored AS "monitored!: bool",
                   s.number AS "season_number!: i64",
                   EXISTS (
                       SELECT 1 FROM episode_file_episodes efe
                       WHERE efe.episode_id = episodes.id
                   ) AS "has_file!: bool",
                   (
                       SELECT SUM(ef.size_bytes)
                       FROM episode_file_episodes efe
                       JOIN episode_files ef ON ef.id = efe.episode_file_id
                       WHERE efe.episode_id = episodes.id
                   ) AS "size_bytes?: i64",
                   (
                       SELECT COUNT(*) FROM episodes e2
                       WHERE e2.season_id = episodes.season_id
                   ) AS "season_episode_count!: i64",
                   episodes.last_search_at AS "last_search_at?: i64"
               FROM episodes
               JOIN seasons s ON s.id = episodes.season_id
               WHERE episodes.aired_at >= ?1 AND episodes.aired_at < ?2
                 AND (?3 = FALSE OR episodes.monitored = TRUE OR EXISTS (
                     SELECT 1 FROM episode_file_episodes efe
                     WHERE efe.episode_id = episodes.id
                 ))
               ORDER BY episodes.aired_at, episodes.id"#,
            start,
            end,
            monitored_only,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| {
                let episode = Self::decode_row(EpisodeRow {
                    id: row.id,
                    series_id: row.series_id,
                    season_id: row.season_id,
                    number: row.number,
                    absolute_number: row.absolute_number,
                    title: row.title,
                    aired_at: row.aired_at,
                    monitored: row.monitored,
                })?;
                Ok(CalendarEpisode {
                    episode,
                    season_number: i64_to_u16(row.season_number, "season_number")?,
                    has_file: row.has_file,
                    size_bytes: row.size_bytes,
                    season_episode_count: i64_to_u32(
                        row.season_episode_count,
                        "season_episode_count",
                    )?,
                    last_search_at: unix_to_datetime_opt(
                        row.last_search_at,
                        "episodes.last_search_at",
                    )?,
                })
            })
            .collect()
    }

    /// Per-season episode counts for a series: total episodes and how many have
    /// at least one attached file ("downloaded"), keyed by `season_id`.
    ///
    /// A multi-episode file counts for every episode it backs. Seasons with no
    /// episodes do not appear.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a count that does not fit `u32`, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn season_counts(
        &self,
        series_id: i64,
    ) -> Result<Vec<SeasonEpisodeCounts>, StorageError> {
        let rows = sqlx::query!(
            r#"SELECT
                   season_id AS "season_id!: i64",
                   COUNT(*) AS "total!: i64",
                   SUM(
                       CASE WHEN EXISTS (
                           SELECT 1 FROM episode_file_episodes
                           WHERE episode_file_episodes.episode_id = episodes.id
                       ) THEN 1 ELSE 0 END
                   ) AS "downloaded!: i64"
               FROM episodes
               WHERE series_id = ?1
               GROUP BY season_id
               ORDER BY season_id"#,
            series_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(SeasonEpisodeCounts {
                    season_id: row.season_id,
                    total: i64_to_u32(row.total, "episode total")?,
                    downloaded: i64_to_u32(row.downloaded, "episode downloaded")?,
                })
            })
            .collect()
    }

    /// How far each season of `series_id` has arrived at `now`, keyed by
    /// season number; a season with no episodes reads nothing aired.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn season_delivery(
        &self,
        series_id: i64,
        now: Timestamp,
    ) -> Result<BTreeMap<u16, SeasonDelivery>, StorageError> {
        let seasons = super::SeasonRepo::new(self.pool)
            .by_series(series_id)
            .await?;
        let episodes = self.by_series_with_file_presence(series_id).await?;
        let air_dates = SeasonAirDates::from_episodes(episodes.iter().map(|row| &row.episode));
        Ok(seasons
            .into_iter()
            .map(|season| {
                let delivery = SeasonDelivery::from_episodes(
                    episodes
                        .iter()
                        .filter(|row| row.episode.season_id == season.id)
                        .map(|row| {
                            (
                                air_dates.airing(season.id, row.episode.aired_at),
                                row.has_file,
                            )
                        }),
                    now,
                );
                (season.number, delivery)
            })
            .collect())
    }

    /// The season numbers of series `series_id` holding a monitored episode with
    /// no file, aired or not: the seasons the library still wants an episode of.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn seasons_wanting_an_episode(
        &self,
        series_id: i64,
    ) -> Result<BTreeSet<u16>, StorageError> {
        let seasons = super::SeasonRepo::new(self.pool)
            .by_series(series_id)
            .await?;
        let episodes = self.by_series_with_file_presence(series_id).await?;
        Ok(seasons
            .into_iter()
            .filter(|season| {
                episodes.iter().any(|row| {
                    row.episode.season_id == season.id && row.episode.monitored && !row.has_file
                })
            })
            .map(|season| season.number)
            .collect())
    }

    /// Series-wide episode counts for `series_ids`: total episodes and how many
    /// have at least one attached file ("downloaded"), keyed by `series_id`.
    ///
    /// Episodes of the specials season ([`SPECIALS_SEASON_NUMBER`]) are left
    /// out. A multi-episode file counts for every episode it backs. A series
    /// with no regular-season episodes (or one not in the database) has no
    /// entry in the returned map.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a count that does not fit `u32`, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn counts_for_series(
        &self,
        series_ids: &[i64],
    ) -> Result<HashMap<i64, SeriesEpisodeCounts>, StorageError> {
        if series_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut builder = QueryBuilder::new(
            "SELECT episodes.series_id AS series_id, COUNT(*) AS total, \
                 SUM(CASE WHEN EXISTS ( \
                     SELECT 1 FROM episode_file_episodes \
                     WHERE episode_file_episodes.episode_id = episodes.id \
                 ) THEN 1 ELSE 0 END) AS downloaded \
             FROM episodes JOIN seasons ON seasons.id = episodes.season_id \
             WHERE seasons.number <> ",
        );
        builder.push_bind(i64::from(SPECIALS_SEASON_NUMBER));
        builder.push(" AND episodes.series_id IN (");
        let mut separated = builder.separated(", ");
        for id in series_ids {
            separated.push_bind(*id);
        }
        builder.push(") GROUP BY episodes.series_id");
        let rows = builder
            .build_query_as::<(i64, i64, i64)>()
            .fetch_all(self.pool.read())
            .await?;
        rows.into_iter()
            .map(|(series_id, total, downloaded)| {
                Ok((
                    series_id,
                    SeriesEpisodeCounts {
                        total: i64_to_u32(total, "episode total")?,
                        downloaded: i64_to_u32(downloaded, "episode downloaded")?,
                    },
                ))
            })
            .collect()
    }

    /// How many series hold a file on an episode of a regular season.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn series_holding_files(&self) -> Result<u64, StorageError> {
        let specials = i64::from(SPECIALS_SEASON_NUMBER);
        sqlx::query_scalar!(
            r#"SELECT COUNT(DISTINCT episodes.series_id) AS "count!: u32"
               FROM episodes
               JOIN seasons ON seasons.id = episodes.season_id
               JOIN episode_file_episodes ON episode_file_episodes.episode_id = episodes.id
               WHERE seasons.number <> ?1"#,
            specials,
        )
        .fetch_one(self.pool.read())
        .await
        .map(u64::from)
        .map_err(StorageError::from)
    }

    /// Each of `series_ids`' monitored-episode [`SeriesMonitoredCounts`] as of
    /// `now_unix`, none for a series with no monitored episode. An undated episode
    /// has aired once an episode of its season has; one in `downloading` is
    /// neither aired-missing nor future.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a count that does not fit `u32`, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn monitored_counts_for_series(
        &self,
        series_ids: &[i64],
        downloading: &HashSet<i64>,
        now_unix: i64,
    ) -> Result<HashMap<i64, SeriesMonitoredCounts>, StorageError> {
        if series_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut builder = QueryBuilder::new(
            "SELECT series_id, COUNT(*) AS monitored_total, \
                 SUM(CASE WHEN EXISTS ( \
                     SELECT 1 FROM episode_file_episodes \
                     WHERE episode_file_episodes.episode_id = episodes.id \
                 ) THEN 1 ELSE 0 END) AS monitored_with_file, \
                 SUM(CASE WHEN NOT EXISTS ( \
                     SELECT 1 FROM episode_file_episodes \
                     WHERE episode_file_episodes.episode_id = episodes.id \
                 )",
        );
        push_not_downloading(&mut builder, downloading);
        builder.push(" AND ");
        push_has_aired(&mut builder, now_unix);
        builder.push(
            " THEN 1 ELSE 0 END) AS aired_missing_count, \
                 SUM(CASE WHEN NOT EXISTS ( \
                     SELECT 1 FROM episode_file_episodes \
                     WHERE episode_file_episodes.episode_id = episodes.id \
                 )",
        );
        push_not_downloading(&mut builder, downloading);
        builder.push(" AND NOT ");
        push_has_aired(&mut builder, now_unix);
        builder.push(
            " THEN 1 ELSE 0 END) AS future_monitored_count \
             FROM episodes WHERE monitored = 1 AND series_id IN (",
        );
        let mut separated = builder.separated(", ");
        for id in series_ids {
            separated.push_bind(*id);
        }
        builder.push(") GROUP BY series_id");
        let rows = builder
            .build_query_as::<(i64, i64, i64, i64, i64)>()
            .fetch_all(self.pool.read())
            .await?;
        rows.into_iter()
            .map(|row| {
                let (
                    series_id,
                    monitored_total,
                    monitored_with_file,
                    aired_missing_count,
                    future_monitored_count,
                ) = row;
                Ok((
                    series_id,
                    SeriesMonitoredCounts {
                        monitored_total: i64_to_u32(monitored_total, "monitored total")?,
                        monitored_with_file: i64_to_u32(
                            monitored_with_file,
                            "monitored with file",
                        )?,
                        aired_missing_count: i64_to_u32(
                            aired_missing_count,
                            "aired missing count",
                        )?,
                        future_monitored_count: i64_to_u32(
                            future_monitored_count,
                            "future monitored count",
                        )?,
                    },
                ))
            })
            .collect()
    }

    /// The [`SeriesListFacets`] at `now_unix` of each of `series_ids`, by
    /// `series_id`; a series with no episodes, or of no row, has no entry.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a count that does not fit `u32` or a
    /// timestamp out of range, or [`StorageError::Query`] on a query failure.
    pub async fn list_facets_for_series(
        &self,
        series_ids: &[i64],
        now_unix: i64,
    ) -> Result<HashMap<i64, SeriesListFacets>, StorageError> {
        if series_ids.is_empty() {
            return Ok(HashMap::new());
        }
        // `next` ranks each series' future episodes by air date (ties by season and
        // episode number); its first row joins every row of the group, so the bare
        // columns read the same value whichever row SQLite takes.
        let mut builder = QueryBuilder::new(
            "WITH next AS ( \
                 SELECT episodes.series_id AS series_id, episodes.aired_at AS aired_at, \
                     seasons.number AS season_number, episodes.number AS episode_number, \
                     ROW_NUMBER() OVER ( \
                         PARTITION BY episodes.series_id \
                         ORDER BY episodes.aired_at, seasons.number, episodes.number \
                     ) AS rank \
                 FROM episodes JOIN seasons ON seasons.id = episodes.season_id \
                 WHERE episodes.aired_at > ",
        );
        builder.push_bind(now_unix);
        builder.push(" AND episodes.series_id IN (");
        let mut separated = builder.separated(", ");
        for id in series_ids {
            separated.push_bind(*id);
        }
        builder.push(
            ")) SELECT episodes.series_id AS series_id, \
                 COUNT(DISTINCT CASE WHEN seasons.number <> ",
        );
        builder.push_bind(i64::from(SPECIALS_SEASON_NUMBER));
        builder.push(
            " THEN episodes.season_id END) AS season_count, \
                 next.aired_at AS next_airing_at, next.season_number AS next_season_number, \
                 next.episode_number AS next_episode_number, \
                 MIN(CASE WHEN seasons.number <> ",
        );
        builder.push_bind(i64::from(SPECIALS_SEASON_NUMBER));
        builder.push(
            " AND NOT EXISTS ( \
                     SELECT 1 FROM episodes dated \
                     WHERE dated.season_id = seasons.id AND dated.aired_at IS NOT NULL \
                 ) THEN seasons.number END) AS announced_season \
             FROM episodes JOIN seasons ON seasons.id = episodes.season_id \
             LEFT JOIN next ON next.series_id = episodes.series_id AND next.rank = 1 \
             WHERE episodes.series_id IN (",
        );
        let mut separated = builder.separated(", ");
        for id in series_ids {
            separated.push_bind(*id);
        }
        builder.push(") GROUP BY episodes.series_id");
        let rows = builder
            .build_query_as::<(i64, i64, Option<i64>, Option<i64>, Option<i64>, Option<i64>)>()
            .fetch_all(self.pool.read())
            .await?;
        rows.into_iter()
            .map(|row| {
                let (
                    series_id,
                    season_count,
                    next_airing_at,
                    next_season,
                    next_episode,
                    announced_season,
                ) = row;
                let next_airing = match (next_airing_at, next_season, next_episode) {
                    (Some(at), Some(season), Some(episode)) => Some(NextAiring {
                        at: unix_to_datetime(at, "next_airing_at")?,
                        season_number: i64_to_u16(season, "next_season_number")?,
                        episode_number: i64_to_u16(episode, "next_episode_number")?,
                    }),
                    _ => None,
                };
                Ok((
                    series_id,
                    SeriesListFacets {
                        season_count: i64_to_u32(season_count, "season count")?,
                        next_airing,
                        announced_season: announced_season
                            .map(|number| i64_to_u16(number, "announced_season"))
                            .transpose()?,
                    },
                ))
            })
            .collect()
    }

    /// Apply a partial update, writing only the fields it names, and return the
    /// stored row, or `None` if no row has `id`.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn update(
        &self,
        id: i64,
        update: &EpisodeUpdate,
    ) -> Result<Option<Episode>, StorageError> {
        let aired_at = update.aired_at.map(datetime_to_unix);
        let row = sqlx::query_as!(
            EpisodeRow,
            r#"UPDATE episodes
                   SET title = COALESCE(?2, title),
                       aired_at = COALESCE(?3, aired_at),
                       monitored = COALESCE(?4, monitored)
                 WHERE id = ?1
               RETURNING
                   id AS "id!: i64",
                   series_id AS "series_id!: i64",
                   season_id AS "season_id!: i64",
                   number AS "number!: i64",
                   absolute_number AS "absolute_number?: i64",
                   title AS "title?: String",
                   aired_at AS "aired_at?: i64",
                   monitored AS "monitored!: bool""#,
            id,
            update.title,
            aired_at,
            update.monitored,
        )
        .fetch_optional(self.pool.write())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// Set an episode's monitored flag. A no-op when no row has `id`.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn set_monitored(&self, id: i64, monitored: bool) -> Result<(), StorageError> {
        sqlx::query!(
            "UPDATE episodes SET monitored = ?2 WHERE id = ?1",
            id,
            monitored,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// When the automatic search last searched each episode of series
    /// `series_id`, keyed by episode id; an episode never searched has no
    /// entry.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn last_searched(
        &self,
        series_id: i64,
    ) -> Result<HashMap<i64, Timestamp>, StorageError> {
        sqlx::query!(
            r#"SELECT id AS "id!: i64", last_search_at AS "last_search_at!: i64"
               FROM episodes
               WHERE series_id = ?1 AND last_search_at IS NOT NULL"#,
            series_id,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| {
            unix_to_datetime(row.last_search_at, "episodes.last_search_at")
                .map(|searched_at| (row.id, searched_at))
        })
        .collect()
    }

    /// When the automatic search last searched episode `id`; `None` when it
    /// never did or no episode has `id`.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn last_search_at(&self, id: i64) -> Result<Option<Timestamp>, StorageError> {
        let searched_at = sqlx::query_scalar!(
            r#"SELECT last_search_at AS "last_search_at?: i64" FROM episodes WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?
        .flatten();
        unix_to_datetime_opt(searched_at, "episodes.last_search_at")
    }

    /// The earliest air date among season `season_id`'s dated episodes; `None`
    /// while none is dated.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn season_first_aired(
        &self,
        season_id: i64,
    ) -> Result<Option<Timestamp>, StorageError> {
        let first_aired = sqlx::query_scalar!(
            r#"SELECT MIN(aired_at) AS "first_aired?: i64" FROM episodes WHERE season_id = ?1"#,
            season_id,
        )
        .fetch_one(self.pool.read())
        .await?;
        unix_to_datetime_opt(first_aired, "episodes.aired_at")
    }

    /// Stamp `last_search_at` on each of the episodes `ids` at `searched_at`.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn mark_searched(
        &self,
        ids: &[i64],
        searched_at: Timestamp,
    ) -> Result<(), StorageError> {
        let ids = serde_json::to_string(ids)?;
        let at = datetime_to_unix(searched_at);
        sqlx::query!(
            "UPDATE episodes SET last_search_at = ?2
              WHERE id IN (SELECT value FROM json_each(?1))",
            ids,
            at,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    fn decode_row(row: EpisodeRow) -> Result<Episode, StorageError> {
        Ok(Episode {
            id: row.id,
            series_id: row.series_id,
            season_id: row.season_id,
            number: i64_to_u16(row.number, "number")?,
            absolute_number: i64_to_u16_opt(row.absolute_number, "absolute_number")?,
            title: row.title,
            aired_at: unix_to_datetime_opt(row.aired_at, "aired_at")?,
            monitored: row.monitored,
        })
    }
}

pub(super) async fn insert_with<'executor, E>(
    executor: E,
    episode: &NewEpisode,
) -> Result<Episode, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let number = u16_to_i64(episode.number);
    let absolute_number = u16_to_i64_opt(episode.absolute_number);
    let aired_at = episode.aired_at.map(datetime_to_unix);
    let row = sqlx::query_as!(
        EpisodeRow,
        r#"INSERT INTO episodes
                   (series_id, season_id, number, absolute_number, title, aired_at,
                    monitored)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
               RETURNING
                   id AS "id!: i64",
                   series_id AS "series_id!: i64",
                   season_id AS "season_id!: i64",
                   number AS "number!: i64",
                   absolute_number AS "absolute_number?: i64",
                   title AS "title?: String",
                   aired_at AS "aired_at?: i64",
                   monitored AS "monitored!: bool""#,
        episode.series_id,
        episode.season_id,
        number,
        absolute_number,
        episode.title,
        aired_at,
        episode.monitored,
    )
    .fetch_one(executor)
    .await
    .map_err(|err| {
        write_error(
            err,
            &format!(
                "episode season {} number {}",
                episode.season_id, episode.number
            ),
        )
    })?;
    EpisodeRepo::decode_row(row)
}

/// Monitor `episode_id`, the season holding it, and every episode of that
/// season airing after `now` (Unix seconds), inside the caller's transaction.
///
/// # Errors
/// [`StorageError::Query`] on a query failure.
pub(super) async fn monitor_landed(
    conn: &mut SqliteConnection,
    episode_id: i64,
    now: i64,
) -> Result<(), StorageError> {
    sqlx::query!(
        "UPDATE episodes SET monitored = 1 WHERE id = ?1",
        episode_id
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        "UPDATE seasons SET monitored = 1
         WHERE id = (SELECT season_id FROM episodes WHERE id = ?1)",
        episode_id,
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        "UPDATE episodes SET monitored = 1
         WHERE season_id = (SELECT season_id FROM episodes WHERE id = ?1)
           AND ?2 < aired_at",
        episode_id,
        now,
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod test;
