use tempfile::TempDir;

use crate::pool::Pool;

use super::super::run;
use super::{
    applied_versions, apply_through_version, fk_check_is_empty, run_soft_rollback, schema_objects,
    seed_album, seed_artist, seed_movie, seed_series, soft_rollback_through,
};

const FILE_GRAB_LINK_VERSION: i64 = 77;

// Migration 0078: a grab or blocklist row typed to a title that is gone, or
// to an id a later title took over, is detached (target_kind and target_id
// cleared together); an open one is first retired as failed, the same step a
// title delete now takes. Data only: every row is kept.

// The `failure_reason` 0078 and a title delete record on an open grab they retire.
const TITLE_DELETED: &str = "its library title was deleted";

// A retired grab's reason that 0078 must leave as it was.
const STALLED: &str = "stalled: no download progress within the stall TTL";

const OCCUPANT_ADDED_AT: i64 = 1_000;

// A `grab_history` row as `(id, target_kind, target_id, status, failure_reason)`.
type GrabTargetRow = (i64, Option<String>, Option<i64>, String, Option<String>);

// A `download_blocklist` row as `(id, target_kind, target_id)`.
type BlocklistTargetRow = (i64, Option<String>, Option<i64>);

#[derive(Clone, Copy)]
enum Detach {
    Kept,
    Detached,
    Retired,
}

struct StaleTargets {
    grabs: Vec<(GrabTargetRow, Detach)>,
    blocklist: Vec<(BlocklistTargetRow, Detach)>,
}

impl StaleTargets {
    fn grabs_before(&self) -> Vec<GrabTargetRow> {
        self.grabs.iter().map(|(row, _)| row.clone()).collect()
    }

    fn grabs_after(&self) -> Vec<GrabTargetRow> {
        self.grabs
            .iter()
            .map(
                |((id, kind, target, status, reason), outcome)| match outcome {
                    Detach::Kept => (*id, kind.clone(), *target, status.clone(), reason.clone()),
                    Detach::Detached => (*id, None, None, status.clone(), reason.clone()),
                    Detach::Retired => (
                        *id,
                        None,
                        None,
                        "failed".to_owned(),
                        Some(TITLE_DELETED.to_owned()),
                    ),
                },
            )
            .collect()
    }

    fn blocklist_after(&self) -> Vec<BlocklistTargetRow> {
        self.blocklist
            .iter()
            .map(|((id, kind, target), outcome)| match outcome {
                Detach::Kept => (*id, kind.clone(), *target),
                Detach::Detached | Detach::Retired => (*id, None, None),
            })
            .collect()
    }
}

// A seeded row's typed target as `(target_kind, target_id)`, or `None`.
type SeedTarget = Option<(&'static str, i64)>;

struct GrabSeed {
    target: SeedTarget,
    status: &'static str,
    grabbed_at: i64,
    failure_reason: Option<&'static str>,
    outcome: Detach,
}

const fn grab_seed(
    target: SeedTarget,
    status: &'static str,
    grabbed_at: i64,
    failure_reason: Option<&'static str>,
    outcome: Detach,
) -> GrabSeed {
    GrabSeed {
        target,
        status,
        grabbed_at,
        failure_reason,
        outcome,
    }
}

// The titles a 0078 test's rows point at: a movie and a series added at [`OCCUPANT_ADDED_AT`], and an album (albums record no added time).
struct Occupants {
    movie: i64,
    series: i64,
    album: i64,
}

const GONE_MOVIE: i64 = 900;
const GONE_SERIES: i64 = 901;
const GONE_ALBUM: i64 = 902;

async fn seed_occupants(pool: &Pool) -> Occupants {
    let movie = seed_movie(pool).await;
    let (series, _season, _episode) = seed_series(pool).await;
    for table in ["movies", "series"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET added_at = ?1"
        )))
        .bind(OCCUPANT_ADDED_AT)
        .execute(pool.write())
        .await
        .expect("date the occupant");
    }
    let artist = seed_artist(pool, "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await;
    let album = seed_album(pool, artist, "f22942a1-6f70-4f48-866e-238cb2308fbd").await;
    Occupants {
        movie,
        series,
        album,
    }
}

