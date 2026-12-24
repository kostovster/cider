use tempfile::TempDir;

use crate::pool::Pool;
use crate::repo::RequestRepo;

use super::super::{MIGRATOR, run};
use super::{
    applied_versions, apply_through_version, run_soft_rollback, schema_objects, season_monitoring,
    seed, soft_rollback_through, whole_series_request_pool,
};

fn request_monitoring_version() -> i64 {
    MIGRATOR
        .iter()
        .find(|migration| migration.description == "request approval monitoring")
        .expect("the migration of what an approval changed")
        .version
}

// Two approved requests whose titles are as old as their decisions, a movie
// and a series, and two whose titles were there before.
async fn approved_requests_pool(dir: &TempDir) -> Pool {
    let pool = whole_series_request_pool(dir).await;
    apply_through_version(&pool, request_monitoring_version() - 1).await;
    seed(
        &pool,
        &[
            "UPDATE requests SET decided_at = 100",
            "UPDATE activity_event SET at = 102",
            "UPDATE series SET added_at = 100 WHERE tvdb_id = 81189",
            "UPDATE series SET monitors_new_seasons = 1",
            "UPDATE seasons SET monitored = 1
                  WHERE series_id = (SELECT id FROM series WHERE tvdb_id = 318970)",
            "INSERT INTO movies
                     (tmdb_id, title, genres, monitored, quality_profile_id, root_folder_id, added_at)
                 SELECT ids.tmdb_id, 'A movie', '[]', 1, series.quality_profile_id,
                        series.root_folder_id, ids.added_at
                   FROM series, (SELECT 550 AS tmdb_id, 100 AS added_at UNION ALL SELECT 551, 1) ids
                  WHERE series.tvdb_id = 81189",
            "INSERT INTO requests
                     (request_user_id, target_kind, target_tmdb_id, status, created_at,
                      decided_at, target_title)
                 SELECT request_user_id, 'movie', ids.tmdb_id, 'approved', 1, 100, 'title'
                   FROM requests, (SELECT 550 AS tmdb_id UNION ALL SELECT 551) ids
                  WHERE requests.target_tvdb_id = 81189",
        ],
    )
    .await;
    pool
}

type ApprovalRow = (i64, bool, bool, i64, i64, i64);

// Per request: its external id, whether it added its title and turned New
// seasons on, and how many movies, seasons and episodes it switched on.
async fn approvals(pool: &Pool) -> Vec<ApprovalRow> {
    sqlx::query_as(
        "SELECT coalesce(target_tmdb_id, target_tvdb_id) AS target,
                    coalesce(added_movie_id, added_series_id) IS NOT NULL,
                    turned_on_new_seasons,
                    count(movie_id), count(season_id), count(episode_id)
               FROM requests
               LEFT JOIN request_monitoring
                 ON request_id = requests.id
              GROUP BY requests.id ORDER BY target",
    )
    .fetch_all(pool.read())
    .await
    .expect("the approvals read")
}

// Each request's id, requester, external id, status and decision time.
async fn stored_requests(pool: &Pool) -> Vec<(i64, i64, i64, String, Option<i64>)> {
    sqlx::query_as(
        "SELECT id, request_user_id, coalesce(target_tmdb_id, target_tvdb_id), status,
                    decided_at
               FROM requests ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("the requests read")
}

const APPROVALS_AT_THE_UPGRADE: [ApprovalRow; 5] = [
    (550, true, false, 1, 0, 0),
    (551, false, false, 0, 0, 0),
    (81189, true, true, 0, 1, 1),
    (305_288, false, false, 0, 0, 0),
    (318_970, false, false, 0, 0, 0),
];

#[tokio::test]
async fn an_approved_request_starts_with_the_title_it_added_and_what_it_switched_on() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = approved_requests_pool(&dir).await;
    let (before, _events) = season_monitoring(&pool).await;

    run(&pool).await.expect("the migration applies");

    let (after, _events) = season_monitoring(&pool).await;
    assert_eq!(
        (APPROVALS_AT_THE_UPGRADE.to_vec(), before),
        (approvals(&pool).await, after),
        "a title older than the decision was there before, a season monitored before the \
             decision is not the request's, and no flag changes",
    );
    pool.close().await;
}

// Off and on again long after the decision: a movie and a season that arrived
// monitored, and one the approval had switched on.
#[tokio::test]
async fn what_the_operator_switched_on_before_the_upgrade_is_no_approvals() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = approved_requests_pool(&dir).await;
    seed(
        &pool,
        &[
            "UPDATE movies SET monitored = 0 WHERE tmdb_id = 550",
            "UPDATE movies SET monitored = 1 WHERE tmdb_id = 550",
            "UPDATE seasons SET monitored = 0
                  WHERE series_id = (SELECT id FROM series WHERE tvdb_id = 81189)",
            "UPDATE seasons SET monitored = 1 WHERE number <> 0
                    AND series_id = (SELECT id FROM series WHERE tvdb_id = 81189)",
        ],
    )
    .await;
    run(&pool).await.expect("the migration applies");
    let recorded = approvals(&pool).await;

    for request in sqlx::query_as::<_, (i64, i64)>(
        "SELECT id, request_user_id FROM requests WHERE target_tmdb_id = 550 OR target_tvdb_id = 81189",
    )
    .fetch_all(pool.read())
    .await
    .expect("the requests")
    {
        RequestRepo::new(&pool)
            .take_back(request.0, request.1)
            .await
            .expect("the request is taken back");
    }

    let kept: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM movies WHERE tmdb_id = 550 AND monitored = 1),
                    (SELECT count(*) FROM seasons JOIN series ON series.id = seasons.series_id
                      WHERE series.tvdb_id = 81189 AND seasons.monitored = 1)",
    )
    .fetch_one(pool.read())
    .await
    .expect("the flags");
    assert_eq!(
        ((550, true, false, 0, 0, 0), (1, 2)),
        (recorded[0], kept),
        "taking the request back leaves what the operator switched on",
    );
    pool.close().await;
}

