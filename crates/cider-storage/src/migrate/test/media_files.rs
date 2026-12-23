use cider_core::QualityTier;
use tempfile::TempDir;

use crate::pool::Pool;

use super::super::run;
use super::{
    PRE_FILE_GRAB_LINK_VERSION, applied_versions, apply_through_version, fk_check_is_empty,
    migrated_pool, run_soft_rollback, schema_objects, seed, seed_file_library, seed_track_library,
    shipped_versions, soft_rollback_through, table_count,
};

// A `grab_id` column as `(table, declared type, notnull, default, parent table, parent column, ON DELETE action)`.
type GrabLinkColumn = (
    String,
    String,
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

#[tokio::test]
async fn s2_0077_adds_a_nullable_grab_link_to_every_file_table() {
    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_FILE_GRAB_LINK_VERSION).await;
    seed_file_library(&pool).await;

    run(&pool).await.expect("0077 applies");

    let expected: Vec<GrabLinkColumn> = ["episode_files", "movie_files", "track_files"]
        .into_iter()
        .map(|table| {
            (
                table.to_owned(),
                "INTEGER".to_owned(),
                0,
                None,
                Some("grab_history".to_owned()),
                Some("id".to_owned()),
                Some("NO ACTION".to_owned()),
            )
        })
        .collect();
    assert_eq!(
        expected,
        grab_link_columns(&pool).await,
        "each file table gains a nullable, default-less grab_id referencing \
             grab_history(id) with no ON DELETE action",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0077_keeps_every_file_row_and_leaves_every_link_null() {
    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_FILE_GRAB_LINK_VERSION).await;
    seed_file_library(&pool).await;
    let before = file_table_digest(&pool).await;

    apply_through_version(&pool, PRE_FILE_GRAB_LINK_VERSION + 1).await;

    assert_eq!(
        (before, vec![None; 9], true),
        (
            file_table_digest(&pool).await,
            file_grab_ids(&pool).await,
            fk_check_is_empty(&pool).await,
        ),
        "0077 changes no existing value or row count of the file tables, backfills \
             no link, and leaves every foreign key satisfied",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0077_refuses_a_link_to_a_grab_that_does_not_exist() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let seeded = seed_file_library(&pool).await;

    let movie = sqlx::query(
        "INSERT INTO movie_files (movie_id, path, size_bytes, quality, added_at, grab_id)
             VALUES (?1, '/data/movies/dangling.mkv', 1, 'WebDl1080p', 1, 999)",
    )
    .bind(seeded.movie_id)
    .execute(pool.write())
    .await;
    let episode = sqlx::query(
        "INSERT INTO episode_files (path, size_bytes, imported_at, grab_id)
             VALUES ('/data/tv/dangling.mkv', 1, 1, 999)",
    )
    .execute(pool.write())
    .await;
    let track = sqlx::query(
        "INSERT INTO track_files (track_id, path, size_bytes, imported_at, grab_id)
             VALUES (?1, '/data/music/dangling.flac', 1, 1, 999)",
    )
    .bind(seeded.track_id)
    .execute(pool.write())
    .await;
    let refused = [movie, episode, track].map(|outcome| {
        outcome
            .map_err(|err| err.to_string())
            .is_err_and(|message| message.contains("FOREIGN KEY constraint failed"))
    });

    assert_eq!(
        [true; 3], refused,
        "a new file row linked to a grab id no grab_history row carries fails the \
             foreign key in every file table",
    );
    pool.close().await;
}

// One line per row, so "no value or row count changed" is one comparison.
async fn file_table_digest(pool: &Pool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT 'movie_files ' || quote(id) || ' ' || quote(movie_id) || ' ' || quote(path)
                    || ' ' || quote(size_bytes) || ' ' || quote(quality) || ' ' || quote(added_at)
             FROM movie_files
             UNION ALL
             SELECT 'episode_files ' || quote(id) || ' ' || quote(path) || ' '
                    || quote(size_bytes) || ' ' || quote(quality) || ' ' || quote(parsed) || ' '
                    || quote(imported_at)
             FROM episode_files
             UNION ALL
             SELECT 'episode_file_episodes ' || quote(episode_file_id) || ' ' || quote(episode_id)
             FROM episode_file_episodes
             UNION ALL
             SELECT 'track_files ' || quote(id) || ' ' || quote(track_id) || ' ' || quote(path)
                    || ' ' || quote(size_bytes) || ' ' || quote(quality) || ' ' || quote(parsed)
                    || ' ' || quote(imported_at)
             FROM track_files
             ORDER BY 1",
    )
    .fetch_all(pool.read())
    .await
    .expect("file table digest")
}

async fn file_grab_ids(pool: &Pool) -> Vec<Option<i64>> {
    sqlx::query_scalar(
        "SELECT grab_id FROM (
                 SELECT 'episode_files' AS source, id, grab_id FROM episode_files
                 UNION ALL SELECT 'movie_files', id, grab_id FROM movie_files
                 UNION ALL SELECT 'track_files', id, grab_id FROM track_files
             ) ORDER BY source, id",
    )
    .fetch_all(pool.read())
    .await
    .expect("file grab links")
}

