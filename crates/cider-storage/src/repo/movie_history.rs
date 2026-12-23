//! Movie-history persistence — the per-movie audit trail.
//!
//! The repo maps the domain [`MovieHistory`] ([`MovieHistoryKind`] event,
//! `Timestamp` `created_at`) to/from SQLite scalar columns; the event is
//! the [`MovieHistoryKind::as_str`] storage-contract string, parsed back with
//! a typed error on an unrecognised value. A history row's `movie_id` is `ON
//! DELETE CASCADE`, so a movie's trail is removed with the movie.

use cider_core::{FailureReason, MovieHistory, MovieHistoryKind};
use jiff::Timestamp;
use sqlx::{Executor, Sqlite};

use super::convert::{datetime_to_unix, unix_to_datetime};
use super::failure_backoff::{ConsecutiveFailures, MOVIE_STREAK_ENDS};
use crate::error::StorageError;
use crate::pool::Pool;
use crate::redact;

/// Input to [`MovieHistoryRepo::insert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMovieHistory {
    /// Owning movie.
    pub movie_id: i64,
    /// What happened.
    pub event: MovieHistoryKind,
    /// Free-form human detail, when present.
    pub detail: Option<String>,
    /// When the event occurred.
    pub created_at: Timestamp,
}

/// A movie failure to record once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovieFailure<'a> {
    /// Grab `grab_id` of `release_title` retired for `reason`; recorded only
    /// while that grab still names the movie.
    Retired {
        grab_id: i64,
        reason: &'a FailureReason,
        release_title: &'a str,
    },
    /// An import found another file at `destination`.
    ImportConflict { destination: &'a str },
}

struct MovieHistoryRow {
    id: i64,
    movie_id: i64,
    event: String,
    detail: Option<String>,
    created_at: i64,
}

/// Persistence for the `movie_history` table.
pub struct MovieHistoryRepo<'a> {
    pool: &'a Pool,
}

