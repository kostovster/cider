//! What each request put on monitoring (`request_monitoring`): one row per movie,
//! season or episode, with the newest switch to on it had then, none for one that
//! arrived monitored. The request's until somebody switches it on again.

use std::collections::HashSet;

use sqlx::SqliteConnection;

use crate::error::StorageError;
use crate::repo::convert;

// A checked query whose `switched_on(kind, table, column)` reads the newest
// switch to on of the item `table.column` names.
macro_rules! checked {
    (@splice [$($done:tt)*] switched_on($kind:tt, $table:tt, $column:tt) $($rest:tt)*) => {
        checked!(@splice [$($done)*
            "(SELECT max(event.id) FROM activity_event event
               WHERE event.subject_kind = '" + $kind + "'
                 AND event.subject_id = " + $table + "." + $column + "
                 AND event.kind = 'remonitored')"
        ] $($rest)*)
    };
    (@splice [$($done:tt)*] $next:tt $($rest:tt)*) => {
        checked!(@splice [$($done)* $next] $($rest)*)
    };
    (@splice [$($done:tt)*]) => {
        sqlx::query!($($done)*)
    };
    ($($body:tt)*) => {
        checked!(@splice [] $($body)*)
    };
}

macro_rules! record {
    ($kind:tt, $table:tt, $column:tt; $request_id:ident, $ids:ident, $since:ident) => {
        checked!(
            "INSERT INTO request_monitoring (request_id, "
                + $column
                + ", switched_on_event_id)
             SELECT ?1, asked.id, asked.switched_on
               FROM (SELECT id, "
                + switched_on($kind, $table, "id")
                + " AS switched_on
                       FROM "
                + $table
                + "
                      WHERE id IN (SELECT value FROM json_each(?2))) asked
              WHERE ?3 < asked.switched_on
                 OR EXISTS (SELECT 1 FROM request_monitoring other
                              JOIN requests ON requests.id = other.request_id
                             WHERE other."
                + $column
                + " = asked.id
                               AND requests.status = 'approved'
                               AND other.switched_on_event_id IS asked.switched_on)",
            $request_id,
            $ids,
            $since,
        )
    };
}

