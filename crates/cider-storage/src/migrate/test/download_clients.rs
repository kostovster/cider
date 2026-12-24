use sqlx::Row as _;
use tempfile::TempDir;

use crate::pool::Pool;

use super::super::{MIGRATOR, run};
use super::{
    applied_versions, apply_through_version, run_soft_rollback, schema_objects, seed,
    shipped_versions, soft_rollback_through,
};

// The rows carry real production state (credentials, path mappings, health), so the drop must leave every surviving field intact on an upgraded row.
#[tokio::test]
async fn s2_0074_drops_the_category_column_and_preserves_the_client_row() {
    use sqlx::migrate::Migrate as _;

    const PRE_CATEGORY_DROP_VERSION: i64 = 73;

    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_CATEGORY_DROP_VERSION).await;

    // A non-'cider' category is the interesting case: the value is the one
    // thing the drop discards, so everything beside it must survive.
    sqlx::query(
        "INSERT INTO download_clients
                 (name, kind, url, auth_kind, username, password_enc, category,
                  path_mappings, enabled, created_at, downloads_dir)
             VALUES ('qbit', 'qbittorrent', 'http://127.0.0.1:8080', 'password',
                     'op', ?1, 'tv-sonarr', ?2, 1, 7, '/downloads')",
    )
    .bind(vec![9_u8, 9, 9])
    .bind(r#"[{"remote":"/downloads","local":"/mnt/dl"}]"#)
    .execute(pool.write())
    .await
    .expect("seed a pre-0074 download client");

    let mut conn = pool.write().acquire().await.expect("acquire");
    for migration in MIGRATOR.iter() {
        if migration.migration_type.is_down_migration()
            || migration.version <= PRE_CATEGORY_DROP_VERSION
        {
            continue;
        }
        conn.apply(&MIGRATOR.table_name, migration)
            .await
            .expect("apply 0074 and later");
    }
    drop(conn);

    let retired = sqlx::query("SELECT category FROM download_clients")
        .fetch_all(pool.read())
        .await;
    assert!(
        retired.is_err(),
        "0074 must drop the retired category column"
    );

    let row = sqlx::query(
        "SELECT name, kind, url, auth_kind, username, password_enc, path_mappings,
                    enabled, created_at, downloads_dir
             FROM download_clients WHERE name = 'qbit'",
    )
    .fetch_one(pool.read())
    .await
    .expect("the client row survives the drop");
    assert_eq!("qbittorrent", row.get::<String, _>("kind"));
    assert_eq!("http://127.0.0.1:8080", row.get::<String, _>("url"));
    assert_eq!("password", row.get::<String, _>("auth_kind"));
    assert_eq!(
        Some("op".to_owned()),
        row.get::<Option<String>, _>("username")
    );
    assert_eq!(
        Some(vec![9_u8, 9, 9]),
        row.get::<Option<Vec<u8>>, _>("password_enc"),
        "the encrypted credential must survive a column drop untouched",
    );
    assert_eq!(
        r#"[{"remote":"/downloads","local":"/mnt/dl"}]"#,
        row.get::<String, _>("path_mappings"),
    );
    assert_eq!(1_i64, row.get::<i64, _>("enabled"));
    assert_eq!(7_i64, row.get::<i64, _>("created_at"));
    assert_eq!(
        Some("/downloads".to_owned()),
        row.get::<Option<String>, _>("downloads_dir"),
    );
    pool.close().await;
}

const PRE_MATCH_FOLDERS_VERSION: i64 = 129;

const SEED_TWO_EXPECTATIONS: [&str; 1] = [
    "INSERT INTO soulseek_match_expectations (release_id, expected_audio_count, matched_at)
         VALUES ('album', 23, 100), ('item', 1, 100)",
];

const SEED_THEIR_FOLDERS: [&str; 3] = [
    "INSERT INTO soulseek_match_folders (release_id, folder) VALUES ('album', 'Music\\Album\\Disc 1')",
    "INSERT INTO soulseek_match_folders (release_id, folder) VALUES ('album', 'Music\\Album\\Disc 2')",
    "INSERT INTO soulseek_match_folders (release_id, folder) VALUES ('item', 'Music\\Compilation')",
];

async fn expectations(pool: &Pool) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT release_id, expected_audio_count FROM soulseek_match_expectations ORDER BY 1",
    )
    .fetch_all(pool.read())
    .await
    .expect("the expectations read")
}

async fn match_folders(pool: &Pool) -> Vec<(String, String)> {
    sqlx::query_as("SELECT release_id, folder FROM soulseek_match_folders ORDER BY 1, 2")
        .fetch_all(pool.read())
        .await
        .expect("the match folders read")
}