impl<'a> MovieHistoryRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a history row and return the stored record.
    ///
    /// A [`MovieHistoryKind::Failed`] row's `detail` is sanitised on the way in
    /// (the redact module's [`crate::ClientReportedError`] fold): it is the one
    /// event whose prose quotes the download client's own error, and a tracker
    /// refusal quotes its announce URL back.
    ///
    /// Every other event's `detail` is **cider-composed**, and is stored
    /// verbatim. It is not therefore all cider-*authored*: an import's detail is
    /// a destination path followed by the names of the media files the feature
    /// choice passed over, which come from inside a torrent. Those are bounded
    /// at the composition site instead (`cider-import`'s `import_detail`: a
    /// per-name character cap and a cap on how many are named), because folding
    /// them here would collapse a long path's own spacing and truncate it for no
    /// gain — and a file name carries no URL for the redactor to act on.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure (an unknown `movie_id`
    /// violates the FK).
    pub async fn insert(&self, history: &NewMovieHistory) -> Result<MovieHistory, StorageError> {
        insert_with(self.pool.write(), history).await
    }

    /// Record `failure` as a `Failed` row on `movie_id` unless the movie's newest
    /// row already is that failure; true when a row was written.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn record_failed_once(
        &self,
        movie_id: i64,
        failure: MovieFailure<'_>,
        created_at: Timestamp,
    ) -> Result<bool, StorageError> {
        let (detail, grab_id) = match failure {
            MovieFailure::Retired {
                grab_id,
                reason,
                release_title,
            } => (format!("{reason} ({release_title})"), Some(grab_id)),
            MovieFailure::ImportConflict { destination } => {
                (super::import_conflict_note(destination), None)
            }
        };
        let detail = redact::sanitize_failure_reason(&detail);
        let failed = MovieHistoryKind::Failed.as_str();
        let created_at = datetime_to_unix(created_at);
        let written = sqlx::query!(
            r#"INSERT INTO movie_history (movie_id, event, detail, created_at)
                   SELECT ?1, ?2, ?3, ?4
                    WHERE (?5 IS NULL OR EXISTS (SELECT 1 FROM grab_history
                                                  WHERE id = ?5 AND movie_id = ?1))
                      AND NOT COALESCE((SELECT h.event = ?2 AND h.detail IS ?3
                                          FROM movie_history h
                                         WHERE h.movie_id = ?1
                                         ORDER BY h.created_at DESC, h.id DESC
                                         LIMIT 1), 0)"#,
            movie_id,
            failed,
            detail,
            created_at,
            grab_id,
        )
        .execute(self.pool.write())
        .await?;
        Ok(written.rows_affected() != 0)
    }

    fn stored_detail(history: &NewMovieHistory) -> Option<String> {
        match history.event {
            MovieHistoryKind::Failed => history
                .detail
                .as_deref()
                .map(redact::sanitize_failure_reason),
            _ => history.detail.clone(),
        }
    }

    /// List `movie_id`'s history, newest first then by id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_movie(&self, movie_id: i64) -> Result<Vec<MovieHistory>, StorageError> {
        let rows = sqlx::query_as!(
            MovieHistoryRow,
            r#"SELECT
                   id AS "id!: i64",
                   movie_id AS "movie_id!: i64",
                   event,
                   detail AS "detail?: String",
                   created_at AS "created_at!: i64"
               FROM movie_history
               WHERE movie_id = ?1
               ORDER BY created_at DESC, id DESC"#,
            movie_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The movie's consecutive import/grab failures: the `Failed` rows recorded
    /// after its newest `Imported` or `Upgraded` row (all of them when it has
    /// neither), with the newest failure's time; [`ConsecutiveFailures::none`]
    /// when there is none.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a timestamp decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn consecutive_failures(
        &self,
        movie_id: i64,
    ) -> Result<ConsecutiveFailures, StorageError> {
        let failed = MovieHistoryKind::Failed.as_str();
        let [imported, upgraded] = MOVIE_STREAK_ENDS.map(MovieHistoryKind::as_str);
        let floor = i64::MIN;
        let row = sqlx::query!(
            r#"SELECT
                   COUNT(*) AS "count!: u32",
                   MAX(created_at) AS "last_failed_at?: i64"
               FROM movie_history
               WHERE movie_id = ?1
                 AND event = ?2
                 AND created_at > COALESCE(
                     (SELECT MAX(created_at) FROM movie_history
                      WHERE movie_id = ?1 AND event IN (?3, ?5)),
                     ?4)"#,
            movie_id,
            failed,
            imported,
            floor,
            upgraded,
        )
        .fetch_one(self.pool.read())
        .await?;
        ConsecutiveFailures::from_stored(row.count, row.last_failed_at)
    }

    fn decode_row(row: MovieHistoryRow) -> Result<MovieHistory, StorageError> {
        let event = MovieHistoryKind::parse(&row.event).ok_or_else(|| {
            StorageError::MalformedData(format!("unknown movie_history event {:?}", row.event))
        })?;
        Ok(MovieHistory {
            id: row.id,
            movie_id: row.movie_id,
            event,
            detail: row.detail,
            created_at: unix_to_datetime(row.created_at, "created_at")?,
        })
    }
}

/// [`MovieHistoryRepo::insert`] on a caller-supplied executor — the same
/// `detail` handling and the same stored row — so a unit of work in a sibling
/// repo can record history inside its own transaction.
///
/// # Errors
/// As [`MovieHistoryRepo::insert`].
pub(super) async fn insert_with<'executor, E>(
    executor: E,
    history: &NewMovieHistory,
) -> Result<MovieHistory, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let event = history.event.as_str();
    let detail = MovieHistoryRepo::stored_detail(history);
    let created_at = datetime_to_unix(history.created_at);
    let row = sqlx::query_as!(
        MovieHistoryRow,
        r#"INSERT INTO movie_history (movie_id, event, detail, created_at)
               VALUES (?1, ?2, ?3, ?4)
               RETURNING
                   id AS "id!: i64",
                   movie_id AS "movie_id!: i64",
                   event,
                   detail AS "detail?: String",
                   created_at AS "created_at!: i64""#,
        history.movie_id,
        event,
        detail,
        created_at,
    )
    .fetch_one(executor)
    .await?;
    MovieHistoryRepo::decode_row(row)
}

#[cfg(test)]
mod test;
