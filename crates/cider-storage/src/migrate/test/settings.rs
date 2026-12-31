use cider_core::Genre;
use sqlx::Row as _;
use tempfile::TempDir;

use crate::pool::Pool;
use crate::repo::{DueLook, LooksDue, PlexLook, PlexLookRepo};
use crate::test_util::at;

use super::super::{MIGRATOR, run};
use super::{
    applied_versions, apply_through_version, insert_file, insert_track, migrated_pool,
    run_soft_rollback, schema_objects, seed_album, seed_artist, seed_track_library,
    soft_rollback_through,
};

// The quorum it held is derived from `watch_accounts` afterwards, so the drop must not disturb that JSON — or any other surviving field — on an upgraded row.
#[tokio::test]
async fn s2_0073_drops_the_quorum_column_and_preserves_the_policy_row() {
    use sqlx::migrate::Migrate as _;

    const PRE_QUORUM_DROP_VERSION: i64 = 72;
    const ACCOUNTS: &str = r#"[{"id":1,"name":"kostovster"},{"id":2,"name":"guest"}]"#;

    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_QUORUM_DROP_VERSION).await;

    sqlx::query(
        "UPDATE cleanup_settings
             SET enabled = 1, report_only = 0, cadence = 'weekly', schedule_time = '04:30',
                 weekday = 6, margin_hours = 72, required_watchers = 2, watch_accounts = ?1
             WHERE id = 1",
    )
    .bind(ACCOUNTS)
    .execute(pool.write())
    .await
    .expect("seed a pre-0073 cleanup policy");

    let mut conn = pool.write().acquire().await.expect("acquire");
    for migration in MIGRATOR.iter() {
        if migration.migration_type.is_down_migration()
            || migration.version <= PRE_QUORUM_DROP_VERSION
        {
            continue;
        }
        conn.apply(&MIGRATOR.table_name, migration)
            .await
            .expect("apply 0073 and later");
    }
    drop(conn);

    let retired = sqlx::query("SELECT required_watchers FROM cleanup_settings")
        .fetch_all(pool.read())
        .await;
    assert!(retired.is_err(), "0073 must drop the retired quorum column");

    let row = sqlx::query(
        "SELECT enabled, report_only, cadence, schedule_time, weekday, margin_hours,
                    watch_accounts
             FROM cleanup_settings WHERE id = 1",
    )
    .fetch_one(pool.read())
    .await
    .expect("the singleton policy row survives the drop");
    assert_eq!(1_i64, row.get::<i64, _>("enabled"));
    assert_eq!(0_i64, row.get::<i64, _>("report_only"));
    assert_eq!("weekly", row.get::<String, _>("cadence"));
    assert_eq!("04:30", row.get::<String, _>("schedule_time"));
    assert_eq!(Some(6_i64), row.get::<Option<i64>, _>("weekday"));
    assert_eq!(72_i64, row.get::<i64, _>("margin_hours"));
    assert_eq!(
        ACCOUNTS,
        row.get::<String, _>("watch_accounts"),
        "the JSON the quorum is now derived from must survive untouched",
    );
    pool.close().await;
}

// Migration 0081: the download policy gains `unmonitor_at_cutoff`, on for an
// existing install as for a fresh one.

const PRE_UNMONITOR_AT_CUTOFF_VERSION: i64 = 80;

async fn download_policy(pool: &Pool) -> (bool, Option<i64>) {
    sqlx::query_as("SELECT unmonitor_at_cutoff, updated_at FROM download_settings WHERE id = 1")
        .fetch_one(pool.read())
        .await
        .expect("download policy")
}

async fn pre_unmonitor_at_cutoff_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_UNMONITOR_AT_CUTOFF_VERSION).await;
    sqlx::query("UPDATE download_settings SET remove_imported_from_client = 1, updated_at = 7")
        .execute(pool.write())
        .await
        .expect("edit the download policy");
    pool
}

#[tokio::test]
async fn s2_0081_turns_unmonitor_at_cutoff_on_and_keeps_the_stored_policy() {
    let dir = TempDir::new().expect("tempdir");
    let pool = pre_unmonitor_at_cutoff_pool(&dir).await;

    run(&pool).await.expect("0081 applies");

    assert_eq!(
        (true, Some(7)),
        download_policy(&pool).await,
        "0081 switches unmonitor-at-cutoff on and leaves the edited policy as it was",
    );
    pool.close().await;
}

