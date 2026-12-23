use tempfile::TempDir;

use crate::pool::Pool;

use super::super::run;
use super::{
    applied_versions, apply_through_version, run_soft_rollback, schema_objects, search_resume_pool,
    seed_file_library, soft_rollback_through,
};

// Migration 0082: `activity_event` keeps what cider changed on its own;
// triggers record a remonitor and drop a deleted subject's events.

const PRE_ACTIVITY_EVENT_VERSION: i64 = 81;

// No migration before it creates any.
const ACTIVITY_EVENT_TRIGGERS: [&str; 8] = [
    "activity_event_album_deleted",
    "activity_event_album_remonitored",
    "activity_event_episode_deleted",
    "activity_event_episode_remonitored",
    "activity_event_movie_deleted",
    "activity_event_movie_remonitored",
    "activity_event_season_deleted",
    "activity_event_season_remonitored",
];

async fn trigger_names(pool: &Pool) -> Vec<String> {
    sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'trigger' ORDER BY name")
        .fetch_all(pool.read())
        .await
        .expect("trigger names")
}

async fn activity_event_count(pool: &Pool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM activity_event")
        .fetch_one(pool.read())
        .await
        .expect("activity event count")
}

// With every movie, season, episode and album unmonitored, as v0.39.0 leaves an item an import brought to its cutoff.
async fn pre_activity_event_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_ACTIVITY_EVENT_VERSION).await;
    seed_file_library(&pool).await;
    for statement in [
        "UPDATE movies SET monitored = 0",
        "UPDATE seasons SET monitored = 0",
        "UPDATE episodes SET monitored = 0",
        "UPDATE albums SET monitored = 0",
    ] {
        sqlx::query(statement)
            .execute(pool.write())
            .await
            .expect("unmonitor a seeded table");
    }
    pool
}

#[tokio::test]
async fn s2_0082_creates_the_triggers_and_records_nothing_for_items_already_unmonitored() {
    let dir = TempDir::new().expect("tempdir");
    let pool = pre_activity_event_pool(&dir).await;

    run(&pool).await.expect("0082 applies");

    assert_eq!(
        (ACTIVITY_EVENT_TRIGGERS.map(str::to_owned).to_vec(), 0),
        (
            trigger_names(&pool).await,
            activity_event_count(&pool).await
        ),
        "0082 creates its eight triggers and backfills no event for an item an \
             earlier release unmonitored",
    );
    pool.close().await;
}

const PRE_COPY_SETTLED_VERSION: i64 = 115;

async fn activity_events(pool: &Pool) -> Vec<(i64, i64, String, i64, String, String)> {
    sqlx::query_as(
        "SELECT id, at, subject_kind, subject_id, kind, reason FROM activity_event ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("the events read")
}

async fn every_trigger(pool: &Pool) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT name, tbl_name, sql FROM sqlite_master WHERE type = 'trigger' ORDER BY name",
    )
    .fetch_all(pool.read())
    .await
    .expect("the triggers read")
}

async fn insert_album_event(pool: &Pool, kind: &str) -> bool {
    sqlx::query(
        "INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason, detail)
             VALUES (500, 'album', 1, ?1, 'removed_copy', '{\"from\":\"/a\",\"kept\":\"/b\"}')",
    )
    .bind(kind)
    .execute(pool.write())
    .await
    .is_ok()
}

#[tokio::test]
async fn s2_0116_keeps_every_event_and_trigger_and_takes_the_copy_settled_kind() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = search_resume_pool(&dir).await;
    apply_through_version(&pool, PRE_COPY_SETTLED_VERSION).await;
    sqlx::query("UPDATE albums SET monitored = 0")
        .execute(pool.write())
        .await
        .expect("the albums are unmonitored");
    sqlx::query("UPDATE albums SET monitored = 1 WHERE id IN (2, 4)")
        .execute(pool.write())
        .await
        .expect("two albums are monitored again, which the trigger records");
    let events_before = activity_events(&pool).await;
    let triggers_before = every_trigger(&pool).await;

    run(&pool).await.expect("0116 applies");
    let events_after = activity_events(&pool).await;
    for statement in [
        "UPDATE albums SET monitored = 0 WHERE id = 2",
        "UPDATE albums SET monitored = 1 WHERE id = 2",
        "DELETE FROM albums WHERE id = 4",
    ] {
        sqlx::query(statement)
            .execute(pool.write())
            .await
            .expect("an album is monitored again, then another deleted");
    }
    let kept_and_triggered: Vec<(i64, String)> =
        sqlx::query_as("SELECT subject_id, kind FROM activity_event ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the events read");

    assert_eq!(
        (
            (2, events_before),
            triggers_before,
            vec![(2, "remonitored".to_owned()), (2, "remonitored".to_owned())],
            (true, false),
        ),
        (
            (events_after.len(), events_after),
            every_trigger(&pool).await,
            kept_and_triggered,
            (
                insert_album_event(&pool, "copy_settled").await,
                insert_album_event(&pool, "unknown_kind").await,
            ),
        ),
        "the two events stay, the eight triggers are the ones 0082 wrote and still \
             record a remonitor and drop a deleted album's events, and only the new kind \
             joins the list",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0116_soft_rollback_restores_the_0115_schema_and_keeps_every_other_event() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = search_resume_pool(&dir).await;
    apply_through_version(&pool, PRE_COPY_SETTLED_VERSION).await;
    sqlx::query("UPDATE albums SET monitored = 0")
        .execute(pool.write())
        .await
        .expect("the albums are unmonitored");
    sqlx::query("UPDATE albums SET monitored = 1 WHERE id = 2")
        .execute(pool.write())
        .await
        .expect("an album is monitored again, which the trigger records");
    let schema_before = schema_objects(&pool).await;
    let events_before = activity_events(&pool).await;
    run(&pool).await.expect("0116 applies");
    assert!(
        insert_album_event(&pool, "copy_settled").await,
        "a settle event lands"
    );

    run_soft_rollback(&pool, &soft_rollback_through(116)).await;
    let rolled_back = (
        applied_versions(&pool).await.contains(&116),
        schema_objects(&pool).await,
        activity_events(&pool).await,
    );
    run(&pool).await.expect("0116 applies again");

    assert_eq!(
        ((false, schema_before, events_before), true),
        (rolled_back, insert_album_event(&pool, "copy_settled").await),
        "the rollback leaves the earlier schema and every event but the settle's, and a \
             redeploy takes the kind again",
    );
    pool.close().await;
}
