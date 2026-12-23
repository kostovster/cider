use tempfile::TempDir;

use crate::pool::Pool;

use super::super::{MIGRATOR, run};
use super::{
    PRE_WHOLE_SERIES_SEASONS_VERSION, applied_versions, apply_through_version, columns,
    run_soft_rollback, schema_objects, season_monitoring, seed, seed_movie, seed_series,
    soft_rollback_through, whole_series_request_pool,
};

#[tokio::test]
async fn s2_0076_moves_every_announced_movie_to_released_and_keeps_other_gates() {
    const PRE_RELEASED_DEFAULT_VERSION: i64 = 75;

    async fn gates(pool: &Pool) -> Vec<(i64, String)> {
        sqlx::query_as("SELECT tmdb_id, availability_min FROM movies ORDER BY tmdb_id")
            .fetch_all(pool.read())
            .await
            .expect("read the stored gates")
    }

    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_RELEASED_DEFAULT_VERSION).await;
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
    // (tmdb_id, gate, in_cinemas_at, digital_release_at, physical_release_at)
    for (tmdb_id, gate, in_cinemas, digital, physical) in [
        (1_i64, "announced", Some(100_i64), None, None),
        (2, "in_cinemas", Some(100), None, None),
        (3, "released", None, Some(200), None),
        (4, "physical_release", None, None, Some(300)),
        (5, "announced", None, Some(200), None),
        (6, "announced", None, None, Some(300)),
        (7, "announced", None, None, None),
    ] {
        sqlx::query(
            "INSERT INTO movies
                     (tmdb_id, title, genres, monitored, root_folder_id, quality_profile_id,
                      availability_min, in_cinemas_at, digital_release_at, physical_release_at,
                      added_at)
                 VALUES (?1, 'Film', '[]', 1, ?2, ?3, ?4, ?5, ?6, ?7, 1)",
        )
        .bind(tmdb_id)
        .bind(root)
        .bind(profile)
        .bind(gate)
        .bind(in_cinemas)
        .bind(digital)
        .bind(physical)
        .execute(pool.write())
        .await
        .expect("seed a pre-0076 movie");
    }

    apply_through_version(&pool, PRE_RELEASED_DEFAULT_VERSION + 1).await;

    let expected: Vec<(i64, String)> = [
        (1, "released"),
        (2, "in_cinemas"),
        (3, "released"),
        (4, "physical_release"),
        (5, "released"),
        (6, "released"),
        (7, "released"),
    ]
    .into_iter()
    .map(|(tmdb_id, gate)| (tmdb_id, gate.to_owned()))
    .collect();
    assert_eq!(
        expected,
        gates(&pool).await,
        "every announced gate becomes released, undated included; other gates stay",
    );

    apply_through_version(&pool, PRE_RELEASED_DEFAULT_VERSION + 1).await;
    assert_eq!(
        expected,
        gates(&pool).await,
        "re-applying the migrations leaves the flipped gates as they are",
    );
    pool.close().await;
}

// Migration 0086: the original language of every movie and series
// (`original_language`). Every existing title starts unknown.

const PRE_ORIGINAL_LANGUAGE_VERSION: i64 = 85;

// `(table, id, original_language)` for every movie, then every series.
async fn original_languages(pool: &Pool) -> Vec<(String, i64, Option<String>)> {
    sqlx::query_as(
        "SELECT 'movies', id, original_language FROM movies
             UNION ALL
             SELECT 'series', id, original_language FROM series
             ORDER BY 1, 2",
    )
    .fetch_all(pool.read())
    .await
    .expect("original languages")
}

// `(table, declared type, notnull, default)` of each `original_language` column.
async fn original_language_columns(pool: &Pool) -> Vec<(String, String, i64, Option<String>)> {
    sqlx::query_as(
        "SELECT 'movies', type, \"notnull\", dflt_value FROM pragma_table_info('movies')
                 WHERE name = 'original_language'
             UNION ALL
             SELECT 'series', type, \"notnull\", dflt_value FROM pragma_table_info('series')
                 WHERE name = 'original_language'
             ORDER BY 1",
    )
    .fetch_all(pool.read())
    .await
    .expect("original language columns")
}