// Migration 0087: the singleton `jellyfin_settings` row: the Jellyfin
// server's URL and its API key, encrypted at rest, seeded unconfigured.

// The last migration v0.42.0 ships, before 0087 adds the Jellyfin settings row.
const PRE_JELLYFIN_SETTINGS_VERSION: i64 = 86;

#[tokio::test]
async fn s2_0087_creates_the_singleton_and_seeds_row_1() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_JELLYFIN_SETTINGS_VERSION).await;

    run(&pool).await.expect("0087 applies");
    let strict: i64 =
        sqlx::query_scalar("SELECT strict FROM pragma_table_list('jellyfin_settings')")
            .fetch_one(pool.read())
            .await
            .expect("pragma_table_list lists jellyfin_settings");

    assert_eq!(
        (
            vec![
                ("id".to_owned(), "INTEGER".to_owned(), 0, 1),
                ("url".to_owned(), "TEXT".to_owned(), 0, 0),
                ("api_key_enc".to_owned(), "BLOB".to_owned(), 0, 0),
                ("updated_at".to_owned(), "INTEGER".to_owned(), 0, 0),
            ],
            1,
            vec![(1, None, None, None)],
        ),
        (
            jellyfin_settings_columns(&pool).await,
            strict,
            jellyfin_settings_rows(&pool).await,
        ),
        "0087 creates a STRICT jellyfin_settings table keyed by id with a nullable url, \
             api_key_enc and updated_at, and seeds the one unconfigured row 1",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0087_refuses_a_second_row() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = migrated_pool(&dir).await;

    let refused = sqlx::query("INSERT INTO jellyfin_settings (id) VALUES (2)")
        .execute(pool.write())
        .await
        .map_err(|err| err.to_string());

    assert_eq!(
        (true, vec![(1, None, None, None)]),
        (
            refused.is_err_and(|message| message.contains("CHECK constraint failed")),
            jellyfin_settings_rows(&pool).await,
        ),
        "a second jellyfin_settings row fails the id = 1 CHECK and the singleton stays alone",
    );
    pool.close().await;
}

// The `jellyfin_settings` columns as `(name, declared type, notnull, pk)`.
async fn jellyfin_settings_columns(pool: &Pool) -> Vec<(String, String, i64, i64)> {
    sqlx::query_as(
        "SELECT name, type, \"notnull\", pk FROM pragma_table_info('jellyfin_settings')
             ORDER BY cid",
    )
    .fetch_all(pool.read())
    .await
    .expect("pragma_table_info reads the jellyfin_settings columns")
}

// Every `jellyfin_settings` row as `(id, url, api_key_enc, updated_at)`.
async fn jellyfin_settings_rows(
    pool: &Pool,
) -> Vec<(i64, Option<String>, Option<Vec<u8>>, Option<i64>)> {
    sqlx::query_as("SELECT id, url, api_key_enc, updated_at FROM jellyfin_settings ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the jellyfin_settings rows read")
}

// Migration 0091: the retired MCP server's three tables are dropped.

const PRE_MCP_DROP_VERSION: i64 = 90;

const MCP_OBJECTS: [&str; 4] = [
    "idx_mcp_invocations_token_created",
    "mcp_invocations",
    "mcp_settings",
    "mcp_tokens",
];

#[tokio::test]
async fn s2_0091_drops_the_mcp_tables_and_keeps_every_other_object() {
    use sqlx::migrate::Migrate as _;
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_MCP_DROP_VERSION).await;
    seed_mcp_rows(&pool).await;
    let before = mcp_objects(&pool).await;
    let kept: Vec<_> = schema_objects(&pool)
        .await
        .into_iter()
        .filter(|(_, name, _)| !name.contains("mcp_"))
        .collect();

    // 0091 alone: a later migration may change another object.
    let mut conn = pool.write().acquire().await.expect("acquire");
    for migration in MIGRATOR.iter() {
        if migration.migration_type.is_down_migration()
            || migration.version != PRE_MCP_DROP_VERSION + 1
        {
            continue;
        }
        conn.apply(&MIGRATOR.table_name, migration)
            .await
            .expect("0091 applies");
    }
    drop(conn);

    assert_eq!(
        (MCP_OBJECTS.map(str::to_owned).to_vec(), Vec::new(), kept),
        (
            before,
            mcp_objects(&pool).await,
            schema_objects(&pool).await
        ),
        "0091 drops the three MCP tables, their rows and their index, and leaves \
             every other schema object as it was",
    );
    pool.close().await;
}

