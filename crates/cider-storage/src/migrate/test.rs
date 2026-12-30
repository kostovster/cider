use std::time::{SystemTime, UNIX_EPOCH};

use sqlx::Row as _;
use tempfile::TempDir;

use crate::pool::Pool;

use super::MIGRATOR;

mod activity;
mod album_editions;
mod constraints;
mod discography;
mod download_clients;
mod fresh_database;
mod grab_targets;
mod grabs;
mod indexers;
mod indexes;
mod media_files;
mod movies_and_series;
mod quality_profiles;
mod request_approvals;
mod scan_review;
mod searches;
mod settings;
mod subtitles;
mod tracks;
mod users;

// A bare pool on the fully migrated template, not `Storage`: these tests read
// the schema every migration leaves; the ones that run migrations set up their own.
async fn migrated_pool(dir: &TempDir) -> Pool {
    let path = dir.path().join("c.db");
    crate::test_util::seed_at(&path);
    Pool::open(path).await.expect("open")
}

// A schema from before migration 0114 still stores each movie's availability.
async fn seed_movie(pool: &Pool) -> i64 {
    let stores_availability = columns(pool, "movies")
        .await
        .contains(&"availability_min".to_owned());
    seed_movie_with(
        pool,
        if stores_availability {
            "INSERT INTO movies
                     (tmdb_id, title, genres, monitored, root_folder_id, quality_profile_id,
                      availability_min, added_at)
                 VALUES (550, 'Fight Club', '[]', 1, ?1, ?2, 'released', 1) RETURNING id"
        } else {
            "INSERT INTO movies
                     (tmdb_id, title, genres, monitored, root_folder_id, quality_profile_id,
                      added_at)
                 VALUES (550, 'Fight Club', '[]', 1, ?1, ?2, 1) RETURNING id"
        },
    )
    .await
}

async fn seed_movie_with(pool: &Pool, insert: &'static str) -> i64 {
    let root: i64 = sqlx::query_scalar(
        "INSERT INTO root_folders (path, media_type, created_at)
             VALUES ('/data/movies', 'movies', 1) RETURNING id",
    )
    .fetch_one(pool.write())
    .await
    .expect("root folder");
    let profile: i64 = sqlx::query_scalar(
        "INSERT INTO quality_profiles
                 (name, media_type, allowed, preferred_order, upgrade_allowed, cutoff, created_at)
             VALUES ('P', 'movies', '[]', '[]', 1, '\"WebDl1080p\"', 1) RETURNING id",
    )
    .fetch_one(pool.write())
    .await
    .expect("quality profile");
    sqlx::query_scalar(insert)
        .bind(root)
        .bind(profile)
        .fetch_one(pool.write())
        .await
        .expect("movie")
}

async fn seed_series(pool: &Pool) -> (i64, i64, i64) {
    let root: i64 = sqlx::query_scalar(
        "INSERT INTO root_folders (path, media_type, created_at)
             VALUES ('/data/tv', 'tv', 1) RETURNING id",
    )
    .fetch_one(pool.write())
    .await
    .expect("root folder");
    let profile: i64 = sqlx::query_scalar(
        "INSERT INTO quality_profiles
                 (name, media_type, allowed, preferred_order, upgrade_allowed, cutoff, created_at)
             VALUES ('TV', 'tv', '[]', '[]', 1, '\"WebDl1080p\"', 1) RETURNING id",
    )
    .fetch_one(pool.write())
    .await
    .expect("quality profile");
    let series: i64 = sqlx::query_scalar(
        "INSERT INTO series
                 (tvdb_id, title, status, quality_profile_id, root_folder_id, added_at)
             VALUES (81189, 'Breaking Bad', 'ended', ?1, ?2, 1) RETURNING id",
    )
    .bind(profile)
    .bind(root)
    .fetch_one(pool.write())
    .await
    .expect("series");
    let season: i64 = sqlx::query_scalar(
        "INSERT INTO seasons (series_id, number, monitored)
             VALUES (?1, 1, 1) RETURNING id",
    )
    .bind(series)
    .fetch_one(pool.write())
    .await
    .expect("season");
    let episode: i64 = sqlx::query_scalar(
        "INSERT INTO episodes
                 (series_id, season_id, number, aired_at, monitored)
             VALUES (?1, ?2, 1, 1000, 1) RETURNING id",
    )
    .bind(series)
    .bind(season)
    .fetch_one(pool.write())
    .await
    .expect("episode");
    (series, season, episode)
}

