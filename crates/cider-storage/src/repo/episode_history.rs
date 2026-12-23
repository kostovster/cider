//! Episode-history persistence — the per-episode audit trail.
//!
//! A history row's `episode_id` is `ON
//! DELETE CASCADE`, so an episode's trail is removed with the episode.

use std::collections::HashMap;

use cider_core::{EpisodeHistory, EpisodeHistoryKind, FailureReason, QualityTier};
use jiff::Timestamp;
use sqlx::{Executor, QueryBuilder, Sqlite};

use super::convert::{datetime_to_unix, i64_to_u16, str_to_quality_opt, unix_to_datetime};
use super::failure_backoff::{ConsecutiveFailures, EPISODE_STREAK_ENDS};
use crate::error::StorageError;
use crate::pool::Pool;
use crate::redact;

/// The `release_title` cleanup gives each `deleted` row it writes for an
/// episode whose file it removed after the episode was watched.
pub const REMOVED_AFTER_WATCHING: &str = "removed after watching";

/// The removal of an episode's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EpisodeRemoval {
    /// When the file was removed.
    pub at: Timestamp,
    /// The removed file's quality tier, when it was known.
    pub quality: Option<QualityTier>,
    /// Whether cleanup removed it after the episode was watched, by its own note
    /// ([`REMOVED_AFTER_WATCHING`]) alone.
    pub after_watching: bool,
}

/// Input to [`EpisodeHistoryRepo::record`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEpisodeHistory {
    /// Owning episode.
    pub episode_id: i64,
    /// What happened.
    pub kind: EpisodeHistoryKind,
    /// The release title involved, when relevant.
    pub release_title: Option<String>,
    /// The quality tier involved, when relevant.
    pub quality: Option<QualityTier>,
    /// Error message, when the event is a failure.
    pub error: Option<String>,
    /// The `grab_history` row this event originated from, when known — set on a
    /// `grabbed` row so the derived "still waiting on a live grab" read can join
    /// through to the grab's own lifecycle status. `None` for events with no
    /// originating grab (imports without a recorded grab, deletions, and legacy
    /// rows the migration backfill could not resolve).
    pub grab_id: Option<i64>,
    /// When the event occurred.
    pub created_at: Timestamp,
}

/// One monitored-scope episode's open-grab download handle (returned by
/// [`EpisodeHistoryRepo::open_grab_coverage_for_series`]).
///
/// An episode whose grab has gone terminal (`imported`/`failed`), or
/// which has no linked open grab, is not returned.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EpisodeGrabCoverage {
    /// The episode an open grab covers.
    pub episode_id: i64,
    /// The number of that episode's season.
    pub season_number: u16,
    /// Client-side handle id (qBittorrent info-hash) of the covering open grab to
    /// intersect with the in-flight queue, or `None` when the client reported
    /// none.
    pub external_id: Option<String>,
}

/// An episode failure to record once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpisodeFailure<'a> {
    /// Release `release_title` failed for `reason`, keyed by the release and
    /// the stored error.
    Release {
        release_title: &'a str,
        reason: &'a FailureReason,
        grab_id: Option<i64>,
    },
    /// An import of `source` found another file at `destination`, keyed by the
    /// stored error alone, so another download conflicting there is no new
    /// failure.
    ImportConflict {
        source: &'a str,
        destination: &'a str,
    },
}

// The raw `episode_history` row — `kind` still the contract string.
struct EpisodeHistoryRow {
    id: i64,
    episode_id: i64,
    kind: String,
    release_title: Option<String>,
    quality: Option<String>,
    error: Option<String>,
    created_at: i64,
}

/// Persistence for the `episode_history` table.
pub struct EpisodeHistoryRepo<'a> {
    pool: &'a Pool,
}