async fn seed_mcp_rows(pool: &Pool) {
    for statement in [
        "INSERT INTO mcp_tokens (name, hash, scope, created_at, revoked_at, call_count) \
             VALUES ('claude-desktop', 'abc123', 'read+write', 100, 200, 1)",
        "INSERT INTO mcp_invocations \
             (token_id, tool, outcome, duration_ms, arguments_redacted, created_at) \
             VALUES (1, 'library_search', 'ok', 12, '{\"query\":\"…\"}', 150)",
        "UPDATE mcp_settings SET enabled = 1, updated_at = 300 WHERE id = 1",
    ] {
        sqlx::query(statement)
            .execute(pool.write())
            .await
            .expect("an MCP row seeds");
    }
}

async fn mcp_objects(pool: &Pool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE name LIKE 'mcp\\_%' ESCAPE '\\' \
             OR name LIKE 'idx\\_mcp\\_%' ESCAPE '\\' ORDER BY name",
    )
    .fetch_all(pool.read())
    .await
    .expect("the MCP schema objects read")
}

const PRE_TVDB_KEY_DROP_VERSION: i64 = 92;

const POST_TVDB_KEY_DROP_COLUMNS: [&str; 5] = [
    "id",
    "tmdb_api_key_enc",
    "tmdb_region",
    "musicbrainz_user_agent",
    "updated_at",
];

type MetadataRow = (i64, Vec<u8>, String, String, i64);

async fn tvdb_key_drop_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_TVDB_KEY_DROP_VERSION).await;
    sqlx::query(
        "UPDATE metadata_settings
                SET tmdb_api_key_enc = ?1, tmdb_region = 'GB', tvdb_api_key_enc = ?2,
                    musicbrainz_user_agent = 'cider/0.1 (you@example.com)', updated_at = 7
              WHERE id = 1",
    )
    .bind(vec![1_u8, 2, 3])
    .bind(vec![4_u8, 5, 6])
    .execute(pool.write())
    .await
    .expect("the metadata row takes both keys");
    pool
}

async fn metadata_columns(pool: &Pool) -> Vec<String> {
    sqlx::query_scalar("SELECT name FROM pragma_table_info('metadata_settings') ORDER BY cid")
        .fetch_all(pool.read())
        .await
        .expect("pragma_table_info reads the metadata_settings columns")
}

async fn metadata_row(pool: &Pool) -> MetadataRow {
    sqlx::query_as(
        "SELECT id, tmdb_api_key_enc, tmdb_region, musicbrainz_user_agent, updated_at
             FROM metadata_settings",
    )
    .fetch_one(pool.read())
    .await
    .expect("the one metadata row reads")
}

fn seeded_metadata_row() -> MetadataRow {
    (
        1,
        vec![1_u8, 2, 3],
        "GB".to_owned(),
        "cider/0.1 (you@example.com)".to_owned(),
        7,
    )
}

#[tokio::test]
async fn s2_0093_drops_the_tvdb_key_and_keeps_the_rest_of_the_metadata_row() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = tvdb_key_drop_pool(&dir).await;

    run(&pool).await.expect("0093 applies");

    assert_eq!(
        (
            POST_TVDB_KEY_DROP_COLUMNS.map(str::to_owned).to_vec(),
            seeded_metadata_row(),
        ),
        (metadata_columns(&pool).await, metadata_row(&pool).await),
        "0093 drops the TVDB key column and keeps the TMDB key, region, User-Agent and \
             write time of the one metadata row",
    );
    pool.close().await;
}

const PRE_REMOVE_IMPORTED_DROP_VERSION: i64 = 94;

const POST_REMOVE_IMPORTED_DROP_COLUMNS: [&str; 3] = ["id", "updated_at", "unmonitor_at_cutoff"];

