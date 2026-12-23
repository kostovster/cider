use std::collections::HashMap;
use std::num::NonZeroU32;
use std::time::Duration;

use sqlx::{Executor, Sqlite, SqliteConnection};

use crate::error::StorageError;
use crate::pool::Pool;
use crate::repo::sit_out::{self, SitOut, SourceCause};

const SEARCH_OUTCOME_RETENTION_SECS: i64 = 30 * 86_400;

// Every read of an outcome here seeks on the index over (indexer_id, id); without it the
// query is slower than a scan of the whole table.
const STREAKS: &str = "WITH counted AS (
         SELECT i.*,
                MAX(COALESCE((SELECT o.id FROM indexer_search_outcome o
                               WHERE o.indexer_id = i.id AND o.via = 'search'
                                 AND o.outcome IN (?1, ?4)
                               ORDER BY o.id DESC LIMIT 1), 0),
                    COALESCE(i.failures_counted_after, 0)) AS failures_after,
                COALESCE((SELECT o.id FROM indexer_search_outcome o
                           WHERE o.indexer_id = i.id AND o.via = 'search'
                             AND o.outcome NOT IN (?2, ?5)
                           ORDER BY o.id DESC LIMIT 1), 0) AS timeouts_after
           FROM indexers i
          WHERE CASE WHEN ?3 IS NULL THEN i.enabled = 1 ELSE i.id = ?3 END
     )
     SELECT i.id AS indexer_id, i.name,
            i.sit_out_cause, i.sit_out_since, i.sit_out_until, i.sit_out_strikes,
            i.sit_out_detail, i.sit_out_judge,
            (SELECT COUNT(*) FROM indexer_search_outcome o
              WHERE o.indexer_id = i.id AND i.timeouts_after < o.id
                AND o.via = 'search' AND o.outcome = ?2) AS timeouts_in_a_row,
            COUNT(failed.id) AS streak, MIN(failed.searched_at) AS streak_since
       FROM counted i
       LEFT JOIN indexer_search_outcome failed
              ON failed.indexer_id = i.id AND i.failures_after < failed.id
             AND failed.via = 'search' AND failed.outcome NOT IN (?1, ?4, ?5)
      GROUP BY i.id
      ORDER BY i.id";

const LAST_SEARCHES: &str = "SELECT i.id, o.searched_at
       FROM indexers i
       JOIN indexer_search_outcome o
         ON o.id = (SELECT newest.id FROM indexer_search_outcome newest
                     WHERE newest.indexer_id = i.id AND newest.via = 'search'
                     ORDER BY newest.searched_at DESC LIMIT 1)";

/// How a dialled indexer answered a search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchOutcomeKind {
    /// It answered, with releases or none.
    Answered,
    /// The caller's budget, or its wait for its turn at cider's own queue, ran
    /// out before it answered: never the indexer's fault.
    Cut,
    /// It answered that it is rate limiting cider.
    RateLimited,
    /// It did not answer before its own deadline, or its own request timed out.
    TimedOut,
    /// A bot challenge answered in its place.
    Challenged,
    /// It refused cider's credential or login.
    AuthRefused,
    /// It could not be reached, or answered an error status.
    Unreachable,
    /// Its answer could not be read.
    Malformed,
    /// It failed in any other way, or the search failed on cider's side.
    Failed,
}

impl SearchOutcomeKind {
    const ALL: [Self; 9] = [
        Self::Answered,
        Self::Cut,
        Self::RateLimited,
        Self::TimedOut,
        Self::Challenged,
        Self::AuthRefused,
        Self::Unreachable,
        Self::Malformed,
        Self::Failed,
    ];