macro_rules! switch_off {
    ($kind:tt, $table:tt, $column:tt; $request_id:ident, $ids:ident) => {
        checked!(
            "UPDATE "
                + $table
                + " SET monitored = 0
              WHERE monitored = 1 AND id IN (SELECT value FROM json_each(?2))
                AND EXISTS (SELECT 1 FROM request_monitoring own
                             WHERE own.request_id = ?1 AND own."
                + $column
                + " = "
                + $table
                + ".id
                               AND own.switched_on_event_id IS "
                + switched_on($kind, $table, "id")
                + ")",
            $request_id,
            $ids,
        )
    };
}

/// What a request can put on.
#[derive(Debug, Clone, Copy)]
pub(super) enum Subject {
    Movie,
    Season,
    Episode,
}

impl Subject {
    /// Record those of `ids` switched on since event `since` as `request_id`'s,
    /// and those another approved request put on and nobody switched since.
    ///
    /// # Errors
    /// [`StorageError::Json`] or [`StorageError::Query`] on a failed write.
    pub async fn record(
        self,
        conn: &mut SqliteConnection,
        request_id: i64,
        ids: &[i64],
        since: i64,
    ) -> Result<(), StorageError> {
        let ids = serde_json::to_string(ids)?;
        match self {
            Self::Movie => {
                record!("movie", "movies", "movie_id"; request_id, ids, since)
                    .execute(conn)
                    .await
            }
            Self::Season => {
                record!("season", "seasons", "season_id"; request_id, ids, since)
                    .execute(conn)
                    .await
            }
            Self::Episode => {
                record!("episode", "episodes", "episode_id"; request_id, ids, since)
                    .execute(conn)
                    .await
            }
        }
        .map(|_done| ())
        .map_err(StorageError::from)
    }

    /// Switch off those of `ids` that are still `request_id`'s.
    ///
    /// # Errors
    /// [`StorageError::Json`] or [`StorageError::Query`] on a failed write.
    pub async fn switch_off(
        self,
        conn: &mut SqliteConnection,
        request_id: i64,
        ids: &[i64],
    ) -> Result<(), StorageError> {
        let ids = serde_json::to_string(ids)?;
        match self {
            Self::Movie => {
                switch_off!("movie", "movies", "movie_id"; request_id, ids)
                    .execute(conn)
                    .await
            }
            Self::Season => {
                switch_off!("season", "seasons", "season_id"; request_id, ids)
                    .execute(conn)
                    .await
            }
            Self::Episode => {
                switch_off!("episode", "episodes", "episode_id"; request_id, ids)
                    .execute(conn)
                    .await
            }
        }
        .map(|_done| ())
        .map_err(StorageError::from)
    }
}

/// The numbers of the seasons request `request_id` put on or put an episode of
/// on, one it never asked for included: New seasons brings those.
///
/// # Errors
/// [`StorageError::Query`] on a query failure, or
/// [`StorageError::MalformedData`] on a number out of range.
pub async fn seasons_brought(
    conn: &mut SqliteConnection,
    request_id: i64,
) -> Result<HashSet<u16>, StorageError> {
    sqlx::query_scalar!(
        r#"SELECT DISTINCT seasons.number AS "number!: i64"
             FROM request_monitoring own
             LEFT JOIN episodes ON episodes.id = own.episode_id
             JOIN seasons ON seasons.id = COALESCE(own.season_id, episodes.season_id)
            WHERE own.request_id = ?1"#,
        request_id,
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|number| convert::i64_to_u16(number, "number"))
    .collect()
}

/// The newest event, to tell the switches made after it.
///
/// # Errors
/// [`StorageError::Query`] on a query failure.
pub async fn newest_event(conn: &mut SqliteConnection) -> Result<i64, StorageError> {
    sqlx::query_scalar!(r#"SELECT COALESCE(max(id), 0) AS "newest!: i64" FROM activity_event"#)
        .fetch_one(conn)
        .await
        .map_err(StorageError::from)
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
    let seasons = serde_json::to_string(seasons)?;
    let episodes = serde_json::to_string(episodes)?;
    // A season comes on by New seasons, so it is every request's that turned it on.
    checked!(
        "INSERT OR REPLACE INTO request_monitoring (request_id, season_id, switched_on_event_id)
         SELECT requests.id, gained.id, gained.switched_on
           FROM (SELECT id, "
            + switched_on("season", "seasons", "id")
            + " AS switched_on
                   FROM seasons WHERE series_id = ?1 AND monitored = 1) gained
           JOIN requests ON requests.status = 'approved' AND requests.target_kind = 'series'
            AND requests.target_tvdb_id = (SELECT tvdb_id FROM series WHERE id = ?1)
            AND requests.turned_on_new_seasons = 1
          WHERE gained.id IN (SELECT value FROM json_each(?2)) OR ?3 < gained.switched_on",
        series_id,
        seasons,
        since,
    )
    .execute(&mut *conn)
    .await?;
    // A new episode comes on by its season, so it is whose the season is; a listed
    // one by New seasons.
    checked!(
        "INSERT OR REPLACE INTO request_monitoring (request_id, episode_id, switched_on_event_id)
         SELECT requests.id, gained.id, gained.switched_on
           FROM (SELECT id, season_id, "
            + switched_on("episode", "episodes", "id")
            + " AS switched_on
                   FROM episodes WHERE series_id = ?1 AND monitored = 1) gained
           JOIN requests ON requests.status = 'approved' AND requests.target_kind = 'series'
            AND requests.target_tvdb_id = (SELECT tvdb_id FROM series WHERE id = ?1)
          WHERE (gained.id IN (SELECT value FROM json_each(?2))
                 AND EXISTS (SELECT 1 FROM request_monitoring season
                              WHERE season.request_id = requests.id
                                AND season.season_id = gained.season_id
                                AND season.switched_on_event_id IS "
            + switched_on("season", "gained", "season_id")
            + "))
             OR (?3 < gained.switched_on AND requests.turned_on_new_seasons = 1)",
        series_id,
        episodes,
        since,
    )
    .execute(conn)
    .await
    .map(|_done| ())
    .map_err(StorageError::from)
}