fn stale_grab_seeds(occupants: &Occupants) -> Vec<GrabSeed> {
    let (movie, series, album) = (
        Some(("movie", occupants.movie)),
        Some(("series", occupants.series)),
        Some(("album", occupants.album)),
    );
    let (before, at, after) = (
        OCCUPANT_ADDED_AT - 1,
        OCCUPANT_ADDED_AT,
        OCCUPANT_ADDED_AT + 1,
    );
    vec![
        grab_seed(movie, "imported", after, None, Detach::Kept),
        grab_seed(movie, "grabbed", at, None, Detach::Kept),
        grab_seed(movie, "imported", before, None, Detach::Detached),
        grab_seed(movie, "failed", before, Some(STALLED), Detach::Detached),
        grab_seed(movie, "grabbed", before, None, Detach::Retired),
        grab_seed(
            Some(("movie", GONE_MOVIE)),
            "imported",
            after,
            None,
            Detach::Detached,
        ),
        grab_seed(
            Some(("movie", GONE_MOVIE)),
            "failed",
            after,
            None,
            Detach::Detached,
        ),
        grab_seed(
            Some(("movie", GONE_MOVIE)),
            "grabbed",
            after,
            None,
            Detach::Retired,
        ),
        grab_seed(series, "imported", after, None, Detach::Kept),
        grab_seed(series, "imported", before, None, Detach::Detached),
        grab_seed(series, "grabbed", before, None, Detach::Retired),
        grab_seed(
            Some(("series", GONE_SERIES)),
            "failed",
            after,
            Some(STALLED),
            Detach::Detached,
        ),
        grab_seed(album, "imported", 1, None, Detach::Kept),
        grab_seed(
            Some(("album", GONE_ALBUM)),
            "imported",
            after,
            None,
            Detach::Detached,
        ),
        grab_seed(
            Some(("album", GONE_ALBUM)),
            "grabbed",
            after,
            None,
            Detach::Retired,
        ),
        grab_seed(None, "imported", 1, None, Detach::Kept),
    ]
}

fn stale_blocklist_seeds(occupants: &Occupants) -> Vec<(SeedTarget, i64, Detach)> {
    let (movie, series) = (
        Some(("movie", occupants.movie)),
        Some(("series", occupants.series)),
    );
    let (before, after) = (OCCUPANT_ADDED_AT - 1, OCCUPANT_ADDED_AT + 1);
    vec![
        (movie, after, Detach::Kept),
        (movie, before, Detach::Detached),
        (Some(("movie", GONE_MOVIE)), after, Detach::Detached),
        (series, after, Detach::Kept),
        (series, before, Detach::Detached),
        (Some(("series", GONE_SERIES)), after, Detach::Detached),
        (Some(("album", occupants.album)), 1, Detach::Kept),
        (Some(("album", GONE_ALBUM)), after, Detach::Detached),
        (None, after, Detach::Kept),
    ]
}

async fn seed_stale_targets(pool: &Pool) -> StaleTargets {
    let occupants = seed_occupants(pool).await;
    let mut grabs = Vec::new();
    for (index, seed) in (0_i64..).zip(stale_grab_seeds(&occupants)) {
        let (kind, target_id) = seed.target.unzip();
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO grab_history
                     (release_id, title, download_client, external_id, target_kind, target_id,
                      status, grabbed_at, failure_reason)
                 VALUES (?1, 'Release', 1, ?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
        )
        .bind(format!("rid-{index}"))
        .bind(kind)
        .bind(target_id)
        .bind(seed.status)
        .bind(seed.grabbed_at)
        .bind(seed.failure_reason)
        .fetch_one(pool.write())
        .await
        .expect("seed a grab");
        let row = (
            id,
            kind.map(str::to_owned),
            target_id,
            seed.status.to_owned(),
            seed.failure_reason.map(str::to_owned),
        );
        grabs.push((row, seed.outcome));
    }
    let mut blocklist = Vec::new();
    for (index, (target, blocklisted_at, outcome)) in
        (0_i64..).zip(stale_blocklist_seeds(&occupants))
    {
        let (kind, target_id) = target.unzip();
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO download_blocklist
                     (release_id, title, target_kind, target_id, reason, blocklisted_at)
                 VALUES (?1, 'Release', ?2, ?3, 'stalled', ?4) RETURNING id",
        )
        .bind(format!("rid-blocked-{index}"))
        .bind(kind)
        .bind(target_id)
        .bind(blocklisted_at)
        .fetch_one(pool.write())
        .await
        .expect("seed a blocklist row");
        blocklist.push(((id, kind.map(str::to_owned), target_id), outcome));
    }
    StaleTargets { grabs, blocklist }
}

