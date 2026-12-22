//! What each request put on monitoring (`request_monitoring`): one row per movie,
//! season or episode, with the newest switch to on it had then, none for one that
//! arrived monitored. The request's until somebody switches it on again.

use sqlx::SqliteConnection;

use crate::error::StorageError;

macro_rules! switched_on {
    ($kind:literal, $table:literal, $column:literal) => {
        concat!(
            "(SELECT max(event.id) FROM activity_event event
               WHERE event.subject_kind = '",
            $kind,
            "' AND event.subject_id = ",
            $table,
            ".",
            $column,
            " AND event.kind = 'remonitored')"
        )
    };
}

/// The statements over the titles, seasons or episodes a request can put on.
pub(super) struct Subjects {
    record: &'static str,
    switch_off: &'static str,
}

macro_rules! subjects {
    ($kind:literal, $table:literal, $column:literal) => {
        Subjects {
            record: concat!(
                "INSERT INTO request_monitoring (request_id, ",
                $column,
                ", switched_on_event_id)
                 SELECT ?1, asked.id, asked.switched_on
                   FROM (SELECT id, ",
                switched_on!($kind, $table, "id"),
                " AS switched_on
                           FROM ",
                $table,
                " WHERE id IN (SELECT value FROM json_each(?2))) asked
                  WHERE ?3 < asked.switched_on
                     OR EXISTS (SELECT 1 FROM request_monitoring other
                                  JOIN requests ON requests.id = other.request_id
                                 WHERE other.",
                $column,
                " = asked.id AND requests.status = 'approved'
                                   AND other.switched_on_event_id IS asked.switched_on)"
            ),
            switch_off: concat!(
                "UPDATE ",
                $table,
                " SET monitored = 0
                  WHERE monitored = 1 AND id IN (SELECT value FROM json_each(?2))
                    AND EXISTS (SELECT 1 FROM request_monitoring own
                                 WHERE own.request_id = ?1 AND own.",
                $column,
                " = ",
                $table,
                ".id AND own.switched_on_event_id IS ",
                switched_on!($kind, $table, "id"),
                ")"
            ),
        }
    };
}

pub(super) const MOVIES: Subjects = subjects!("movie", "movies", "movie_id");
pub(super) const SEASONS: Subjects = subjects!("season", "seasons", "season_id");
pub(super) const EPISODES: Subjects = subjects!("episode", "episodes", "episode_id");

// A season comes on by New seasons, so it is every request's that turned it on.
const GAINED_SEASONS: &str = concat!(
    "INSERT OR REPLACE INTO request_monitoring (request_id, season_id, switched_on_event_id)
     SELECT requests.id, gained.id, gained.switched_on
       FROM (SELECT id, ",
    switched_on!("season", "seasons", "id"),
    " AS switched_on FROM seasons WHERE series_id = ?1 AND monitored = 1) gained
       JOIN requests ON requests.status = 'approved' AND requests.target_kind = 'series'
        AND requests.target_tvdb_id = (SELECT tvdb_id FROM series WHERE id = ?1)
        AND requests.turned_on_new_seasons = 1
      WHERE gained.id IN (SELECT value FROM json_each(?2)) OR ?3 < gained.switched_on"
);

// A new episode comes on by its season, so it is whose the season is; a listed one
// by New seasons.
const GAINED_EPISODES: &str = concat!(
    "INSERT OR REPLACE INTO request_monitoring (request_id, episode_id, switched_on_event_id)
     SELECT requests.id, gained.id, gained.switched_on
       FROM (SELECT id, season_id, ",
    switched_on!("episode", "episodes", "id"),
    " AS switched_on FROM episodes WHERE series_id = ?1 AND monitored = 1) gained
       JOIN requests ON requests.status = 'approved' AND requests.target_kind = 'series'
        AND requests.target_tvdb_id = (SELECT tvdb_id FROM series WHERE id = ?1)
      WHERE (gained.id IN (SELECT value FROM json_each(?2))
             AND EXISTS (SELECT 1 FROM request_monitoring season
                          WHERE season.request_id = requests.id
                            AND season.season_id = gained.season_id
                            AND season.switched_on_event_id IS ",
    switched_on!("season", "gained", "season_id"),
    "))
         OR (?3 < gained.switched_on AND requests.turned_on_new_seasons = 1)"
);

/// The newest event, to tell the switches made after it.
///
/// # Errors
/// [`StorageError::Query`] on a query failure.
pub async fn newest_event(conn: &mut SqliteConnection) -> Result<i64, StorageError> {
    sqlx::query_scalar("SELECT COALESCE(max(id), 0) FROM activity_event")
        .fetch_one(conn)
        .await
        .map_err(StorageError::from)
}

impl Subjects {
    /// Record those of `ids` switched on since event `since` as `request_id`'s,
    /// and those another approved request put on and nobody switched since.
    ///
    /// # Errors
    /// [`StorageError::Json`] or [`StorageError::Query`] on a failed write.
    pub async fn record(
        &self,
        conn: &mut SqliteConnection,
        request_id: i64,
        ids: &[i64],
        since: i64,
    ) -> Result<(), StorageError> {
        sqlx::query(self.record)
            .bind(request_id)
            .bind(serde_json::to_string(ids)?)
            .bind(since)
            .execute(conn)
            .await?;
        Ok(())
    }

    /// Switch off those of `ids` that are still `request_id`'s.
    ///
    /// # Errors
    /// [`StorageError::Json`] or [`StorageError::Query`] on a failed write.
    pub async fn switch_off(
        &self,
        conn: &mut SqliteConnection,
        request_id: i64,
        ids: &[i64],
    ) -> Result<(), StorageError> {
        sqlx::query(self.switch_off)
            .bind(request_id)
            .bind(serde_json::to_string(ids)?)
            .execute(conn)
            .await?;
        Ok(())
    }
}

/// Record what series `series_id` gained as the requests' that brought it: the
/// monitored ones of `seasons` and `episodes`, just inserted, and those switched
/// on since event `since`.
///
/// # Errors
/// [`StorageError::Json`] or [`StorageError::Query`] on a failed write.
pub async fn record_gained(
    conn: &mut SqliteConnection,
    series_id: i64,
    seasons: &[i64],
    episodes: &[i64],
    since: i64,
) -> Result<(), StorageError> {
    for (sql, inserted) in [(GAINED_SEASONS, seasons), (GAINED_EPISODES, episodes)] {
        sqlx::query(sql)
            .bind(series_id)
            .bind(serde_json::to_string(inserted)?)
            .bind(since)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}