#[tokio::test]
async fn s2_0086_existing_titles_get_an_unknown_original_language() {
    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_ORIGINAL_LANGUAGE_VERSION).await;
    let movie_id = seed_movie(&pool).await;
    let (series_id, _season_id, _episode_id) = seed_series(&pool).await;

    run(&pool).await.expect("0086 applies");

    assert_eq!(
        (
            vec![
                ("movies".to_owned(), "TEXT".to_owned(), 0, None),
                ("series".to_owned(), "TEXT".to_owned(), 0, None),
            ],
            vec![
                ("movies".to_owned(), movie_id, None),
                ("series".to_owned(), series_id, None),
            ],
        ),
        (
            original_language_columns(&pool).await,
            original_languages(&pool).await
        ),
        "0086 adds a nullable, default-less TEXT original_language to movies and series, \
             and every existing title reads unknown",
    );
    pool.close().await;
}

const PRE_AVAILABILITY_DROP_VERSION: i64 = 113;

// Two movies, one with a grab, a file and history, the other with history alone.
async fn availability_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_AVAILABILITY_DROP_VERSION).await;
    for statement in [
        "INSERT INTO root_folders (id, path, media_type, created_at)
             VALUES (1, '/library', 'movies', 1)",
        "INSERT INTO movies
                 (id, tmdb_id, title, genres, monitored, root_folder_id, quality_profile_id,
                  availability_min, in_cinemas_at, added_at)
             VALUES (1, 603, 'The Matrix', '[]', 1, 1, 1, 'announced', 100, 1),
                    (2, 550, 'Fight Club', '[]', 0, 1, 1, 'released', NULL, 2)",
        "INSERT INTO grab_history
                 (id, release_id, title, download_client, external_id, status, grabbed_at,
                  movie_id)
             VALUES (1, 'r1', 'The.Matrix', 1, 'h1', 'imported', 10, 1)",
        "INSERT INTO movie_files (id, movie_id, path, size_bytes, quality, added_at, grab_id)
             VALUES (1, 1, '/library/The Matrix.mkv', 1, 'Bluray1080p', 1, 1)",
        "INSERT INTO movie_history (movie_id, event, created_at)
             VALUES (1, 'imported', 11), (2, 'grabbed', 12)",
    ] {
        sqlx::query(statement)
            .execute(pool.write())
            .await
            .expect("the 0113 movies are seeded");
    }
    pool
}

type MovieChildren = (i64, i64, i64, Vec<Option<i64>>);

async fn movie_children(pool: &Pool) -> MovieChildren {
    let (movies, files, history): (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM movies), (SELECT COUNT(*) FROM movie_files),
                    (SELECT COUNT(*) FROM movie_history)",
    )
    .fetch_one(pool.read())
    .await
    .expect("the movie rows count");
    let grabs: Vec<Option<i64>> =
        sqlx::query_scalar("SELECT movie_id FROM grab_history ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the grabs read");
    (movies, files, history, grabs)
}

async fn movie_indexes_and_triggers(pool: &Pool) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT type, name, sql FROM sqlite_master
              WHERE tbl_name = 'movies' AND type IN ('index', 'trigger') ORDER BY type, name",
    )
    .fetch_all(pool.read())
    .await
    .expect("the movie indexes and triggers read")
}

#[tokio::test]
async fn s2_0114_drops_availability_min_and_keeps_every_movie_child_index_and_trigger() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = availability_pool(&dir).await;
    let before = (
        movie_children(&pool).await,
        movie_indexes_and_triggers(&pool).await,
    );

    run(&pool).await.expect("0114 applies");

    assert_eq!(
        (false, before),
        (
            columns(&pool, "movies")
                .await
                .contains(&"availability_min".to_owned()),
            (
                movie_children(&pool).await,
                movie_indexes_and_triggers(&pool).await,
            ),
        ),
        "the column goes; every movie, file, history row and grab link stays, and so do \
             the movie indexes and both activity triggers",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0114_soft_rollback_restores_the_0113_schema_and_every_movie() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = availability_pool(&dir).await;
    let pre_drop_schema = schema_objects(&pool).await;
    let children = movie_children(&pool).await;
    run(&pool).await.expect("0114 and 0115 apply");

    run_soft_rollback(&pool, &soft_rollback_through(114)).await;
    let availability: Vec<String> =
        sqlx::query_scalar("SELECT availability_min FROM movies ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the movies read");
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        movie_children(&pool).await,
        availability,
    );
    run(&pool).await.expect("0114 and 0115 apply again");

    assert_eq!(
        (
            (
                (1..=PRE_AVAILABILITY_DROP_VERSION).collect::<Vec<_>>(),
                pre_drop_schema,
                children,
                vec!["in_cinemas".to_owned(), "in_cinemas".to_owned()],
            ),
            false,
        ),
        (
            rolled_back,
            columns(&pool, "movies")
                .await
                .contains(&"availability_min".to_owned()),
        ),
        "the rollback leaves versions 1 to 113, exactly the 0113 schema, every movie and \
             its children, each movie back on in_cinemas, and a redeploy drops the column again",
    );
    pool.close().await;
}