async fn remove_imported_drop_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_REMOVE_IMPORTED_DROP_VERSION).await;
    sqlx::query(
        "UPDATE download_settings
                SET remove_imported_from_client = 1, unmonitor_at_cutoff = 0, updated_at = 7",
    )
    .execute(pool.write())
    .await
    .expect("the download policy takes the operator's edit");
    pool
}

async fn download_settings_columns(pool: &Pool) -> Vec<String> {
    sqlx::query_scalar("SELECT name FROM pragma_table_info('download_settings') ORDER BY cid")
        .fetch_all(pool.read())
        .await
        .expect("pragma_table_info reads the download_settings columns")
}

async fn download_settings_row(pool: &Pool) -> (i64, Option<i64>, bool) {
    sqlx::query_as("SELECT id, updated_at, unmonitor_at_cutoff FROM download_settings")
        .fetch_one(pool.read())
        .await
        .expect("the one download_settings row reads")
}

#[tokio::test]
async fn s2_0095_drops_the_remove_imported_switch_and_keeps_the_rest_of_the_policy() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = remove_imported_drop_pool(&dir).await;

    run(&pool).await.expect("0095 applies");

    assert_eq!(
        (
            POST_REMOVE_IMPORTED_DROP_COLUMNS
                .map(str::to_owned)
                .to_vec(),
            (1, Some(7), false),
        ),
        (
            download_settings_columns(&pool).await,
            download_settings_row(&pool).await,
        ),
        "0095 drops the remove-imported switch and keeps the unmonitor-at-cutoff switch \
             and the write time of the one download_settings row",
    );
    pool.close().await;
}

const PRE_CALENDAR_DROP_VERSION: i64 = 102;

#[tokio::test]
async fn s2_0103_soft_rollback_restores_the_0102_schema_and_the_seed_row() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_CALENDAR_DROP_VERSION).await;
    let pre_drop_schema = schema_objects(&pool).await;
    run(&pool).await.expect("0103 and 0104 apply");

    run_soft_rollback(&pool, &soft_rollback_through(103)).await;
    let seed: Vec<(i64, Option<i64>, Option<i64>)> =
        sqlx::query_as("SELECT id, default_token_expiry_secs, updated_at FROM calendar_settings")
            .fetch_all(pool.read())
            .await
            .expect("the recreated row reads");
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        seed,
    );

    assert_eq!(
        (
            (1..=PRE_CALENDAR_DROP_VERSION).collect::<Vec<_>>(),
            pre_drop_schema,
            vec![(1, None, None)],
        ),
        rolled_back,
        "the rollback leaves versions 1 to 102, exactly the 0102 schema and the seed row \
             0068 wrote",
    );
    pool.close().await;
}

const PRE_COPIES_ACCEPTED_VERSION: i64 = 107;

async fn copies_accepted_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_COPIES_ACCEPTED_VERSION).await;
    sqlx::query(
        "INSERT INTO root_folders (id, path, media_type, created_at)
             VALUES (1, '/library/movies', 'movies', 1), (2, '/music', 'music', 2)",
    )
    .execute(pool.write())
    .await
    .expect("the root folders are seeded");
    pool
}

async fn root_folder_rows(pool: &Pool) -> Vec<(i64, String, String, i64)> {
    sqlx::query_as("SELECT id, path, media_type, created_at FROM root_folders ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the root folders read")
}

#[tokio::test]
async fn s2_0108_starts_every_root_folder_with_no_copies_accepted() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = copies_accepted_pool(&dir).await;

    run(&pool).await.expect("0108 applies");

    let accepted: Vec<(i64, Option<i64>)> =
        sqlx::query_as("SELECT id, copies_accepted_at FROM root_folders ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the root folders read");
    assert_eq!(
        vec![(1, None), (2, None)],
        accepted,
        "no root folder has its copies accepted",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0108_soft_rollback_restores_the_0107_schema_and_keeps_every_root_folder() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = copies_accepted_pool(&dir).await;
    let pre_copies_accepted_schema = schema_objects(&pool).await;
    let roots = root_folder_rows(&pool).await;
    run(&pool).await.expect("0108 applies");
    sqlx::query("UPDATE root_folders SET copies_accepted_at = 50 WHERE id = 2")
        .execute(pool.write())
        .await
        .expect("a root folder's copies are accepted");

    run_soft_rollback(&pool, &soft_rollback_through(108)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        root_folder_rows(&pool).await,
    );
    run(&pool).await.expect("0108 applies again");

    assert_eq!(
        (
            (1..=PRE_COPIES_ACCEPTED_VERSION).collect::<Vec<_>>(),
            pre_copies_accepted_schema,
            roots,
        ),
        rolled_back,
        "the rollback leaves versions 1 to 107, exactly the 0107 schema and every root folder",
    );
    pool.close().await;
}