async fn grab_link_columns(pool: &Pool) -> Vec<GrabLinkColumn> {
    sqlx::query_as(
        r#"SELECT t.name, c.type, c."notnull", c.dflt_value, f."table", f."to", f.on_delete
               FROM (SELECT 'episode_files' AS name
                     UNION ALL SELECT 'movie_files'
                     UNION ALL SELECT 'track_files') AS t
               JOIN pragma_table_info(t.name) AS c ON c.name = 'grab_id'
               LEFT JOIN pragma_foreign_key_list(t.name) AS f ON f."from" = 'grab_id'
               ORDER BY t.name"#,
    )
    .fetch_all(pool.read())
    .await
    .expect("grab link columns")
}

// Migration 0083: the singleton `quality_backfill` job row of the pass that
// records the quality of music files imported before imports classified them.

type QualityBackfillRow = (String, i64, i64, i64, i64, Option<i64>, Option<i64>);

async fn quality_backfill_rows(pool: &Pool) -> Vec<QualityBackfillRow> {
    sqlx::query_as(
        "SELECT state, cursor, probed, filled, unreadable, started_at, finished_at
             FROM quality_backfill ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("quality_backfill rows")
}

#[tokio::test]
async fn s2_0083_seeds_one_pending_pass_that_has_read_nothing() {
    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_BACKFILL_DROP_VERSION).await;
    let second = sqlx::query("INSERT INTO quality_backfill (id) VALUES (2)")
        .execute(pool.write())
        .await
        .is_err();
    let unknown_state = sqlx::query("UPDATE quality_backfill SET state = 'paused'")
        .execute(pool.write())
        .await
        .is_err();

    assert_eq!(
        (
            vec![("pending".to_owned(), 0, 0, 0, 0, None, None)],
            true,
            true,
        ),
        (quality_backfill_rows(&pool).await, second, unknown_state),
        "0083 seeds one pending job at cursor 0, and its CHECKs refuse a second row \
             and a state outside pending, running and completed",
    );
    pool.close().await;
}

// Migration 0109: the finished quality backfill's job table goes.

const PRE_BACKFILL_DROP_VERSION: i64 = 108;

async fn track_qualities(pool: &Pool) -> Vec<(i64, Option<String>)> {
    sqlx::query_as("SELECT id, quality FROM track_files ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the track files read")
}

#[tokio::test]
async fn s2_0109_drops_the_quality_backfill_and_keeps_every_track_quality() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_BACKFILL_DROP_VERSION).await;
    seed_track_library(&pool).await;
    sqlx::query("UPDATE quality_backfill SET state = 'running', cursor = 2")
        .execute(pool.write())
        .await
        .expect("the pass is left unfinished");
    let qualities = track_qualities(&pool).await;

    run(&pool).await.expect("0109 applies");

    assert_eq!(
        (qualities, 0),
        (
            track_qualities(&pool).await,
            table_count(&pool, "quality_backfill").await
        ),
        "0109 drops the job table, an unfinished pass's row included, and every music \
             file keeps its quality, NULL included",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0109_soft_rollback_restores_the_0108_schema_with_the_backfill_completed() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_BACKFILL_DROP_VERSION).await;
    let pre_drop_schema = schema_objects(&pool).await;
    run(&pool).await.expect("0109 applies");

    run_soft_rollback(&pool, &soft_rollback_through(109)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        quality_backfill_rows(&pool).await,
    );
    run(&pool).await.expect("0109 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_BACKFILL_DROP_VERSION).collect::<Vec<_>>(),
                pre_drop_schema,
                vec![("completed".to_owned(), 0, 0, 0, 0, None, None)],
            ),
            0,
        ),
        (rolled_back, table_count(&pool, "quality_backfill").await),
        "the rollback leaves versions 1 to 108, exactly the 0108 schema and a completed \
             pass, so v0.50.0 never starts it again; a redeploy drops the table again",
    );
    pool.close().await;
}

const PRE_BARE_MOVIE_QUALITY_VERSION: i64 = 125;

