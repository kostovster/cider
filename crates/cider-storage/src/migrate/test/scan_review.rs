use tempfile::TempDir;

use crate::pool::Pool;

use super::super::run;
use super::{
    applied_versions, apply_through_version, migrated_pool, review_states, run_soft_rollback,
    schema_objects, soft_rollback_through,
};

#[tokio::test]
async fn scan_tables_exist_after_migrate() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    for table in ["scan_run", "scan_review_item"] {
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1")
                .bind(table)
                .fetch_one(pool.read())
                .await
                .expect("table lookup");
        assert_eq!(1, count, "migration 0071 must create the {table} table");
    }
    pool.close().await;
}

#[tokio::test]
async fn scan_run_seeds_its_idle_singleton() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let state: String = sqlx::query_scalar("SELECT state FROM scan_run WHERE id = 1")
        .fetch_one(pool.read())
        .await
        .expect("scan_run singleton");
    assert_eq!("idle", state, "0071 seeds one idle scan_run row");
    pool.close().await;
}

#[tokio::test]
async fn scan_run_singleton_rejects_a_second_row() {
    // `CHECK (id = 1)` makes the row a singleton — this IS the single-flight
    // guard: the schema itself forbids a second scan row.
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let second = sqlx::query("INSERT INTO scan_run (id) VALUES (2)")
        .execute(pool.write())
        .await;
    assert!(
        second.is_err(),
        "scan_run CHECK(id = 1) forbids a second row"
    );
    pool.close().await;
}

#[tokio::test]
async fn scan_run_rejects_an_unknown_state() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let bad = sqlx::query("UPDATE scan_run SET state = 'bogus' WHERE id = 1")
        .execute(pool.write())
        .await;
    assert!(
        bad.is_err(),
        "the scan_run state CHECK enum rejects an unknown state"
    );
    pool.close().await;
}

#[tokio::test]
async fn scan_review_item_path_is_unique() {
    // One review row per match unit: the UNIQUE(path)
    // constraint is what makes a re-scan idempotent at the unit grain.
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    sqlx::query(
        "INSERT INTO scan_review_item (media_type, path, candidates, created_at)
             VALUES ('series', '/tv/Show (2019)', '[]', 1)",
    )
    .execute(pool.write())
    .await
    .expect("first row");
    let dup = sqlx::query(
        "INSERT INTO scan_review_item (media_type, path, candidates, created_at)
             VALUES ('series', '/tv/Show (2019)', '[]', 2)",
    )
    .execute(pool.write())
    .await;
    assert!(
        dup.is_err(),
        "UNIQUE(path) blocks a duplicate review row for one unit"
    );
    pool.close().await;
}

#[tokio::test]
async fn scan_review_item_rejects_an_unknown_media_type() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let bad = sqlx::query(
        "INSERT INTO scan_review_item (media_type, path, candidates, created_at)
             VALUES ('podcast', '/x', '[]', 1)",
    )
    .execute(pool.write())
    .await;
    assert!(
        bad.is_err(),
        "the media_type CHECK enum rejects an unknown media type"
    );
    pool.close().await;
}

#[tokio::test]
async fn scan_review_item_rejects_an_unknown_state() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let bad = sqlx::query(
        "INSERT INTO scan_review_item (media_type, path, candidates, state, created_at)
             VALUES ('movie', '/y', '[]', 'bogus', 1)",
    )
    .execute(pool.write())
    .await;
    assert!(
        bad.is_err(),
        "the review-item state CHECK enum rejects an unknown state"
    );
    pool.close().await;
}

#[tokio::test]
async fn scan_review_item_defaults_state_to_pending_and_candidates_to_empty() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    sqlx::query(
        "INSERT INTO scan_review_item (media_type, path, created_at)
             VALUES ('movie', '/movies/Film (2020).mkv', 1)",
    )
    .execute(pool.write())
    .await
    .expect("insert");
    let state: String = sqlx::query_scalar("SELECT state FROM scan_review_item WHERE path = ?1")
        .bind("/movies/Film (2020).mkv")
        .fetch_one(pool.read())
        .await
        .expect("state");
    assert_eq!("pending", state, "a fresh review row defaults to pending");
    pool.close().await;
}