    /// Parse a stored `outcome` string; `None` for anything else.
    #[must_use]
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == code)
    }

    /// The stored `outcome` string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Answered => "answered",
            Self::Cut => "cut",
            Self::RateLimited => "rate_limited",
            Self::TimedOut => "timed_out",
            Self::Challenged => "challenged",
            Self::AuthRefused => "auth_refused",
            Self::Unreachable => "unreachable",
            Self::Malformed => "malformed",
            Self::Failed => "failed",
        }
    }

    /// The outcome of a search or probe that failed for `cause`; panics on
    /// `Blocked`.
    #[must_use]
    pub fn of_cause(cause: SourceCause) -> Self {
        match cause {
            SourceCause::RateLimited => Self::RateLimited,
            SourceCause::TimedOut => Self::TimedOut,
            SourceCause::Challenged => Self::Challenged,
            SourceCause::AuthRefused => Self::AuthRefused,
            SourceCause::Unreachable => Self::Unreachable,
            SourceCause::Malformed => Self::Malformed,
            SourceCause::Failed => Self::Failed,
            SourceCause::Blocked => unreachable!("invariant: a blocked source is never dialled"),
        }
    }
}

/// Whether a cache answered a search in its indexer's place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerCache {
    /// A cache answered.
    Hit,
    /// The indexer's origin answered.
    Miss,
}

impl AnswerCache {
    /// The stored `cache` string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Miss => "miss",
        }
    }
}

/// One dialled indexer's outcome of one search or probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexerSearchOutcome {
    /// The `indexers` row dialled.
    pub indexer_id: i64,
    /// How it answered.
    pub kind: SearchOutcomeKind,
    /// Whether a cache answered, or `None` when its answer did not say.
    pub cache: Option<AnswerCache>,
    /// How long cider waited for it.
    pub duration: Duration,
}

/// An indexer's recent search record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerStreak {
    /// The `indexers` row.
    pub indexer_id: i64,
    pub name: String,
    /// Its open run of failures, or `None`.
    pub sit_out: Option<SitOut>,
    /// Its failed searches since its newest answered or rate-limited one (or
    /// since its first record) and since a probe or a Test last ended its
    /// run, cut searches not counted, or `None` when none failed since.
    pub streak: Option<Streak>,
    /// Its newest searches that timed out, counted back to the newest that
    /// neither timed out nor was cut.
    pub timeouts_in_a_row: u32,
}

/// A run of failed searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Streak {
    pub count: NonZeroU32,
    /// When the first of them was searched, Unix seconds.
    pub since: i64,
}

/// Persistence for `indexer_search_outcome`.
pub struct IndexerSearchOutcomeRepo<'pool> {
    pool: &'pool Pool,
}

impl<'pool> IndexerSearchOutcomeRepo<'pool> {
    #[must_use]
    pub const fn new(pool: &'pool Pool) -> Self {
        Self { pool }
    }

    /// Every enabled indexer's [`IndexerStreak`], by indexer id.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure or on a stored value
    /// that does not decode.
    pub async fn streaks(&self) -> Result<Vec<IndexerStreak>, StorageError> {
        read_streaks(self.pool.read(), None).await
    }

    /// The indexer `indexer_id`'s [`IndexerStreak`], enabled or not; `None`
    /// when no such indexer exists.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure or on a stored value
    /// that does not decode.
    pub async fn streak(&self, indexer_id: i64) -> Result<Option<IndexerStreak>, StorageError> {
        read_streaks(self.pool.read(), Some(indexer_id))
            .await
            .map(|mut streaks| streaks.pop())
    }

    /// The mean time each indexer took over its searches answered at or after
    /// `since` (Unix seconds), in whole milliseconds, by indexer id; an indexer
    /// with none is absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn answer_times(&self, since: i64) -> Result<HashMap<i64, u64>, StorageError> {
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT indexer_id, CAST(ROUND(AVG(duration_ms)) AS INTEGER)
               FROM indexer_search_outcome
              WHERE via = 'search' AND outcome = ?1 AND searched_at >= ?2
              GROUP BY indexer_id",
        )
        .bind(SearchOutcomeKind::Answered.as_str())
        .bind(since)
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|(indexer_id, millis)| {
                u64::try_from(millis)
                    .map(|millis| (indexer_id, millis))
                    .map_err(StorageError::decode)
            })
            .collect()
    }

    /// When each indexer was last dialled by a search, Unix seconds, by indexer
    /// id; an indexer no kept outcome names is absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn last_searched_at(&self) -> Result<HashMap<i64, i64>, StorageError> {
        let rows: Vec<(i64, i64)> = sqlx::query_as(LAST_SEARCHES)
            .fetch_all(self.pool.read())
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// When a search last had each indexer answer, Unix seconds, by indexer id;
    /// an indexer no kept answered search names is absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn last_answered_at(&self) -> Result<HashMap<i64, i64>, StorageError> {
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT indexer_id, MAX(searched_at) FROM indexer_search_outcome
              WHERE via = 'search' AND outcome = ?1 GROUP BY indexer_id",
        )
        .bind(SearchOutcomeKind::Answered.as_str())
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows.into_iter().collect())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Search,
    Probe,
}