// Production on 2026-12-06 in small: every quality word its movie files
// store, JSON-quoted.
const SEED_QUOTED_MOVIE_QUALITIES: [&str; 3] = [
    "INSERT INTO root_folders (id, path, media_type, created_at) VALUES (1, '/movies', 'movies', 1)",
    "INSERT INTO movies (id, tmdb_id, title, genres, monitored, root_folder_id,
                             quality_profile_id, added_at)
         VALUES (1, 603, 'The Matrix', '[]', 1, 1, 1, 1)",
    "INSERT INTO movie_files (id, movie_id, path, size_bytes, quality, added_at)
         VALUES (1, 1, '/movies/a.mkv', 1, '\"BluRay1080p\"', 1),
                (2, 1, '/movies/b.mkv', 1, '\"Unknown\"', 1),
                (3, 1, '/movies/c.mkv', 1, '\"WebDl1080p\"', 1)",
];

async fn movie_qualities(pool: &Pool) -> Vec<(i64, String)> {
    sqlx::query_as("SELECT id, quality FROM movie_files ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the movie files read")
}

#[tokio::test]
async fn s2_0126_stores_every_quoted_movie_quality_as_its_bare_word() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_BARE_MOVIE_QUALITY_VERSION).await;
    seed(&pool, &SEED_QUOTED_MOVIE_QUALITIES).await;

    run(&pool).await.expect("0126 applies");

    assert_eq!(
        vec![
            (1, "BluRay1080p".to_owned()),
            (2, "Unknown".to_owned()),
            (3, "WebDl1080p".to_owned()),
        ],
        movie_qualities(&pool).await,
        "every quoted word production stores loses its quotes",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0126_soft_rollback_quotes_every_word_again_and_a_redeploy_unquotes_it() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_BARE_MOVIE_QUALITY_VERSION).await;
    let pre_bare_schema = schema_objects(&pool).await;
    seed(&pool, &SEED_QUOTED_MOVIE_QUALITIES).await;
    let quoted = movie_qualities(&pool).await;
    run(&pool).await.expect("0126 applies");
    let bare = movie_qualities(&pool).await;

    run_soft_rollback(&pool, &soft_rollback_through(126)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        movie_qualities(&pool).await,
    );
    run(&pool).await.expect("0126 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_BARE_MOVIE_QUALITY_VERSION).collect::<Vec<_>>(),
                pre_bare_schema,
                quoted,
            ),
            bare,
        ),
        (rolled_back, movie_qualities(&pool).await),
        "the rollback leaves versions 1 to 125, the 0125 schema and every movie file's \
             quality quoted as 0125 stored it, and a redeploy stores the bare words again",
    );
    pool.close().await;
}

const PRE_ADOPTED_QUALITY_VERSION: i64 = 128;

// Movie and episode files recorded with no quality, named with the naming
// scheme's tag or otherwise, and two that record a quality.
const SEED_FILES_OF_NO_KNOWN_QUALITY: [&str; 4] = [
    "INSERT INTO root_folders (id, path, media_type, created_at) VALUES (1, '/m', 'movies', 1)",
    "INSERT INTO movies (id, tmdb_id, title, genres, monitored, root_folder_id,
                             quality_profile_id, added_at)
         VALUES (1, 949, 'Heat', '[]', 1, 1, 1, 1)",
    "INSERT INTO movie_files (id, movie_id, path, size_bytes, quality, added_at)
         VALUES (1, 1, '/m/Heat (1995)/Heat (1995) Bluray-1080p.mkv', 1, 'Unknown', 1),
                (2, 1, '/m/Heat 2/Heat (1995) Bluray-1080p.mkv', 1, 'WebDl720p', 1),
                (3, 1, '/m/Heat 3/Heat.1995.1080p.BluRay.mkv', 1, 'Unknown', 1),
                (4, 1, '/m/Heat 4/Heat (1995) Bluray-1080p.part.mkv', 1, 'Unknown', 1),
                (5, 1, '/m/Heat Bluray-1080p.d/Heat.mkv', 1, 'Unknown', 1),
                (6, 1, '/m/Heat 6/HeatWEBDL-1080p.mkv', 1, 'Unknown', 1),
                (7, 1, '/m/Heat (1995)/Extras/Making of 1080p.mkv', 1, 'Unknown', 1),
                (8, 1, '/m/My Extras/Heat (1995) 2160p.mkv', 1, 'Unknown', 1),
                (9, 1, '/m/Heat (1995)/Extras/Cut/Heat (1995) WEBDL-720p.mkv', 1, 'Unknown', 1)",
    "INSERT INTO episode_files (id, path, size_bytes, quality, imported_at)
         VALUES (1, '/tv/S/Season 1/S - S01E01 - T WEBDL-1080p.mkv', 1, NULL, 1),
                (2, '/tv/S/Season 1/S - S01E02 - T 1080p.mkv', 1, NULL, 1),
                (3, '/tv/S/Season 1/S - S01E03 - T bluray-1080p.mkv', 1, NULL, 1),
                (4, '/tv/S/Season 1/S - S01E04 - T Bluray-1080p.mkv', 1, 'WebDl720p', 1),
                (5, '/tv/S/Featurettes/S - S01E05 - T WEBDL-1080p.mkv', 1, NULL, 1)",
];