async fn query_plan(pool: &Pool, sql: &str) -> String {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}")))
        .fetch_all(pool.read())
        .await
        .expect("explain query plan");
    rows.iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>()
        .join(" | ")
}

// The caller passes `mb_id` so the UNIQUE tests can drive a collision.
async fn seed_artist(pool: &Pool, mb_id: &str) -> i64 {
    let root: i64 = sqlx::query_scalar(
        "INSERT INTO root_folders (path, media_type, created_at)
             VALUES ('/data/music', 'music', 1) RETURNING id",
    )
    .fetch_one(pool.write())
    .await
    .expect("root folder");
    let quality: i64 =
        sqlx::query_scalar("SELECT id FROM quality_profiles WHERE media_type = 'music'")
            .fetch_one(pool.read())
            .await
            .expect("seeded music quality profile");
    let metadata: i64 =
        sqlx::query_scalar("SELECT id FROM metadata_profiles WHERE name = 'Standard'")
            .fetch_one(pool.read())
            .await
            .expect("seeded Standard metadata profile");
    sqlx::query_scalar(
        "INSERT INTO artists
                 (mb_id, name, sort_name, metadata_profile_id,
                  quality_profile_id, root_folder_id, added_at)
             VALUES (?1, 'Radiohead', 'Radiohead', ?2, ?3, ?4, 1) RETURNING id",
    )
    .bind(mb_id)
    .bind(metadata)
    .bind(quality)
    .bind(root)
    .fetch_one(pool.write())
    .await
    .expect("artist")
}

async fn seed_album(pool: &Pool, artist_id: i64, mb_id: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO albums (artist_id, mb_id, title, release_type, released_at, monitored)
             VALUES (?1, ?2, 'OK Computer', 'Album', 1000, 1) RETURNING id",
    )
    .bind(artist_id)
    .bind(mb_id)
    .fetch_one(pool.write())
    .await
    .expect("album")
}

// The low-level `Migrate` API, because the all-at-once `run` cannot
// interleave seeding between two migrations; applied versions are skipped,
// so a test can step a database one migration further.
async fn apply_through_version(pool: &Pool, max_version: i64) {
    use sqlx::migrate::Migrate;
    let mut conn = pool.write().acquire().await.expect("acquire");
    conn.ensure_migrations_table(&MIGRATOR.table_name)
        .await
        .expect("ensure table");
    let applied: Vec<i64> = conn
        .list_applied_migrations(&MIGRATOR.table_name)
        .await
        .expect("list applied migrations")
        .into_iter()
        .map(|migration| migration.version)
        .collect();
    for migration in MIGRATOR.iter() {
        if migration.migration_type.is_down_migration() || applied.contains(&migration.version) {
            continue;
        }
        if migration.version > max_version {
            break;
        }
        conn.apply(&MIGRATOR.table_name, migration)
            .await
            .expect("apply migration");
    }
}

async fn seed_operator(pool: &Pool, username: &str, role: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, role, created_at)
             VALUES (?1, 'hash', ?2, 1) RETURNING id",
    )
    .bind(username)
    .bind(role)
    .fetch_one(pool.write())
    .await
    .expect("operator user")
}

async fn table_count(pool: &Pool, name: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1")
        .bind(name)
        .fetch_one(pool.read())
        .await
        .expect("table lookup")
}

async fn fk_check_is_empty(pool: &Pool) -> bool {
    sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(pool.read())
        .await
        .expect("foreign_key_check")
        .is_empty()
}

// A `tracks` row as `(id, album_id, mb_id, disc_number, track_number, title, duration_ms)`.
type TrackTuple = (i64, i64, Option<String>, i64, i64, String, Option<i64>);

struct SeededTrackLibrary {
    // The first album; its slot `(1, 1)` is taken.
    album_id: i64,
    // A track backed by two files and two history rows.
    multi_file_track_id: i64,
}

// Migration 0077: every library file row records the grab it landed from
// (`grab_id`), added by ALTER TABLE on the three STRICT tables, so every
// existing row keeps its values and starts unlinked.

const PRE_FILE_GRAB_LINK_VERSION: i64 = 76;

