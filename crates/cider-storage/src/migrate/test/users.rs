use sqlx::Row as _;
use tempfile::TempDir;

use crate::pool::Pool;

use super::super::{MIGRATOR, run};
use super::{apply_through_version, fk_check_is_empty, migrated_pool, seed_operator, table_count};

// The data migrations (0046 request_users->users, 0047 requests FK repoint)
// cannot use the usual "full-migrate then seed" harness — the rows must exist
// at the intermediate schema BEFORE the transform. `apply_through_version`
// applies migrations up to a version, so a test seeds at that point, then
// `run` (or `unify_after_seed_through`) applies the remainder.

// Highest migration version that still has both `request_users` and the post-0045 `users` shape.
const PRE_UNIFY_VERSION: i64 = 45;

async fn unify_after_seed<F, Fut>(dir: &TempDir, seed: F) -> Pool
where
    F: FnOnce(Pool) -> Fut,
    Fut: std::future::Future<Output = Pool>,
{
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_UNIFY_VERSION).await;
    let pool = seed(pool).await;
    run(&pool).await.expect("unification migrations apply");
    // Precondition shared by every unification test: the invariant/safety
    // assertions below are trivially satisfied by an UNMIGRATED DB (nothing
    // changed ⇒ nothing broken), so they cannot be red on their own. Gating
    // on "the unification actually ran" (request_users is gone) makes them
    // fail until 0046–0048 exist, then exercises the real post-migration
    // state.
    assert_eq!(
        0,
        table_count(&pool, "request_users").await,
        "unification precondition: request_users must be dropped after 0046–0048 run",
    );
    pool
}

// Some post-0046 state is transient — the `migrated_from_request_user_id` provenance column is populated by 0046 and dropped by 0048 — so a test that observes it must read at an intermediate version (e.g. 47) before the drop.
async fn unify_after_seed_through<F, Fut>(dir: &TempDir, max_version: i64, seed: F) -> Pool
where
    F: FnOnce(Pool) -> Fut,
    Fut: std::future::Future<Output = Pool>,
{
    use sqlx::migrate::Migrate;
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_UNIFY_VERSION).await;
    let pool = seed(pool).await;
    let mut conn = pool.write().acquire().await.expect("acquire");
    for migration in MIGRATOR.iter() {
        if migration.migration_type.is_down_migration() {
            continue;
        }
        if migration.version <= PRE_UNIFY_VERSION || migration.version > max_version {
            continue;
        }
        conn.apply(&MIGRATOR.table_name, migration)
            .await
            .expect("apply unification migration");
    }
    drop(conn);
    pool
}

async fn seed_ru(pool: &Pool, plex_user_id: i64, plex_username: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO request_users (plex_user_id, plex_username, first_seen_at, last_seen_at)
             VALUES (?1, ?2, 1, 1) RETURNING id",
    )
    .bind(plex_user_id)
    .bind(plex_username)
    .fetch_one(pool.write())
    .await
    .expect("request user")
}

async fn seed_req(pool: &Pool, request_user_id: i64, decided_by: Option<i64>) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO requests
                 (request_user_id, target_kind, target_tmdb_id, status, created_at, decided_by)
             VALUES (?1, 'movie', 550, 'pending', 1, ?2) RETURNING id",
    )
    .bind(request_user_id)
    .bind(decided_by)
    .fetch_one(pool.write())
    .await
    .expect("request")
}

#[tokio::test]
async fn s2_0045_users_gain_identity_columns_defaulting_additively() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, role, created_at)
             VALUES ('op', 'h', 'admin', 1) RETURNING id",
    )
    .fetch_one(pool.write())
    .await
    .expect("user");
    let row =
        sqlx::query("SELECT email, thumb_url, auto_approve, plex_user_id FROM users WHERE id = ?1")
            .bind(id)
            .fetch_one(pool.read())
            .await
            .expect("0045 columns must exist on users");
    assert_eq!(None, row.get::<Option<String>, _>("email"));
    assert_eq!(None, row.get::<Option<String>, _>("thumb_url"));
    assert_eq!(0, row.get::<i64, _>("auto_approve"));
    assert_eq!(None, row.get::<Option<i64>, _>("plex_user_id"));
    pool.close().await;
}