const PRE_QUORUM_RULE_VERSION: i64 = 130;

const FIVE_ACCOUNTS: &str = r#"[{"id":1,"name":"owner"},{"id":2,"name":"kim"},{"id":3,"name":"Robin"},{"id":4,"name":"alex"},{"id":5,"name":"jo"}]"#;

// An operator's policy: five accounts, Delete watched, a 24-hour wait.
async fn seed_a_five_account_policy(pool: &Pool) {
    sqlx::query(
        "UPDATE cleanup_settings
             SET enabled = 1, report_only = 0, cadence = 'daily', schedule_time = '04:30',
                 weekday = NULL, margin_hours = 24, updated_at = 1700000000, watch_accounts = ?1
             WHERE id = 1",
    )
    .bind(FIVE_ACCOUNTS)
    .execute(pool.write())
    .await
    .expect("the five-account policy is stored");
}

type PolicyRow = (
    i64,
    i64,
    String,
    String,
    Option<i64>,
    i64,
    String,
    Option<i64>,
);

async fn cleanup_policy(pool: &Pool) -> PolicyRow {
    sqlx::query_as(
        "SELECT enabled, report_only, cadence, schedule_time, weekday, margin_hours,
                    watch_accounts, updated_at
             FROM cleanup_settings WHERE id = 1",
    )
    .fetch_one(pool.read())
    .await
    .expect("the cleanup policy reads")
}

async fn quorum_rule(pool: &Pool) -> String {
    sqlx::query_scalar("SELECT watch_quorum_rule FROM cleanup_settings WHERE id = 1")
        .fetch_one(pool.read())
        .await
        .expect("the quorum rule reads")
}

#[tokio::test]
async fn s2_0131_keeps_every_stored_cleanup_policy_at_least_half() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_QUORUM_RULE_VERSION).await;
    seed_a_five_account_policy(&pool).await;
    let before = cleanup_policy(&pool).await;

    run(&pool).await.expect("0131 applies");
    let third_rule =
        sqlx::query("UPDATE cleanup_settings SET watch_quorum_rule = 'three' WHERE id = 1")
            .execute(pool.write())
            .await;

    assert_eq!(
        (before, "half".to_owned(), true),
        (
            cleanup_policy(&pool).await,
            quorum_rule(&pool).await,
            third_rule.is_err()
        ),
        "the upgraded policy keeps every column and reads at least half, and the rule takes \
             no third value",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0131_soft_rollback_keeps_the_policy_and_drops_the_rule() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_QUORUM_RULE_VERSION).await;
    let pre_rule = (applied_versions(&pool).await, schema_objects(&pool).await);
    seed_a_five_account_policy(&pool).await;
    run(&pool).await.expect("0131 applies");
    sqlx::query("UPDATE cleanup_settings SET watch_quorum_rule = 'any_two' WHERE id = 1")
        .execute(pool.write())
        .await
        .expect("the operator chooses any two");
    let policy = cleanup_policy(&pool).await;

    run_soft_rollback(&pool, &soft_rollback_through(131)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        cleanup_policy(&pool).await,
    );
    run(&pool).await.expect("0131 applies again");

    assert_eq!(
        ((pre_rule.0, pre_rule.1, policy), "half".to_owned()),
        (rolled_back, quorum_rule(&pool).await),
        "the rollback leaves the versions and schema 0130 left and the whole policy, and a \
             redeploy reads at least half again",
    );
    pool.close().await;
}

// Migration 0138: whether cider tidies up the music folders is a singleton
// settings row, off, and a scan run counts the albums it tidied up.

const PRE_LIBRARY_SETTINGS_VERSION: i64 = 137;

