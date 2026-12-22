//! Season persistence — the seasons of a series.
//!
//! The repo maps the domain [`Season`] (`u16` season number, `bool`
//! monitored) to/from SQLite scalar columns. A season's `series_id` is `ON
//! DELETE CASCADE`, so deleting a series removes its seasons (and the episodes
//! that cascade from each season).

use std::collections::HashMap;

use cider_core::{SPECIALS_SEASON_NUMBER, Season, SeasonNumbers};
use jiff::Timestamp;
use sqlx::{Executor, Sqlite, SqliteConnection};

use super::convert::{datetime_to_unix, i64_to_u16, i64_to_u32, u16_to_i64};
use super::search_outcome::{self, CycleItems, SearchCycle};
use crate::error::StorageError;
use crate::pool::Pool;

/// Input to [`SeasonRepo::create`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSeason {
    /// Owning series.
    pub series_id: i64,
    /// Season number (`0` for specials). Unique within its series.
    pub number: u16,
    /// Whether the search loop includes this season.
    pub monitored: bool,
}

#[derive(Clone, Copy)]
struct SeasonRow {
    id: i64,
    series_id: i64,
    number: i64,
    monitored: bool,
}

/// Persistence for the `seasons` table.
pub struct SeasonRepo<'a> {
    pool: &'a Pool,
}

impl<'a> SeasonRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a season and return the stored row.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] if `(series_id, number)` already exists,
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure (an unknown `series_id`
    /// violates the FK).
    pub async fn create(&self, season: &NewSeason) -> Result<Season, StorageError> {
        insert_with(self.pool.write(), season).await
    }

    /// Fetch a season by surrogate id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<Season>, StorageError> {
        let row = sqlx::query_as!(
            SeasonRow,
            r#"SELECT
                   id AS "id!: i64",
                   series_id AS "series_id!: i64",
                   number AS "number!: i64",
                   monitored AS "monitored!: bool"
               FROM seasons WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// List every season of `series_id`, by season number then id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_series(&self, series_id: i64) -> Result<Vec<Season>, StorageError> {
        let rows = sqlx::query_as!(
            SeasonRow,
            r#"SELECT
                   id AS "id!: i64",
                   series_id AS "series_id!: i64",
                   number AS "number!: i64",
                   monitored AS "monitored!: bool"
               FROM seasons WHERE series_id = ?1 ORDER BY number, id"#,
            series_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// Season `number` of series `series_id`, or `None` if the series has none.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_series_and_number(
        &self,
        series_id: i64,
        number: u16,
    ) -> Result<Option<Season>, StorageError> {
        let number = u16_to_i64(number);
        let row = sqlx::query_as!(
            SeasonRow,
            r#"SELECT
                   id AS "id!: i64",
                   series_id AS "series_id!: i64",
                   number AS "number!: i64",
                   monitored AS "monitored!: bool"
               FROM seasons WHERE series_id = ?1 AND number = ?2"#,
            series_id,
            number,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// The season numbers of series `series_id`, by season id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn numbers(&self, series_id: i64) -> Result<SeasonNumbers, StorageError> {
        self.by_series(series_id)
            .await
            .map(|seasons| seasons.into_iter().collect())
    }

    /// Set a season's monitored flag and every one of its episodes' to
    /// `monitored`, all or nothing. A no-op when no row has `id`.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn set_monitored_with_episodes(
        &self,
        id: i64,
        monitored: bool,
    ) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        set_monitored_with_episodes(&mut tx, &[id], monitored).await?;
        tx.commit().await.map_err(StorageError::from)
    }

    /// How many automatic search passes found nothing for each season of
    /// series `series_id` since the season's last grab, keyed by season id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored count out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn empty_search_cycles(
        &self,
        series_id: i64,
    ) -> Result<HashMap<i64, u32>, StorageError> {
        sqlx::query!(
            r#"SELECT id AS "id!: i64", empty_search_cycles AS "cycles!: i64"
               FROM seasons WHERE series_id = ?1"#,
            series_id,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| {
            i64_to_u32(row.cycles, "seasons.empty_search_cycles").map(|cycles| (row.id, cycles))
        })
        .collect()
    }

    /// Weigh one more automatic search pass of each of the seasons `ids` on its
    /// empty-search count, as `cycle` says.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn note_search_cycle(
        &self,
        ids: &[i64],
        cycle: SearchCycle,
    ) -> Result<(), StorageError> {
        search_outcome::note_search_cycle(self.pool, CycleItems::Seasons, ids, cycle).await
    }

    /// Start the empty-search count again for the season of each of the
    /// episodes `episode_ids`.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn reset_empty_search_cycles(&self, episode_ids: &[i64]) -> Result<(), StorageError> {
        let ids = serde_json::to_string(episode_ids)?;
        sqlx::query!(
            "UPDATE seasons SET empty_search_cycles = 0
              WHERE empty_search_cycles <> 0
                AND id IN (SELECT season_id FROM episodes
                            WHERE id IN (SELECT value FROM json_each(?1)))",
            ids,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    fn decode_row(row: SeasonRow) -> Result<Season, StorageError> {
        Ok(Season {
            id: row.id,
            series_id: row.series_id,
            number: i64_to_u16(row.number, "number")?,
            monitored: row.monitored,
        })
    }
}

