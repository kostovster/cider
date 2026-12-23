//! What an approval switches on, recorded in the transaction that decides it.

use cider_core::{Request, RequestStatus, RequestTarget};
use sqlx::SqliteConnection;

use super::monitoring::{self, Subject};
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

/// Switch on what the pending `request` asks for in `title`, and record what
/// this switched on and whether it added the title.
///
/// # Errors
/// [`StorageError::Json`] / [`StorageError::Query`] on a failed write.
pub(super) async fn switch_on(
    conn: &mut SqliteConnection,
    request: &Request,
    title: ApprovedTitle,
) -> Result<(), StorageError> {
    debug_assert!(
        matches!(request.status, RequestStatus::Pending),
        "invariant: only a pending request is approved"
    );
    let since = monitoring::newest_event(conn).await?;
    match request.target {
        RequestTarget::Movie { .. } => {
            movie::monitor_fileless(&mut *conn, title.id).await?;
            Subject::Movie
                .record(conn, request.id, &[title.id], since)
                .await?;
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
            let episodes = super::episode_ids(conn, &seasons).await?;
            Subject::Season
                .record(conn, request.id, &seasons, since)
                .await?;
            Subject::Episode
                .record(conn, request.id, &episodes, since)
                .await?;
        }
    }
    if title.added {
        record_added(conn, request, title.id).await?;
    }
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