#[tokio::test]
async fn s2_0130_an_empty_match_folder_is_refused() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    run(&pool).await.expect("0130 applies");
    seed(&pool, &SEED_TWO_EXPECTATIONS).await;

    let refusal =
        sqlx::query("INSERT INTO soulseek_match_folders (release_id, folder) VALUES ('item', '')")
            .execute(pool.write())
            .await
            .expect_err("the empty folder is refused")
            .to_string();

    assert!(
        refusal.contains("CHECK constraint failed"),
        "the table's CHECK refuses the empty folder: {refusal}"
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0130_deleting_an_expectation_deletes_its_folders() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    run(&pool).await.expect("0130 applies");
    seed(&pool, &SEED_TWO_EXPECTATIONS).await;
    seed(&pool, &SEED_THEIR_FOLDERS).await;

    sqlx::query("DELETE FROM soulseek_match_expectations WHERE release_id = 'album'")
        .execute(pool.write())
        .await
        .expect("the album's expectation is deleted");

    assert_eq!(
        vec![("item".to_owned(), r"Music\Compilation".to_owned())],
        match_folders(&pool).await,
        "the deleted expectation's folders went with it, the other's stayed",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0130_soft_rollback_keeps_every_expectation_and_drops_the_folders() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_MATCH_FOLDERS_VERSION).await;
    let pre_folders = (applied_versions(&pool).await, schema_objects(&pool).await);
    seed(&pool, &SEED_TWO_EXPECTATIONS).await;
    run(&pool).await.expect("0130 applies");
    seed(&pool, &SEED_THEIR_FOLDERS).await;

    run_soft_rollback(&pool, &soft_rollback_through(130)).await;
    let rolled_back = (applied_versions(&pool).await, schema_objects(&pool).await);
    let kept = expectations(&pool).await;
    run(&pool).await.expect("0130 applies again");

    assert_eq!(
        (
            pre_folders,
            vec![("album".to_owned(), 23), ("item".to_owned(), 1)],
            Vec::<(String, String)>::new(),
        ),
        (rolled_back, kept, match_folders(&pool).await),
        "the rollback leaves the versions and schema 0129 left and every expectation's \
             count, and a redeploy makes the table again with no folder",
    );
    pool.close().await;
}

fn unread_since_version() -> i64 {
    MIGRATOR
        .iter()
        .find(|migration| migration.description == "download client unread since")
        .expect("the migration ships")
        .version
}

const SEED_CLIENTS_OF_EVERY_VERDICT: [&str; 1] = [
    "INSERT INTO download_clients
             (id, name, kind, url, auth_kind, enabled, created_at, last_health_check_at, health,
              last_error)
         VALUES
             (1, 'private', 'qbittorrent', 'http://192.168.1.10:8080', 'subnet', 1, 1, 9,
              'unhealthy', 'download-client url host must not be a loopback or private address unless Allow local-network addresses is turned on in Settings → Network'),
             (2, 'private once', 'qbittorrent', 'http://192.168.1.10:8080', 'subnet', 0, 1, 9,
              'unhealthy', 'download-client url host must not be a loopback or private address unless Allow local-network addresses is turned on in Settings → Network & security'),
             (3, 'refused', 'qbittorrent', 'https://a.example', 'subnet', 1, 1, 9, 'unhealthy',
              'download client unreachable: connection refused'),
             (4, 'role', 'soulseek', 'https://b.example', 'api_key', 1, 1, 9, 'unhealthy',
              'slskd refused to reconnect to the Soulseek network'),
             (5, 'healthy', 'sabnzbd', 'https://c.example', 'api_key', 1, 1, 9, 'healthy', NULL),
             (6, 'new', 'nzbget', 'https://d.example', 'password', 1, 1, NULL, NULL, NULL)",
];

async fn verdicts(pool: &Pool) -> Vec<(i64, Option<String>, Option<String>)> {
    sqlx::query_as("SELECT id, health, last_error FROM download_clients ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the clients read")
}

#[tokio::test]
async fn unread_since_starts_empty_and_only_a_refused_address_loses_its_verdict() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, unread_since_version() - 1).await;
    seed(&pool, &SEED_CLIENTS_OF_EVERY_VERDICT).await;
    let before = verdicts(&pool).await;

    run(&pool).await.expect("the migration applies");

    let since: Vec<Option<i64>> = sqlx::query_scalar("SELECT unread_since FROM download_clients")
        .fetch_all(pool.read())
        .await
        .expect("the starts read");
    let expected: Vec<_> = before
        .into_iter()
        .map(|(id, health, error)| match id {
            1 | 2 => (id, None, None),
            _ => (id, health, error),
        })
        .collect();
    assert_eq!(
        (vec![None; 6], expected),
        (since, verdicts(&pool).await),
        "a client refused for its address is judged anew, in either wording; every verdict \
             a Test or slskd's own refusal gave stays",
    );
    pool.close().await;
}

#[tokio::test]
async fn the_unread_since_rollback_clears_what_only_a_test_would_clear_there() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    let version = unread_since_version();
    apply_through_version(&pool, version - 1).await;
    let earlier_schema = schema_objects(&pool).await;
    seed(&pool, &SEED_CLIENTS_OF_EVERY_VERDICT).await;
    run(&pool).await.expect("the migration applies");
    sqlx::query(
        "UPDATE download_clients
                SET health = 'unhealthy', last_error = 'timed out', unread_since = 100
              WHERE id = 5",
    )
    .execute(pool.write())
    .await
    .expect("a client stops answering");
    let before = verdicts(&pool).await;

    let oldest = u32::try_from(version).expect("a version is small");
    run_soft_rollback(&pool, &soft_rollback_through(oldest)).await;
    let rolled_back = (applied_versions(&pool).await, schema_objects(&pool).await);
    let kept = verdicts(&pool).await;
    run(&pool).await.expect("the migration applies again");

    let expected: Vec<_> = before
        .into_iter()
        .map(|(id, health, error)| match id {
            5 => (id, None, None),
            _ => (id, health, error),
        })
        .collect();
    assert_eq!(
        (
            ((1..version).collect::<Vec<_>>(), earlier_schema),
            expected,
            shipped_versions(),
        ),
        (rolled_back, kept, applied_versions(&pool).await),
        "the rollback leaves the schema before it and every other verdict, and a redeploy \
             applies the migration again",
    );
    pool.close().await;
}