fn monitored_after_0105() -> (Vec<(i64, i64, i64, i64)>, i64) {
    (
        vec![
            (81189, 0, 0, 0),
            (81189, 1, 1, 1),
            (81189, 2, 1, 1),
            (305_288, 1, 0, 0),
            (305_288, 2, 0, 0),
            (318_970, 1, 0, 0),
            (318_970, 2, 0, 0),
        ],
        2,
    )
}

#[tokio::test]
async fn s2_0105_monitors_every_regular_season_behind_an_approved_whole_series_request() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = whole_series_request_pool(&dir).await;

    run(&pool).await.expect("0105 applies");

    assert_eq!(
        monitored_after_0105(),
        season_monitoring(&pool).await,
        "the approved whole-series request's season 2 and its episode are monitored, \
             recording two remonitor events; its Specials, the season request's series and the \
             completed request's series stay as they were",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0105_soft_rollback_keeps_the_flags_and_a_redeploy_changes_nothing() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = whole_series_request_pool(&dir).await;
    let pre_seasons_schema = schema_objects(&pool).await;
    run(&pool).await.expect("0105 applies");

    run_soft_rollback(&pool, &soft_rollback_through(105)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        season_monitoring(&pool).await,
    );
    run(&pool).await.expect("0105 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_WHOLE_SERIES_SEASONS_VERSION).collect::<Vec<_>>(),
                pre_seasons_schema,
                monitored_after_0105(),
            ),
            monitored_after_0105(),
        ),
        (rolled_back, season_monitoring(&pool).await),
        "the rollback leaves versions 1 to 104, the 0104 schema and the flags as 0105 set \
             them, and a redeploy changes nothing",
    );
    pool.close().await;
}

const PRE_REMOVAL_NOTE_VERSION: i64 = 105;

async fn removal_note_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_REMOVAL_NOTE_VERSION).await;
    let (series, season, watched) = seed_series(&pool).await;
    for (number, monitored) in [(2, 1), (3, 0)] {
        sqlx::query(
            "INSERT INTO episodes (series_id, season_id, number, aired_at, monitored)
                 VALUES (?1, ?2, ?3, 1000, ?4)",
        )
        .bind(series)
        .bind(season)
        .bind(number)
        .bind(monitored)
        .execute(pool.write())
        .await
        .expect("episode");
    }
    sqlx::query("UPDATE episodes SET monitored = 0 WHERE id = ?1")
        .bind(watched)
        .execute(pool.write())
        .await
        .expect("cleanup unmonitors the watched episode");
    for (episode, release_title) in [
        (watched, None),
        (watched + 1, None),
        (
            watched + 2,
            Some("file disappeared outside cider: /tv/s01e03.mkv"),
        ),
    ] {
        sqlx::query(
            "INSERT INTO episode_history (episode_id, kind, release_title, quality, created_at)
                 VALUES (?1, 'deleted', ?2, 'WebDl1080p', 2000)",
        )
        .bind(episode)
        .bind(release_title)
        .execute(pool.write())
        .await
        .expect("deleted row");
    }
    pool
}

async fn deleted_release_titles(pool: &Pool) -> Vec<Option<String>> {
    sqlx::query_scalar(
        "SELECT release_title FROM episode_history WHERE kind = 'deleted' ORDER BY episode_id",
    )
    .fetch_all(pool.read())
    .await
    .expect("deleted rows")
}