#[tokio::test]
async fn the_library_settings_come_switched_off_and_go_leaving_every_scan_and_track() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_LIBRARY_SETTINGS_VERSION).await;
    seed_track_library(&pool).await;
    for statement in [
        "UPDATE tracks SET artist_credit = 'Artist ' || id",
        "UPDATE scan_run SET state = 'completed', started_at = 1, finished_at = 2, cursor = '{}',
                total_seen = 9, confident = 7, needs_review = 1, no_match = 1, updated_at = 2",
    ] {
        sqlx::query(statement)
            .execute(pool.write())
            .await
            .expect("the library holds a scan and credits");
    }
    let earlier = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        scanned(&pool).await,
        credited(&pool).await,
    );

    run(&pool).await.expect("0138 applies");
    let seeded: (i64, Option<i64>, i64) = sqlx::query_as(
        "SELECT tidy_music_folders, l.updated_at, tidied_albums
             FROM library_settings l, scan_run",
    )
    .fetch_one(pool.read())
    .await
    .expect("one row of each");
    let mut taken = Vec::new();
    for statement in [
        "UPDATE library_settings SET tidy_music_folders = 1, updated_at = 3",
        "UPDATE library_settings SET tidy_music_folders = 2",
        "INSERT INTO library_settings (id) VALUES (2)",
        "UPDATE scan_run SET tidied_albums = 5",
    ] {
        taken.push(sqlx::query(statement).execute(pool.write()).await.is_ok());
    }
    let oldest = u32::try_from(PRE_LIBRARY_SETTINGS_VERSION + 1).expect("a version is small");
    run_soft_rollback(&pool, &soft_rollback_through(oldest)).await;

    assert_eq!(
        ((0, None, 0), vec![true, false, false, true], earlier),
        (
            seeded,
            taken,
            (
                applied_versions(&pool).await,
                schema_objects(&pool).await,
                scanned(&pool).await,
                credited(&pool).await,
            ),
        ),
        "the switch is off and nothing tidied up, the one row takes on or off alone, and the \
             rollback drops both with every other column and row kept, 0137's too",
    );
    pool.close().await;
}

// The scan's row as `(state, cursor, total_seen, confident, needs_review, no_match, updated_at)`.
type ScannedTuple = (String, Option<String>, i64, i64, i64, i64, Option<i64>);

async fn scanned(pool: &Pool) -> Vec<ScannedTuple> {
    sqlx::query_as(
        "SELECT state, cursor, total_seen, confident, needs_review, no_match, updated_at
             FROM scan_run",
    )
    .fetch_all(pool.read())
    .await
    .expect("the scan's row reads")
}

async fn credited(pool: &Pool) -> Vec<(i64, Option<String>)> {
    sqlx::query_as("SELECT id, artist_credit FROM tracks ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the credits read")
}

// Migration 0140: whether cider writes its names into the songs is a switch of
// its own, off; each file can keep the mark of the names it was last looked at
// with; and a scan run counts the songs it wrote names into.

const PRE_SONG_NAMES_VERSION: i64 = 139;