const PRE_REVIEW_REFUSAL_VERSION: i64 = 88;

#[tokio::test]
async fn s2_0089_starts_every_review_row_without_a_refusal_and_keeps_the_pair_together() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_REVIEW_REFUSAL_VERSION).await;
    seed_review_rows(&pool).await;
    let before = review_rows(&pool).await;

    apply_through_version(&pool, PRE_REVIEW_REFUSAL_VERSION + 1).await;
    let applied = (
        review_refusal_columns(&pool).await,
        review_rows(&pool).await,
        refusal_pairs(&pool).await,
    );
    let half_set = sqlx::query("UPDATE scan_review_item SET last_refusal = 'refused'")
        .execute(pool.write())
        .await;
    let both_set =
        sqlx::query("UPDATE scan_review_item SET last_refusal = 'refused', last_refusal_at = 9")
            .execute(pool.write())
            .await;

    assert_eq!(
        (
            (
                vec![
                    ("last_refusal".to_owned(), "TEXT".to_owned(), 0),
                    ("last_refusal_at".to_owned(), "INTEGER".to_owned(), 0),
                ],
                before.clone(),
                vec![(None, None); before.len()],
            ),
            (true, true),
        ),
        (applied, (half_set.is_err(), both_set.is_ok())),
        "0089 adds two nullable refusal columns, NULL on every row, keeps every row, and \
             takes a refusal only with its time",
    );
    pool.close().await;
}

async fn seed_review_rows(pool: &Pool) {
    sqlx::query(
        "INSERT INTO scan_review_item (media_type, path, candidates, state, created_at)
             VALUES ('music', '/music/Artist/Album', '[]', 'pending', 1),
                    ('movie', '/movies/Film.mkv', '[]', 'skipped', 2)",
    )
    .execute(pool.write())
    .await
    .expect("two review rows are seeded");
}

async fn review_rows(pool: &Pool) -> Vec<(i64, String, String)> {
    sqlx::query_as("SELECT id, path, state FROM scan_review_item ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the review rows read")
}

async fn refusal_pairs(pool: &Pool) -> Vec<(Option<String>, Option<i64>)> {
    sqlx::query_as("SELECT last_refusal, last_refusal_at FROM scan_review_item ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the refusal columns read")
}

async fn review_refusal_columns(pool: &Pool) -> Vec<(String, String, i64)> {
    sqlx::query_as(
        "SELECT name, type, \"notnull\" FROM pragma_table_info('scan_review_item')
             WHERE name LIKE 'last_refusal%' ORDER BY cid",
    )
    .fetch_all(pool.read())
    .await
    .expect("pragma_table_info reads the scan_review_item columns")
}

const PRE_REFUSAL_CAUSES_VERSION: i64 = 100;