async fn seed_track_library(pool: &Pool) -> SeededTrackLibrary {
    let artist_id = seed_artist(pool, "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await;
    let album_id = seed_album(pool, artist_id, "f22942a1-6f70-4f48-866e-238cb2308fbd").await;
    let other_album = seed_album(pool, artist_id, "a1111111-2222-4333-8444-555555555555").await;
    let multi_file_track_id = insert_track(
        pool,
        album_id,
        Some("a1b2c3d4-0000-4000-8000-000000000001"),
        1,
        1,
        "Airbag",
    )
    .await;
    let second = insert_track(
        pool,
        album_id,
        Some("a1b2c3d4-0000-4000-8000-000000000002"),
        1,
        2,
        "Paranoid Android",
    )
    .await;
    let unlinked = insert_track(pool, album_id, None, 2, 1, "Hidden Track").await;
    let other = insert_track(
        pool,
        other_album,
        Some("a1b2c3d4-0000-4000-8000-000000000003"),
        1,
        1,
        "Lucky",
    )
    .await;
    let files = [
        (
            multi_file_track_id,
            "OK Computer/01 Airbag.flac",
            Some("Flac"),
            Some(r#"{"group":"A"}"#),
        ),
        (
            multi_file_track_id,
            "Airbag EP/01 Airbag.flac",
            Some("Mp3_320"),
            None,
        ),
        (second, "OK Computer/02 Paranoid Android.flac", None, None),
        (
            unlinked,
            "OK Computer/2-01 Hidden Track.flac",
            Some("Flac"),
            None,
        ),
        (other, "Airbag EP/01 Lucky.flac", Some("Flac"), None),
    ];
    for (imported_at, (track_id, path, quality, parsed)) in (1_i64..).zip(files) {
        sqlx::query(
            "INSERT INTO track_files (track_id, path, size_bytes, quality, parsed, imported_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(track_id)
        .bind(format!("/data/music/Radiohead/{path}"))
        .bind(imported_at * 1_000)
        .bind(quality)
        .bind(parsed)
        .bind(imported_at * 100)
        .execute(pool.write())
        .await
        .expect("track file");
    }
    let history = [
        (multi_file_track_id, "imported", Some("OK Computer"), 10),
        (multi_file_track_id, "upgraded", None, 20),
        (other, "grabbed", Some("Airbag EP"), 30),
    ];
    for (track_id, kind, release_title, created_at) in history {
        sqlx::query(
            "INSERT INTO track_history (track_id, kind, release_title, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(track_id)
        .bind(kind)
        .bind(release_title)
        .bind(created_at)
        .execute(pool.write())
        .await
        .expect("track history");
    }
    SeededTrackLibrary {
        album_id,
        multi_file_track_id,
    }
}

async fn insert_track(
    pool: &Pool,
    album_id: i64,
    mb_id: Option<&str>,
    disc: i64,
    number: i64,
    title: &str,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO tracks (album_id, mb_id, disc_number, track_number, title, duration_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
    )
    .bind(album_id)
    .bind(mb_id)
    .bind(disc)
    .bind(number)
    .bind(title)
    .bind(number * 60_000)
    .fetch_one(pool.write())
    .await
    .expect("track")
}

async fn insert_file(pool: &Pool, track_id: i64, path: &str) {
    sqlx::query(
        "INSERT INTO track_files (track_id, path, size_bytes, imported_at)
             VALUES (?1, ?2, 1000, 1)",
    )
    .bind(track_id)
    .bind(path)
    .execute(pool.write())
    .await
    .expect("track file");
}

async fn track_tuples(pool: &Pool) -> Vec<TrackTuple> {
    sqlx::query_as(
        "SELECT id, album_id, mb_id, disc_number, track_number, title, duration_ms
             FROM tracks ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("tracks rows")
}

struct SeededFileLibrary {
    // The movie holding two files.
    movie_id: i64,
    // A track whose album holds files.
    track_id: i64,
}

async fn seed_file_library(pool: &Pool) -> SeededFileLibrary {
    let movie_id = seed_movie(pool).await;
    for (path, size, quality, added_at) in [
        (
            "Fight Club (1999) WEBDL-720p.mkv",
            700_i64,
            "\"WebDl720p\"",
            10_i64,
        ),
        (
            "Fight Club (1999) Bluray-1080p.mkv",
            1_400,
            "\"BluRay1080p\"",
            20,
        ),
    ] {
        sqlx::query(
            "INSERT INTO movie_files (movie_id, path, size_bytes, quality, added_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(movie_id)
        .bind(format!("/data/movies/Fight Club (1999)/{path}"))
        .bind(size)
        .bind(quality)
        .bind(added_at)
        .execute(pool.write())
        .await
        .expect("movie file");
    }
    let (series_id, season_id, first_episode) = seed_series(pool).await;
    let second_episode: i64 = sqlx::query_scalar(
        "INSERT INTO episodes (series_id, season_id, number, aired_at, monitored)
             VALUES (?1, ?2, 2, 2000, 1) RETURNING id",
    )
    .bind(series_id)
    .bind(season_id)
    .fetch_one(pool.write())
    .await
    .expect("second episode");
    let episode_files = [
        (
            "S01E01.mkv",
            Some("WebDl1080p"),
            None,
            30_i64,
            vec![first_episode],
        ),
        (
            "S01E01E02.mkv",
            None,
            Some(r#"{"group":"A"}"#),
            40,
            vec![first_episode, second_episode],
        ),
    ];
    for (name, quality, parsed, imported_at, episodes) in episode_files {
        let file_id: i64 = sqlx::query_scalar(
            "INSERT INTO episode_files (path, size_bytes, quality, parsed, imported_at)
                 VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
        )
        .bind(format!("/data/tv/Breaking Bad/Season 01/{name}"))
        .bind(imported_at * 10)
        .bind(quality)
        .bind(parsed)
        .bind(imported_at)
        .fetch_one(pool.write())
        .await
        .expect("episode file");
        for episode_id in episodes {
            sqlx::query(
                "INSERT INTO episode_file_episodes (episode_file_id, episode_id)
                     VALUES (?1, ?2)",
            )
            .bind(file_id)
            .bind(episode_id)
            .execute(pool.write())
            .await
            .expect("episode file link");
        }
    }
    let tracks = seed_track_library(pool).await;
    SeededFileLibrary {
        movie_id,
        track_id: tracks.multi_file_track_id,
    }
}

async fn applied_versions(pool: &Pool) -> Vec<i64> {
    sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
        .fetch_all(pool.read())
        .await
        .expect("applied migrations")
}

fn shipped_versions() -> Vec<i64> {
    MIGRATOR.iter().map(|migration| migration.version).collect()
}

// Every table, index and trigger as `(type, name, sql)`, so "the schema is what it was" is one comparison.
async fn schema_objects(pool: &Pool) -> Vec<(String, String, Option<String>)> {
    let objects: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT type, name, sql FROM sqlite_master
             WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
    )
    .fetch_all(pool.read())
    .await
    .expect("schema objects");
    // The rollback recipe holds one statement per line, so a table a soft
    // rollback recreates is stored on one line; the DDL is compared with its
    // whitespace folded, the space `ADD COLUMN` leaves before its comma
    // included.
    objects
        .into_iter()
        .map(|(kind, name, sql)| (kind, name, sql.as_deref().map(folded_ddl)))
        .collect()
}

fn folded_ddl(sql: &str) -> String {
    let folded = sql
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("( ", "(")
        .replace(" )", ")")
        .replace(" ,", ",");
    // A rollback rebuilds a table under another name and renames it into
    // place, and SQLite stores the renamed name quoted.
    match folded
        .strip_prefix("CREATE TABLE \"")
        .and_then(|rest| rest.split_once('"'))
    {
        Some((name, rest)) => format!("CREATE TABLE {name}{rest}"),
        None => folded,
    }
}

const PRE_SEARCH_RESUME_VERSION: i64 = 96;

// Four albums of one artist: Animals failed and never imported, Meddle
// failed and imported after, Wish You Were Here failed after an import, and
// Atom Heart Mother has no history.
async fn search_resume_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_SEARCH_RESUME_VERSION).await;
    let artist = seed_artist(&pool, "83d91898-7763-47d7-b03b-b92132375c47").await;
    for (album, mb_id) in [
        (1, "f22942a1-6f70-4f48-866e-238cb2308fb1"),
        (2, "f22942a1-6f70-4f48-866e-238cb2308fb2"),
        (3, "f22942a1-6f70-4f48-866e-238cb2308fb3"),
        (4, "f22942a1-6f70-4f48-866e-238cb2308fb4"),
    ] {
        let id = seed_album(&pool, artist, mb_id).await;
        assert_eq!(album, id, "the albums are seeded in order");
        sqlx::query(
            "INSERT INTO tracks (id, album_id, disc_number, track_number, title)
                 VALUES (?1, ?1, 1, 1, 'Track')",
        )
        .bind(album)
        .execute(pool.write())
        .await
        .expect("the album's track is seeded");
    }
    sqlx::query(
        "INSERT INTO track_history (track_id, kind, release_title, created_at)
             VALUES (1, 'failed', 'Pink Floyd - Animals', 100),
                    (2, 'failed', 'Pink Floyd - Meddle', 100),
                    (2, 'imported', 'Pink Floyd - Meddle', 200),
                    (3, 'imported', 'Pink Floyd - Wish You Were Here', 100),
                    (3, 'failed', 'Pink Floyd - Wish You Were Here', 200)",
    )
    .execute(pool.write())
    .await
    .expect("the history is seeded");
    pool
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok())
        .expect("the clock reads after the epoch")
}

async fn columns(pool: &Pool, table: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT name FROM pragma_table_info(?1) ORDER BY cid")
        .bind(table)
        .fetch_all(pool.read())
        .await
        .expect("the columns read")
}

// An operator runs this file through `sqlite3 -bail`: the statement before
// `BEGIN;`, then the transaction, one statement per line.
const SOFT_ROLLBACK_RECIPE: &str =
    include_str!("../../../../examples/sql/soft-rollback-to-v0.50.0.sql");

// The lines between the recipe's `BEGIN;` and `COMMIT;`, its `-- NNNN` headings included.
fn soft_rollback_lines() -> impl Iterator<Item = &'static str> {
    SOFT_ROLLBACK_RECIPE
        .lines()
        .skip_while(|line| *line != "BEGIN;")
        .skip(1)
        .take_while(|line| *line != "COMMIT;")
}

// The recipe's statements that undo migration `oldest` and every newer one.
fn soft_rollback_through(oldest: u32) -> Vec<&'static str> {
    soft_rollback_lines()
        .take_while(|line| {
            line.strip_prefix("-- ")
                .and_then(|heading| heading.parse::<u32>().ok())
                .is_none_or(|version| oldest <= version)
        })
        .filter(|line| !line.starts_with("--"))
        .collect()
}

// Runs `statements` as the recipe does: foreign keys off on the writer
// connection, then one transaction, so a table rebuild cascades into no
// child row.
async fn run_soft_rollback(pool: &Pool, statements: &[&'static str]) {
    let mut conn = pool.write().acquire().await.expect("the writer connection");
    for statement in SOFT_ROLLBACK_RECIPE
        .lines()
        .take_while(|line| *line != "BEGIN;")
        .filter(|line| !line.starts_with("--"))
    {
        sqlx::query(statement)
            .execute(&mut *conn)
            .await
            .expect("foreign keys go off");
    }
    let mut tx = sqlx::Connection::begin(&mut *conn)
        .await
        .expect("the soft rollback transaction begins");
    for statement in statements {
        sqlx::query(sqlx::AssertSqlSafe(*statement))
            .execute(&mut *tx)
            .await
            .expect("the soft rollback statement applies");
    }
    tx.commit().await.expect("the soft rollback commits");
    sqlx::query("PRAGMA foreign_keys=ON")
        .execute(&mut *conn)
        .await
        .expect("foreign keys go back on");
}

const PRE_MUSIC_LAST_RESORT_VERSION: i64 = 99;

#[tokio::test]
async fn the_rollback_recipe_starts_at_the_heading_of_the_newest_migration_applied() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_MUSIC_LAST_RESORT_VERSION).await;
    let v0_50_0 = (applied_versions(&pool).await, schema_objects(&pool).await);

    for newest in shipped_versions()
        .into_iter()
        .filter(|version| PRE_MUSIC_LAST_RESORT_VERSION < *version)
    {
        let heading = format!("-- {newest:04}");
        apply_through_version(&pool, newest).await;
        let steps: Vec<&'static str> = soft_rollback_lines()
            .skip_while(|line| *line != heading)
            .filter(|line| !line.starts_with("--"))
            .collect();
        run_soft_rollback(&pool, &steps).await;

        assert_eq!(
            v0_50_0,
            (applied_versions(&pool).await, schema_objects(&pool).await),
            "a database whose newest migration is {newest} is back at v0.50.0's",
        );
    }
    pool.close().await;
}