impl<'a> EpisodeHistoryRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Record a history row and return the stored record.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure (an unknown `episode_id`
    /// violates the FK).
    pub async fn record(
        &self,
        history: &NewEpisodeHistory,
    ) -> Result<EpisodeHistory, StorageError> {
        record_with(self.pool.write(), history).await
    }

    /// Record `failure` as a `Failed` row on `episode_id` unless the episode's
    /// newest row already is that failure; true when a row was written.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn record_failed_once(
        &self,
        episode_id: i64,
        failure: EpisodeFailure<'_>,
        created_at: Timestamp,
    ) -> Result<bool, StorageError> {
        let (release_title, error, grab_id, keyed_on_release) = match failure {
            EpisodeFailure::Release {
                release_title,
                reason,
                grab_id,
            } => (
                release_title,
                redact::sanitize_failure_reason(&reason.to_string()),
                grab_id,
                true,
            ),
            EpisodeFailure::ImportConflict {
                source,
                destination,
            } => (
                source,
                redact::sanitize_failure_reason(&super::import_conflict_note(destination)),
                None,
                false,
            ),
        };
        let failed = EpisodeHistoryKind::Failed.as_str();
        let created_at = datetime_to_unix(created_at);
        let written = sqlx::query!(
            r#"INSERT INTO episode_history
                   (episode_id, kind, release_title, quality, error, grab_id, created_at)
                   SELECT ?1, ?2, ?3, NULL, ?4, ?5, ?6
                    WHERE NOT COALESCE((SELECT h.kind = ?2
                                               AND (NOT ?7 OR h.release_title IS ?3)
                                               AND h.error IS ?4
                                          FROM episode_history h
                                         WHERE h.episode_id = ?1
                                         ORDER BY h.created_at DESC, h.id DESC
                                         LIMIT 1), 0)"#,
            episode_id,
            failed,
            release_title,
            error,
            grab_id,
            created_at,
            keyed_on_release,
        )
        .execute(self.pool.write())
        .await?;
        Ok(written.rows_affected() != 0)
    }

    /// List `episode_id`'s history, newest first then by id. Served by the
    /// `(episode_id, created_at)` index.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_episode(&self, episode_id: i64) -> Result<Vec<EpisodeHistory>, StorageError> {
        let rows = sqlx::query_as!(
            EpisodeHistoryRow,
            r#"SELECT
                   id AS "id!: i64",
                   episode_id AS "episode_id!: i64",
                   kind,
                   release_title AS "release_title?: String",
                   quality AS "quality?: String",
                   error AS "error?: String",
                   created_at AS "created_at!: i64"
               FROM episode_history
               WHERE episode_id = ?1
               ORDER BY created_at DESC, id DESC"#,
            episode_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// List every history row of series `series_id`'s episodes, newest first
    /// then by id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_series(&self, series_id: i64) -> Result<Vec<EpisodeHistory>, StorageError> {
        let rows = sqlx::query_as!(
            EpisodeHistoryRow,
            r#"SELECT
                   episode_history.id AS "id!: i64",
                   episode_history.episode_id AS "episode_id!: i64",
                   episode_history.kind AS "kind!: String",
                   episode_history.release_title AS "release_title?: String",
                   episode_history.quality AS "quality?: String",
                   episode_history.error AS "error?: String",
                   episode_history.created_at AS "created_at!: i64"
               FROM episode_history
               JOIN episodes ON episodes.id = episode_history.episode_id
               WHERE episodes.series_id = ?1
               ORDER BY episode_history.created_at DESC, episode_history.id DESC"#,
            series_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The newest removal of a file of each of `episode_ids`, for the episodes not
    /// imported again since; an episode with none has no entry.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range or a
    /// stored quality that names no tier, or [`StorageError::Query`] on a
    /// query failure.
    pub async fn last_removals(
        &self,
        episode_ids: &[i64],
    ) -> Result<HashMap<i64, EpisodeRemoval>, StorageError> {
        if episode_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut builder = QueryBuilder::<Sqlite>::new(
            "SELECT h.episode_id AS episode_id, h.created_at AS created_at, \
                 h.quality AS quality, h.release_title IS ",
        );
        builder.push_bind(REMOVED_AFTER_WATCHING);
        builder.push(
            " AS after_watching \
             FROM episode_history h \
             WHERE h.kind = ",
        );
        builder.push_bind(EpisodeHistoryKind::Deleted.as_str());
        builder.push(
            " AND h.created_at > COALESCE((SELECT MAX(i.created_at) FROM episode_history i \
                 WHERE i.episode_id = h.episode_id AND i.kind IN (",
        );
        builder.push_bind(EpisodeHistoryKind::Imported.as_str());
        builder.push(", ");
        builder.push_bind(EpisodeHistoryKind::Upgraded.as_str());
        builder.push(")), ");
        builder.push_bind(i64::MIN);
        builder.push(") AND h.episode_id IN (");
        let mut separated = builder.separated(", ");
        for id in episode_ids {
            separated.push_bind(*id);
        }
        builder.push(") ORDER BY h.created_at, h.id");
        let rows = builder
            .build_query_as::<(i64, i64, Option<String>, bool)>()
            .fetch_all(self.pool.read())
            .await?;
        // Rows come oldest first, so each episode keeps its newest removal.
        rows.into_iter()
            .map(|(episode_id, created_at, quality, after_watching)| {
                Ok((
                    episode_id,
                    EpisodeRemoval {
                        at: unix_to_datetime(created_at, "episode_history.created_at")?,
                        quality: str_to_quality_opt(quality, "episode_history")?,
                        after_watching,
                    },
                ))
            })
            .collect()
    }

    /// The episode ids under `series_id` whose `Grabbed` history row is still
    /// backed by an *open* grab — one whose `grab_history.status` is `grabbed`.
    /// This is the persisted no-double-grab gate: an episode with a live grab is
    /// not re-grabbed, but one whose grab has since failed or imported (or whose
    /// `grabbed` row has no linked grab at all) re-opens for search.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn open_grabbed_episode_ids(&self, series_id: i64) -> Result<Vec<i64>, StorageError> {
        let kind = EpisodeHistoryKind::Grabbed.as_str();
        let rows = sqlx::query!(
            r#"SELECT DISTINCT eh.episode_id AS "episode_id!: i64"
               FROM episode_history eh
               JOIN episodes e ON e.id = eh.episode_id
               JOIN grab_history gh ON gh.id = eh.grab_id
               WHERE e.series_id = ?1 AND eh.kind = ?2 AND gh.status = 'grabbed'"#,
            series_id,
            kind,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows.into_iter().map(|row| row.episode_id).collect())
    }

    /// Each episode of `series_id` an open grab covers, with that grab's download
    /// handle; an episode no open grab covers is omitted.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn open_grab_coverage_for_series(
        &self,
        series_id: i64,
    ) -> Result<Vec<EpisodeGrabCoverage>, StorageError> {
        let kind = EpisodeHistoryKind::Grabbed.as_str();
        let rows = sqlx::query!(
            r#"SELECT DISTINCT
                   eh.episode_id AS "episode_id!: i64",
                   s.number AS "season_number!: i64",
                   gh.external_id AS "external_id?: String"
               FROM episode_history eh
               JOIN episodes e ON e.id = eh.episode_id
               JOIN seasons s ON s.id = e.season_id
               JOIN grab_history gh ON gh.id = eh.grab_id
               WHERE e.series_id = ?1 AND eh.kind = ?2 AND gh.status = 'grabbed'
               ORDER BY eh.episode_id"#,
            series_id,
            kind,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(EpisodeGrabCoverage {
                    episode_id: row.episode_id,
                    season_number: i64_to_u16(row.season_number, "season_number")?,
                    external_id: row.external_id,
                })
            })
            .collect()
    }

    /// The episode ids whose `Grabbed` history row links to `grab_id` — exactly
    /// the episodes THIS grab covered.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn episode_ids_for_grab(&self, grab_id: i64) -> Result<Vec<i64>, StorageError> {
        let kind = EpisodeHistoryKind::Grabbed.as_str();
        let mut builder =
            QueryBuilder::new("SELECT DISTINCT episode_id FROM episode_history WHERE grab_id = ");
        builder.push_bind(grab_id);
        builder.push(" AND kind = ");
        builder.push_bind(kind);
        builder
            .build_query_scalar::<i64>()
            .fetch_all(self.pool.read())
            .await
            .map_err(StorageError::from)
    }

    /// The episode's consecutive import/grab failures: the `Failed` rows recorded
    /// after its newest `Imported` or `Upgraded` row (all of them when it has
    /// neither), with the newest failure's time; [`ConsecutiveFailures::none`]
    /// when there is none.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a timestamp decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn consecutive_failures(
        &self,
        episode_id: i64,
    ) -> Result<ConsecutiveFailures, StorageError> {
        let failed = EpisodeHistoryKind::Failed.as_str();
        let [imported, upgraded] = EPISODE_STREAK_ENDS.map(EpisodeHistoryKind::as_str);
        let floor = i64::MIN;
        let row = sqlx::query!(
            r#"SELECT
                   COUNT(*) AS "count!: u32",
                   MAX(created_at) AS "last_failed_at?: i64"
               FROM episode_history
               WHERE episode_id = ?1
                 AND kind = ?2
                 AND created_at > COALESCE(
                     (SELECT MAX(created_at) FROM episode_history
                      WHERE episode_id = ?1 AND kind IN (?3, ?5)),
                     ?4)"#,
            episode_id,
            failed,
            imported,
            floor,
            upgraded,
        )
        .fetch_one(self.pool.read())
        .await?;
        ConsecutiveFailures::from_stored(row.count, row.last_failed_at)
    }

    fn decode_row(row: EpisodeHistoryRow) -> Result<EpisodeHistory, StorageError> {
        let kind = EpisodeHistoryKind::parse(&row.kind).ok_or_else(|| {
            StorageError::MalformedData(format!("unknown episode_history kind {:?}", row.kind))
        })?;
        Ok(EpisodeHistory {
            id: row.id,
            episode_id: row.episode_id,
            kind,
            release_title: row.release_title,
            quality: str_to_quality_opt(row.quality, "episode_history")?,
            error: row.error,
            created_at: unix_to_datetime(row.created_at, "created_at")?,
        })
    }
}