#[tokio::test]
async fn s2_0045_users_duplicate_non_null_plex_id_violates_partial_unique() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    sqlx::query(
        "INSERT INTO users (username, password_hash, role, created_at, plex_user_id)
             VALUES ('a', 'h', 'user', 1, 7)",
    )
    .execute(pool.write())
    .await
    .expect("first plex-linked user");
    let dup = sqlx::query(
        "INSERT INTO users (username, password_hash, role, created_at, plex_user_id)
             VALUES ('b', 'h', 'user', 1, 7)",
    )
    .execute(pool.write())
    .await;
    assert!(
        dup.is_err(),
        "a duplicate non-null plex_user_id must violate the partial UNIQUE index",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0046_request_users_migrate_one_to_one() {
    let dir = TempDir::new().expect("tempdir");
    let pool = unify_after_seed(&dir, |pool| async move {
        seed_ru(&pool, 1, "ivan").await;
        seed_ru(&pool, 2, "sam").await;
        seed_ru(&pool, 3, "lena").await;
        pool
    })
    .await;
    let user_tier: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE role = 'user'")
        .fetch_one(pool.read())
        .await
        .expect("user count");
    assert_eq!(
        3, user_tier,
        "each request_users row must become one role=user users row",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0046_migrated_user_carries_profile_provenance_and_sentinel_hash() {
    let dir = TempDir::new().expect("tempdir");
    // Observe at v47: the migrated_from_request_user_id provenance column is
    // populated by 0046 and dropped by 0048, so this test reads it after the
    // repoint but before the drop (0048 is verified separately by
    // s2_0048_provenance_column_is_dropped).
    let pool = unify_after_seed_through(&dir, 47, |pool| async move {
        sqlx::query(
            "INSERT INTO request_users
                     (plex_user_id, plex_username, email, thumb_url, auto_approve,
                      first_seen_at, last_seen_at)
                 VALUES (42, 'ivan', 'ivan@example.com', 'http://img/i.png', 1, 1, 1)",
        )
        .execute(pool.write())
        .await
        .expect("request user");
        pool
    })
    .await;
    let row = sqlx::query(
        "SELECT username, role, password_hash, email, thumb_url, auto_approve,
                    plex_user_id, migrated_from_request_user_id
             FROM users WHERE plex_user_id = 42",
    )
    .fetch_one(pool.read())
    .await
    .expect("migrated user row");
    assert_eq!("user", row.get::<String, _>("role"));
    assert_eq!(
        Some("ivan@example.com".to_owned()),
        row.get::<Option<String>, _>("email")
    );
    assert_eq!(1, row.get::<i64, _>("auto_approve"));
    assert!(
        row.get::<String, _>("password_hash").starts_with('!'),
        "a migrated user gets a non-argon2 sentinel hash (admin sets a real one later)",
    );
    assert!(
        row.get::<Option<i64>, _>("migrated_from_request_user_id")
            .is_some(),
        "the provenance column must record the source request_users id",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0046_username_collision_with_existing_user_is_disambiguated() {
    let dir = TempDir::new().expect("tempdir");
    let pool = unify_after_seed(&dir, |pool| async move {
        // An operator already named `ivan`; the incoming request user shares
        // the name and must be suffixed with its plex_user_id to stay unique.
        seed_operator(&pool, "ivan", "admin").await;
        seed_ru(&pool, 42, "ivan").await;
        pool
    })
    .await;
    let named_ivan: i64 =
        sqlx::query_scalar("SELECT count(*) FROM users WHERE username LIKE 'ivan%'")
            .fetch_one(pool.read())
            .await
            .expect("count");
    assert_eq!(
        2, named_ivan,
        "the colliding migrated user must be disambiguated, not dropped or merged",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0046_intra_request_users_duplicate_username_is_disambiguated() {
    let dir = TempDir::new().expect("tempdir");
    let pool = unify_after_seed(&dir, |pool| async move {
        // Two DISTINCT Plex accounts sharing a plex_username — both migrate,
        // disambiguated by their distinct plex_user_id suffix.
        seed_ru(&pool, 10, "sam").await;
        seed_ru(&pool, 20, "sam").await;
        pool
    })
    .await;
    let distinct_usernames: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT username) FROM users WHERE role = 'user'")
            .fetch_one(pool.read())
            .await
            .expect("count");
    assert_eq!(
        2, distinct_usernames,
        "two same-named request users must yield two distinct usernames",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0047_request_count_is_preserved() {
    let dir = TempDir::new().expect("tempdir");
    let pool = unify_after_seed(&dir, |pool| async move {
        let a = seed_ru(&pool, 1, "ivan").await;
        let b = seed_ru(&pool, 2, "sam").await;
        for _ in 0..3 {
            seed_req(&pool, a, None).await;
        }
        seed_req(&pool, b, None).await;
        seed_req(&pool, b, None).await;
        pool
    })
    .await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM requests")
        .fetch_one(pool.read())
        .await
        .expect("request count");
    assert_eq!(
        5, count,
        "COUNT(requests) must be identical pre and post repoint"
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0047_every_request_resolves_to_a_users_row() {
    let dir = TempDir::new().expect("tempdir");
    let pool = unify_after_seed(&dir, |pool| async move {
        let a = seed_ru(&pool, 1, "ivan").await;
        seed_req(&pool, a, None).await;
        seed_req(&pool, a, None).await;
        pool
    })
    .await;
    let orphans: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM requests r
             LEFT JOIN users u ON u.id = r.request_user_id
             WHERE u.id IS NULL",
    )
    .fetch_one(pool.read())
    .await
    .expect("orphan count");
    assert_eq!(
        0, orphans,
        "every request_user_id must repoint to a users row"
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0047_decided_by_is_repointed_to_the_deciding_users_row() {
    let dir = TempDir::new().expect("tempdir");
    let pool = unify_after_seed(&dir, |pool| async move {
        let requester = seed_ru(&pool, 1, "ivan").await;
        let admin = seed_ru(&pool, 2, "sam").await;
        seed_req(&pool, requester, Some(admin)).await;
        pool
    })
    .await;
    let dangling: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM requests r
             WHERE r.decided_by IS NOT NULL
               AND r.decided_by NOT IN (SELECT id FROM users)",
    )
    .fetch_one(pool.read())
    .await
    .expect("dangling decided_by count");
    assert_eq!(
        0, dangling,
        "a non-null decided_by must repoint to a users row"
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0047_foreign_key_check_is_empty_after_repoint() {
    let dir = TempDir::new().expect("tempdir");
    let pool = unify_after_seed(&dir, |pool| async move {
        let a = seed_ru(&pool, 1, "ivan").await;
        seed_req(&pool, a, None).await;
        pool
    })
    .await;
    assert!(
        fk_check_is_empty(&pool).await,
        "PRAGMA foreign_key_check must be empty after the STRICT rebuild",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0047_leaves_no_scratch_table() {
    let dir = TempDir::new().expect("tempdir");
    let pool = unify_after_seed(&dir, |pool| async move {
        let a = seed_ru(&pool, 1, "ivan").await;
        seed_req(&pool, a, None).await;
        pool
    })
    .await;
    assert_eq!(
        0,
        table_count(&pool, "requests_new").await,
        "the STRICT rebuild must drop its `requests_new` scratch table (re-runnable state)",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0048_request_tables_are_dropped() {
    let dir = TempDir::new().expect("tempdir");
    let pool = unify_after_seed(&dir, |pool| async move {
        seed_ru(&pool, 1, "ivan").await;
        pool
    })
    .await;
    assert_eq!(0, table_count(&pool, "request_users").await);
    assert_eq!(0, table_count(&pool, "request_sessions").await);
    pool.close().await;
}

#[tokio::test]
async fn s2_0048_users_row_count_is_stable_across_the_drop() {
    let dir = TempDir::new().expect("tempdir");
    let pool = unify_after_seed(&dir, |pool| async move {
        seed_ru(&pool, 1, "ivan").await;
        seed_ru(&pool, 2, "sam").await;
        pool
    })
    .await;
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(pool.read())
        .await
        .expect("user count");
    assert_eq!(
        2, users,
        "dropping the request tables must not touch migrated users"
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0048_provenance_column_is_dropped() {
    let dir = TempDir::new().expect("tempdir");
    let pool = unify_after_seed(&dir, |pool| async move {
        seed_ru(&pool, 1, "ivan").await;
        pool
    })
    .await;
    let still_present = sqlx::query("SELECT migrated_from_request_user_id FROM users")
        .fetch_all(pool.read())
        .await;
    assert!(
        still_present.is_err(),
        "0048 must drop the transient provenance column once the repoint is done",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0048_no_dangling_fk_after_drop() {
    let dir = TempDir::new().expect("tempdir");
    let pool = unify_after_seed(&dir, |pool| async move {
        let a = seed_ru(&pool, 1, "ivan").await;
        seed_req(&pool, a, None).await;
        pool
    })
    .await;
    assert!(
        fk_check_is_empty(&pool).await,
        "no dangling foreign key may remain after the request tables are dropped",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_preflight_fails_on_a_non_admin_api_key_owner() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let owner = seed_operator(&pool, "bob", "user").await;
    sqlx::query(
        "INSERT INTO api_keys (user_id, name, key_hash, prefix, created_at)
             VALUES (?1, 'k', 'h', 'pfx12345', 1)",
    )
    .bind(owner)
    .execute(pool.write())
    .await
    .expect("api key");
    let result = super::super::preflight_api_keys_admin_only(&pool).await;
    assert!(
        result.is_err(),
        "a user-tier account owning an api key must fail the startup preflight loudly",
    );
    pool.close().await;
}