#[tokio::test]
async fn writing_names_into_songs_comes_switched_off_and_goes_leaving_every_row() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_SONG_NAMES_VERSION).await;
    seed_track_library(&pool).await;
    for statement in [
        "UPDATE library_settings SET tidy_music_folders = 1, updated_at = 3",
        "UPDATE scan_run SET state = 'completed', started_at = 1, finished_at = 2, cursor = '{}',
                total_seen = 9, confident = 7, needs_review = 1, no_match = 1, tidied_albums = 5,
                updated_at = 2",
    ] {
        sqlx::query(statement)
            .execute(pool.write())
            .await
            .expect("the library holds a scan and a choice");
    }
    let earlier = (applied_versions(&pool).await, schema_objects(&pool).await);
    let rows = (
        tidying(&pool).await,
        scanned(&pool).await,
        recorded_files(&pool).await,
    );

    run(&pool).await.expect("0140 applies");
    let upgraded = (
        tidying(&pool).await,
        scanned(&pool).await,
        recorded_files(&pool).await,
    );
    let start: (i64, i64, i64) = sqlx::query_as(
        "SELECT tag_music_files, named_songs, (SELECT count(names_mark) FROM track_files)
             FROM library_settings, scan_run",
    )
    .fetch_one(pool.read())
    .await
    .expect("one row of each");
    let mut taken = Vec::new();
    for statement in [
        "UPDATE library_settings SET tag_music_files = 1",
        "UPDATE library_settings SET tag_music_files = 2",
        "UPDATE scan_run SET named_songs = 7",
        "UPDATE track_files SET names_mark = zeroblob(32)",
        "UPDATE track_files SET names_mark = zeroblob(31)",
        "UPDATE track_files SET names_mark = '01234567890123456789012345678901'",
    ] {
        taken.push(sqlx::query(statement).execute(pool.write()).await.is_ok());
    }
    let oldest = u32::try_from(PRE_SONG_NAMES_VERSION + 1).expect("a version is small");
    run_soft_rollback(&pool, &soft_rollback_through(oldest)).await;

    assert_eq!(
        (
            rows.clone(),
            (0, 0, 0),
            vec![true, false, true, true, false, false],
            (earlier, rows),
        ),
        (
            upgraded,
            start,
            taken,
            (
                (applied_versions(&pool).await, schema_objects(&pool).await),
                (
                    tidying(&pool).await,
                    scanned(&pool).await,
                    recorded_files(&pool).await,
                ),
            ),
        ),
        "the switch is off, no song is named or looked at, a mark is 32 bytes or none, and the \
             rollback drops the three columns with every other column and row kept",
    );
    pool.close().await;
}

// The tidy-up's switch, when it was set, and how many albums the last scan tidied up.
async fn tidying(pool: &Pool) -> (i64, Option<i64>, i64) {
    sqlx::query_as(
        "SELECT tidy_music_folders, l.updated_at, tidied_albums FROM library_settings l, scan_run",
    )
    .fetch_one(pool.read())
    .await
    .expect("one row of each")
}

async fn recorded_files(pool: &Pool) -> Vec<(i64, i64, String, i64, Option<String>, i64)> {
    sqlx::query_as(
        "SELECT id, track_id, path, size_bytes, quality, imported_at FROM track_files ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("the files read")
}

const PLEX_LOOKS_VERSION: u32 = 142;

#[tokio::test]
async fn the_plex_looks_come_switched_off_and_empty_and_go_leaving_the_settings_and_albums() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, i64::from(PLEX_LOOKS_VERSION) - 1).await;
    let artist = seed_artist(&pool, "83d91898-7763-47d7-b03b-b92132375c47").await;
    let album = seed_album(&pool, artist, "f22942a1-6f70-4f48-866e-238cb2308fb1").await;
    sqlx::query("UPDATE plex_settings SET url = 'http://192.0.2.10:32400', music_section = '7'")
        .execute(pool.write())
        .await
        .expect("a Plex server is saved");
    let earlier = (applied_versions(&pool).await, schema_objects(&pool).await);

    run(&pool).await.expect("0142 applies");
    let at_first: (i64, i64) = sqlx::query_as(
        "SELECT genres_and_covers, (SELECT count(*) FROM plex_looks) FROM plex_settings",
    )
    .fetch_one(pool.read())
    .await
    .expect("the one row");
    sqlx::query(
        "INSERT INTO plex_looks (album_id, cover_put_up, seen, asked, next_at)
         VALUES (?1, 0, '', 1, 5)",
    )
    .bind(album)
    .execute(pool.write())
    .await
    .expect("a look");
    let mut taken = Vec::new();
    for statement in [
        "UPDATE plex_settings SET genres_and_covers = 1",
        "UPDATE plex_settings SET genres_and_covers = 2",
        "UPDATE plex_looks SET cover_put_up = 1",
        "UPDATE plex_looks SET cover_put_up = 2",
    ] {
        taken.push(sqlx::query(statement).execute(pool.write()).await.is_ok());
    }
    run_soft_rollback(&pool, &soft_rollback_through(PLEX_LOOKS_VERSION)).await;
    let kept: (String, String, i64) = sqlx::query_as(
        "SELECT url, music_section, (SELECT count(*) FROM albums) FROM plex_settings",
    )
    .fetch_one(pool.read())
    .await
    .expect("the settings read");

    assert_eq!(
        (
            (0, 0),
            vec![true, false, true, false],
            earlier,
            ("http://192.0.2.10:32400".to_owned(), "7".to_owned(), 1),
        ),
        (
            at_first,
            taken,
            (applied_versions(&pool).await, schema_objects(&pool).await),
            kept,
        ),
        "the switch is off, it and a cover's mark take on or off alone, and the rollback keeps \
             the server and the album",
    );
    pool.close().await;
}