#[tokio::test]
async fn s2_0106_notes_cleanups_removals_and_leaves_the_operators_deletes() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = removal_note_pool(&dir).await;

    run(&pool).await.expect("0106 applies");

    assert_eq!(
        vec![
            Some("removed after watching".to_owned()),
            None,
            Some("file disappeared outside cider: /tv/s01e03.mkv".to_owned()),
        ],
        deleted_release_titles(&pool).await,
        "only the unnoted delete of an unmonitored episode is noted as cleanup's",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0106_soft_rollback_restores_the_0105_schema_and_keeps_the_notes() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = removal_note_pool(&dir).await;
    let pre_note_schema = schema_objects(&pool).await;
    run(&pool).await.expect("0106 applies");
    let noted = deleted_release_titles(&pool).await;

    run_soft_rollback(&pool, &soft_rollback_through(106)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        deleted_release_titles(&pool).await,
    );
    run(&pool).await.expect("0106 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_REMOVAL_NOTE_VERSION).collect::<Vec<_>>(),
                pre_note_schema,
                noted.clone(),
            ),
            noted,
        ),
        (rolled_back, deleted_release_titles(&pool).await),
        "the rollback leaves versions 1 to 105, exactly the 0105 schema and the \
             notes, and a redeploy changes no row",
    );
    pool.close().await;
}

const PRE_SERIES_ALIASES_VERSION: i64 = 123;

const SEED_TWO_SERIES: [&str; 3] = [
    "INSERT INTO root_folders (id, path, media_type, created_at) VALUES (1, '/tv', 'tv', 1)",
    "INSERT INTO series (id, tvdb_id, title, status, quality_profile_id, root_folder_id,
                             added_at)
         VALUES (26, 318970, 'Great Greek Myths', 'ended', 2, 1, 1),
                (27, 81189, 'Breaking Bad', 'ended', 2, 1, 1)",
    "INSERT INTO series_aliases (series_id, title, year)
         VALUES (26, 'Great Greek Myths The Iliad', 2019),
                (27, 'Breaking Bad Extended', NULL),
                (26, 'Great Greek Myths The Odyssey', 2020)",
];

async fn alias_rows(pool: &Pool) -> Vec<(i64, String, Option<i64>)> {
    sqlx::query_as("SELECT series_id, title, year FROM series_aliases ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the aliases read")
}

async fn series_count(pool: &Pool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM series")
        .fetch_one(pool.read())
        .await
        .expect("the series count")
}

async fn insert_alias(pool: &Pool, title: &str, year: Option<i64>) -> bool {
    sqlx::query("INSERT INTO series_aliases (series_id, title, year) VALUES (26, ?1, ?2)")
        .bind(title)
        .bind(year)
        .execute(pool.write())
        .await
        .is_ok()
}

#[tokio::test]
async fn s2_0124_deleting_a_series_deletes_its_aliases() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    run(&pool).await.expect("every migration applies");
    seed(&pool, &SEED_TWO_SERIES).await;

    sqlx::query("DELETE FROM series WHERE id = 26")
        .execute(pool.write())
        .await
        .expect("the series is deleted");

    assert_eq!(
        vec![(27, "Breaking Bad Extended".to_owned(), None)],
        alias_rows(&pool).await,
        "a deleted series takes its aliases with it and leaves every other series' aliases",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0124_stores_only_a_title_of_1_to_512_bytes_and_a_four_digit_year() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    run(&pool).await.expect("every migration applies");
    seed(&pool, &SEED_TWO_SERIES[..2]).await;
    let too_long = "x".repeat(513);
    let longest = "é".repeat(256);

    let stored = [
        insert_alias(&pool, "", None).await,
        insert_alias(&pool, &too_long, None).await,
        insert_alias(&pool, "The Iliad", Some(999)).await,
        insert_alias(&pool, "The Iliad", Some(10_000)).await,
        insert_alias(&pool, &longest, Some(1000)).await,
        insert_alias(&pool, "The Odyssey", Some(9999)).await,
    ];

    assert_eq!(
        [false, false, false, false, true, true],
        stored,
        "an empty title, a title past 512 bytes and a year outside 1000 to 9999 are \
             refused; 512 bytes of two-byte letters and the edge years are stored",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0124_soft_rollback_restores_the_0123_schema_and_keeps_every_series() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_SERIES_ALIASES_VERSION).await;
    let pre_aliases_schema = schema_objects(&pool).await;
    run(&pool).await.expect("0124 applies");
    seed(&pool, &SEED_TWO_SERIES).await;

    run_soft_rollback(&pool, &soft_rollback_through(124)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        series_count(&pool).await,
    );
    run(&pool).await.expect("0124 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_SERIES_ALIASES_VERSION).collect::<Vec<_>>(),
                pre_aliases_schema,
                2,
            ),
            Vec::<(i64, String, Option<i64>)>::new(),
        ),
        (rolled_back, alias_rows(&pool).await),
        "the rollback leaves versions 1 to 123, the 0123 schema and every series, and a \
             redeploy starts every series with no alias",
    );
    pool.close().await;
}