async fn grab_target_rows(pool: &Pool) -> Vec<GrabTargetRow> {
    sqlx::query_as(
        "SELECT id, target_kind, target_id, status, failure_reason
             FROM grab_history ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("grab rows")
}

async fn blocklist_target_rows(pool: &Pool) -> Vec<BlocklistTargetRow> {
    sqlx::query_as("SELECT id, target_kind, target_id FROM download_blocklist ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("blocklist rows")
}

// Rows of `grab_history` and of `download_blocklist` with exactly one of `target_kind` / `target_id` set, a shape every reader rejects.
async fn half_set_target_rows(pool: &Pool) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM grab_history
                      WHERE (target_kind IS NULL) <> (target_id IS NULL)),
                    (SELECT count(*) FROM download_blocklist
                      WHERE (target_kind IS NULL) <> (target_id IS NULL))",
    )
    .fetch_one(pool.read())
    .await
    .expect("half-set target counts")
}

async fn stale_target_pool(dir: &TempDir) -> (Pool, StaleTargets) {
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, FILE_GRAB_LINK_VERSION).await;
    let seeded = seed_stale_targets(&pool).await;
    (pool, seeded)
}

#[tokio::test]
async fn s2_0078_retires_and_detaches_every_grab_of_a_gone_or_later_title() {
    let dir = TempDir::new().expect("tempdir");
    let (pool, seeded) = stale_target_pool(&dir).await;

    apply_through_version(&pool, FILE_GRAB_LINK_VERSION + 1).await;

    assert_eq!(
        seeded.grabs_after(),
        grab_target_rows(&pool).await,
        "a grab typed to a movie, series or album id no row holds, or grabbed before the \
             movie or series now holding its id was added, is detached, and retired as failed \
             first when open; a grab of an existing title grabbed at or after it was added, an \
             album grab of an existing album, and an untargeted grab are kept",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0078_detaches_every_blocklist_row_of_a_gone_or_later_title() {
    let dir = TempDir::new().expect("tempdir");
    let (pool, seeded) = stale_target_pool(&dir).await;

    apply_through_version(&pool, FILE_GRAB_LINK_VERSION + 1).await;

    assert_eq!(
        seeded.blocklist_after(),
        blocklist_target_rows(&pool).await,
        "a blocklist row typed to an id no row holds, or blocklisted before the movie or \
             series now holding its id was added, is detached; the rest are kept",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0078_keeps_every_row_and_leaves_no_half_set_target() {
    let dir = TempDir::new().expect("tempdir");
    let (pool, seeded) = stale_target_pool(&dir).await;
    let before = seeded.grabs_before().len();

    apply_through_version(&pool, FILE_GRAB_LINK_VERSION + 1).await;

    assert_eq!(
        (before, seeded.blocklist.len(), (0, 0), true, true),
        (
            grab_target_rows(&pool).await.len(),
            blocklist_target_rows(&pool).await.len(),
            half_set_target_rows(&pool).await,
            fk_check_is_empty(&pool).await,
            target_detach_applied(&pool).await,
        ),
        "0078 deletes no grab or blocklist row, never clears one target column without \
             the other, leaves every foreign key satisfied, and is recorded as applied",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0078_a_half_set_target_fails_its_guard_and_changes_nothing() {
    // A row carrying a target id with no kind names no title 0078 could
    // detach, and every reader rejects it; 0078 fails closed rather than
    // leave it behind, and rolls back the rows it did detach.
    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, FILE_GRAB_LINK_VERSION).await;
    sqlx::query(
        "INSERT INTO grab_history
                 (release_id, title, download_client, external_id, target_kind, target_id,
                  status, grabbed_at)
             VALUES ('rid-gone', 'Release', 1, 'hash-gone', 'movie', ?1, 'grabbed', 1)",
    )
    .bind(GONE_MOVIE)
    .execute(pool.write())
    .await
    .expect("seed a grab of a gone movie");
    sqlx::query(
        "INSERT INTO download_blocklist
                 (release_id, title, target_kind, target_id, reason, blocklisted_at)
             VALUES ('rid-half', 'Release', NULL, 7, 'stalled', 1)",
    )
    .execute(pool.write())
    .await
    .expect("seed a half-set blocklist row");
    let before = (
        grab_target_rows(&pool).await,
        blocklist_target_rows(&pool).await,
    );

    let outcome = run(&pool).await.map_err(|err| err.to_string());

    assert_eq!(
        (true, before, false),
        (
            outcome.is_err_and(|message| message.contains("target_detach_no_half_set")),
            (
                grab_target_rows(&pool).await,
                blocklist_target_rows(&pool).await,
            ),
            target_detach_applied(&pool).await,
        ),
        "a half-set target fails 0078 on its guard, and the grab it had retired and \
             detached is back as it was, with 0078 unrecorded",
    );
    pool.close().await;
}

async fn target_detach_applied(pool: &Pool) -> bool {
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE version = 78 AND success")
            .fetch_one(pool.read())
            .await
            .expect("migration lookup");
    count == 1
}

const PRE_GRAB_TARGET_FK_VERSION: i64 = 109;

async fn grab_targets_pool(dir: &TempDir, dangling: bool) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_GRAB_TARGET_FK_VERSION).await;
    let mut statements = vec![
        "INSERT INTO root_folders (id, path, media_type, created_at)
             VALUES (1, '/library', 'movies', 1)",
        "INSERT INTO movies
                 (id, tmdb_id, title, genres, monitored, root_folder_id, quality_profile_id,
                  availability_min, added_at)
             VALUES (1, 603, 'The Matrix', '[]', 1, 1, 1, 'released', 1)",
        "INSERT INTO series (id, tvdb_id, title, status, quality_profile_id, root_folder_id,
                                 added_at)
             VALUES (2, 81189, 'Breaking Bad', 'ended', 2, 1, 1)",
        "INSERT INTO artists
                 (id, name, sort_name, metadata_profile_id, quality_profile_id, root_folder_id,
                  added_at)
             VALUES (1, 'Radiohead', 'Radiohead', 1, 3, 1, 1)",
        "INSERT INTO albums (id, artist_id, title, release_type, monitored)
             VALUES (5, 1, 'OK Computer', 'Album', 1)",
        "INSERT INTO grab_history
                 (id, release_id, title, download_client, external_id, status, grabbed_at,
                  target_kind, target_id)
             VALUES (1, 'r1', 'The.Matrix', 1, 'h1', 'imported', 10, 'movie', 1),
                    (2, 'r2', 'Breaking.Bad.S01', 1, 'h2', 'failed', 11, 'series', 2),
                    (3, 'r3', 'Radiohead - OK Computer', 1, 'h3', 'grabbed', 12, 'album', 5),
                    (4, 'r4', 'Free text', 1, 'h4', 'grabbed', 13, NULL, NULL)",
        "INSERT INTO download_blocklist
                 (release_id, title, target_kind, target_id, reason, blocklisted_at)
             VALUES ('b1', 'The.Matrix.CAM', 'movie', 1, 'unusable', 20),
                    ('b2', 'Radiohead - OK Computer [MP3]', 'album', 5, 'stalled', 21),
                    ('b3', 'Free text', NULL, NULL, 'stalled', 22)",
        "INSERT INTO grab_refusal (release_id, target_kind, target_id, reason, refused_at)
             VALUES ('f1', 'series', 2, 'refused', 30),
                    ('f2', NULL, NULL, 'refused', 31)",
        "INSERT INTO movie_files (id, movie_id, path, size_bytes, quality, added_at, grab_id)
             VALUES (1, 1, '/library/The Matrix.mkv', 1, 'Bluray1080p', 1, 1)",
        "INSERT INTO download_hold (download_client, external_id, grab_id, held_at)
             VALUES (1, 'h3', 3, 40)",
    ];
    if dangling {
        statements.extend([
            "INSERT INTO grab_history
                     (id, release_id, title, download_client, external_id, status, grabbed_at,
                      target_kind, target_id)
                 VALUES (5, 'r5', 'Gone.Movie', 1, 'h5', 'grabbed', 14, 'movie', 9),
                        (6, 'r6', 'Gone - Album', 1, 'h6', 'imported', 15, 'album', 6)",
            "INSERT INTO download_blocklist
                     (release_id, title, target_kind, target_id, reason, blocklisted_at)
                 VALUES ('b4', 'Gone.Movie', 'movie', 9, 'unusable', 23)",
            "INSERT INTO grab_refusal (release_id, target_kind, target_id, reason, refused_at)
                 VALUES ('f3', 'album', 6, 'refused', 32)",
        ]);
    }
    for statement in statements {
        sqlx::query(statement)
            .execute(pool.write())
            .await
            .expect("the 0109 rows are seeded");
    }
    pool
}

type TitleColumns = (Option<i64>, Option<i64>, Option<i64>);
type GrabTitleRow = (
    i64,
    String,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);
type TitleRow = (String, Option<i64>, Option<i64>, Option<i64>);

async fn grab_title_columns(pool: &Pool) -> Vec<(i64, String, Option<String>, TitleColumns)> {
    let rows: Vec<GrabTitleRow> = sqlx::query_as(
        "SELECT id, status, failure_reason, movie_id, series_id, album_id
                   FROM grab_history ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("the grabs read");
    rows.into_iter()
        .map(|(id, status, reason, movie, series, album)| {
            (id, status, reason, (movie, series, album))
        })
        .collect()
}

async fn title_columns(pool: &Pool, table: &str) -> Vec<(String, TitleColumns)> {
    let rows: Vec<TitleRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT release_id, movie_id, series_id, album_id FROM {table} ORDER BY id"
    )))
    .fetch_all(pool.read())
    .await
    .expect("the rows read");
    rows.into_iter()
        .map(|(release_id, movie, series, album)| (release_id, (movie, series, album)))
        .collect()
}

