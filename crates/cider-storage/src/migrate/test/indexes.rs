use tempfile::TempDir;

use crate::pool::Pool;

use super::{PRE_SEARCH_RESUME_VERSION, apply_through_version, migrated_pool, query_plan};

#[tokio::test]
async fn tmdb_lookup_uses_an_index_not_a_scan() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let plan = query_plan(&pool, "SELECT id FROM movies WHERE tmdb_id = 550").await;
    // SQLite renders an index lookup as `SEARCH ... USING [COVERING] INDEX`
    // (here the `tmdb_id UNIQUE` auto-index `sqlite_autoindex_movies_1`); a
    // full-table read is a bare `SCAN movies` with no index.
    assert!(
        plan.contains("USING") && plan.contains("INDEX") && !plan.contains("SCAN movies"),
        "tmdb_id point lookup must use the UNIQUE index, got plan: {plan}",
    );
    pool.close().await;
}

#[tokio::test]
async fn list_monitored_uses_the_monitored_index() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let plan = query_plan(
        &pool,
        "SELECT id FROM movies WHERE monitored = 1 ORDER BY last_search_at, id",
    )
    .await;
    assert!(
        plan.contains("idx_movies_monitored"),
        "list-monitored must use idx_movies_monitored, got plan: {plan}",
    );
    pool.close().await;
}

#[tokio::test]
async fn recent_history_uses_the_movie_created_index() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let plan = query_plan(
        &pool,
        "SELECT id FROM movie_history WHERE movie_id = 1 ORDER BY created_at DESC, id DESC",
    )
    .await;
    assert!(
        plan.contains("idx_movie_history_movie_created"),
        "per-movie recent history must use idx_movie_history_movie_created, got plan: {plan}",
    );
    pool.close().await;
}

#[tokio::test]
async fn calendar_query_uses_aired_at_index() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    // The exact statement `EpisodeRepo::for_calendar` issues — the enriched
    // projection (the `seasons` join plus the two correlated file-presence
    // subqueries), the same half-open `aired_at` window plus the
    // `monitored_only` disjunct, and the same `ORDER BY aired_at, id` — with
    // its `?1/?2/?3` placeholders filled by representative bound values and
    // the sqlx `"col!: type"` annotations reduced to plain aliases so it is
    // valid raw SQLite. The main `episodes` access must be served by
    // `idx_episodes_aired_at`, never a full `SCAN episodes`; the correlated
    // subqueries scan their own tables and never touch `episodes`.
    let plan = query_plan(
        &pool,
        "SELECT \
                 episodes.id AS id, \
                 episodes.series_id AS series_id, \
                 episodes.season_id AS season_id, \
                 episodes.number AS number, \
                 episodes.absolute_number AS absolute_number, \
                 episodes.title AS title, \
                 episodes.aired_at AS aired_at, \
                 episodes.monitored AS monitored, \
                 s.number AS season_number, \
                 EXISTS ( \
                     SELECT 1 FROM episode_file_episodes efe \
                     WHERE efe.episode_id = episodes.id \
                 ) AS has_file, \
                 ( \
                     SELECT SUM(ef.size_bytes) \
                     FROM episode_file_episodes efe \
                     JOIN episode_files ef ON ef.id = efe.episode_file_id \
                     WHERE efe.episode_id = episodes.id \
                 ) AS size_bytes \
             FROM episodes \
             JOIN seasons s ON s.id = episodes.season_id \
             WHERE episodes.aired_at >= 100 AND episodes.aired_at < 200 \
               AND (FALSE = FALSE OR episodes.monitored = TRUE OR EXISTS ( \
                   SELECT 1 FROM episode_file_episodes efe \
                   WHERE efe.episode_id = episodes.id \
               )) \
             ORDER BY episodes.aired_at, episodes.id",
    )
    .await;
    assert!(
        plan.contains("SEARCH episodes USING INDEX idx_episodes_aired_at"),
        "the calendar range scan must serve `episodes` from idx_episodes_aired_at, got plan: {plan}",
    );
    assert!(
        !plan.contains("SCAN episodes"),
        "the calendar range scan must not full-scan episodes, got plan: {plan}",
    );
    pool.close().await;
}

#[tokio::test]
async fn pending_queue_uses_the_status_created_index() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let plan = query_plan(
        &pool,
        "SELECT id FROM requests WHERE status = 'pending' ORDER BY created_at, id",
    )
    .await;
    assert!(
        plan.contains("idx_requests_status_created"),
        "the pending-queue scan must use idx_requests_status_created, got plan: {plan}",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0097_an_albums_grabs_are_read_through_the_target_index() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_SEARCH_RESUME_VERSION + 1).await;

    let plan = query_plan(
        &pool,
        "SELECT id FROM grab_history WHERE target_kind = 'album' AND target_id = 7",
    )
    .await;

    assert!(
        plan.contains("idx_grab_history_target"),
        "an album's grabs are read through idx_grab_history_target, got plan: {plan}",
    );
    pool.close().await;
}
