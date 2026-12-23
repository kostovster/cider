//! The item grabs covering one track: whether one is open, how often one failed
//! since the track last imported a file, and which releases failed lately.

use cider_core::{FailureReason, GrabStatus};

use super::GrabHistoryRepo;
use crate::error::StorageError;
use crate::repo::blocklist::TEMPORARY_BLOCKLIST_SECS;
use crate::repo::failure_backoff::{ConsecutiveFailures, StoredStreak, TRACK_STREAK_END};

// The item grabs `g` of track `?1` that speak against their copy: `?2` is the
// failed status, `?3` the reason of a download imported for another title,
// whose copy of the track nobody tried.
macro_rules! failed_item_grabs {
    () => {
        "grab_tracks c JOIN grab_history g ON g.id = c.grab_id
          WHERE c.track_id = ?1 AND g.status = ?2 AND g.finished_at IS NOT NULL
            AND g.failure_reason IS NOT ?3"
    };
}

const ITEM_FAILURES: &str = concat!(
    "WITH floor AS MATERIALIZED (
         SELECT MAX(created_at) AS at FROM track_history WHERE track_id = ?1 AND kind = ?4
     )
     SELECT COUNT(DISTINCT g.finished_at) AS streak, MAX(g.finished_at) AS streak_last
       FROM floor f JOIN ",
    failed_item_grabs!(),
    " AND (f.at IS NULL OR f.at < g.finished_at)"
);

const FAILED_ITEM_RELEASES: &str = concat!(
    "SELECT DISTINCT g.release_id FROM ",
    failed_item_grabs!(),
    " AND g.finished_at > ?4 ORDER BY g.release_id"
);

impl<'a> GrabHistoryRepo<'a> {
    /// Whether an open item grab covers track `track_id`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn has_open_item_grab(&self, track_id: i64) -> Result<bool, StorageError> {
        let present: i64 = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM grab_tracks c JOIN grab_history g ON g.id = c.grab_id
                  WHERE c.track_id = ?1 AND g.status = ?2)",
        )
        .bind(track_id)
        .bind(GrabStatus::Grabbed.as_str())
        .fetch_one(self.pool.read())
        .await?;
        Ok(present != 0)
    }

    /// Track `track_id`'s consecutive item-grab failures since it last
    /// imported a file: the distinct times an item grab covering it ended
    /// failed, and the newest of them. A grab ended with no end time counts
    /// none, nor does one whose download was imported for another title.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn item_failures(&self, track_id: i64) -> Result<ConsecutiveFailures, StorageError> {
        let streak = sqlx::query_as::<_, StoredStreak>(ITEM_FAILURES)
            .bind(track_id)
            .bind(GrabStatus::Failed.as_str())
            .bind(FailureReason::ImportedForAnother.to_string())
            .bind(TRACK_STREAK_END.as_str())
            .fetch_one(self.pool.read())
            .await?;
        ConsecutiveFailures::from_stored(streak.count, streak.last_failed_at)
    }

    /// The release ids of the item grabs covering track `track_id` that ended
    /// failed in the 14 days before `now` (Unix seconds), but one whose download
    /// was imported for another title.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn failed_item_releases(
        &self,
        track_id: i64,
        now: i64,
    ) -> Result<Vec<String>, StorageError> {
        sqlx::query_scalar(FAILED_ITEM_RELEASES)
            .bind(track_id)
            .bind(GrabStatus::Failed.as_str())
            .bind(FailureReason::ImportedForAnother.to_string())
            .bind(now.strict_sub(TEMPORARY_BLOCKLIST_SECS))
            .fetch_all(self.pool.read())
            .await
            .map_err(StorageError::from)
    }
}