#[tokio::test]
async fn s2_0110_maps_each_target_pair_to_its_column_and_clears_dangling_ones() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = grab_targets_pool(&dir, true).await;

    run(&pool).await.expect("0110 applies");
    sqlx::query("DELETE FROM albums WHERE id = 5")
        .execute(pool.write())
        .await
        .expect("the album is deleted");

    let gone = Some(TITLE_DELETED.to_owned());
    assert_eq!(
        (
            vec![
                (1, "imported".to_owned(), None, (Some(1), None, None)),
                (2, "failed".to_owned(), None, (None, Some(2), None)),
                (3, "grabbed".to_owned(), None, (None, None, None)),
                (4, "grabbed".to_owned(), None, (None, None, None)),
                (5, "failed".to_owned(), gone, (None, None, None)),
                (6, "imported".to_owned(), None, (None, None, None)),
            ],
            vec![
                ("b1".to_owned(), (Some(1), None, None)),
                ("b2".to_owned(), (None, None, None)),
                ("b3".to_owned(), (None, None, None)),
                ("b4".to_owned(), (None, None, None)),
            ],
            vec![
                ("f1".to_owned(), (None, Some(2), None)),
                ("f2".to_owned(), (None, None, None)),
                ("f3".to_owned(), (None, None, None)),
            ],
        ),
        (
            grab_title_columns(&pool).await,
            title_columns(&pool, "download_blocklist").await,
            title_columns(&pool, "grab_refusal").await,
        ),
        "each pair naming a title moves to that title's column, a pair naming no row \
             becomes no target (an open grab of it retired as its title deleted), and deleting \
             a title clears its column on every row naming it",
    );
    pool.close().await;
}

