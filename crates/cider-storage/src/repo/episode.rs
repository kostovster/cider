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

    /// Series facets for `series_ids`: the distinct season count, the episode
    /// airing next across the series and the season announced with no date, keyed
    /// by `series_id`.
    ///
    /// Neither a season with no episodes nor the specials season is counted.
    /// `next_airing` is the episode with the earliest `aired_at` strictly greater
    /// than `now_unix` across every season, specials included, `None` when every
    /// episode has already aired (or has no air date). A series with no episodes (or one not
    /// in the database) has no entry in the returned map.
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{
        CalendarEpisode, EpisodeUpdate, NewEpisode, NextAiring, SeriesEpisodeCounts,
        SeriesMonitoredCounts, StorageError,
    };
    use crate::repo::quality_profile::NewQualityProfile;
    use crate::repo::root_folder::NewRootFolder;
    use crate::repo::season::NewSeason;
    use crate::repo::series::NewSeries;
    use crate::storage::Storage;
    use crate::test_util::{self, TestStorage, at, storage};
    use cider_core::{
        MediaType, ProfileLanguage, QualityProfile, QualityTier, SeriesStatus, TvdbId,
    };
    use jiff::Timestamp;
    use std::collections::{BTreeSet, HashMap, HashSet};

    async fn season(storage: &Storage, tvdb: u32) -> (i64, i64) {
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: format!("/data/tv-{tvdb}"),
                media_type: MediaType::Tv,
                created_at: at(1),
            })
            .await
            .expect("root");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: format!("Test-{tvdb}"),
                    media_type: MediaType::Tv,
                    allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                    preferred_order: vec![QualityTier::WebDl1080p],
                    upgrade_allowed: true,
                    cutoff: QualityTier::WebDl1080p,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("profile");
        let series = storage
            .series()
            .create(&NewSeries {
                tvdb_id: TvdbId::try_from(tvdb).expect("tvdb"),
                tmdb_id: None,
                imdb_id: None,
                title: format!("Series {tvdb}"),
                original_title: None,
                original_language: None,
                year: Some(2008),
                status: SeriesStatus::Continuing,
                overview: None,
                network: None,
                poster_url: None,
                backdrop_url: None,
                quality_profile_id: profile.id,
                root_folder_id: root.id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("series");
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: series.id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season");
        (series.id, season.id)
    }

    fn sample(series_id: i64, season_id: i64, number: u16) -> NewEpisode {
        NewEpisode {
            series_id,
            season_id,
            number,
            absolute_number: Some(number),
            title: Some(format!("Episode {number}")),
            aired_at: Some(at(1_000)),
            monitored: true,
        }
    }

    #[tokio::test]
    async fn create_round_trips_by_id() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let repo = storage.episodes();
        let created = repo
            .create(&sample(series_id, season_id, 1))
            .await
            .expect("create");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(created, loaded);
        assert_eq!(1, loaded.number);
        assert_eq!(Some(1), loaded.absolute_number);
        assert_eq!(Some(at(1_000)), loaded.aired_at);
    }

    #[tokio::test]
    async fn mark_searched_stamps_only_the_episodes_it_names() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let repo = storage.episodes();
        let mut ids = Vec::new();
        for number in 1..=3 {
            ids.push(
                repo.create(&sample(series_id, season_id, number))
                    .await
                    .expect("create")
                    .id,
            );
        }

        repo.mark_searched(&ids[..2], at(5_000))
            .await
            .expect("mark searched");

        assert_eq!(
            (
                [(ids[0], at(5_000)), (ids[1], at(5_000))]
                    .into_iter()
                    .collect::<HashMap<_, _>>(),
                Some(at(5_000)),
                None,
            ),
            (
                repo.last_searched(series_id).await.expect("last searched"),
                repo.last_search_at(ids[0]).await.expect("first episode"),
                repo.last_search_at(ids[2]).await.expect("third episode"),
            ),
        );
    }

    #[tokio::test]
    async fn duplicate_season_number_is_rejected() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let repo = storage.episodes();
        repo.create(&sample(series_id, season_id, 1))
            .await
            .expect("first");
        let err = repo
            .create(&sample(series_id, season_id, 1))
            .await
            .expect_err("UNIQUE(season_id, number) must reject a duplicate");
        assert!(matches!(err, StorageError::AlreadyExists(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn create_with_unknown_season_violates_fk() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, _season_id) = season(&storage, 1).await;
        let err = storage
            .episodes()
            .create(&sample(series_id, 9_999, 1))
            .await;
        assert!(err.is_err(), "unknown season_id must violate the FK");
    }

    #[tokio::test]
    async fn a_seasons_first_air_date_is_its_earliest_dated_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let (other_series, other_season) = season(&storage, 2).await;
        let (undated_series, undated_season) = season(&storage, 3).await;
        let repo = storage.episodes();
        for (series, season, number, aired_at) in [
            (series_id, season_id, 1, Some(at(2_000))),
            (series_id, season_id, 2, None),
            (series_id, season_id, 3, Some(at(1_500))),
            (other_series, other_season, 1, Some(at(500))),
            (undated_series, undated_season, 1, None),
        ] {
            repo.create(&NewEpisode {
                aired_at,
                ..sample(series, season, number)
            })
            .await
            .expect("episode");
        }

        assert_eq!(
            (Some(at(1_500)), None, None),
            (
                repo.season_first_aired(season_id)
                    .await
                    .expect("dated season"),
                repo.season_first_aired(undated_season)
                    .await
                    .expect("undated season"),
                repo.season_first_aired(9_999).await.expect("no season"),
            ),
            "the earliest dated episode of the season alone; none while nothing is dated",
        );
    }

    #[tokio::test]
    async fn by_series_orders_by_season_then_number() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let repo = storage.episodes();
        repo.create(&sample(series_id, season_id, 2))
            .await
            .expect("e2");
        repo.create(&sample(series_id, season_id, 1))
            .await
            .expect("e1");
        let listed = repo.by_series(series_id).await.expect("by_series");
        assert_eq!(vec![1, 2], vec![listed[0].number, listed[1].number]);
    }

    #[tokio::test]
    async fn by_season_and_number_finds_the_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let repo = storage.episodes();
        let created = repo
            .create(&sample(series_id, season_id, 7))
            .await
            .expect("create");
        let found = repo
            .by_season_and_number(season_id, 7)
            .await
            .expect("by_season_and_number")
            .expect("some");
        assert_eq!(created.id, found.id);
        assert_eq!(
            None,
            repo.by_season_and_number(season_id, 99)
                .await
                .expect("absent number"),
        );
        assert_eq!(
            None,
            repo.by_season_and_number(9_999, 7)
                .await
                .expect("absent season"),
        );
    }

    #[tokio::test]
    async fn for_calendar_returns_half_open_window_sorted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let repo = storage.episodes();
        // aired at 100, 200, 300; window [200, 300) must yield only the 200 one.
        for (number, secs) in [(1_u16, 100_i64), (2, 200), (3, 300)] {
            let mut ep = sample(series_id, season_id, number);
            ep.aired_at = Some(at(secs));
            repo.create(&ep).await.expect("create");
        }
        // An episode with NULL aired_at is never in any window.
        let mut undated = sample(series_id, season_id, 4);
        undated.aired_at = None;
        repo.create(&undated).await.expect("undated");

        let window = repo
            .for_calendar(at(200), at(300), false)
            .await
            .expect("for_calendar");
        assert_eq!(1, window.len(), "[start, end) excludes the end boundary");
        assert_eq!(2, window[0].episode.number);
        // The season join and file-presence subqueries enrich each row: the sole
        // season is number 1 and no files are attached in this fixture.
        assert_eq!(1, window[0].season_number);
        assert!(!window[0].has_file);
        assert_eq!(None, window[0].size_bytes);

        // A wider window returns the 100 and 200 episodes, sorted by air date.
        let wider = repo
            .for_calendar(at(100), at(300), false)
            .await
            .expect("wider");
        assert_eq!(
            vec![1, 2],
            vec![wider[0].episode.number, wider[1].episode.number]
        );
    }

    #[tokio::test]
    async fn for_calendar_respects_monitored_filter() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let repo = storage.episodes();
        let mut monitored = sample(series_id, season_id, 1);
        monitored.aired_at = Some(at(150));
        monitored.monitored = true;
        repo.create(&monitored).await.expect("monitored");
        let mut unmonitored = sample(series_id, season_id, 2);
        unmonitored.aired_at = Some(at(160));
        unmonitored.monitored = false;
        repo.create(&unmonitored).await.expect("unmonitored");

        let all = repo
            .for_calendar(at(100), at(200), false)
            .await
            .expect("all");
        assert_eq!(2, all.len(), "monitored_only=false returns both");

        let only = repo
            .for_calendar(at(100), at(200), true)
            .await
            .expect("only");
        assert_eq!(
            1,
            only.len(),
            "monitored_only=true excludes the unmonitored"
        );
        assert!(only[0].episode.monitored);
    }

    #[tokio::test]
    async fn for_calendar_counts_its_whole_season_and_reads_its_own_last_search() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let (other_series_id, other_season_id) = season(&storage, 2).await;
        let repo = storage.episodes();
        let mut aired = sample(series_id, season_id, 1);
        aired.aired_at = Some(at(150));
        let aired = repo.create(&aired).await.expect("aired");
        let mut unaired = sample(series_id, season_id, 2);
        unaired.aired_at = Some(at(900));
        repo.create(&unaired).await.expect("unaired");
        let mut unmonitored = sample(series_id, season_id, 3);
        unmonitored.aired_at = Some(at(160));
        unmonitored.monitored = false;
        repo.create(&unmonitored).await.expect("unmonitored");
        let mut elsewhere = sample(other_series_id, other_season_id, 1);
        elsewhere.aired_at = Some(at(170));
        let elsewhere = repo.create(&elsewhere).await.expect("elsewhere");
        repo.mark_searched(&[aired.id], at(5_000))
            .await
            .expect("mark searched");

        let rows = repo
            .for_calendar(at(100), at(200), true)
            .await
            .expect("for_calendar");

        assert_eq!(
            vec![
                CalendarEpisode {
                    episode: aired,
                    season_number: 1,
                    has_file: false,
                    size_bytes: None,
                    season_episode_count: 3,
                    last_search_at: Some(at(5_000)),
                },
                CalendarEpisode {
                    episode: elsewhere,
                    season_number: 1,
                    has_file: false,
                    size_bytes: None,
                    season_episode_count: 1,
                    last_search_at: None,
                },
            ],
            rows,
            "each row counts its own season, the unaired and unmonitored episodes too",
        );
    }

    #[tokio::test]
    async fn for_calendar_keeps_an_unmonitored_episode_that_holds_a_file() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let repo = storage.episodes();
        let mut arrived = sample(series_id, season_id, 1);
        arrived.aired_at = Some(at(150));
        arrived.monitored = false;
        let arrived = repo.create(&arrived).await.expect("arrived");
        let mut dropped = sample(series_id, season_id, 2);
        dropped.aired_at = Some(at(160));
        dropped.monitored = false;
        repo.create(&dropped).await.expect("dropped");
        let file = storage
            .episode_files()
            .create(&test_util::episode_file(
                "/data/tv/s01e01.mkv".to_owned(),
                1_024,
                Some(QualityTier::WebDl1080p),
                None,
                at(170),
            ))
            .await
            .expect("file");
        storage
            .episode_files()
            .attach(file.id, &[arrived.id])
            .await
            .expect("attach");

        let only = repo
            .for_calendar(at(100), at(200), true)
            .await
            .expect("only");

        assert_eq!(
            vec![CalendarEpisode {
                episode: arrived,
                season_number: 1,
                has_file: true,
                size_bytes: Some(1_024),
                season_episode_count: 2,
                last_search_at: None,
            }],
            only,
            "monitored_only=true keeps the episode that holds a file",
        );
    }

    #[tokio::test]
    async fn season_counts_reports_total_and_downloaded_per_season() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let repo = storage.episodes();
        // Three episodes in season 1; attach a file to one of them.
        let e1 = repo
            .create(&sample(series_id, season_id, 1))
            .await
            .expect("e1");
        repo.create(&sample(series_id, season_id, 2))
            .await
            .expect("e2");
        repo.create(&sample(series_id, season_id, 3))
            .await
            .expect("e3");
        let file = storage
            .episode_files()
            .create(&test_util::episode_file(
                "/data/tv/s01e01.mkv".to_owned(),
                1_024,
                Some(QualityTier::WebDl1080p),
                None,
                at(2_000),
            ))
            .await
            .expect("file");
        storage
            .episode_files()
            .attach(file.id, &[e1.id])
            .await
            .expect("attach");

        let counts = repo.season_counts(series_id).await.expect("season_counts");
        assert_eq!(1, counts.len(), "one season with episodes");
        assert_eq!(season_id, counts[0].season_id);
        assert_eq!(3, counts[0].total);
        assert_eq!(1, counts[0].downloaded);
    }

    // `now` is `at(5_000)`: past `at(1_000)`, future `at(9_000)`.
    async fn series_with_gap_shape(
        storage: &Storage,
        tvdb: u32,
        filed: u16,
        aired_missing: u16,
        future: u16,
    ) -> i64 {
        let (series_id, season_id) = season(storage, tvdb).await;
        let repo = storage.episodes();
        let mut number: u16 = 0;
        for _ in 0..filed {
            number += 1;
            let mut ep = sample(series_id, season_id, number);
            ep.aired_at = Some(at(1_000));
            let created = repo.create(&ep).await.expect("filed episode");
            let file = storage
                .episode_files()
                .create(&test_util::episode_file(
                    format!("/data/tv/{tvdb}-e{number}.mkv"),
                    1_024,
                    Some(QualityTier::WebDl1080p),
                    None,
                    at(2_000),
                ))
                .await
                .expect("file");
            storage
                .episode_files()
                .attach(file.id, &[created.id])
                .await
                .expect("attach");
        }
        for _ in 0..aired_missing {
            number += 1;
            let mut ep = sample(series_id, season_id, number);
            ep.aired_at = Some(at(1_000));
            repo.create(&ep).await.expect("aired-missing episode");
        }
        for _ in 0..future {
            number += 1;
            let mut ep = sample(series_id, season_id, number);
            ep.aired_at = Some(at(9_000));
            repo.create(&ep).await.expect("future episode");
        }
        series_id
    }

    #[tokio::test]
    async fn monitored_counts_split_missing_from_upcoming_at_the_same_fraction() {
        // Both series read 10/12 downloaded; the plain fraction cannot tell them
        // apart. The monitored-scoped aggregate must: series A's remaining two are
        // one aired-missing + one future (→ missing), series B's are both future
        // (→ upcoming).
        let TestStorage { storage, dir: _dir } = storage().await;
        let series_a = series_with_gap_shape(&storage, 1, 10, 1, 1).await;
        let series_b = series_with_gap_shape(&storage, 2, 10, 0, 2).await;

        let counts = storage
            .episodes()
            .monitored_counts_for_series(&[series_a, series_b], &HashSet::new(), 5_000)
            .await
            .expect("monitored counts");

        assert_eq!(
            Some(&SeriesMonitoredCounts {
                monitored_total: 12,
                monitored_with_file: 10,
                aired_missing_count: 1,
                future_monitored_count: 1,
            }),
            counts.get(&series_a),
            "one aired gap + one future gap reads as a missing 10/12 series",
        );
        assert_eq!(
            Some(&SeriesMonitoredCounts {
                monitored_total: 12,
                monitored_with_file: 10,
                aired_missing_count: 0,
                future_monitored_count: 2,
            }),
            counts.get(&series_b),
            "two future gaps read as an upcoming 10/12 series",
        );
    }

    #[tokio::test]
    async fn monitored_counts_count_an_undated_episode_aired_once_its_season_has_aired() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let aired_season = series_with_gap_shape(&storage, 1, 0, 1, 0).await;
        let future_season = series_with_gap_shape(&storage, 2, 0, 0, 1).await;
        let repo = storage.episodes();
        for series_id in [aired_season, future_season] {
            let season_id = repo.by_series(series_id).await.expect("episodes")[0].season_id;
            let mut undated = sample(series_id, season_id, 9);
            undated.aired_at = None;
            repo.create(&undated).await.expect("undated episode");
        }

        let counts = repo
            .monitored_counts_for_series(&[aired_season, future_season], &HashSet::new(), 5_000)
            .await
            .expect("monitored counts");

        assert_eq!(
            (Some((2, 0)), Some((0, 2))),
            (
                counts
                    .get(&aired_season)
                    .map(|c| (c.aired_missing_count, c.future_monitored_count)),
                counts
                    .get(&future_season)
                    .map(|c| (c.aired_missing_count, c.future_monitored_count)),
            ),
            "an undated episode is aired beside an aired one, upcoming beside a future one",
        );
    }

    #[tokio::test]
    async fn monitored_counts_exclude_unmonitored_episodes() {
        // An unmonitored, aired, file-less episode must not inflate the
        // aired-missing count or the monitored total (derived-monitored rollup).
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let repo = storage.episodes();
        let mut monitored = sample(series_id, season_id, 1);
        monitored.aired_at = Some(at(1_000));
        monitored.monitored = true;
        repo.create(&monitored).await.expect("monitored");
        let mut unmonitored = sample(series_id, season_id, 2);
        unmonitored.aired_at = Some(at(1_000));
        unmonitored.monitored = false;
        repo.create(&unmonitored).await.expect("unmonitored");

        let counts = storage
            .episodes()
            .monitored_counts_for_series(&[series_id], &HashSet::new(), 5_000)
            .await
            .expect("monitored counts");

        assert_eq!(
            Some(&SeriesMonitoredCounts {
                monitored_total: 1,
                monitored_with_file: 0,
                aired_missing_count: 1,
                future_monitored_count: 0,
            }),
            counts.get(&series_id),
            "only the one monitored episode is counted",
        );
    }

    #[tokio::test]
    async fn monitored_counts_leave_out_the_episodes_downloading_now() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let series_id = series_with_gap_shape(&storage, 1, 0, 2, 1).await;
        let repo = storage.episodes();
        let episodes = repo.by_series(series_id).await.expect("episodes");
        let downloading: HashSet<i64> = [episodes[0].id, episodes[2].id].into();

        let counts = repo
            .monitored_counts_for_series(&[series_id], &downloading, 5_000)
            .await
            .expect("monitored counts");

        assert_eq!(
            Some((1, 0)),
            counts
                .get(&series_id)
                .map(|c| (c.aired_missing_count, c.future_monitored_count)),
            "an aired and a future episode under a download in flight are neither missing nor future",
        );
    }

    #[tokio::test]
    async fn season_delivery_reads_each_season_by_number_from_its_aired_episodes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_one) = season(&storage, 1).await;
        storage
            .seasons()
            .create(&NewSeason {
                series_id,
                number: 2,
                monitored: true,
            })
            .await
            .expect("season two");
        let repo = storage.episodes();
        let filed = repo
            .create(&sample(series_id, season_one, 1))
            .await
            .expect("filed");
        repo.create(&NewEpisode {
            aired_at: None,
            ..sample(series_id, season_one, 2)
        })
        .await
        .expect("undated");
        let file = storage
            .episode_files()
            .create(&test_util::episode_file(
                "/data/tv/s01e01.mkv".to_owned(),
                1_024,
                Some(QualityTier::WebDl1080p),
                None,
                at(2_000),
            ))
            .await
            .expect("file");
        storage
            .episode_files()
            .attach(file.id, &[filed.id])
            .await
            .expect("attach");

        let delivery = repo
            .season_delivery(series_id, at(5_000))
            .await
            .expect("season delivery");

        assert_eq!(
            vec![(1, (true, true, false)), (2, (false, false, false))],
            delivery
                .iter()
                .map(|(number, season)| (
                    *number,
                    (
                        season.has_aired(),
                        season.is_partial(),
                        season.is_complete()
                    ),
                ))
                .collect::<Vec<_>>(),
            "season 1's undated episode airs with its season and still lacks a file; season 2 \
             has no episode",
        );
    }

    #[tokio::test]
    async fn seasons_wanting_an_episode_are_those_holding_a_monitored_episode_with_no_file() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_one) = season(&storage, 1).await;
        let mut seasons = vec![season_one];
        for number in 2..=4 {
            seasons.push(
                storage
                    .seasons()
                    .create(&NewSeason {
                        series_id,
                        number,
                        monitored: true,
                    })
                    .await
                    .expect("season")
                    .id,
            );
        }
        let repo = storage.episodes();
        repo.create(&sample(series_id, seasons[0], 1))
            .await
            .expect("s1 monitored, no file");
        let filed = repo
            .create(&sample(series_id, seasons[1], 1))
            .await
            .expect("s2 monitored");
        repo.create(&NewEpisode {
            monitored: false,
            ..sample(series_id, seasons[1], 2)
        })
        .await
        .expect("s2 unmonitored, no file");
        repo.create(&NewEpisode {
            monitored: false,
            ..sample(series_id, seasons[2], 1)
        })
        .await
        .expect("s3 unmonitored");
        repo.create(&NewEpisode {
            aired_at: Some(Timestamp::now() + jiff::SignedDuration::from_hours(24 * 7)),
            ..sample(series_id, seasons[3], 1)
        })
        .await
        .expect("s4 monitored, not aired");
        let file = storage
            .episode_files()
            .create(&test_util::episode_file(
                "/data/tv/s02e01.mkv".to_owned(),
                1_024,
                Some(QualityTier::WebDl1080p),
                None,
                at(2_000),
            ))
            .await
            .expect("file");
        storage
            .episode_files()
            .attach(file.id, &[filed.id])
            .await
            .expect("attach");
        let (empty_series, _) = season(&storage, 2).await;

        assert_eq!(
            (BTreeSet::from([1, 4]), BTreeSet::new()),
            (
                repo.seasons_wanting_an_episode(series_id)
                    .await
                    .expect("wanted seasons"),
                repo.seasons_wanting_an_episode(empty_series)
                    .await
                    .expect("wanted seasons of a series with no episode"),
            ),
            "season 1 and the unaired season 4 want an episode; season 2's monitored episode \
             holds a file and season 3's are unmonitored; a series with no episode wants none",
        );
    }

    #[tokio::test]
    async fn by_series_with_file_presence_flags_each_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let repo = storage.episodes();
        // Three episodes ordered out of insertion order to assert the sort.
        let e2 = repo
            .create(&sample(series_id, season_id, 2))
            .await
            .expect("e2");
        let e1 = repo
            .create(&sample(series_id, season_id, 1))
            .await
            .expect("e1");
        let e3 = repo
            .create(&sample(series_id, season_id, 3))
            .await
            .expect("e3");
        // One file backs both e1 and e3 (multi-episode file); e2 has none.
        let file = storage
            .episode_files()
            .create(&test_util::episode_file(
                "/data/tv/s01e01-e03.mkv".to_owned(),
                1_024,
                Some(QualityTier::WebDl1080p),
                None,
                at(2_000),
            ))
            .await
            .expect("file");
        storage
            .episode_files()
            .attach(file.id, &[e1.id, e3.id])
            .await
            .expect("attach");

        let rows = repo
            .by_series_with_file_presence(series_id)
            .await
            .expect("by_series_with_file_presence");
        assert_eq!(3, rows.len(), "every episode is returned");
        // Ordered by season then episode number then id.
        assert_eq!(
            vec![1, 2, 3],
            rows.iter().map(|r| r.episode.number).collect::<Vec<_>>()
        );
        // The multi-episode file marks both e1 and e3; e2 stays file-less.
        assert!(rows[0].has_file, "e1 has the attached file");
        assert!(!rows[1].has_file, "e2 has no file");
        assert!(rows[2].has_file, "e3 also has the multi-episode file");
        // The size is the SUM over each episode's joined files; the shared file's
        // 1_024 bytes counts for both e1 and e3, and e2 (file-less) is None.
        assert_eq!(Some(1_024), rows[0].size_bytes, "e1 sums its file's size");
        assert_eq!(None, rows[1].size_bytes, "e2 has no file, so no size");
        assert_eq!(
            Some(1_024),
            rows[2].size_bytes,
            "e3 shares the multi-episode file's size",
        );
        assert_eq!(e2.id, rows[1].episode.id);
        assert_eq!(
            Some(QualityTier::WebDl1080p),
            rows[0].quality,
            "e1 carries its file's quality",
        );
        assert_eq!(None, rows[1].quality, "e2 has no file, so no quality");
    }

    #[tokio::test]
    async fn by_series_with_file_presence_reads_the_newest_files_quality() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let e1 = storage
            .episodes()
            .create(&sample(series_id, season_id, 1))
            .await
            .expect("e1");
        for (path, quality) in [
            ("/data/tv/old.mkv", QualityTier::WebDl720p),
            ("/data/tv/new.mkv", QualityTier::BluRay1080p),
        ] {
            let file = storage
                .episode_files()
                .create(&test_util::episode_file(
                    path.to_owned(),
                    1_024,
                    Some(quality),
                    None,
                    at(2_000),
                ))
                .await
                .expect("file");
            storage
                .episode_files()
                .attach(file.id, &[e1.id])
                .await
                .expect("attach");
        }
        let rows = storage
            .episodes()
            .by_series_with_file_presence(series_id)
            .await
            .expect("by_series_with_file_presence");
        assert_eq!(
            Some(QualityTier::BluRay1080p),
            rows[0].quality,
            "the episode names the quality of its newest file",
        );
    }

    #[tokio::test]
    async fn by_series_with_file_presence_empty_for_seriesless_series() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, _season_id) = season(&storage, 1).await;
        let rows = storage
            .episodes()
            .by_series_with_file_presence(series_id)
            .await
            .expect("by_series_with_file_presence");
        assert!(rows.is_empty(), "a series with no episodes yields no rows");
    }

    #[tokio::test]
    async fn season_counts_empty_for_seriesless_series() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, _season_id) = season(&storage, 1).await;
        // No episodes created → no count rows.
        let counts = storage
            .episodes()
            .season_counts(series_id)
            .await
            .expect("season_counts");
        assert!(counts.is_empty());
    }

    #[tokio::test]
    async fn counts_for_series_aggregates_each_series_in_one_pass() {
        let TestStorage { storage, dir: _dir } = storage().await;
        // Series A: three episodes; a multi-episode file backs two of them, so
        // two count as downloaded.
        let (series_a, season_a) = season(&storage, 1).await;
        let repo = storage.episodes();
        let a1 = repo
            .create(&sample(series_a, season_a, 1))
            .await
            .expect("a1");
        repo.create(&sample(series_a, season_a, 2))
            .await
            .expect("a2");
        let a3 = repo
            .create(&sample(series_a, season_a, 3))
            .await
            .expect("a3");
        let multi = storage
            .episode_files()
            .create(&test_util::episode_file(
                "/data/tv/a-s01e01-e03.mkv".to_owned(),
                2_048,
                Some(QualityTier::WebDl1080p),
                None,
                at(2_000),
            ))
            .await
            .expect("multi file");
        storage
            .episode_files()
            .attach(multi.id, &[a1.id, a3.id])
            .await
            .expect("attach multi");

        // Series B: one episode, no file → 0 downloaded of 1.
        let (series_b, season_b) = season(&storage, 2).await;
        storage
            .episodes()
            .create(&sample(series_b, season_b, 1))
            .await
            .expect("b1");

        // Series C: no episodes at all → no map entry (caller defaults 0/0).
        let (series_c, _season_c) = season(&storage, 3).await;

        let counts = storage
            .episodes()
            .counts_for_series(&[series_a, series_b, series_c])
            .await
            .expect("counts_for_series");
        let a = counts.get(&series_a).copied().expect("series A counted");
        assert_eq!(3, a.total, "series A spans three episodes");
        assert_eq!(
            2, a.downloaded,
            "the multi-episode file marks both e1 and e3"
        );
        let b = counts.get(&series_b).copied().expect("series B counted");
        assert_eq!(1, b.total);
        assert_eq!(0, b.downloaded);
        assert!(
            !counts.contains_key(&series_c),
            "an episode-less series has no entry; the caller defaults it to 0/0",
        );
    }

    #[tokio::test]
    async fn counts_for_series_empty_input_returns_empty_map() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let counts = storage
            .episodes()
            .counts_for_series(&[])
            .await
            .expect("counts_for_series");
        assert!(counts.is_empty());
    }

    #[tokio::test]
    async fn list_facets_for_series_reports_season_count_and_next_airing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = 1_000_000_i64;
        let repo = storage.episodes();

        // Series A: two seasons with episodes. Season 1 is all past; season 2 has
        // a past episode plus two future ones. season_count = 2 (both seasons have
        // episodes); next airing = the earliest future air date.
        let (series_a, season_a1) = season(&storage, 1).await;
        let season_a2 = storage
            .seasons()
            .create(&NewSeason {
                series_id: series_a,
                number: 2,
                monitored: true,
            })
            .await
            .expect("season a2")
            .id;
        for (season_id, number, secs) in [
            (season_a1, 1_u16, 100_i64),
            (season_a1, 2, 200),
            (season_a2, 1, 300),
            (season_a2, 2, now + 900),
            (season_a2, 3, now + 500),
        ] {
            let mut ep = sample(series_a, season_id, number);
            ep.aired_at = Some(at(secs));
            repo.create(&ep).await.expect("episode a");
        }

        // Series B: one season, every episode already aired → next airing None.
        let (series_b, season_b) = season(&storage, 2).await;
        let mut b1 = sample(series_b, season_b, 1);
        b1.aired_at = Some(at(300));
        repo.create(&b1).await.expect("b1");

        // Series C: a season row but no episodes → no facet entry at all.
        let (series_c, _season_c) = season(&storage, 3).await;

        let facets = repo
            .list_facets_for_series(&[series_a, series_b, series_c, 9_999], now)
            .await
            .expect("list_facets_for_series");

        let a = facets.get(&series_a).copied().expect("series A faceted");
        assert_eq!(2, a.season_count, "both seasons carry episodes");
        assert_eq!(
            Some(NextAiring {
                at: at(now + 500),
                season_number: 2,
                episode_number: 3,
            }),
            a.next_airing,
            "next airing is the episode with the earliest future air date",
        );
        let b = facets.get(&series_b).copied().expect("series B faceted");
        assert_eq!(1, b.season_count);
        assert_eq!(None, b.next_airing, "no future episode → no next airing");
        assert!(
            !facets.contains_key(&series_c),
            "an episode-less series has no entry; the caller defaults it to 0/None",
        );
        assert!(
            !facets.contains_key(&9_999),
            "an unknown series id has no entry",
        );
    }

    #[tokio::test]
    async fn a_season_with_no_date_is_announced() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.episodes();
        let (series_id, aired) = season(&storage, 1).await;
        repo.create(&sample(series_id, aired, 1))
            .await
            .expect("an aired episode");
        let undated = |season_id, number| NewEpisode {
            aired_at: None,
            ..sample(series_id, season_id, number)
        };
        repo.create(&undated(aired, 2))
            .await
            .expect("an undated episode of a season that aired");
        let announced = || async {
            repo.list_facets_for_series(&[series_id], 1_000_000)
                .await
                .expect("list_facets_for_series")[&series_id]
                .announced_season
        };

        let mut read = vec![announced().await];
        for number in [0, 4, 3, 2] {
            let season_id = storage
                .seasons()
                .create(&NewSeason {
                    series_id,
                    number,
                    monitored: false,
                })
                .await
                .expect("season")
                .id;
            if number > 2 || number == 0 {
                repo.create(&undated(season_id, 1))
                    .await
                    .expect("an undated episode");
            }
            read.push(announced().await);
        }

        assert_eq!(
            vec![None, None, Some(4), Some(3), Some(3)],
            read,
            "neither a season with one date, the specials nor a season listing no episode \
             is announced; of two that are, the first",
        );
    }

    #[tokio::test]
    async fn series_totals_leave_the_specials_season_out() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = 1_000_000_i64;
        let repo = storage.episodes();
        // Season 1 holds two aired episodes; the specials season (0) holds a filed
        // special plus the next episode to air.
        let (series_id, season_1) = season(&storage, 1).await;
        let specials = storage
            .seasons()
            .create(&NewSeason {
                series_id,
                number: 0,
                monitored: false,
            })
            .await
            .expect("specials season")
            .id;
        for number in [1_u16, 2] {
            repo.create(&sample(series_id, season_1, number))
                .await
                .expect("regular episode");
        }
        let filed_special = repo
            .create(&sample(series_id, specials, 1))
            .await
            .expect("filed special");
        let mut upcoming_special = sample(series_id, specials, 2);
        upcoming_special.aired_at = Some(at(now + 60));
        repo.create(&upcoming_special)
            .await
            .expect("upcoming special");
        let file = storage
            .episode_files()
            .create(&test_util::episode_file(
                "/data/tv/s00e01.mkv".to_owned(),
                1_024,
                None,
                None,
                at(2_000),
            ))
            .await
            .expect("file");
        storage
            .episode_files()
            .attach(file.id, &[filed_special.id])
            .await
            .expect("attach");

        let counts = repo
            .counts_for_series(&[series_id])
            .await
            .expect("counts_for_series");
        assert_eq!(
            Some(SeriesEpisodeCounts {
                total: 2,
                downloaded: 0,
            }),
            counts.get(&series_id).copied(),
            "only season 1's episodes count toward the series totals",
        );
        let facets = repo
            .list_facets_for_series(&[series_id], now)
            .await
            .expect("list_facets_for_series");
        let facet = facets.get(&series_id).copied().expect("series faceted");
        assert_eq!(
            1, facet.season_count,
            "specials are not counted as a season"
        );
        assert_eq!(
            Some(NextAiring {
                at: at(now + 60),
                season_number: 0,
                episode_number: 2,
            }),
            facet.next_airing,
            "a special airing next is still the next airing",
        );
    }

    #[tokio::test]
    async fn a_series_with_only_a_special_on_disk_holds_no_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.episodes();
        let (series_id, regular) = season(&storage, 1).await;
        let specials = storage
            .seasons()
            .create(&NewSeason {
                series_id,
                number: 0,
                monitored: false,
            })
            .await
            .expect("specials season")
            .id;
        let mut counted = Vec::new();
        for season_id in [specials, regular] {
            let episode = repo
                .create(&sample(series_id, season_id, 1))
                .await
                .expect("episode");
            let file = storage
                .episode_files()
                .create(&test_util::episode_file(
                    format!("/data/tv/{season_id}.mkv"),
                    1_024,
                    None,
                    None,
                    at(2_000),
                ))
                .await
                .expect("file");
            storage
                .episode_files()
                .attach(file.id, &[episode.id])
                .await
                .expect("attach");
            counted.push(repo.series_holding_files().await.expect("count"));
        }

        assert_eq!(vec![0, 1], counted, "a special's file, then a regular one");
    }

    #[tokio::test]
    async fn list_facets_for_series_empty_input_returns_empty_map() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let facets = storage
            .episodes()
            .list_facets_for_series(&[], 0)
            .await
            .expect("list_facets_for_series");
        assert!(facets.is_empty());
    }

    #[tokio::test]
    async fn update_patches_and_set_monitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id) = season(&storage, 1).await;
        let repo = storage.episodes();
        let created = repo
            .create(&sample(series_id, season_id, 1))
            .await
            .expect("create");
        let updated = repo
            .update(
                created.id,
                &EpisodeUpdate {
                    title: Some("Renamed".to_owned()),
                    aired_at: Some(at(9_999)),
                    monitored: Some(false),
                },
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!(Some("Renamed".to_owned()), updated.title);
        assert_eq!(Some(at(9_999)), updated.aired_at);
        assert!(!updated.monitored);

        repo.set_monitored(created.id, true)
            .await
            .expect("set_monitored");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert!(loaded.monitored);
    }

    #[tokio::test]
    async fn update_missing_row_returns_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let result = storage
            .episodes()
            .update(9_999, &EpisodeUpdate::default())
            .await
            .expect("update");
        assert_eq!(None, result);
    }
}