#[tokio::test]
async fn a_request_for_chosen_seasons_that_added_its_series_takes_it_back_out() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = approved_requests_pool(&dir).await;
    seed(
        &pool,
        &[
            "UPDATE requests SET season_partial = '[2]' WHERE target_tvdb_id = 81189",
            "UPDATE seasons SET monitored = 0 WHERE number = 1
                    AND series_id = (SELECT id FROM series WHERE tvdb_id = 81189)",
            "UPDATE episodes SET monitored = 0
                  WHERE season_id = (SELECT seasons.id FROM seasons
                                       JOIN series ON series.id = seasons.series_id
                                      WHERE series.tvdb_id = 81189 AND seasons.number = 1)",
        ],
    )
    .await;

    run(&pool).await.expect("the migration applies");
    let recorded = approvals(&pool).await[2];
    let (id, requester): (i64, i64) =
        sqlx::query_as("SELECT id, request_user_id FROM requests WHERE target_tvdb_id = 81189")
            .fetch_one(pool.read())
            .await
            .expect("the request");
    RequestRepo::new(&pool)
        .take_back(id, requester)
        .await
        .expect("the request is taken back");

    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM series WHERE tvdb_id = 81189")
        .fetch_one(pool.read())
        .await
        .expect("the series count");
    assert_eq!(
        ((81189, true, true, 0, 1, 1), 0),
        (recorded, left),
        "New seasons is the approval's too, so nothing keeps the series in the library",
    );
    pool.close().await;
}

// Season 1 was on beside the one asked for, or season 2 itself was switched
// on again after the approval.
#[tokio::test]
async fn a_season_somebody_else_monitors_keeps_new_seasons_from_a_request_for_chosen_ones() {
    for theirs in [
        vec![],
        vec![
            "UPDATE seasons SET monitored = 0
                  WHERE series_id = (SELECT id FROM series WHERE tvdb_id = 81189)",
            "UPDATE seasons SET monitored = 1 WHERE number = 2
                    AND series_id = (SELECT id FROM series WHERE tvdb_id = 81189)",
        ],
    ] {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = approved_requests_pool(&dir).await;
        seed(
            &pool,
            &["UPDATE requests SET season_partial = '[2]' WHERE target_tvdb_id = 81189"],
        )
        .await;
        seed(&pool, &theirs).await;

        run(&pool).await.expect("the migration applies");
        let turned_on = approvals(&pool).await[2].2;
        let (id, requester): (i64, i64) =
            sqlx::query_as("SELECT id, request_user_id FROM requests WHERE target_tvdb_id = 81189")
                .fetch_one(pool.read())
                .await
                .expect("the request");
        RequestRepo::new(&pool)
            .take_back(id, requester)
            .await
            .expect("the request is taken back");

        let follows: Option<bool> =
            sqlx::query_scalar("SELECT monitors_new_seasons FROM series WHERE tvdb_id = 81189")
                .fetch_optional(pool.read())
                .await
                .expect("the switch reads");
        assert_eq!(
            (false, Some(true)),
            (turned_on, follows),
            "the switch is not the request's to take along: {theirs:?}",
        );
        pool.close().await;
    }
}

#[tokio::test]
async fn every_request_keeps_its_id_and_no_later_one_is_given_the_id_of_another() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = approved_requests_pool(&dir).await;
    let kept = "SELECT id, coalesce(target_tmdb_id, target_tvdb_id) FROM requests ORDER BY id";
    let before: Vec<(i64, i64)> = sqlx::query_as(kept)
        .fetch_all(pool.read())
        .await
        .expect("the requests");
    let newest = before.last().expect("a request").0;

    run(&pool).await.expect("the migration applies");
    let after: Vec<(i64, i64)> = sqlx::query_as(kept)
        .fetch_all(pool.read())
        .await
        .expect("the requests");
    sqlx::query("DELETE FROM requests WHERE id = ?1")
        .bind(newest)
        .execute(pool.write())
        .await
        .expect("the newest request goes");
    let next: i64 = sqlx::query_scalar(
        "INSERT INTO requests (request_user_id, target_kind, target_tmdb_id, status, created_at)
             SELECT id, 'movie', 552, 'pending', 1 FROM users LIMIT 1 RETURNING id",
    )
    .fetch_one(pool.write())
    .await
    .expect("a new request");

    assert_eq!((before, newest + 1), (after, next));
    pool.close().await;
}

#[tokio::test]
async fn the_soft_rollback_of_what_an_approval_changed_keeps_every_request() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = approved_requests_pool(&dir).await;
    let before = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        season_monitoring(&pool).await.0,
        stored_requests(&pool).await,
    );
    run(&pool).await.expect("the migration applies");

    let version = u32::try_from(request_monitoring_version()).expect("a small version");
    run_soft_rollback(&pool, &soft_rollback_through(version)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        season_monitoring(&pool).await.0,
        stored_requests(&pool).await,
    );
    run(&pool).await.expect("the migration applies again");

    assert_eq!(
        (before, APPROVALS_AT_THE_UPGRADE.to_vec()),
        (rolled_back, approvals(&pool).await),
        "the rollback leaves the versions, the schema, every flag and every request under its \
             id as they were, and a redeploy reads the same approvals again",
    );
    pool.close().await;
}
