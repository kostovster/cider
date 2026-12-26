//! Taking an approved request back: what its approval switched on goes off, and
//! the title it added goes with it.

use std::collections::BTreeSet;

use cider_core::{
    EpisodeHistoryKind, FailureReason, GrabStatus, MovieHistoryKind, Request, RequestStatus,
    RequestTarget, SeasonPartial,
};
use sqlx::SqliteConnection;

use super::monitoring::{self, Subject};
use crate::error::StorageError;
use crate::repo::convert;
use crate::repo::title_delete::{LeftDownload, LeftDownloads, RetiredGrab};
use crate::repo::{movie, series};

/// How taking a request back ended; every outcome but the first wrote nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakeBack {
    /// The request is gone.
    TakenBack(TakenBack),
    /// The user has no request with the id.
    NotFound,
    /// The request ended before: declined or completed.
    Decided(RequestStatus),
    /// Something it asked for has arrived.
    Arrived,
}

/// What a request taken back changed in the library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TakenBack {
    /// Its title; `None` for a request that was still pending or whose title
    /// had left the library.
    pub title: Option<TitleChange>,
    /// The downloads of the grabs it retired, for the caller to remove.
    pub downloads: LeftDownloads,
}

/// What became of the title of a request taken back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleChange {
    /// The library row with this id is deleted.
    Removed(i64),
    /// The library row with this id stays; what the approval switched on is off.
    Stopped(i64),
}

struct OtherRequests {
    active: bool,
    approved: Vec<Option<SeasonPartial>>,
}

impl OtherRequests {
    fn cover_season(&self, number: u16) -> bool {
        self.approved
            .iter()
            .any(|partial| cider_core::asks_for_season(partial.as_ref(), number))
    }
}

/// Delete `request` and undo what its approval changed in the library, unless it
/// ended before or something it asked for arrived. The caller commits.
///
/// # Errors
/// Any [`StorageError`] of a read or write.
pub(super) async fn end(
    conn: &mut SqliteConnection,
    request: &Request,
) -> Result<TakeBack, StorageError> {
    let outcome = match request.status {
        RequestStatus::Pending => TakeBack::TakenBack(TakenBack::default()),
        RequestStatus::Approved if arrived(conn, request).await? => TakeBack::Arrived,
        RequestStatus::Approved => TakeBack::TakenBack(undo(conn, request).await?),
        ended @ (RequestStatus::Declined | RequestStatus::Completed) => TakeBack::Decided(ended),
    };
    if matches!(outcome, TakeBack::TakenBack(_)) {
        sqlx::query!("DELETE FROM requests WHERE id = ?1", request.id)
            .execute(conn)
            .await?;
    }
    Ok(outcome)
}

/// Whether anything the approved `request` asks for arrived since its decision:
/// an import of a requested episode, or, for a movie, an import or any file.
///
/// # Errors
/// [`StorageError::MalformedData`] on a decode failure, or
/// [`StorageError::Query`] on a query failure.
pub(super) async fn arrived(
    conn: &mut SqliteConnection,
    request: &Request,
) -> Result<bool, StorageError> {
    let since = decided_at(request)?;
    match request.target {
        RequestTarget::Movie { tmdb_id } => {
            let natural = convert::tmdb_to_i64(tmdb_id);
            let imported = MovieHistoryKind::Imported.as_str();
            sqlx::query_scalar!(
                r#"SELECT EXISTS (
                       SELECT 1 FROM movies
                        WHERE tmdb_id = ?1
                          AND (EXISTS (SELECT 1 FROM movie_files
                                        WHERE movie_files.movie_id = movies.id)
                               OR EXISTS (SELECT 1 FROM movie_history history
                                           WHERE history.movie_id = movies.id
                                             AND history.event = ?2
                                             AND history.created_at >= ?3))
                   ) AS "arrived!: bool""#,
                natural,
                imported,
                since,
            )
            .fetch_one(conn)
            .await
            .map_err(StorageError::from)
        }
        RequestTarget::Series { tvdb_id, .. } => {
            let natural = convert::tvdb_to_i64(tvdb_id);
            let imported = EpisodeHistoryKind::Imported.as_str();
            sqlx::query_scalar!(
                r#"SELECT DISTINCT seasons.number AS "number!: i64"
                     FROM episode_history history
                     JOIN episodes ON episodes.id = history.episode_id
                     JOIN seasons ON seasons.id = episodes.season_id
                     JOIN series ON series.id = seasons.series_id
                    WHERE series.tvdb_id = ?1 AND history.kind = ?2
                      AND history.created_at >= ?3"#,
                natural,
                imported,
                since,
            )
            .fetch_all(conn)
            .await?
            .into_iter()
            .map(|number| convert::i64_to_u16(number, "number"))
            .try_fold(false, |arrived, number| {
                Ok(arrived || cider_core::asks_for_season(request.partial.as_ref(), number?))
            })
        }
    }
}

async fn undo(conn: &mut SqliteConnection, request: &Request) -> Result<TakenBack, StorageError> {
    match title_row(conn, request.target).await? {
        Some(title) => undo_on(conn, request, title).await,
        None => Ok(TakenBack::default()),
    }
}