const PRE_WHOLE_SERIES_SEASONS_VERSION: i64 = 104;

// At 0104: Breaking Bad (seeded by `seed_series` with season 1 monitored)
// gains unmonitored Specials and an unmonitored season 2, each with one
// unmonitored episode, behind an approved whole-series request; a second
// series has an approved request for its season 2 only, and a third a
// completed whole-series request, both with every season unmonitored.
async fn whole_series_request_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_WHOLE_SERIES_SEASONS_VERSION).await;
    let (whole, _season, _episode) = seed_series(&pool).await;
    let user = seed_operator(&pool, "sam", "user").await;
    let (profile, root): (i64, i64) =
        sqlx::query_as("SELECT quality_profile_id, root_folder_id FROM series WHERE id = ?1")
            .bind(whole)
            .fetch_one(pool.read())
            .await
            .expect("the seeded placement");
    for (series, number) in [(whole, 0), (whole, 2)] {
        seed_unmonitored_season(&pool, series, number).await;
    }
    for (tvdb_id, partial, status) in [
        (81189, None, "approved"),
        (318_970, Some("[2]"), "approved"),
        (305_288, None, "completed"),
    ] {
        if tvdb_id != 81189 {
            let series: i64 = sqlx::query_scalar(
                "INSERT INTO series
                         (tvdb_id, title, status, quality_profile_id, root_folder_id, added_at)
                     VALUES (?1, 'Other', 'continuing', ?2, ?3, 1) RETURNING id",
            )
            .bind(tvdb_id)
            .bind(profile)
            .bind(root)
            .fetch_one(pool.write())
            .await
            .expect("series");
            for number in [1, 2] {
                seed_unmonitored_season(&pool, series, number).await;
            }
        }
        sqlx::query(
            "INSERT INTO requests
                     (request_user_id, target_kind, target_tvdb_id, status, season_partial,
                      created_at, target_title)
                 VALUES (?1, 'series', ?2, ?3, ?4, 1, 'title')",
        )
        .bind(user)
        .bind(tvdb_id)
        .bind(status)
        .bind(partial)
        .execute(pool.write())
        .await
        .expect("request");
    }
    pool
}