/// Set `monitored` on each of the seasons `ids` and on its episodes, inside the
/// caller's transaction.
///
/// # Errors
/// [`StorageError::Json`] if the ids cannot be encoded, or
/// [`StorageError::Query`] on a query failure.
pub(super) async fn set_monitored_with_episodes(
    conn: &mut SqliteConnection,
    ids: &[i64],
    monitored: bool,
) -> Result<(), StorageError> {
    let ids = serde_json::to_string(ids)?;
    sqlx::query!(
        "UPDATE seasons SET monitored = ?2 WHERE id IN (SELECT value FROM json_each(?1))",
        ids,
        monitored,
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        "UPDATE episodes SET monitored = ?2
          WHERE season_id IN (SELECT value FROM json_each(?1))",
        ids,
        monitored,
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

// A season yet to start: a regular one none of whose episodes has aired by ?3,
// as `cider_core::SeasonAirDates` tells an undated episode's airing.
macro_rules! seasons_yet_to_start {
    (@splice [$($callee:ident)::+] [$($done:tt)*] $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)*
            "seasons.series_id = ?1 AND seasons.number <> ?4 \
             AND NOT EXISTS (SELECT 1 FROM episodes \
                              WHERE episodes.season_id = seasons.id AND episodes.aired_at <= ?3)"
        ] $($rest)*)
    };
}