async fn undo_on(
    conn: &mut SqliteConnection,
    request: &Request,
    title: i64,
) -> Result<TakenBack, StorageError> {
    let others = other_requests(conn, request).await?;
    let retired = match request.target {
        RequestTarget::Movie { .. } => stop_movie(conn, request, title, &others).await?,
        RequestTarget::Series { .. } => stop_series(conn, request, title, &others).await?,
    };
    let mut downloads: BTreeSet<LeftDownload> = retired
        .into_iter()
        .filter_map(RetiredGrab::into_download)
        .collect();
    let change = if !others.active && is_only_this_requests(conn, request, title).await? {
        let retired = match request.target {
            RequestTarget::Movie { .. } => movie::delete_with(conn, title).await?,
            RequestTarget::Series { .. } => series::delete_with(conn, title).await?,
        };
        downloads.extend(retired.into_downloads().0);
        TitleChange::Removed(title)
    } else {
        TitleChange::Stopped(title)
    };
    Ok(TakenBack {
        title: Some(change),
        downloads: LeftDownloads(downloads),
    })
}

fn decided_at(request: &Request) -> Result<i64, StorageError> {
    debug_assert!(
        matches!(request.status, RequestStatus::Approved),
        "invariant: only an approved request changed the library"
    );
    request.decided_at.ok_or_else(|| {
        StorageError::MalformedData(format!(
            "requests: approved request {} has no decided_at",
            request.id
        ))
    })
}

async fn title_row(
    conn: &mut SqliteConnection,
    target: RequestTarget,
) -> Result<Option<i64>, StorageError> {
    match target {
        RequestTarget::Movie { tmdb_id } => {
            let natural = convert::tmdb_to_i64(tmdb_id);
            sqlx::query_scalar!(
                r#"SELECT id AS "id!: i64" FROM movies WHERE tmdb_id = ?1"#,
                natural,
            )
            .fetch_optional(conn)
            .await
        }
        RequestTarget::Series { tvdb_id, .. } => {
            let natural = convert::tvdb_to_i64(tvdb_id);
            sqlx::query_scalar!(
                r#"SELECT id AS "id!: i64" FROM series WHERE tvdb_id = ?1"#,
                natural,
            )
            .fetch_optional(conn)
            .await
        }
    }
    .map_err(StorageError::from)
}

async fn other_requests(
    conn: &mut SqliteConnection,
    request: &Request,
) -> Result<OtherRequests, StorageError> {
    let title = super::encode_target(request.target.by_own_id());
    let pending = RequestStatus::Pending.as_str();
    let approved = RequestStatus::Approved.as_str();
    let rows = sqlx::query!(
        r#"SELECT status AS "status!: String", season_partial AS "season_partial?: String"
             FROM requests
            WHERE id <> ?1 AND target_kind = ?2
              AND (?3 IS NULL OR target_tmdb_id = ?3)
              AND (?4 IS NULL OR target_tvdb_id = ?4)
              AND status IN (?5, ?6)"#,
        request.id,
        title.kind,
        title.tmdb_id,
        title.tvdb_id,
        pending,
        approved,
    )
    .fetch_all(conn)
    .await?;
    Ok(OtherRequests {
        active: !rows.is_empty(),
        approved: rows
            .into_iter()
            .filter(|row| row.status == approved)
            .map(|row| super::decode_partial(row.season_partial))
            .collect::<Result<_, _>>()?,
    })
}

async fn stop_movie(
    conn: &mut SqliteConnection,
    request: &Request,
    movie_id: i64,
    others: &OtherRequests,
) -> Result<Vec<RetiredGrab>, StorageError> {
    if others.approved.is_empty() {
        Subject::Movie
            .switch_off(conn, request.id, &[movie_id])
            .await?;
        retire_movie_grabs(conn, request, movie_id).await
    } else {
        Ok(Vec::new())
    }
}