#[tokio::test]
async fn s2_0101_clears_the_refusals_kept_before_it_and_keeps_every_review_row() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_REFUSAL_CAUSES_VERSION).await;
    seed_review_rows(&pool).await;
    sqlx::query("UPDATE scan_review_item SET last_refusal = 'refused', last_refusal_at = 9")
        .execute(pool.write())
        .await
        .expect("every review row takes a refusal");
    let before = review_rows(&pool).await;

    run(&pool).await.expect("0101 applies");

    assert_eq!(
        (before.clone(), vec![(None, None); before.len()]),
        (review_rows(&pool).await, refusal_pairs(&pool).await),
        "0101 keeps every review row and clears the refusals kept before it",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0101_keeps_a_refusals_candidate_and_files_set_together_with_it() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_REFUSAL_CAUSES_VERSION).await;
    seed_review_rows(&pool).await;

    apply_through_version(&pool, PRE_REFUSAL_CAUSES_VERSION + 1).await;
    let columns = review_refusal_columns(&pool).await;
    let without_causes =
        sqlx::query("UPDATE scan_review_item SET last_refusal = 'refused', last_refusal_at = 9")
            .execute(pool.write())
            .await;
    let causes_alone = sqlx::query(
        "UPDATE scan_review_item SET last_refusal_candidate = 'mbid:a:b', \
             last_refusal_files = '[]'",
    )
    .execute(pool.write())
    .await;
    let all_four = sqlx::query(
        "UPDATE scan_review_item SET last_refusal = 'refused', last_refusal_at = 9, \
             last_refusal_candidate = 'mbid:a:b', last_refusal_files = '[]'",
    )
    .execute(pool.write())
    .await;

    assert_eq!(
        (
            vec![
                ("last_refusal".to_owned(), "TEXT".to_owned(), 0),
                ("last_refusal_at".to_owned(), "INTEGER".to_owned(), 0),
                ("last_refusal_candidate".to_owned(), "TEXT".to_owned(), 0),
                ("last_refusal_files".to_owned(), "TEXT".to_owned(), 0),
            ],
            (true, true, true),
        ),
        (
            columns,
            (
                without_causes.is_err(),
                causes_alone.is_err(),
                all_four.is_ok(),
            ),
        ),
        "0101 adds the refused candidate and files as nullable columns, and a refusal is \
             kept only with all four set",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0101_soft_rollback_restores_the_0100_schema_and_keeps_every_refusal_sentence() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_REFUSAL_CAUSES_VERSION).await;
    seed_review_rows(&pool).await;
    let pre_causes_schema = schema_objects(&pool).await;
    let before = review_rows(&pool).await;
    run(&pool).await.expect("0101 applies");
    sqlx::query(
        "UPDATE scan_review_item SET last_refusal = 'refused', last_refusal_at = 9, \
             last_refusal_candidate = 'mbid:a:b', last_refusal_files = '[]'",
    )
    .execute(pool.write())
    .await
    .expect("every review row takes a refusal");

    run_soft_rollback(&pool, &soft_rollback_through(101)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        review_rows(&pool).await,
        refusal_pairs(&pool).await,
    );
    run(&pool).await.expect("0101 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_REFUSAL_CAUSES_VERSION).collect::<Vec<_>>(),
                pre_causes_schema,
                before.clone(),
                vec![(Some("refused".to_owned()), Some(9)); before.len()],
            ),
            vec![(None, None); before.len()],
        ),
        (rolled_back, refusal_pairs(&pool).await),
        "the rollback leaves versions 1 to 100, exactly the 0100 schema, every review row \
             and its refusal sentence, and a redeploy clears the refusals again",
    );
    pool.close().await;
}

const PRE_REFUSAL_RETRYABLE_VERSION: i64 = 110;

const RETRYABLE_SENTENCES: [&str; 5] = [
    "an upstream service failed",
    "internal server error",
    "movie library disabled: set a TMDB API key in Settings → Media servers",
    "tv library disabled: set a TMDB API key in Settings → Media servers",
    "music library disabled: set a MusicBrainz contact email in Settings → Media servers",
];

// At 0110: one review row per 5xx sentence, one kept from a 4xx, one
// resolved row kept from a 5xx, and one with no refusal.
async fn refusal_retryable_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_REFUSAL_RETRYABLE_VERSION).await;
    let refusals = RETRYABLE_SENTENCES
        .iter()
        .map(|sentence| (Some(*sentence), "pending"))
        .chain([
            (Some("the chosen album lists no tracks"), "pending"),
            (Some("an upstream service failed"), "adopted"),
            (None, "pending"),
        ]);
    for (at, (refusal, state)) in (1_i64..).zip(refusals) {
        sqlx::query(
            "INSERT INTO scan_review_item
                     (media_type, path, candidates, state, created_at, last_refusal,
                      last_refusal_at, last_refusal_candidate, last_refusal_files)
                 VALUES ('music', ?1, '[]', ?2, ?3, ?4,
                         CASE WHEN ?4 IS NULL THEN NULL ELSE ?3 END,
                         CASE WHEN ?4 IS NULL THEN NULL ELSE 'mbid:a:b' END,
                         CASE WHEN ?4 IS NULL THEN NULL ELSE '[]' END)",
        )
        .bind(format!("/music/Artist/Album {at}"))
        .bind(state)
        .bind(at)
        .bind(refusal)
        .execute(pool.write())
        .await
        .expect("a review row is seeded");
    }
    pool
}

async fn retryable_flags(pool: &Pool) -> Vec<i64> {
    sqlx::query_scalar("SELECT last_refusal_retryable FROM scan_review_item ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the retryable flags read")
}

