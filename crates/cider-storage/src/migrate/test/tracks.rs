use tempfile::TempDir;

use crate::pool::Pool;

use super::super::{MIGRATOR, run};
use super::{
    PRE_FILE_GRAB_LINK_VERSION, applied_versions, apply_through_version, fk_check_is_empty,
    insert_file, insert_track, migrated_pool, query_plan, run_soft_rollback, schema_objects,
    seed_album, seed_artist, seed_track_library, soft_rollback_through, track_tuples,
};

// Migration 0075: `tracks.mb_id` is the MusicBrainz *recording* id and
// must not be globally UNIQUE — two albums can share a recording. Track
// identity is the `(album_id, disc_number, track_number)` slot. Dropping the
// column constraint needs a STRICT rebuild of `tracks`, the first rebuilt
// table with FK children (`track_files`, `track_history`, both ON DELETE
// CASCADE), so every test below seeds at the pre-rebuild schema and checks
// the children survive.

const PRE_TRACK_REBUILD_VERSION: i64 = 74;

const TRACK_REBUILD_VERSION: i64 = 75;

// A `track_files` row as `(id, track_id, path, size_bytes, quality, parsed, imported_at)`.
type TrackFileTuple = (i64, i64, String, i64, Option<String>, Option<String>, i64);

// A `track_history` row as `(id, track_id, kind, release_title, created_at)`.
type TrackHistoryTuple = (i64, i64, String, Option<String>, i64);