fn new_seasons_version() -> i64 {
    MIGRATOR
        .iter()
        .find(|migration| migration.description == "series new seasons")
        .expect("the migration of the New seasons switch")
        .version
}

// A series with its regular seasons monitored, one with a lone episode
// monitored under a season that is not, and one with nothing monitored.
async fn new_seasons_pool(dir: &TempDir) -> Pool {
    let pool = whole_series_request_pool(dir).await;
    apply_through_version(&pool, new_seasons_version() - 1).await;
    sqlx::query(
        "UPDATE episodes SET monitored = 1
             WHERE id = (SELECT max(episodes.id) FROM episodes
                         JOIN series ON series.id = episodes.series_id
                         WHERE series.tvdb_id = 318970)",
    )
    .execute(pool.write())
    .await
    .expect("a lone episode is monitored");
    pool
}

async fn new_seasons_switches(pool: &Pool) -> Vec<(i64, i64)> {
    sqlx::query_as("SELECT tvdb_id, monitors_new_seasons FROM series ORDER BY tvdb_id")
        .fetch_all(pool.read())
        .await
        .expect("the switches read")
}

async fn requests_that_turned_it_on(pool: &Pool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM requests WHERE turned_on_new_seasons <> 0")
        .fetch_one(pool.read())
        .await
        .expect("the requests read")
}

#[tokio::test]
async fn new_seasons_start_on_exactly_where_a_season_is_monitored() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = new_seasons_pool(&dir).await;
    let before = season_monitoring(&pool).await;

    run(&pool).await.expect("the migration applies");
    let third_value = sqlx::query("UPDATE series SET monitors_new_seasons = 2")
        .execute(pool.write())
        .await;

    assert_eq!(
        (
            vec![(81189, 1), (305_288, 0), (318_970, 0)],
            before,
            0,
            true
        ),
        (
            new_seasons_switches(&pool).await,
            season_monitoring(&pool).await,
            requests_that_turned_it_on(&pool).await,
            third_value.is_err(),
        ),
        "the switch starts on for the one series with a monitored season, a lone monitored \
             episode is no follow, no season or episode changes, no stored request turned it on, \
             and it takes only a yes or a no",
    );
    pool.close().await;
}

#[tokio::test]
async fn the_soft_rollback_of_the_new_seasons_switch_keeps_every_series_and_request() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = new_seasons_pool(&dir).await;
    let before = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        season_monitoring(&pool).await,
    );
    run(&pool).await.expect("the migration applies");
    sqlx::query("UPDATE series SET monitors_new_seasons = 1")
        .execute(pool.write())
        .await
        .expect("every switch is turned on");

    let version = u32::try_from(new_seasons_version()).expect("a small version");
    run_soft_rollback(&pool, &soft_rollback_through(version)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        season_monitoring(&pool).await,
    );
    run(&pool).await.expect("the migration applies again");

    assert_eq!(
        (before, vec![(81189, 1), (305_288, 0), (318_970, 0)]),
        (rolled_back, new_seasons_switches(&pool).await),
        "the rollback leaves the versions, the schema and every flag as they were, and a \
             redeploy starts each switch from its seasons again",
    );
    pool.close().await;
}
