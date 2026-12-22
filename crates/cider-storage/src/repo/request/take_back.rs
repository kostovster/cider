//! Taking an approved request back: what its approval switched on goes off, and
//! the title it added goes with it.

use cider_core::{
    EpisodeHistoryKind, GrabStatus, MovieHistoryKind, Request, RequestStatus, RequestTarget,
    SeasonPartial,
};
use sqlx::SqliteConnection;

use crate::error::StorageError;
use crate::repo::convert;
use crate::repo::title_delete::{LeftDownload, RetiredGrab};
use crate::repo::{movie, series};

pub(super) const REQUEST_TAKEN_BACK_REASON: &str = "the request it was grabbed for was taken back";

/// How taking a request back ended; every outcome but the first wrote nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakeBack {
    /// The request is gone.
    TakenBack(TakenBack),
    /// No request has the id.
    NotFound,
    /// The request is another user's.
    NotTheRequesters,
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
    pub downloads: Vec<LeftDownload>,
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
    let since = decided_at(request);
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

/// Undo what approving `request` changed in the library. Runs on the caller's
/// transaction, which deletes the request after it.
///
/// # Errors
/// Any [`StorageError`] of a read or write.
pub(super) async fn undo(
    conn: &mut SqliteConnection,
    request: &Request,
) -> Result<TakenBack, StorageError> {
    let Some(title) = title_row(conn, request.target).await? else {
        return Ok(TakenBack::default());
    };
    let others = other_requests(conn, request).await?;
    let retired = match request.target {
        RequestTarget::Movie { .. } => stop_movie(conn, request, title, &others).await?,
        RequestTarget::Series { .. } => stop_series(conn, request, title, &others).await?,
    };
    let mut downloads: Vec<LeftDownload> = retired
        .into_iter()
        .filter_map(RetiredGrab::into_download)
        .collect();
    let change = if !others.active && is_only_this_requests(conn, request, title).await? {
        let retired = match request.target {
            RequestTarget::Movie { .. } => movie::delete_with(conn, title).await?,
            RequestTarget::Series { .. } => series::delete_with(conn, title).await?,
        };
        downloads.extend(retired.into_downloads());
        TitleChange::Removed(title)
    } else {
        TitleChange::Stopped(title)
    };
    Ok(TakenBack {
        title: Some(change),
        downloads,
    })
}

fn decided_at(request: &Request) -> i64 {
    request.decided_at.unwrap_or(request.created_at)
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
    let title = super::encode_target(super::natural_key(request.target));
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

// Off only while the newest switch to on is the approval's own.
async fn stop_movie(
    conn: &mut SqliteConnection,
    request: &Request,
    movie_id: i64,
    others: &OtherRequests,
) -> Result<Vec<RetiredGrab>, StorageError> {
    if !others.approved.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query!(
        "UPDATE movies SET monitored = 0
          WHERE id = ?1 AND monitored = 1
            AND (SELECT switched_on_event_id FROM request_monitoring
                  WHERE movie_id = ?1 AND request_id = ?2)
              = (SELECT max(event.id) FROM activity_event event
                  WHERE event.subject_kind = 'movie' AND event.subject_id = ?1
                    AND event.kind = 'remonitored')",
        movie_id,
        request.id,
    )
    .execute(&mut *conn)
    .await?;
    let failed = GrabStatus::Failed.as_str();
    let grabbed = GrabStatus::Grabbed.as_str();
    let since = decided_at(request);
    sqlx::query_as!(
        RetiredGrab,
        r#"UPDATE grab_history SET status = ?2, failure_reason = ?3
            WHERE movie_id = ?1 AND status = ?4 AND grabbed_at >= ?5 AND picked_by_hand = 0
              AND EXISTS (SELECT 1 FROM movies WHERE id = ?1 AND monitored = 0)
           RETURNING id AS "id!", download_client AS "download_client!", external_id"#,
        movie_id,
        failed,
        REQUEST_TAKEN_BACK_REASON,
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
    let asked = super::season_ids(conn, series_id, |number| {
        cider_core::asks_for_season(request.partial.as_ref(), number)
            && !others.cover_season(number)
    })
    .await?;
    let asked = serde_json::to_string(&asked)?;
    switch_off(conn, request, &asked).await?;
    if request.turned_on_new_seasons && !others.approved.iter().any(Option::is_none) {
        sqlx::query!(
            "UPDATE series SET monitors_new_seasons = 0 WHERE id = ?1",
            series_id,
        )
        .execute(&mut *conn)
        .await?;
    }
    retire_series_grabs(conn, request, series_id, &asked).await
}

// A season or episode the approval found has a row, one listed since has none.
// A found one goes off while the newest switch to on is the approval's own. One
// listed since came on by what the approval switched on, the New seasons switch
// for a season and its season for an episode, unless it was switched on later.
async fn switch_off(
    conn: &mut SqliteConnection,
    request: &Request,
    asked: &str,
) -> Result<(), StorageError> {
    let seasons = sqlx::query_scalar!(
        r#"SELECT season.id AS "id!: i64"
             FROM (SELECT seasons.id, seasons.monitored,
                          (SELECT max(event.id) FROM activity_event event
                            WHERE event.subject_kind = 'season' AND event.subject_id = seasons.id
                              AND event.kind = 'remonitored') AS switched_on
                     FROM seasons) season
             LEFT JOIN request_monitoring found
               ON found.season_id = season.id AND found.request_id = ?1
            WHERE season.id IN (SELECT value FROM json_each(?2)) AND season.monitored = 1
              AND CASE WHEN found.request_id IS NULL THEN ?3 AND season.switched_on IS NULL
                       ELSE found.switched_on_event_id = season.switched_on END"#,
        request.id,
        asked,
        request.turned_on_new_seasons,
    )
    .fetch_all(&mut *conn)
    .await?;
    let seasons = serde_json::to_string(&seasons)?;
    sqlx::query!(
        "UPDATE episodes SET monitored = 0
          WHERE id IN (
              SELECT episode.id
                FROM (SELECT episodes.id, episodes.season_id, episodes.monitored,
                             (SELECT max(event.id) FROM activity_event event
                               WHERE event.subject_kind = 'episode'
                                 AND event.subject_id = episodes.id
                                 AND event.kind = 'remonitored') AS switched_on
                        FROM episodes) episode
                LEFT JOIN request_monitoring found
                  ON found.episode_id = episode.id AND found.request_id = ?1
               WHERE episode.season_id IN (SELECT value FROM json_each(?2))
                 AND episode.monitored = 1
                 AND CASE WHEN found.request_id IS NULL
                          THEN episode.season_id IN (SELECT value FROM json_each(?3))
                               AND episode.switched_on IS NULL
                          ELSE found.switched_on_event_id = episode.switched_on END)",
        request.id,
        asked,
        seasons,
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        "UPDATE seasons SET monitored = 0 WHERE id IN (SELECT value FROM json_each(?1))",
        seasons,
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

// A grab cider made since the decision goes when it covers only episodes of the
// seasons `asked`, one of them switched off and none still wanted. One the
// operator picked stays, and so does one that covers an episode of another
// season or records no episode.
async fn retire_series_grabs(
    conn: &mut SqliteConnection,
    request: &Request,
    series_id: i64,
    asked: &str,
) -> Result<Vec<RetiredGrab>, StorageError> {
    let failed = GrabStatus::Failed.as_str();
    let grabbed = GrabStatus::Grabbed.as_str();
    let since = decided_at(request);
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
        REQUEST_TAKEN_BACK_REASON,
        grabbed,
        since,
        covers,
        asked,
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