// Every tag the naming scheme writes, with the tier it names.
const NAMING_TAGS: [(&str, QualityTier); 12] = [
    ("SDTV", QualityTier::Sdtv),
    ("WEBDL-480p", QualityTier::WebDl480p),
    ("Bluray-480p", QualityTier::BluRay480p),
    ("720p", QualityTier::UnknownSource720p),
    ("WEBDL-720p", QualityTier::WebDl720p),
    ("Bluray-720p", QualityTier::BluRay720p),
    ("1080p", QualityTier::UnknownSource1080p),
    ("WEBDL-1080p", QualityTier::WebDl1080p),
    ("Bluray-1080p", QualityTier::BluRay1080p),
    ("2160p", QualityTier::UnknownSource2160p),
    ("WEBDL-2160p", QualityTier::WebDl2160p),
    ("Bluray-2160p", QualityTier::BluRay2160p),
];

const FIRST_TAGGED_EPISODE_FILE: i64 = 11;

async fn seed_files_of_no_known_quality(pool: &Pool) {
    seed(pool, &SEED_FILES_OF_NO_KNOWN_QUALITY).await;
    for (id, (tag, _tier)) in (FIRST_TAGGED_EPISODE_FILE..).zip(NAMING_TAGS) {
        sqlx::query(
            "INSERT INTO episode_files (id, path, size_bytes, quality, imported_at)
                 VALUES (?1, ?2, 1, NULL, 1)",
        )
        .bind(id)
        .bind(format!("/tv/T/Season 2/T - S02E{id:02} - Title {tag}.mkv"))
        .execute(pool.write())
        .await
        .expect("a tagged episode file is seeded");
    }
}

async fn file_qualities(pool: &Pool) -> (Vec<(i64, String)>, Vec<(i64, Option<String>)>) {
    let episodes = sqlx::query_as("SELECT id, quality FROM episode_files ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the episode files read");
    (movie_qualities(pool).await, episodes)
}

fn word(tier: QualityTier) -> String {
    tier.as_str().to_owned()
}

#[tokio::test]
async fn s2_0129_fills_the_tier_the_naming_tag_states_and_leaves_every_other_row() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_ADOPTED_QUALITY_VERSION).await;
    seed_files_of_no_known_quality(&pool).await;

    run(&pool).await.expect("0129 applies");

    let unknown = word(QualityTier::Unknown);
    let tagged = (FIRST_TAGGED_EPISODE_FILE..)
        .zip(NAMING_TAGS)
        .map(|(id, (_tag, tier))| (id, Some(word(tier))));
    assert_eq!(
        (
            vec![
                (1, word(QualityTier::BluRay1080p)),
                (2, word(QualityTier::WebDl720p)),
                (3, unknown.clone()),
                (4, unknown.clone()),
                (5, unknown.clone()),
                (6, unknown.clone()),
                (7, unknown),
                (8, word(QualityTier::UnknownSource2160p)),
                (9, word(QualityTier::WebDl720p)),
            ],
            [
                (1, Some(word(QualityTier::WebDl1080p))),
                (2, Some(word(QualityTier::UnknownSource1080p))),
                (3, None),
                (4, Some(word(QualityTier::WebDl720p))),
                (5, None),
            ]
            .into_iter()
            .chain(tagged)
            .collect::<Vec<_>>(),
        ),
        file_qualities(&pool).await,
        "a file of no known quality takes the tier of the scheme's tag ending its name \
             after a space, in the scheme's case; a recorded quality, another style of name, a \
             tag before a second extension or in a folder's name, a glued tag and a file \
             directly in a Plex extras folder stay as they were",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0129_soft_rollback_takes_back_its_version_and_keeps_the_filled_tiers() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_ADOPTED_QUALITY_VERSION).await;
    let pre_fill_schema = schema_objects(&pool).await;
    seed_files_of_no_known_quality(&pool).await;
    run(&pool).await.expect("0129 applies");
    let filled = file_qualities(&pool).await;
    let filled_versions = applied_versions(&pool).await;

    run_soft_rollback(&pool, &soft_rollback_through(129)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        file_qualities(&pool).await,
    );
    run(&pool).await.expect("0129 applies again");

    assert_eq!(
        (
            shipped_versions(),
            (
                (1..=PRE_ADOPTED_QUALITY_VERSION).collect::<Vec<_>>(),
                pre_fill_schema,
                filled.clone(),
            ),
            (shipped_versions(), filled),
        ),
        (
            filled_versions,
            rolled_back,
            (applied_versions(&pool).await, file_qualities(&pool).await),
        ),
        "the rollback leaves versions 1 to 128, the 0128 schema and every filled quality, \
             and a redeploy applies 0129 again and fills nothing more",
    );
    pool.close().await;
}