async fn seed_unmonitored_season(pool: &Pool, series: i64, number: i64) {
    let season: i64 = sqlx::query_scalar(
        "INSERT INTO seasons (series_id, number, monitored) VALUES (?1, ?2, 0) RETURNING id",
    )
    .bind(series)
    .bind(number)
    .fetch_one(pool.write())
    .await
    .expect("season");
    sqlx::query(
        "INSERT INTO episodes (series_id, season_id, number, aired_at, monitored)
             VALUES (?1, ?2, 1, 1000, 0)",
    )
    .bind(series)
    .bind(season)
    .execute(pool.write())
    .await
    .expect("episode");
}

// Each season's (tvdb id, number, monitored, monitored episodes), then how
// many `remonitored` activity events were recorded.
async fn season_monitoring(pool: &Pool) -> (Vec<(i64, i64, i64, i64)>, i64) {
    (
        sqlx::query_as(
            "SELECT series.tvdb_id, seasons.number, seasons.monitored,
                        (SELECT count(*) FROM episodes
                         WHERE episodes.season_id = seasons.id AND episodes.monitored = 1)
                 FROM seasons JOIN series ON series.id = seasons.series_id
                 ORDER BY series.tvdb_id, seasons.number",
        )
        .fetch_all(pool.read())
        .await
        .expect("season monitoring"),
        sqlx::query_scalar("SELECT count(*) FROM activity_event WHERE kind = 'remonitored'")
            .fetch_one(pool.read())
            .await
            .expect("remonitored events"),
    )
}

async fn review_states(pool: &Pool) -> Vec<(String, Option<i64>, Option<i64>, Option<String>)> {
    sqlx::query_as(
        "SELECT state, resolved_at, auto_judged_at, last_refusal
               FROM scan_review_item ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("the review states read")
}

async fn seed(pool: &Pool, statements: &[&'static str]) {
    for statement in statements {
        sqlx::query(sqlx::AssertSqlSafe(*statement))
            .execute(pool.write())
            .await
            .expect("the seed statement applies");
    }
}