/// Set `monitored` on each season of series `series_id` yet to start at `now`
/// and on its episodes, inside the caller's transaction. A season that has
/// started and the specials are never touched.
///
/// # Errors
/// [`StorageError::Query`] on a query failure.
pub(super) async fn set_yet_to_start_monitored(
    conn: &mut SqliteConnection,
    series_id: i64,
    monitored: bool,
    now: Timestamp,
) -> Result<(), StorageError> {
    let now = datetime_to_unix(now);
    let specials = i64::from(SPECIALS_SEASON_NUMBER);
    super::with_sql!(sqlx::query {
        "UPDATE episodes SET monitored = ?2
          WHERE season_id IN (SELECT seasons.id FROM seasons WHERE "
            + seasons_yet_to_start!()
            + ")",
        series_id,
        monitored,
        now,
        specials,
    })
    .execute(&mut *conn)
    .await?;
    super::with_sql!(sqlx::query {
        "UPDATE seasons SET monitored = ?2 WHERE " + seasons_yet_to_start!(),
        series_id,
        monitored,
        now,
        specials,
    })
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub(super) async fn insert_with<'executor, E>(
    executor: E,
    season: &NewSeason,
) -> Result<Season, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let number = u16_to_i64(season.number);
    let row = sqlx::query_as!(
        SeasonRow,
        r#"INSERT INTO seasons (series_id, number, monitored)
               VALUES (?1, ?2, ?3)
               RETURNING
                   id AS "id!: i64",
                   series_id AS "series_id!: i64",
                   number AS "number!: i64",
                   monitored AS "monitored!: bool""#,
        season.series_id,
        number,
        season.monitored,
    )
    .fetch_one(executor)
    .await
    .map_err(|err| {
        super::convert::write_error(
            err,
            &format!(
                "season series {} number {}",
                season.series_id, season.number
            ),
        )
    })?;
    SeasonRepo::decode_row(row)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{NewSeason, SearchCycle, StorageError};
    use crate::repo::episode::NewEpisode;
    use crate::repo::series::NewSeries;
    use crate::storage::Storage;
    use crate::test_util::{self, Placement, TestStorage, storage};
    use cider_core::{MediaType, QualityTier};
    use std::collections::HashMap;

    async fn series(storage: &Storage, tvdb: u32) -> i64 {
        let placement = Placement::seed(
            storage,
            &format!("/data/tv-{tvdb}"),
            test_util::quality_profile(
                &format!("Test-{tvdb}"),
                MediaType::Tv,
                &[QualityTier::WebDl1080p],
                QualityTier::WebDl1080p,
            ),
        )
        .await;
        let created = storage
            .series()
            .create(&NewSeries {
                year: Some(2008),
                ..test_util::new_series(tvdb, &format!("Series {tvdb}"), placement)
            })
            .await
            .expect("series");
        created.id
    }

    #[tokio::test]
    async fn create_round_trips_by_id() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let series_id = series(&storage, 1).await;
        let repo = storage.seasons();
        let created = repo
            .create(&NewSeason {
                series_id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("create");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(created, loaded);
        assert_eq!(1, loaded.number);
        assert!(loaded.monitored);
    }

    #[tokio::test]
    async fn duplicate_series_number_is_rejected() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let series_id = series(&storage, 1).await;
        let repo = storage.seasons();
        repo.create(&NewSeason {
            series_id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("first");
        let err = repo
            .create(&NewSeason {
                series_id,
                number: 1,
                monitored: false,
            })
            .await
            .expect_err("UNIQUE(series_id, number) must reject a duplicate");
        assert!(matches!(err, StorageError::AlreadyExists(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn create_with_unknown_series_violates_fk() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let err = storage
            .seasons()
            .create(&NewSeason {
                series_id: 9_999,
                number: 1,
                monitored: true,
            })
            .await;
        assert!(err.is_err(), "unknown series_id must violate the FK");
    }

    #[tokio::test]
    async fn by_series_orders_by_number() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let series_id = series(&storage, 1).await;
        let repo = storage.seasons();
        repo.create(&NewSeason {
            series_id,
            number: 2,
            monitored: true,
        })
        .await
        .expect("s2");
        repo.create(&NewSeason {
            series_id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("s1");
        let listed = repo.by_series(series_id).await.expect("by_series");
        assert_eq!(vec![1, 2], vec![listed[0].number, listed[1].number]);
    }

    #[tokio::test]
    async fn numbers_are_the_seasons_of_that_series_only() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, other_id) = (series(&storage, 1).await, series(&storage, 2).await);
        let repo = storage.seasons();
        let mut ids = Vec::new();
        for (series_id, number) in [(series_id, 0), (series_id, 3), (other_id, 1)] {
            let season = repo
                .create(&NewSeason {
                    series_id,
                    number,
                    monitored: true,
                })
                .await
                .expect("season");
            ids.push(season.id);
        }

        let numbers = repo.numbers(series_id).await.expect("numbers");

        assert_eq!(
            vec![Some(0), Some(3), None],
            ids.iter()
                .map(|&id| numbers.number_of(id))
                .collect::<Vec<_>>(),
            "the series' own seasons read their numbers; another series' season reads none",
        );
    }

    #[tokio::test]
    async fn by_series_and_number_finds_only_that_series_season() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, other_id) = (series(&storage, 1).await, series(&storage, 2).await);
        let repo = storage.seasons();
        let season = |series_id, number| NewSeason {
            series_id,
            number,
            monitored: true,
        };
        let held = repo.create(&season(series_id, 2)).await.expect("season 2");
        repo.create(&season(other_id, 5)).await.expect("season 5");

        let found = (
            repo.by_series_and_number(series_id, 2).await.expect("read"),
            repo.by_series_and_number(series_id, 3).await.expect("read"),
            repo.by_series_and_number(series_id, 5).await.expect("read"),
        );

        assert_eq!(
            (Some(held), None, None),
            found,
            "the series' own season is found; a number it lacks, and another series' season, are not",
        );
    }

    #[tokio::test]
    async fn by_series_empty_when_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let series_id = series(&storage, 1).await;
        let listed = storage
            .seasons()
            .by_series(series_id)
            .await
            .expect("by_series");
        assert!(listed.is_empty());
    }

    #[tokio::test]
    async fn set_monitored_with_episodes_flips_the_season_and_only_its_episodes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let series_id = series(&storage, 1).await;
        let mut seasons = Vec::new();
        for number in [1, 2] {
            let season = storage
                .seasons()
                .create(&NewSeason {
                    series_id,
                    number,
                    monitored: false,
                })
                .await
                .expect("season");
            for episode in [1, 2] {
                storage
                    .episodes()
                    .create(&NewEpisode {
                        series_id,
                        season_id: season.id,
                        number: episode,
                        absolute_number: None,
                        title: None,
                        aired_at: None,
                        monitored: false,
                    })
                    .await
                    .expect("episode");
            }
            seasons.push(season.id);
        }

        storage
            .seasons()
            .set_monitored_with_episodes(seasons[0], true)
            .await
            .expect("toggle");

        let mut flags = Vec::new();
        for season_id in &seasons {
            let season = storage
                .seasons()
                .by_id(*season_id)
                .await
                .expect("season read")
                .expect("season row");
            let episodes: Vec<bool> = storage
                .episodes()
                .by_series(series_id)
                .await
                .expect("episodes")
                .into_iter()
                .filter(|episode| episode.season_id == *season_id)
                .map(|episode| episode.monitored)
                .collect();
            flags.push((season.monitored, episodes));
        }
        assert_eq!(
            vec![(true, vec![true, true]), (false, vec![false, false])],
            flags,
            "the toggled season and its episodes flip; the other season stays as it was",
        );
    }

    #[tokio::test]
    async fn an_empty_search_cycle_counts_up_and_a_grab_of_an_episode_resets_its_season() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let series_id = series(&storage, 1).await;
        let repo = storage.seasons();
        let mut seasons = Vec::new();
        for number in 1..=2 {
            seasons.push(
                repo.create(&NewSeason {
                    series_id,
                    number,
                    monitored: true,
                })
                .await
                .expect("season")
                .id,
            );
        }
        let episode = storage
            .episodes()
            .create(&NewEpisode {
                series_id,
                season_id: seasons[0],
                number: 1,
                absolute_number: None,
                title: None,
                aired_at: None,
                monitored: true,
            })
            .await
            .expect("episode")
            .id;

        repo.note_search_cycle(&seasons, SearchCycle::Empty)
            .await
            .expect("first cycle");
        repo.note_search_cycle(&seasons, SearchCycle::Empty)
            .await
            .expect("second cycle");
        let counted = repo.empty_search_cycles(series_id).await.expect("counts");
        repo.reset_empty_search_cycles(&[episode])
            .await
            .expect("reset");
        let reset = repo.empty_search_cycles(series_id).await.expect("counts");

        assert_eq!(
            (
                HashMap::from([(seasons[0], 2), (seasons[1], 2)]),
                HashMap::from([(seasons[0], 0), (seasons[1], 2)]),
            ),
            (counted, reset),
            "both seasons count two empty cycles; the grabbed episode's season starts again",
        );
    }

    #[tokio::test]
    async fn a_pass_that_missed_sources_counts_its_cycle_once_the_two_before_it_missed_too() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let series_id = series(&storage, 1).await;
        let repo = storage.seasons();
        let season = repo
            .create(&NewSeason {
                series_id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season")
            .id;
        let passes = [
            SearchCycle::EmptyMissingSources,
            SearchCycle::EmptyMissingSources,
            SearchCycle::EmptyMissingSources,
            SearchCycle::EmptyMissingSources,
            SearchCycle::Empty,
            SearchCycle::EmptyMissingSources,
            SearchCycle::SourcesUnavailable,
            SearchCycle::EmptyMissingSources,
        ];
        let mut counts = Vec::new();
        for pass in passes {
            repo.note_search_cycle(&[season], pass)
                .await
                .expect("the pass is weighed");
            counts.push(
                repo.empty_search_cycles(series_id)
                    .await
                    .expect("counts")
                    .get(&season)
                    .copied()
                    .expect("the season's count"),
            );
        }

        assert_eq!(
            vec![0, 0, 1, 2, 3, 3, 3, 4],
            counts,
            "a pass that missed sources counts only after two passes that missed them; a pass \
             that missed none counts and starts the run again, and one no source could answer \
             counts nothing but lengthens the run",
        );
    }
}