/// [`EpisodeHistoryRepo::record`] on a caller-supplied executor — the same
/// `error` sanitising and the same stored row — so a unit of work in a sibling
/// repo can record history inside its own transaction.
///
/// # Errors
/// As [`EpisodeHistoryRepo::record`].
pub(super) async fn record_with<'executor, E>(
    executor: E,
    history: &NewEpisodeHistory,
) -> Result<EpisodeHistory, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let kind = history.kind.as_str();
    // The `error` column exists only for a failure, and a failure's prose
    // quotes the download client's own error — which on a private tracker
    // quotes the announce URL back. Sanitised unconditionally here (the
    // redact module's [`crate::ClientReportedError`] fold); idempotent, so a
    // reason that already went through the type is unchanged.
    let error = history
        .error
        .as_deref()
        .map(redact::sanitize_failure_reason);
    let created_at = datetime_to_unix(history.created_at);
    let quality = history.quality.map(QualityTier::as_str);
    let row = sqlx::query_as!(
        EpisodeHistoryRow,
        r#"INSERT INTO episode_history
                   (episode_id, kind, release_title, quality, error, grab_id, created_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
               RETURNING
                   id AS "id!: i64",
                   episode_id AS "episode_id!: i64",
                   kind,
                   release_title AS "release_title?: String",
                   quality AS "quality?: String",
                   error AS "error?: String",
                   created_at AS "created_at!: i64""#,
        history.episode_id,
        kind,
        history.release_title,
        quality,
        error,
        history.grab_id,
        created_at,
    )
    .fetch_one(executor)
    .await?;
    EpisodeHistoryRepo::decode_row(row)
}

#[cfg(test)]
mod test;