const PLEX_LOOKS_ONCE_MORE_VERSION: u32 = 144;

#[tokio::test]
async fn an_album_whose_cover_cider_did_not_put_up_is_looked_at_once_more_its_covers_sought_anew() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, i64::from(PLEX_LOOKS_ONCE_MORE_VERSION) - 1).await;
    let albums = seed_albums_of_a_song(&pool).await;
    let put_up = PlexLook {
        entry: Some("101".to_owned()),
        cover_put_up: true,
        ..PlexLook::default()
    };
    let sought_in_vain = PlexLook {
        entry: Some("102".to_owned()),
        genre: Some(vec![Genre::listed("house").expect("a genre")]),
        covers_sought_at: Some(at(50)),
        ..PlexLook::default()
    };
    let left_as_wide = PlexLook {
        entry: Some("103".to_owned()),
        ..PlexLook::default()
    };
    let looks = [&put_up, &sought_in_vain, &left_as_wide];
    let repo = PlexLookRepo::new(&pool);
    for (album, look) in albums_due(&repo, 100).await.iter().zip(looks) {
        repo.record(album, look, at(2_000)).await.expect("a look");
    }
    let earlier = applied_versions(&pool).await;
    let due_before = looks_due(&repo, 1_000).await;

    run(&pool).await.expect("0144 applies");
    let (at_once, in_time) = (looks_due(&repo, 1_000).await, looks_due(&repo, 2_000).await);
    run_soft_rollback(&pool, &soft_rollback_through(PLEX_LOOKS_ONCE_MORE_VERSION)).await;

    let sought_anew = PlexLook {
        covers_sought_at: None,
        ..sought_in_vain
    };
    let expected = [
        (albums[1], Some(sought_anew)),
        (albums[2], Some(left_as_wide)),
        (albums[0], Some(put_up)),
    ];
    assert_eq!((vec![], &expected[..2]), (due_before, at_once.as_slice()));
    assert_eq!(
        expected.as_slice(),
        in_time,
        "a cover cider put up stays on record, and its album waits for its time",
    );
    assert_eq!(
        (earlier, in_time),
        (applied_versions(&pool).await, looks_due(&repo, 2_000).await),
        "the rollback changes no row",
    );
    pool.close().await;
}

// Three albums a look can be due for: each holds a song, and its votes were read.
async fn seed_albums_of_a_song(pool: &Pool) -> Vec<i64> {
    let artist = seed_artist(pool, "83d91898-7763-47d7-b03b-b92132375c47").await;
    let mut albums = Vec::new();
    for release_group in [
        "f22942a1-6f70-4f48-866e-238cb2308fb1",
        "f22942a1-6f70-4f48-866e-238cb2308fb2",
        "f22942a1-6f70-4f48-866e-238cb2308fb3",
    ] {
        let album = seed_album(pool, artist, release_group).await;
        let track = insert_track(pool, album, None, 1, 1, "Airbag").await;
        insert_file(pool, track, &format!("/data/music/{album}/01 Airbag.flac")).await;
        albums.push(album);
    }
    sqlx::query("UPDATE albums SET genre_votes = '[]', genres_picked_over = 'files []'")
        .execute(pool.write())
        .await
        .expect("the votes are read");
    albums
}

async fn albums_due(repo: &PlexLookRepo<'_>, now: i64) -> Vec<DueLook> {
    let when = LooksDue {
        now: at(now),
        settled_before: at(now),
        unvoted_since: at(0),
    };
    repo.due(when, 10).await.expect("the due albums")
}

async fn looks_due(repo: &PlexLookRepo<'_>, now: i64) -> Vec<(i64, Option<PlexLook>)> {
    let due = albums_due(repo, now).await;
    due.into_iter()
        .map(|album| (album.album_id, album.last))
        .collect()
}