async fn target_pairs(pool: &Pool) -> Vec<(String, Option<String>, Option<i64>)> {
    sqlx::query_as(
        "SELECT 'grab ' || id || ' ' || status, target_kind, target_id FROM grab_history
             UNION ALL
             SELECT 'blocklist ' || release_id, target_kind, target_id FROM download_blocklist
             UNION ALL
             SELECT 'refusal ' || release_id, target_kind, target_id FROM grab_refusal
             UNION ALL
             SELECT 'file ' || id, NULL, grab_id FROM movie_files
             UNION ALL
             SELECT 'hold ' || external_id, NULL, grab_id FROM download_hold
             ORDER BY 1",
    )
    .fetch_all(pool.read())
    .await
    .expect("the target pairs read")
}

#[tokio::test]
async fn s2_0110_soft_rollback_restores_the_0109_schema_and_keeps_every_grab_entry_and_refusal() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = grab_targets_pool(&dir, false).await;
    let pre_fk_schema = schema_objects(&pool).await;
    let pairs = target_pairs(&pool).await;
    run(&pool).await.expect("0110 applies");

    run_soft_rollback(&pool, &soft_rollback_through(110)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        target_pairs(&pool).await,
    );
    run(&pool).await.expect("0110 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_GRAB_TARGET_FK_VERSION).collect::<Vec<_>>(),
                pre_fk_schema,
                pairs,
            ),
            vec![
                (1, "imported".to_owned(), None, (Some(1), None, None)),
                (2, "failed".to_owned(), None, (None, Some(2), None)),
                (3, "grabbed".to_owned(), None, (None, None, Some(5))),
                (4, "grabbed".to_owned(), None, (None, None, None)),
            ],
        ),
        (rolled_back, grab_title_columns(&pool).await),
        "the rollback leaves versions 1 to 109, exactly the 0109 schema and every grab, \
             blocklist entry, refusal, file link and hold with its target pair, and a redeploy \
             maps the pairs again",
    );
    pool.close().await;
}