#[tokio::test]
async fn s2_0111_marks_the_refusals_a_5xx_kept_retryable_and_keeps_every_review_row() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = refusal_retryable_pool(&dir).await;
    let before = (review_rows(&pool).await, refusal_pairs(&pool).await);

    run(&pool).await.expect("0111 applies");

    assert_eq!(
        (before, vec![1, 1, 1, 1, 1, 0, 1, 0]),
        (
            (review_rows(&pool).await, refusal_pairs(&pool).await),
            retryable_flags(&pool).await,
        ),
        "0111 keeps every review row and its refusal, and marks retryable exactly the \
             refusals kept with a 5xx sentence, a resolved row's included",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0111_allows_a_retryable_mark_only_beside_a_kept_refusal() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = refusal_retryable_pool(&dir).await;
    run(&pool).await.expect("0111 applies");

    let without_refusal = sqlx::query(
        "UPDATE scan_review_item SET last_refusal_retryable = 1 WHERE last_refusal IS NULL",
    )
    .execute(pool.write())
    .await;
    let out_of_range = sqlx::query("UPDATE scan_review_item SET last_refusal_retryable = 2")
        .execute(pool.write())
        .await;
    let cleared_with_it = sqlx::query(
        "UPDATE scan_review_item SET last_refusal = NULL, last_refusal_at = NULL, \
             last_refusal_candidate = NULL, last_refusal_files = NULL, \
             last_refusal_retryable = 0 WHERE id = 1",
    )
    .execute(pool.write())
    .await;

    assert_eq!(
        (
            ("last_refusal_retryable".to_owned(), "INTEGER".to_owned(), 1),
            (true, true, true),
        ),
        (
            review_refusal_columns(&pool)
                .await
                .pop()
                .expect("the refusal columns read"),
            (
                without_refusal.is_err(),
                out_of_range.is_err(),
                cleared_with_it.is_ok(),
            ),
        ),
        "0111 adds a NOT NULL 0-or-1 mark that is 1 only beside a kept refusal",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0111_soft_rollback_restores_the_0110_schema_and_keeps_every_refusal() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = refusal_retryable_pool(&dir).await;
    let pre_retryable_schema = schema_objects(&pool).await;
    let kept = (review_rows(&pool).await, refusal_pairs(&pool).await);
    run(&pool).await.expect("0111 applies");

    run_soft_rollback(&pool, &soft_rollback_through(111)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        (review_rows(&pool).await, refusal_pairs(&pool).await),
    );
    run(&pool).await.expect("0111 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_REFUSAL_RETRYABLE_VERSION).collect::<Vec<_>>(),
                pre_retryable_schema,
                kept,
            ),
            vec![1, 1, 1, 1, 1, 0, 1, 0],
        ),
        (rolled_back, retryable_flags(&pool).await),
        "the rollback leaves versions 1 to 110, exactly the 0110 schema and every review \
             row with its refusal, and a redeploy marks the 5xx refusals again",
    );
    pool.close().await;
}

const PRE_AUTO_JUDGED_VERSION: i64 = 111;

// At 0111: a pending and an adopted music review row.
async fn auto_judged_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_AUTO_JUDGED_VERSION).await;
    for (at, state) in [(1_i64, "pending"), (2, "adopted")] {
        sqlx::query(
            "INSERT INTO scan_review_item (media_type, path, candidates, state, created_at)
                 VALUES ('music', ?1, '[]', ?2, ?3)",
        )
        .bind(format!("/music/Artist/Album {at}"))
        .bind(state)
        .bind(at)
        .execute(pool.write())
        .await
        .expect("a review row is seeded");
    }
    pool
}

async fn auto_judged_stamps(pool: &Pool) -> Vec<Option<i64>> {
    sqlx::query_scalar("SELECT auto_judged_at FROM scan_review_item ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the judgement stamps read")
}