async fn retire_movie_grabs(
    conn: &mut SqliteConnection,
    request: &Request,
    movie_id: i64,
) -> Result<Vec<RetiredGrab>, StorageError> {
    let reason = FailureReason::RequestTakenBack.to_string();
    let failed = GrabStatus::Failed.as_str();
    let grabbed = GrabStatus::Grabbed.as_str();
    let since = decided_at(request)?;
    sqlx::query_as!(
        RetiredGrab,
        r#"UPDATE grab_history SET status = ?2, failure_reason = ?3
            WHERE movie_id = ?1 AND status = ?4 AND grabbed_at >= ?5 AND picked_by_hand = 0
              AND EXISTS (SELECT 1 FROM movies WHERE id = ?1 AND monitored = 0)
           RETURNING id AS "id!", download_client AS "download_client!", external_id"#,
        movie_id,
        failed,
        reason,
        grabbed,
        since,
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(StorageError::from)
}

async fn stop_series(
    conn: &mut SqliteConnection,
    request: &Request,
    series_id: i64,
    others: &OtherRequests,
) -> Result<Vec<RetiredGrab>, StorageError> {
    let brought = monitoring::seasons_brought(conn, request.id).await?;
    let its_own = super::season_ids(conn, series_id, |number| {
        (cider_core::asks_for_season(request.partial.as_ref(), number) || brought.contains(&number))
            && !others.cover_season(number)
    })
    .await?;
    let episodes = super::episode_ids(conn, &its_own).await?;
    Subject::Episode
        .switch_off(conn, request.id, &episodes)
        .await?;
    Subject::Season
        .switch_off(conn, request.id, &its_own)
        .await?;
    if request.turned_on_new_seasons && !others.approved.iter().any(Option::is_none) {
        sqlx::query!(
            "UPDATE series SET monitors_new_seasons = 0 WHERE id = ?1",
            series_id,
        )
        .execute(&mut *conn)
        .await?;
    }
    retire_series_grabs(conn, request, series_id, &serde_json::to_string(&its_own)?).await
}

// A grab cider made since the decision goes when it covers only episodes of the
// seasons `its_own`, one of them switched off and none still wanted. One the
// operator picked stays, and so does one that covers an episode of another
// season or records no episode.
async fn retire_series_grabs(
    conn: &mut SqliteConnection,
    request: &Request,
    series_id: i64,
    its_own: &str,
) -> Result<Vec<RetiredGrab>, StorageError> {
    let reason = FailureReason::RequestTakenBack.to_string();
    let failed = GrabStatus::Failed.as_str();
    let grabbed = GrabStatus::Grabbed.as_str();
    let since = decided_at(request)?;
    let covers = EpisodeHistoryKind::Grabbed.as_str();
    sqlx::query_as!(
        RetiredGrab,
        r#"UPDATE grab_history SET status = ?2, failure_reason = ?3
            WHERE series_id = ?1 AND status = ?4 AND grabbed_at >= ?5 AND picked_by_hand = 0
              AND EXISTS (SELECT 1 FROM episode_history covered
                            JOIN episodes ON episodes.id = covered.episode_id
                           WHERE covered.grab_id = grab_history.id AND covered.kind = ?6
                             AND episodes.monitored = 0)
              AND NOT EXISTS (
                  SELECT 1 FROM episode_history covered
                    JOIN episodes ON episodes.id = covered.episode_id
                   WHERE covered.grab_id = grab_history.id AND covered.kind = ?6
                     AND (episodes.season_id NOT IN (SELECT value FROM json_each(?7))
                          OR (episodes.monitored = 1
                              AND NOT EXISTS (SELECT 1 FROM episode_file_episodes held
                                               WHERE held.episode_id = episodes.id))))
           RETURNING id AS "id!", download_client AS "download_client!", external_id"#,
        series_id,
        failed,
        reason,
        grabbed,
        since,
        covers,
        its_own,
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(StorageError::from)
}

// Whether the approval added the title and nothing of it is anyone else's: no
// file, nothing monitored and no open grab is left.
async fn is_only_this_requests(
    conn: &mut SqliteConnection,
    request: &Request,
    title_id: i64,
) -> Result<bool, StorageError> {
    let grabbed = GrabStatus::Grabbed.as_str();
    match request.target {
        RequestTarget::Movie { .. } => {
            sqlx::query_scalar!(
                r#"SELECT EXISTS (
                       SELECT 1 FROM requests
                         JOIN movies ON movies.id = requests.added_movie_id
                        WHERE requests.id = ?1 AND movies.id = ?2 AND movies.monitored = 0
                          AND NOT EXISTS (SELECT 1 FROM movie_files
                                           WHERE movie_files.movie_id = movies.id)
                          AND NOT EXISTS (SELECT 1 FROM grab_history
                                           WHERE grab_history.movie_id = movies.id
                                             AND grab_history.status = ?3)
                   ) AS "only!: bool""#,
                request.id,
                title_id,
                grabbed,
            )
            .fetch_one(conn)
            .await
        }
        RequestTarget::Series { .. } => {
            sqlx::query_scalar!(
                r#"SELECT EXISTS (
                       SELECT 1 FROM requests
                         JOIN series ON series.id = requests.added_series_id
                        WHERE requests.id = ?1 AND series.id = ?2
                          AND series.monitors_new_seasons = 0
                          AND NOT EXISTS (SELECT 1 FROM seasons
                                           WHERE seasons.series_id = series.id
                                             AND seasons.monitored = 1)
                          AND NOT EXISTS (SELECT 1 FROM episodes
                                           WHERE episodes.series_id = series.id
                                             AND (episodes.monitored = 1
                                                  OR EXISTS (SELECT 1 FROM episode_file_episodes held
                                                              WHERE held.episode_id = episodes.id)))
                          AND NOT EXISTS (SELECT 1 FROM grab_history
                                           WHERE grab_history.series_id = series.id
                                             AND grab_history.status = ?3)
                   ) AS "only!: bool""#,
                request.id,
                title_id,
                grabbed,
            )
            .fetch_one(conn)
            .await
        }
    }
    .map_err(StorageError::from)
}