#[tokio::test]
async fn s2_0075_same_recording_on_two_albums_is_accepted() {
    const RECORDING: &str = "a1b2c3d4-0000-4000-8000-000000000001";

    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let artist_id = seed_artist(&pool, "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await;
    let first_album = seed_album(&pool, artist_id, "f22942a1-6f70-4f48-866e-238cb2308fbd").await;
    let second_album = seed_album(&pool, artist_id, "a1111111-2222-4333-8444-555555555555").await;
    insert_track(&pool, first_album, Some(RECORDING), 1, 1, "Airbag").await;

    let second = sqlx::query(
        "INSERT INTO tracks (album_id, mb_id, disc_number, track_number, title)
             VALUES (?1, ?2, 1, 1, 'Airbag')",
    )
    .bind(second_album)
    .bind(RECORDING)
    .execute(pool.write())
    .await;

    assert!(
        second.is_ok(),
        "a recording already on one album must be accepted on another album — track \
             identity is the album slot, not the recording: {second:?}",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0075_rebuild_preserves_every_track_file_and_history_row() {
    let dir = TempDir::new().expect("tempdir");
    let pool = pre_track_rebuild_pool(&dir).await;
    seed_track_library(&pool).await;
    let before = (
        track_tuples(&pool).await,
        track_file_tuples(&pool).await,
        track_history_tuples(&pool).await,
    );

    drop(apply_track_rebuild(&pool).await);

    let after = (
        track_tuples(&pool).await,
        track_file_tuples(&pool).await,
        track_history_tuples(&pool).await,
    );
    assert_eq!(
        before, after,
        "the rebuild must carry every tracks / track_files / track_history row across \
             unchanged, including every file of a multi-file track",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0075_slot_stays_unique() {
    let dir = TempDir::new().expect("tempdir");
    let pool = pre_track_rebuild_pool(&dir).await;
    let library = seed_track_library(&pool).await;

    drop(apply_track_rebuild(&pool).await);

    let dup = sqlx::query(
        "INSERT INTO tracks (album_id, mb_id, disc_number, track_number, title)
             VALUES (?1, NULL, 1, 1, 'Another Track 1')",
    )
    .bind(library.album_id)
    .execute(pool.write())
    .await;
    assert!(
        dup.is_err(),
        "the rebuilt tracks table must still reject a second track at the same \
             (album_id, disc_number, track_number) slot",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0075_children_reference_the_rebuilt_tracks_and_still_cascade() {
    let dir = TempDir::new().expect("tempdir");
    let pool = pre_track_rebuild_pool(&dir).await;
    let library = seed_track_library(&pool).await;

    // Through 0076 only: 0077 gives track_files a second parent,
    // grab_history, which the 0075 shape asserted here predates.
    drop(apply_track_rebuild_through(&pool, PRE_FILE_GRAB_LINK_VERSION).await);

    let file_parent = foreign_key_targets(&pool, "track_files").await;
    let history_parent = foreign_key_targets(&pool, "track_history").await;
    sqlx::query("DELETE FROM tracks WHERE id = ?1")
        .bind(library.multi_file_track_id)
        .execute(pool.write())
        .await
        .expect("delete the multi-file track");
    let files_left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM track_files WHERE track_id = ?1")
            .bind(library.multi_file_track_id)
            .fetch_one(pool.read())
            .await
            .expect("file count");
    let history_left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM track_history WHERE track_id = ?1")
            .bind(library.multi_file_track_id)
            .fetch_one(pool.read())
            .await
            .expect("history count");

    let tracks_cascade = vec![("tracks".to_owned(), "CASCADE".to_owned())];
    assert_eq!(
        (tracks_cascade.clone(), tracks_cascade, 0, 0),
        (file_parent, history_parent, files_left, history_left),
        "track_files and track_history must reference the rebuilt `tracks` ON DELETE \
             CASCADE, so deleting a track still removes its files and history",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0075_foreign_key_check_is_empty_and_leaves_no_scratch_tables() {
    let dir = TempDir::new().expect("tempdir");
    let pool = pre_track_rebuild_pool(&dir).await;
    seed_track_library(&pool).await;

    let mut conn = apply_track_rebuild(&pool).await;

    let temp_tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_temp_master WHERE type = 'table'")
            .fetch_all(&mut *conn)
            .await
            .expect("temp schema on the migrating connection");
    drop(conn);
    let scratch_tables = [scratch_track_tables(&pool).await, temp_tables].concat();
    assert_eq!(
        (true, Vec::<String>::new()),
        (fk_check_is_empty(&pool).await, scratch_tables),
        "after the rebuild PRAGMA foreign_key_check must be empty and no *_new or TEMP \
             scratch table may remain",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0075_recreates_the_track_indexes() {
    let dir = TempDir::new().expect("tempdir");
    let pool = pre_track_rebuild_pool(&dir).await;
    seed_track_library(&pool).await;

    drop(apply_track_rebuild(&pool).await);

    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master
             WHERE type = 'index'
               AND tbl_name IN ('tracks', 'track_files', 'track_history')
               AND name NOT LIKE 'sqlite_autoindex_%'
             ORDER BY name",
    )
    .fetch_all(pool.read())
    .await
    .expect("track index names");
    let history_plan = query_plan(
        &pool,
        "SELECT id FROM track_history WHERE track_id = 1 ORDER BY created_at DESC",
    )
    .await;
    assert_eq!(
        (
            vec![
                "idx_track_files_track_id".to_owned(),
                "idx_track_history_track_created".to_owned(),
                "idx_tracks_album_id".to_owned(),
                "idx_tracks_mb_id".to_owned(),
            ],
            true,
        ),
        (
            indexes,
            history_plan.contains("idx_track_history_track_created"),
        ),
        "the rebuild must recreate the three track indexes, add a non-unique mb_id \
             index, and the per-track history read must use its index; plan: {history_plan}",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0075_stamps_undamaged_albums_and_leaves_gapped_and_trackless_null() {
    let dir = TempDir::new().expect("tempdir");
    let pool = pre_track_rebuild_pool(&dir).await;
    let artist_id = seed_artist(&pool, "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await;
    let complete = seed_album(&pool, artist_id, "f22942a1-6f70-4f48-866e-238cb2308fbd").await;
    let gapped = seed_album(&pool, artist_id, "a1111111-2222-4333-8444-555555555555").await;
    let trackless = seed_album(&pool, artist_id, "c0000000-0000-4000-8000-00000000000c").await;
    let multi_disc = seed_album(&pool, artist_id, "d0000000-0000-4000-8000-00000000000d").await;
    let second_disc_gapped =
        seed_album(&pool, artist_id, "e0000000-0000-4000-8000-00000000000e").await;
    let missing_first = seed_album(&pool, artist_id, "f0000000-0000-4000-8000-00000000000f").await;
    let missing_disc = seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a1").await;
    let starts_on_disc_two =
        seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a2").await;
    let pregap_gapped = seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a5").await;
    let pregap_whole = seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a6").await;
    for (album_id, disc, number) in [
        (complete, 1, 1),
        (complete, 1, 2),
        (complete, 1, 3),
        (gapped, 1, 1),
        (gapped, 1, 3),
        (multi_disc, 1, 1),
        (multi_disc, 1, 2),
        (multi_disc, 2, 1),
        (multi_disc, 2, 2),
        (multi_disc, 2, 3),
        (second_disc_gapped, 1, 1),
        (second_disc_gapped, 1, 2),
        (second_disc_gapped, 2, 1),
        (second_disc_gapped, 2, 3),
        (missing_first, 1, 2),
        (missing_first, 1, 3),
        (missing_disc, 1, 1),
        (missing_disc, 1, 2),
        (missing_disc, 3, 1),
        (missing_disc, 3, 2),
        (starts_on_disc_two, 2, 1),
        (starts_on_disc_two, 2, 2),
        (pregap_gapped, 1, 0),
        (pregap_gapped, 1, 1),
        (pregap_gapped, 1, 2),
        (pregap_gapped, 1, 3),
        (pregap_gapped, 1, 4),
        (pregap_gapped, 1, 6),
        (pregap_gapped, 1, 7),
        (pregap_gapped, 1, 8),
        (pregap_gapped, 1, 9),
        (pregap_whole, 1, 0),
        (pregap_whole, 1, 1),
        (pregap_whole, 1, 2),
    ] {
        insert_track(&pool, album_id, None, disc, number, "Track").await;
    }

    drop(apply_track_rebuild(&pool).await);

    let stamps: Vec<(i64, Option<i64>)> =
        sqlx::query_as("SELECT id, tracks_refreshed_at FROM albums ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("album stamps");
    assert_eq!(
        vec![
            (complete, Some(0)),
            (gapped, None),
            (trackless, None),
            (multi_disc, Some(0)),
            (second_disc_gapped, None),
            (missing_first, None),
            (missing_disc, None),
            (starts_on_disc_two, None),
            (pregap_gapped, None),
            (pregap_whole, Some(0)),
        ],
        stamps,
        "0075 must stamp 0 on every album whose tracks number 1..highest on every disc \
             (a pregap track 0 aside) of discs numbered from 1, and leave gapped, \
             track-less and disc-gapped albums NULL for the refresh loop to repair",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0075_leaves_albums_null_whose_home_folder_holds_another_tracks_file() {
    let dir = TempDir::new().expect("tempdir");
    let pool = pre_track_rebuild_pool(&dir).await;
    let artist_id = seed_artist(&pool, "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await;
    let surplus_owner = seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a3").await;
    let surplus_home = seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a4").await;
    let lodger = seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a7").await;
    let lodging_home = seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a8").await;
    // `surplus_owner`'s one track holds its own file plus a second file
    // that sits in `surplus_home`'s folder:
    // `surplus_home` is missing the slot that file belongs to.
    let merged = insert_track(&pool, surplus_owner, None, 1, 1, "Airbag").await;
    insert_file(
        &pool,
        merged,
        "/data/music/Radiohead/OK Computer/01 Airbag.flac",
    )
    .await;
    insert_file(
        &pool,
        merged,
        "/data/music/Radiohead/Airbag EP/02 Airbag.flac",
    )
    .await;
    let intro = insert_track(&pool, surplus_home, None, 1, 1, "Lucky").await;
    insert_file(
        &pool,
        intro,
        "/data/music/Radiohead/Airbag EP/01 Lucky.flac",
    )
    .await;
    // `lodger`'s only file is `lodging_home`'s file for a shared recording:
    // it is recorded on `lodger`'s file-less track. Both albums
    // look whole, yet `lodging_home` misses the slot that file belongs to.
    let borrowed = insert_track(&pool, lodger, None, 1, 1, "Borrowed").await;
    insert_file(
        &pool,
        borrowed,
        "/data/music/Radiohead/Lodging Home/03 Borrowed.flac",
    )
    .await;
    for (number, file) in [(1, "01 First.flac"), (2, "02 Second.flac")] {
        let track = insert_track(&pool, lodging_home, None, 1, number, "Track").await;
        insert_file(
            &pool,
            track,
            &format!("/data/music/Radiohead/Lodging Home/{file}"),
        )
        .await;
    }

    drop(apply_track_rebuild(&pool).await);

    let stamps: Vec<(i64, Option<i64>)> =
        sqlx::query_as("SELECT id, tracks_refreshed_at FROM albums ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("album stamps");
    assert_eq!(
        vec![
            (surplus_owner, Some(0)),
            (surplus_home, None),
            (lodger, None),
            (lodging_home, None),
        ],
        stamps,
        "0075 must leave NULL an album whose home folder holds a track's second file \
             or another album's only file, and any album homed in such a folder, while an \
             album whose second file lies elsewhere stays stamped 0",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0075_an_orphaned_child_row_aborts_atomically() {
    use sqlx::ConnectOptions as _;
    use sqlx::Connection as _;

    let dir = TempDir::new().expect("tempdir");
    let pool = pre_track_rebuild_pool(&dir).await;
    seed_track_library(&pool).await;
    // The pool enforces foreign keys, so the dangling row needs its own
    // connection with enforcement off — the state a pre-FK-era DB can hold.
    let mut unchecked = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.path().join("c.db"))
        .foreign_keys(false)
        .connect()
        .await
        .expect("open an FK-unchecked connection");
    sqlx::query(
        "INSERT INTO track_files (track_id, path, size_bytes, imported_at)
             VALUES (987654, '/data/music/orphan.flac', 1, 1)",
    )
    .execute(&mut unchecked)
    .await
    .expect("seed a track_files row whose track does not exist");
    unchecked
        .close()
        .await
        .expect("close the unchecked connection");
    let schema_before = track_table_schema(&pool).await;
    let files_before = track_file_tuples(&pool).await;

    let failed_version = apply_after_pre_rebuild_until_failure(&pool).await;

    assert_eq!(
        (
            Some(TRACK_REBUILD_VERSION),
            schema_before,
            files_before,
            Vec::<String>::new(),
            false,
        ),
        (
            failed_version,
            track_table_schema(&pool).await,
            track_file_tuples(&pool).await,
            scratch_track_tables(&pool).await,
            tracks_refreshed_at_exists(&pool).await,
        ),
        "a dangling track_files row must fail 0075 and roll it back whole: the old track \
             tables and rows intact, no *_new tables, and no stamp column",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0075_an_unexpected_column_aborts_on_the_named_schema_guard() {
    let dir = TempDir::new().expect("tempdir");
    let pool = pre_track_rebuild_pool(&dir).await;
    seed_track_library(&pool).await;
    // A column a later migration adds to a child table, applied before 0075:
    // the rebuild recreates the 0034 shape, so it must refuse rather than
    // drop the column and its values.
    sqlx::query("ALTER TABLE track_files ADD COLUMN grab_id INTEGER")
        .execute(pool.write())
        .await
        .expect("add the foreign column");
    sqlx::query("UPDATE track_files SET grab_id = id * 10")
        .execute(pool.write())
        .await
        .expect("fill the foreign column");
    let schema_before = track_table_schema(&pool).await;
    let grab_ids_before = grab_ids(&pool).await;

    let failure = first_failure_after_pre_rebuild(&pool).await;

    assert_eq!(
        (
            Some((TRACK_REBUILD_VERSION, true)),
            schema_before,
            grab_ids_before,
            Vec::<String>::new(),
            false,
        ),
        (
            failure.map(|(version, message)| {
                (version, message.contains("tracks_rebuild_schema_shape"))
            }),
            track_table_schema(&pool).await,
            grab_ids(&pool).await,
            scratch_track_tables(&pool).await,
            tracks_refreshed_at_exists(&pool).await,
        ),
        "an unexpected track_files column must fail 0075 on the schema-shape guard \
             and roll it back whole: schema, the column's values, no *_new tables, no stamp \
             column",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0075_the_schema_guard_refuses_an_extra_index_trigger_or_referrer() {
    let mut outcomes = Vec::new();
    for setup in [
        "CREATE INDEX idx_track_files_path_size ON track_files (path, size_bytes)",
        "CREATE TRIGGER track_touched AFTER UPDATE ON tracks BEGIN SELECT 1; END",
        "CREATE TABLE track_notes (
                 id       INTEGER PRIMARY KEY,
                 track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE
             ) STRICT",
    ] {
        let dir = TempDir::new().expect("tempdir");
        let pool = pre_track_rebuild_pool(&dir).await;
        seed_track_library(&pool).await;
        sqlx::query(setup)
            .execute(pool.write())
            .await
            .expect("add what the rebuild does not recreate");
        outcomes.push(
            first_failure_after_pre_rebuild(&pool)
                .await
                .map(|(version, message)| {
                    (version, message.contains("tracks_rebuild_schema_shape"))
                }),
        );
        pool.close().await;
    }

    assert_eq!(
        vec![Some((TRACK_REBUILD_VERSION, true)); 3],
        outcomes,
        "an extra index, a trigger on a rebuilt table, or another table referencing \
             tracks must each fail 0075 on the schema-shape guard",
    );
}

// Migration 0137: a track stores the artists MusicBrainz credits it to
// (`tracks.artist_credit`), NULL where they are not known.

const TRACK_ARTIST_CREDIT_VERSION: i64 = 137;

#[tokio::test]
async fn a_track_s_artist_credit_comes_and_goes_and_every_track_stays() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, TRACK_ARTIST_CREDIT_VERSION - 1).await;
    seed_track_library(&pool).await;
    let earlier = (applied_versions(&pool).await, schema_objects(&pool).await);
    let rows = (
        track_tuples(&pool).await,
        track_file_tuples(&pool).await,
        track_history_tuples(&pool).await,
    );

    run(&pool).await.expect("0137 applies");
    let credits: Vec<Option<String>> = sqlx::query_scalar("SELECT artist_credit FROM tracks")
        .fetch_all(pool.read())
        .await
        .expect("the credits read");
    let mut taken = Vec::new();
    for credit in ["Artist A feat. Artist B", ""] {
        taken.push(
            sqlx::query("UPDATE tracks SET artist_credit = ?1")
                .bind(credit)
                .execute(pool.write())
                .await
                .is_ok(),
        );
    }
    let oldest = u32::try_from(TRACK_ARTIST_CREDIT_VERSION).expect("a version is small");
    run_soft_rollback(&pool, &soft_rollback_through(oldest)).await;

    assert_eq!(
        (vec![None; rows.0.len()], vec![true, false], earlier, rows),
        (
            credits,
            taken,
            (applied_versions(&pool).await, schema_objects(&pool).await),
            (
                track_tuples(&pool).await,
                track_file_tuples(&pool).await,
                track_history_tuples(&pool).await,
            ),
        ),
        "every stored track starts with no credit, an empty one is refused, and the rollback \
             drops the column alone",
    );
    pool.close().await;
}

// Migration 0139: the old names of an album's files that are still to go
// (`left_names`), none at first.

const LEFT_NAMES_VERSION: i64 = 139;

#[tokio::test]
async fn the_names_still_to_go_come_empty_and_go_leaving_every_file() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, LEFT_NAMES_VERSION - 1).await;
    seed_track_library(&pool).await;
    let earlier = (applied_versions(&pool).await, schema_objects(&pool).await);
    let files = track_file_tuples(&pool).await;

    run(&pool).await.expect("0139 applies");
    let mut taken = Vec::new();
    // The album, the old name, the one that stands and whether it is a copy.
    for (album, name, stands, equal_copy) in [
        ("1", "x'2f61'", "x'2f62'", "0"),
        ("1", "x'2f61'", "x'2f63'", "0"),
        ("1", "x'2f64'", "x'2f64'", "0"),
        ("1", "x'2f65'", "x'2f62'", "2"),
        ("1", "'/f'", "x'2f62'", "0"),
        ("99", "x'2f67'", "x'2f62'", "0"),
    ] {
        let statement = format!(
            "INSERT INTO left_names (album_id, name, stands, equal_copy)
                 VALUES ({album}, {name}, {stands}, {equal_copy})"
        );
        taken.push(
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .execute(pool.write())
                .await
                .is_ok(),
        );
    }
    let oldest = u32::try_from(LEFT_NAMES_VERSION).expect("a version is small");
    run_soft_rollback(&pool, &soft_rollback_through(oldest)).await;

    assert_eq!(
        (
            vec![true, false, false, false, false, false],
            earlier,
            files
        ),
        (
            taken,
            (applied_versions(&pool).await, schema_objects(&pool).await),
            track_file_tuples(&pool).await,
        ),
        "a name goes once, never for itself, as a link or a copy, as bytes and for an album \
             there is, and the rollback drops the table alone",
    );
    pool.close().await;
}

async fn pre_track_rebuild_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_TRACK_REBUILD_VERSION).await;
    pool
}

// The preservation checks also hold on an untouched DB, so without this gate they could never be red.
async fn apply_track_rebuild(pool: &Pool) -> sqlx::pool::PoolConnection<sqlx::Sqlite> {
    apply_track_rebuild_through(pool, i64::MAX).await
}

async fn apply_track_rebuild_through(
    pool: &Pool,
    last_version: i64,
) -> sqlx::pool::PoolConnection<sqlx::Sqlite> {
    use sqlx::migrate::Migrate as _;
    let mut conn = pool.write().acquire().await.expect("acquire");
    for migration in MIGRATOR.iter() {
        if migration.migration_type.is_down_migration()
            || migration.version <= PRE_TRACK_REBUILD_VERSION
            || last_version < migration.version
        {
            continue;
        }
        conn.apply(&MIGRATOR.table_name, migration)
            .await
            .expect("apply 0075 and later");
    }
    assert!(
        tracks_refreshed_at_exists(pool).await,
        "0075 precondition: albums.tracks_refreshed_at must exist once 0075 has run",
    );
    conn
}

async fn apply_after_pre_rebuild_until_failure(pool: &Pool) -> Option<i64> {
    use sqlx::migrate::Migrate as _;
    let mut conn = pool.write().acquire().await.expect("acquire");
    for migration in MIGRATOR.iter() {
        if migration.migration_type.is_down_migration()
            || migration.version <= PRE_TRACK_REBUILD_VERSION
        {
            continue;
        }
        if conn.apply(&MIGRATOR.table_name, migration).await.is_err() {
            return Some(migration.version);
        }
    }
    None
}

async fn first_failure_after_pre_rebuild(pool: &Pool) -> Option<(i64, String)> {
    use sqlx::migrate::Migrate as _;
    let mut conn = pool.write().acquire().await.expect("acquire");
    for migration in MIGRATOR.iter() {
        if migration.migration_type.is_down_migration()
            || migration.version <= PRE_TRACK_REBUILD_VERSION
        {
            continue;
        }
        if let Err(err) = conn.apply(&MIGRATOR.table_name, migration).await {
            return Some((migration.version, err.to_string()));
        }
    }
    None
}

async fn grab_ids(pool: &Pool) -> Vec<Option<i64>> {
    sqlx::query_scalar("SELECT grab_id FROM track_files ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("grab ids")
}

async fn tracks_refreshed_at_exists(pool: &Pool) -> bool {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pragma_table_info('albums') WHERE name = 'tracks_refreshed_at'",
    )
    .fetch_one(pool.read())
    .await
    .expect("albums column lookup");
    count == 1
}

async fn track_file_tuples(pool: &Pool) -> Vec<TrackFileTuple> {
    sqlx::query_as(
        "SELECT id, track_id, path, size_bytes, quality, parsed, imported_at
             FROM track_files ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("track_files rows")
}

async fn track_history_tuples(pool: &Pool) -> Vec<TrackHistoryTuple> {
    sqlx::query_as(
        "SELECT id, track_id, kind, release_title, created_at
             FROM track_history ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("track_history rows")
}

// `(parent table, ON DELETE action)` of every foreign key on `table`.
async fn foreign_key_targets(pool: &Pool, table: &str) -> Vec<(String, String)> {
    sqlx::query_as(r#"SELECT "table", on_delete FROM pragma_foreign_key_list(?1)"#)
        .bind(table)
        .fetch_all(pool.read())
        .await
        .expect("foreign key list")
}

async fn scratch_track_tables(pool: &Pool) -> Vec<String> {
    sqlx::query_scalar(
        r"SELECT name FROM sqlite_master
              WHERE type = 'table' AND name LIKE '%\_new' ESCAPE '\'
              ORDER BY name",
    )
    .fetch_all(pool.read())
    .await
    .expect("scratch table lookup")
}

// `(name, sql)` of the three track tables, as stored in `sqlite_master`.
async fn track_table_schema(pool: &Pool) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT name, sql FROM sqlite_master
             WHERE type = 'table' AND name IN ('tracks', 'track_files', 'track_history')
             ORDER BY name",
    )
    .fetch_all(pool.read())
    .await
    .expect("track table schema")
}
