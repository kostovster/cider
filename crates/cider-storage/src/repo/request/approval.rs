//! What an approval switches on, recorded in the transaction that decides it.

use cider_core::{Request, RequestTarget};
use sqlx::SqliteConnection;

use crate::error::StorageError;
use crate::repo::{movie, season};

/// The library title an approved request resolved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApprovedTitle {
    /// Its library row.
    pub id: i64,
    /// Whether the approval added that row.
    pub added: bool,
}

// One row per movie, season or episode ?3 lists, with the event of the switch
// made since event ?2. One that was on already takes the event of another
// approved request that switched it on, so the last of them taken back switches
// it off.
macro_rules! record_monitoring_sql {
    ($column:literal, $kind:literal, $table:literal) => {
        concat!(
            "INSERT INTO request_monitoring (request_id, ",
            $column,
            ", switched_on_event_id)
             SELECT ?1, asked.id, COALESCE(
                    (SELECT max(event.id) FROM activity_event event
                      WHERE event.subject_kind = '",
            $kind,
            "' AND event.subject_id = asked.id
                        AND event.kind = 'remonitored' AND event.id > ?2),
                    (SELECT max(other.switched_on_event_id) FROM request_monitoring other
                       JOIN requests ON requests.id = other.request_id
                      WHERE other.",
            $column,
            " = asked.id AND requests.status = 'approved'))
               FROM ",
            $table,
            " asked
              WHERE asked.id IN (SELECT value FROM json_each(?3))"
        )
    };
}

const RECORD_MOVIE: &str = record_monitoring_sql!("movie_id", "movie", "movies");
const RECORD_SEASONS: &str = record_monitoring_sql!("season_id", "season", "seasons");
const RECORD_EPISODES: &str = record_monitoring_sql!("episode_id", "episode", "episodes");

/// Switch on what `request` asks for in `title`, and record what this switched
/// on and whether it added the title. The request must still be pending.
///
/// # Errors
/// [`StorageError::Json`] / [`StorageError::Query`] on a failed write.
pub(super) async fn switch_on(
    conn: &mut SqliteConnection,
    request: &Request,
    title: ApprovedTitle,
) -> Result<(), StorageError> {
    let newest_event: i64 = sqlx::query_scalar("SELECT COALESCE(max(id), 0) FROM activity_event")
        .fetch_one(&mut *conn)
        .await?;
    match request.target {
        RequestTarget::Movie { .. } => {
            movie::monitor_fileless(&mut *conn, title.id).await?;
            record(conn, RECORD_MOVIE, request.id, newest_event, &[title.id]).await?;
        }
        RequestTarget::Series { .. } => {
            if request.partial.is_none() {
                follow_new_seasons(conn, request, title.id).await?;
            }
            let seasons = super::season_ids(conn, title.id, |number| {
                cider_core::asks_for_season(request.partial.as_ref(), number)
            })
            .await?;
            season::set_monitored_with_episodes(conn, &seasons, true).await?;
            let episodes = episode_ids(conn, &seasons).await?;
            record(conn, RECORD_SEASONS, request.id, newest_event, &seasons).await?;
            record(conn, RECORD_EPISODES, request.id, newest_event, &episodes).await?;
        }
    }
    if title.added {
        record_added(conn, request, title.id).await?;
    }
    Ok(())
}

async fn episode_ids(
    conn: &mut SqliteConnection,
    seasons: &[i64],
) -> Result<Vec<i64>, StorageError> {
    let seasons = serde_json::to_string(seasons)?;
    sqlx::query_scalar!(
        r#"SELECT id AS "id!: i64" FROM episodes
            WHERE season_id IN (SELECT value FROM json_each(?1))"#,
        seasons,
    )
    .fetch_all(conn)
    .await
    .map_err(StorageError::from)
}

async fn record(
    conn: &mut SqliteConnection,
    sql: &'static str,
    request_id: i64,
    newest_event: i64,
    ids: &[i64],
) -> Result<(), StorageError> {
    sqlx::query(sql)
        .bind(request_id)
        .bind(newest_event)
        .bind(serde_json::to_string(ids)?)
        .execute(conn)
        .await?;
    Ok(())
}

// The request also counts as the one that switched it on where another approved
// request of the series did.
async fn follow_new_seasons(
    conn: &mut SqliteConnection,
    request: &Request,
    series_id: i64,
) -> Result<(), StorageError> {
    let turned_on = sqlx::query!(
        "UPDATE series SET monitors_new_seasons = 1 WHERE id = ?1 AND monitors_new_seasons = 0",
        series_id,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected()
        == 1;
    sqlx::query!(
        "UPDATE requests SET turned_on_new_seasons = 1
          WHERE id = ?1
            AND (?2 OR EXISTS (SELECT 1 FROM requests other
                                WHERE other.id <> ?1 AND other.status = 'approved'
                                  AND other.target_kind = requests.target_kind
                                  AND other.target_tvdb_id = requests.target_tvdb_id
                                  AND other.turned_on_new_seasons = 1))",
        request.id,
        turned_on,
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

// Read back from its table, so a title deleted since the add is not named.
async fn record_added(
    conn: &mut SqliteConnection,
    request: &Request,
    title_id: i64,
) -> Result<(), StorageError> {
    match request.target {
        RequestTarget::Movie { .. } => {
            sqlx::query!(
                "UPDATE requests SET added_movie_id = (SELECT id FROM movies WHERE id = ?2)
                  WHERE id = ?1",
                request.id,
                title_id,
            )
            .execute(conn)
            .await?;
        }
        RequestTarget::Series { .. } => {
            sqlx::query!(
                "UPDATE requests SET added_series_id = (SELECT id FROM series WHERE id = ?2)
                  WHERE id = ?1",
                request.id,
                title_id,
            )
            .execute(conn)
            .await?;
        }
    }
    Ok(())
}