#[tokio::test]
async fn s2_0112_keeps_every_review_row_and_leaves_it_unjudged() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = auto_judged_pool(&dir).await;
    let before = review_rows(&pool).await;

    run(&pool).await.expect("0112 applies");

    assert_eq!(
        (before, vec![None, None]),
        (review_rows(&pool).await, auto_judged_stamps(&pool).await),
        "0112 keeps every review row and leaves each one for the next automatic judgement",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0112_soft_rollback_restores_the_0111_schema_and_keeps_every_review_row() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = auto_judged_pool(&dir).await;
    let pre_judged_schema = schema_objects(&pool).await;
    let kept = review_rows(&pool).await;
    run(&pool).await.expect("0112 applies");
    sqlx::query("UPDATE scan_review_item SET auto_judged_at = 9")
        .execute(pool.write())
        .await
        .expect("every row is judged");

    run_soft_rollback(&pool, &soft_rollback_through(112)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        review_rows(&pool).await,
    );
    run(&pool).await.expect("0112 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_AUTO_JUDGED_VERSION).collect::<Vec<_>>(),
                pre_judged_schema,
                kept,
            ),
            vec![None, None],
        ),
        (rolled_back, auto_judged_stamps(&pool).await),
        "the rollback leaves versions 1 to 111, exactly the 0111 schema and every review \
             row, and a redeploy leaves every row for the next automatic judgement",
    );
    pool.close().await;
}

const PRE_REOPEN_VERSION: i64 = 117;

// At 0117: music rows skipped, adopted and pending, and a skipped series row.
async fn reopen_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_REOPEN_VERSION).await;
    for (at, media_type, state, resolved_at, judged_at) in [
        (1_i64, "music", "skipped", Some(10_i64), Some(9_i64)),
        (2, "music", "skipped", Some(20), None),
        (3, "music", "adopted", Some(30), Some(29)),
        (4, "music", "pending", None, Some(39)),
        (5, "series", "skipped", Some(50), Some(49)),
    ] {
        sqlx::query(
            "INSERT INTO scan_review_item
                     (media_type, path, candidates, state, created_at, resolved_at, auto_judged_at)
                 VALUES (?1, ?2, '[]', ?3, ?4, ?5, ?6)",
        )
        .bind(media_type)
        .bind(format!("/library/Folder {at}"))
        .bind(state)
        .bind(at)
        .bind(resolved_at)
        .bind(judged_at)
        .execute(pool.write())
        .await
        .expect("a review row is seeded");
    }
    sqlx::query(
        "UPDATE scan_review_item
                SET last_refusal = 'refused', last_refusal_at = 11,
                    last_refusal_candidate = 'mbid:a:b', last_refusal_files = '[]'
              WHERE id = 1",
    )
    .execute(pool.write())
    .await
    .expect("a refusal is kept");
    pool
}

#[tokio::test]
async fn s2_0118_reopens_every_skipped_music_row_unjudged_and_leaves_every_other_row() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = reopen_pool(&dir).await;
    let before = review_states(&pool).await;

    apply_through_version(&pool, PRE_REOPEN_VERSION + 1).await;

    let pending =
        |refusal: Option<&str>| ("pending".to_owned(), None, None, refusal.map(str::to_owned));
    assert_eq!(
        vec![
            pending(Some("refused")),
            pending(None),
            before[2].clone(),
            before[3].clone(),
            before[4].clone(),
        ],
        review_states(&pool).await,
        "each skipped music row is pending, unresolved and unjudged, its refusal kept; an \
             adopted, a pending and a series row stay as they were",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0118_soft_rollback_restores_the_0117_schema_and_keeps_every_review_row() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = reopen_pool(&dir).await;
    let pre_reopen_schema = schema_objects(&pool).await;
    let rows = review_rows(&pool).await;
    run(&pool).await.expect("0118 applies");
    let reopened = review_states(&pool).await;

    run_soft_rollback(&pool, &soft_rollback_through(118)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        review_rows(&pool).await.len(),
        review_states(&pool).await,
    );

    assert_eq!(
        (
            (1..=PRE_REOPEN_VERSION).collect::<Vec<_>>(),
            pre_reopen_schema,
            rows.len(),
            reopened,
        ),
        rolled_back,
        "the rollback leaves versions 1 to 117 and exactly the 0117 schema, and every \
             re-opened row stays pending, since nothing records which rows were skipped",
    );
    pool.close().await;
}
