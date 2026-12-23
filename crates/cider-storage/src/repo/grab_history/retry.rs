//! The search at once a dead Usenet post asks for: how many were taken for the
//! titles a grab covers, and which items are still owed one.

use std::collections::HashSet;

use cider_core::{EpisodeHistoryKind, GrabStatus, GrabTargetKind, RETRY_WINDOW, RetryAtOnce};
use jiff::Timestamp;
use sqlx::QueryBuilder;

use super::{GrabHistoryRepo, GrabRecord};
use crate::error::StorageError;
use crate::repo::convert::{unix_to_datetime, unix_to_datetime_opt};
use crate::repo::grab_target::TitleColumns;

const TITLE_RETRIES: &str = "SELECT CASE
         WHEN EXISTS (SELECT 1 FROM grab_tracks c WHERE c.grab_id = ?1) THEN NULL
         ELSE COUNT(*) END
       FROM grab_history
      WHERE (movie_id = ?2 OR album_id = ?3)
        AND retry_at_once = 1 AND status = ?4 AND finished_at > ?5";

const EPISODE_RETRIES: &str = "SELECT MAX(taken) FROM (
         SELECT COUNT(DISTINCT g.id) AS taken
           FROM episode_history covered
           LEFT JOIN episode_history h
             ON h.episode_id = covered.episode_id AND h.kind = ?2
           LEFT JOIN grab_history g
             ON g.id = h.grab_id
            AND g.retry_at_once = 1 AND g.status = ?3 AND g.finished_at > ?4
          WHERE covered.grab_id = ?1 AND covered.kind = ?2
          GROUP BY covered.episode_id)";

/// A movie, series or artist by row id: the titles the automatic search visits,
/// each holding the items it searches for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryScope {
    Movie(i64),
    Series(i64),
    Artist(i64),
}

impl<'a> GrabHistoryRepo<'a> {
    /// How many searches at once were asked for within [`RETRY_WINDOW`] of `now`
    /// for the title `grab` covers, the episode with the most for a series
    /// grab. `None` when it covers none: a grab made for no title, a series
    /// grab that recorded no episode, or an item grab.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure or on a count past
    /// `u32`.
    pub async fn retries_taken(
        &self,
        grab: &GrabRecord,
        now: Timestamp,
    ) -> Result<Option<u32>, StorageError> {
        let Some(target) = grab.media_target else {
            return Ok(None);
        };
        let failed = GrabStatus::Failed.as_str();
        let since = now.as_second().strict_sub(RETRY_WINDOW.as_secs());
        let taken: Option<i64> = match target.kind {
            GrabTargetKind::Series => sqlx::query_scalar(EPISODE_RETRIES)
                .bind(grab.id)
                .bind(EpisodeHistoryKind::Grabbed.as_str())
                .bind(failed)
                .bind(since),
            GrabTargetKind::Movie | GrabTargetKind::Album => {
                let title = TitleColumns::of(Some(target));
                sqlx::query_scalar(TITLE_RETRIES)
                    .bind(grab.id)
                    .bind(title.movie)
                    .bind(title.album)
                    .bind(failed)
                    .bind(since)
            }
        }
        .fetch_one(self.pool.read())
        .await?;
        taken
            .map(|taken| u32::try_from(taken).map_err(StorageError::decode))
            .transpose()
    }

    /// The items of `scope` owed a search at once as of `now`, by id: the
    /// movie itself, episodes of the series, or albums of the artist.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn retries_owed(
        &self,
        scope: RetryScope,
        now: Timestamp,
    ) -> Result<HashSet<i64>, StorageError> {
        let mut query = QueryBuilder::new(
            "SELECT item.id, item.last_search_at, MAX(g.finished_at) FROM grab_history g ",
        );
        match scope {
            RetryScope::Movie(id) => query
                .push("JOIN movies item ON item.id = g.movie_id WHERE g.movie_id = ")
                .push_bind(id),
            // `CROSS JOIN` keeps the few grabs outermost: no index leads from a
            // grab to its history rows.
            RetryScope::Series(id) => query
                .push("CROSS JOIN episode_history h ON h.grab_id = g.id AND h.kind = ")
                .push_bind(EpisodeHistoryKind::Grabbed.as_str())
                .push(" JOIN episodes item ON item.id = h.episode_id WHERE g.series_id = ")
                .push_bind(id),
            RetryScope::Artist(id) => query
                .push("JOIN albums item ON item.id = g.album_id WHERE item.artist_id = ")
                .push_bind(id),
        };
        query
            .push(" AND g.retry_at_once = 1 AND g.status = ")
            .push_bind(GrabStatus::Failed.as_str())
            .push(" GROUP BY item.id");
        let asked: Vec<(i64, Option<i64>, i64)> =
            query.build_query_as().fetch_all(self.pool.read()).await?;
        let mut owed = HashSet::new();
        for (item, last_search_at, asked_at) in asked {
            let retry = RetryAtOnce {
                asked_at: unix_to_datetime(asked_at, "grab_history.finished_at")?,
                last_search_at: unix_to_datetime_opt(last_search_at, "last_search_at")?,
            };
            if retry.is_owed(now) {
                owed.insert(item);
            }
        }
        Ok(owed)
    }
}

#[cfg(test)]
mod test;