impl Via {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Probe => "probe",
        }
    }
}

// Records one outcome and deletes that indexer's outcomes older than 30 days before `at`.
pub async fn record(
    conn: &mut SqliteConnection,
    at: i64,
    via: Via,
    outcome: &IndexerSearchOutcome,
) -> Result<(), StorageError> {
    let cutoff = at - SEARCH_OUTCOME_RETENTION_SECS;
    let kind = outcome.kind.as_str();
    let via = via.as_str();
    let cache = outcome.cache.map(AnswerCache::as_str);
    let duration_ms = i64::try_from(outcome.duration.as_millis()).unwrap_or(i64::MAX);
    sqlx::query!(
        "INSERT INTO indexer_search_outcome
             (indexer_id, searched_at, outcome, duration_ms, via, cache)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        outcome.indexer_id,
        at,
        kind,
        duration_ms,
        via,
        cache,
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        "DELETE FROM indexer_search_outcome WHERE indexer_id = ?1 AND searched_at < ?2",
        outcome.indexer_id,
        cutoff,
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

// The streak read every reader shares, on any executor so a write's own transaction sees its own rows.
pub async fn read_streaks<'e, E>(
    executor: E,
    only: Option<i64>,
) -> Result<Vec<IndexerStreak>, StorageError>
where
    E: Executor<'e, Database = Sqlite>,
{
    let rows: Vec<StreakRow> = sqlx::query_as(STREAKS)
        .bind(SearchOutcomeKind::Answered.as_str())
        .bind(SearchOutcomeKind::TimedOut.as_str())
        .bind(only)
        .bind(SearchOutcomeKind::RateLimited.as_str())
        .bind(SearchOutcomeKind::Cut.as_str())
        .fetch_all(executor)
        .await?;
    rows.into_iter().map(StreakRow::decode).collect()
}

#[derive(sqlx::FromRow)]
struct StreakRow {
    indexer_id: i64,
    name: String,
    sit_out_cause: Option<String>,
    sit_out_since: Option<i64>,
    sit_out_until: Option<i64>,
    sit_out_strikes: Option<i64>,
    sit_out_detail: Option<String>,
    sit_out_judge: Option<String>,
    timeouts_in_a_row: i64,
    streak: i64,
    streak_since: Option<i64>,
}

impl StreakRow {
    fn decode(self) -> Result<IndexerStreak, StorageError> {
        let count = u32::try_from(self.streak).map_err(StorageError::decode)?;
        let streak = match (NonZeroU32::new(count), self.streak_since) {
            (Some(count), Some(since)) => Ok(Some(Streak { count, since })),
            (None, None) => Ok(None),
            (Some(_), None) | (None, Some(_)) => Err(StorageError::decode(format!(
                "indexer {} has a streak of {count} starting {:?}",
                self.indexer_id, self.streak_since
            ))),
        }?;
        Ok(IndexerStreak {
            indexer_id: self.indexer_id,
            name: self.name,
            sit_out: sit_out::from_columns(
                self.sit_out_cause,
                self.sit_out_since,
                self.sit_out_until,
                self.sit_out_strikes,
                self.sit_out_detail,
                self.sit_out_judge,
            )?,
            streak,
            timeouts_in_a_row: u32::try_from(self.timeouts_in_a_row)
                .map_err(StorageError::decode)?,
        })
    }
}

#[cfg(test)]
mod test;
