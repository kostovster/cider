use tempfile::TempDir;

use crate::pool::Pool;

use super::super::run;
use super::{
    PRE_SEARCH_RESUME_VERSION, applied_versions, apply_through_version, columns, run_soft_rollback,
    schema_objects, search_resume_pool, seed_album, seed_artist, seed_series,
    soft_rollback_through, unix_now,
};

async fn search_resumed(pool: &Pool) -> Vec<(i64, Option<i64>)> {
    sqlx::query_as("SELECT id, search_resumed_at FROM albums ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("every album has a search_resumed_at")
}

#[tokio::test]
async fn s2_0097_resumes_every_album_with_a_failure_since_its_last_import() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = search_resume_pool(&dir).await;
    let before = unix_now();

    apply_through_version(&pool, PRE_SEARCH_RESUME_VERSION + 1).await;
    let after = unix_now();
    let resumed: Vec<(i64, bool)> = search_resumed(&pool)
        .await
        .into_iter()
        .map(|(album, at)| (album, at.is_some_and(|at| before <= at && at <= after)))
        .collect();

    assert_eq!(
        vec![(1, true), (2, false), (3, true), (4, false)],
        resumed,
        "an album with a failure since its last import is resumed at the upgrade, \
             one whose failures an import followed or with none is not",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0097_keeps_the_album_triggers_and_marks_no_failure_as_setup() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = search_resume_pool(&dir).await;
    let triggers_before = album_triggers(&pool).await;

    apply_through_version(&pool, PRE_SEARCH_RESUME_VERSION + 1).await;
    let setup_failures: Vec<i64> =
        sqlx::query_scalar("SELECT setup_failure FROM track_history ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("every history row has a setup_failure flag");
    let bad_flag = sqlx::query("UPDATE track_history SET setup_failure = 2")
        .execute(pool.write())
        .await
        .is_err();

    assert_eq!(
        (triggers_before.clone(), vec![0; 5], true, 2),
        (
            album_triggers(&pool).await,
            setup_failures,
            bad_flag,
            triggers_before.len(),
        ),
        "the albums table keeps its two triggers, no earlier failure is a setup \
             failure, and the flag is 0 or 1",
    );
    pool.close().await;
}

async fn album_triggers(pool: &Pool) -> Vec<(String, Option<String>)> {
    sqlx::query_as(
        "SELECT name, sql FROM sqlite_master
              WHERE type = 'trigger' AND tbl_name = 'albums' ORDER BY name",
    )
    .fetch_all(pool.read())
    .await
    .expect("the album triggers read")
}

const PRE_STOP_DROP_VERSION: i64 = 112;

#[tokio::test]
async fn s2_0113_drops_the_stop_columns_and_keeps_every_row_and_album_trigger() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = search_resume_pool(&dir).await;
    apply_through_version(&pool, PRE_STOP_DROP_VERSION).await;
    sqlx::query("UPDATE albums SET search_resumed_at = 300 WHERE id = 1")
        .execute(pool.write())
        .await
        .expect("an album is resumed");
    let triggers_before = album_triggers(&pool).await;

    run(&pool).await.expect("0113 applies");
    let kept: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM albums), (SELECT COUNT(*) FROM track_history)",
    )
    .fetch_one(pool.read())
    .await
    .expect("the rows count");

    assert_eq!(
        ((4, 5), false, false, triggers_before),
        (
            kept,
            columns(&pool, "albums")
                .await
                .contains(&"search_resumed_at".to_owned()),
            columns(&pool, "track_history")
                .await
                .contains(&"setup_failure".to_owned()),
            album_triggers(&pool).await,
        ),
        "both columns go, every album and history row stays, and so do the album \
             triggers",
    );
    pool.close().await;
}

async fn last_searched(pool: &Pool) -> Vec<(i64, Option<i64>)> {
    sqlx::query_as("SELECT id, last_search_at FROM albums ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("every album has a last_search_at")
}

#[tokio::test]
async fn s2_0113_soft_rollback_restores_the_0112_schema_and_keeps_every_row() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = search_resume_pool(&dir).await;
    apply_through_version(&pool, PRE_STOP_DROP_VERSION).await;
    sqlx::query("UPDATE albums SET last_search_at = 400 + id WHERE id IN (1, 3)")
        .execute(pool.write())
        .await
        .expect("two albums were searched");
    let pre_drop_schema = schema_objects(&pool).await;
    let searched = last_searched(&pool).await;
    run(&pool).await.expect("0113 applies");

    run_soft_rollback(&pool, &soft_rollback_through(113)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        last_searched(&pool).await,
        search_resumed(&pool).await,
    );
    run(&pool).await.expect("0113 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_STOP_DROP_VERSION).collect::<Vec<_>>(),
                pre_drop_schema,
                searched,
                vec![(1, None), (2, None), (3, None), (4, None)],
            ),
            false,
        ),
        (
            rolled_back,
            columns(&pool, "albums")
                .await
                .contains(&"search_resumed_at".to_owned()),
        ),
        "the rollback leaves versions 1 to 112, exactly the 0112 schema and every \
             album's last search, with no album resumed, and a redeploy drops the column again",
    );
    pool.close().await;
}

const PRE_ITEM_SEARCH_STAMP_VERSION: i64 = 101;

// A series stamped at 7000 with its one episode, and an artist never
// searched with its one album, at 0101.
async fn item_search_stamp_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_ITEM_SEARCH_STAMP_VERSION).await;
    let (series, _season, _episode) = seed_series(&pool).await;
    sqlx::query("UPDATE series SET last_search_at = 7000 WHERE id = ?1")
        .bind(series)
        .execute(pool.write())
        .await
        .expect("the series is stamped");
    let artist = seed_artist(&pool, "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await;
    seed_album(&pool, artist, "f22942a1-6f70-4f48-866e-238cb2308fbd").await;
    pool
}

async fn item_rows(pool: &Pool) -> (Vec<i64>, Vec<i64>) {
    (
        sqlx::query_scalar("SELECT id FROM episodes ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("episode ids"),
        sqlx::query_scalar("SELECT id FROM albums ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("album ids"),
    )
}

async fn item_stamps(pool: &Pool) -> (Vec<Option<i64>>, Vec<Option<i64>>) {
    (
        sqlx::query_scalar("SELECT last_search_at FROM episodes ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("episode stamps"),
        sqlx::query_scalar("SELECT last_search_at FROM albums ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("album stamps"),
    )
}

#[tokio::test]
async fn s2_0102_starts_each_episode_and_album_at_its_series_or_artist_stamp() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = item_search_stamp_pool(&dir).await;

    run(&pool).await.expect("0102 applies");

    assert_eq!(
        (vec![Some(7000)], vec![None]),
        item_stamps(&pool).await,
        "an episode starts at its series' stamp, and an album of an artist never \
             searched starts unstamped",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0102_soft_rollback_restores_the_0101_schema_and_keeps_every_row() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = item_search_stamp_pool(&dir).await;
    let pre_stamp_schema = schema_objects(&pool).await;
    let before = item_rows(&pool).await;
    run(&pool).await.expect("0102 applies");

    run_soft_rollback(&pool, &soft_rollback_through(102)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        item_rows(&pool).await,
    );
    run(&pool).await.expect("0102 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_ITEM_SEARCH_STAMP_VERSION).collect::<Vec<_>>(),
                pre_stamp_schema,
                before,
            ),
            (vec![Some(7000)], vec![None]),
        ),
        (rolled_back, item_stamps(&pool).await),
        "the rollback leaves versions 1 to 101, exactly the 0101 schema and every \
             episode and album, and a redeploy stamps them again",
    );
    pool.close().await;
}

const PRE_PACK_FALLBACK_VERSION: i64 = 103;

// A series with one season and episode, and an artist with one album, at
// 0103.
async fn pack_fallback_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_PACK_FALLBACK_VERSION).await;
    seed_series(&pool).await;
    let artist = seed_artist(&pool, "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await;
    seed_album(&pool, artist, "f22942a1-6f70-4f48-866e-238cb2308fbd").await;
    pool
}

#[derive(Debug, PartialEq, Eq)]
struct SeasonAndArtistIds {
    seasons: Vec<i64>,
    artists: Vec<i64>,
}

async fn season_and_artist_rows(pool: &Pool) -> SeasonAndArtistIds {
    SeasonAndArtistIds {
        seasons: sqlx::query_scalar("SELECT id FROM seasons ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("season ids"),
        artists: sqlx::query_scalar("SELECT id FROM artists ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("artist ids"),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct PackFallbackColumns {
    empty_search_cycles: Vec<i64>,
    discography_checked_at: Vec<Option<i64>>,
    deleted_release_groups: Vec<String>,
}

impl PackFallbackColumns {
    // The one seeded season and artist as 0104 leaves them.
    fn fresh() -> Self {
        Self {
            empty_search_cycles: vec![0],
            discography_checked_at: vec![None],
            deleted_release_groups: Vec::new(),
        }
    }
}

async fn pack_fallback_columns(pool: &Pool) -> PackFallbackColumns {
    PackFallbackColumns {
        empty_search_cycles: sqlx::query_scalar(
            "SELECT empty_search_cycles FROM seasons ORDER BY id",
        )
        .fetch_all(pool.read())
        .await
        .expect("season counts"),
        discography_checked_at: sqlx::query_scalar(
            "SELECT discography_checked_at FROM artists ORDER BY id",
        )
        .fetch_all(pool.read())
        .await
        .expect("artist checks"),
        deleted_release_groups: sqlx::query_scalar(
            "SELECT mb_id FROM deleted_release_groups ORDER BY mb_id",
        )
        .fetch_all(pool.read())
        .await
        .expect("deleted release groups"),
    }
}

#[tokio::test]
async fn s2_0104_starts_every_season_at_no_empty_search_every_artist_unchecked_and_no_album_deleted()
 {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = pack_fallback_pool(&dir).await;

    run(&pool).await.expect("0104 applies");

    assert_eq!(
        PackFallbackColumns::fresh(),
        pack_fallback_columns(&pool).await,
        "a season starts with no empty search, an artist's discography unchecked, and \
             no deleted release group is remembered",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0104_deleted_release_groups_go_with_their_artist() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = pack_fallback_pool(&dir).await;
    run(&pool).await.expect("0104 applies");
    sqlx::query(
        "INSERT INTO deleted_release_groups (artist_id, mb_id) \
             SELECT id, '2e3c1a6d-6b9f-4a59-9b0a-3f0c2f1d4e01' FROM artists",
    )
    .execute(pool.write())
    .await
    .expect("remember a deleted release group");
    let remembered = pack_fallback_columns(&pool).await.deleted_release_groups;

    sqlx::query("DELETE FROM artists")
        .execute(pool.write())
        .await
        .expect("delete the artist");

    assert_eq!(
        (
            vec!["2e3c1a6d-6b9f-4a59-9b0a-3f0c2f1d4e01".to_owned()],
            Vec::<String>::new()
        ),
        (
            remembered,
            pack_fallback_columns(&pool).await.deleted_release_groups
        ),
        "an artist's deleted release groups are dropped with the artist",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0104_soft_rollback_restores_the_0103_schema_and_keeps_every_season_and_artist() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = pack_fallback_pool(&dir).await;
    let pre_fallback_schema = schema_objects(&pool).await;
    let before = season_and_artist_rows(&pool).await;
    run(&pool).await.expect("0104 applies");
    sqlx::query(
        "INSERT INTO deleted_release_groups (artist_id, mb_id) \
             SELECT id, '2e3c1a6d-6b9f-4a59-9b0a-3f0c2f1d4e01' FROM artists",
    )
    .execute(pool.write())
    .await
    .expect("remember a deleted release group");

    run_soft_rollback(&pool, &soft_rollback_through(104)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        season_and_artist_rows(&pool).await,
    );
    run(&pool).await.expect("0104 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_PACK_FALLBACK_VERSION).collect::<Vec<_>>(),
                pre_fallback_schema,
                before,
            ),
            PackFallbackColumns::fresh(),
        ),
        (rolled_back, pack_fallback_columns(&pool).await),
        "the rollback leaves versions 1 to 103, exactly the 0103 schema and every \
             season and artist, and a redeploy adds both columns and an empty \
             deleted_release_groups back",
    );
    pool.close().await;
}

const PRE_ITEM_FILL_VERSION: i64 = 118;

// At 0118: an album searched at 7000 with two tracks, one of an album never
// searched, an open and an imported grab of the first album, and a refusal.
async fn item_fill_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_ITEM_FILL_VERSION).await;
    let artist = seed_artist(&pool, "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await;
    let searched = seed_album(&pool, artist, "f22942a1-6f70-4f48-866e-238cb2308fbd").await;
    let unsearched = seed_album(&pool, artist, "f22942a1-6f70-4f48-866e-238cb2308fbe").await;
    sqlx::query("UPDATE albums SET last_search_at = 7000 WHERE id = ?1")
        .bind(searched)
        .execute(pool.write())
        .await
        .expect("the album is stamped");
    for (album, number) in [(searched, 1_i64), (searched, 2), (unsearched, 1)] {
        sqlx::query(
            "INSERT INTO tracks (album_id, disc_number, track_number, title)
                 VALUES (?1, 1, ?2, 'Airbag')",
        )
        .bind(album)
        .bind(number)
        .execute(pool.write())
        .await
        .expect("a track is seeded");
    }
    for (external_id, status) in [("hash-open", "grabbed"), ("hash-done", "imported")] {
        sqlx::query(
            "INSERT INTO grab_history
                     (release_id, title, download_client, external_id, status, grabbed_at, album_id)
                 VALUES (?1, 'OK Computer', 1, ?1, ?2, 100, ?3)",
        )
        .bind(external_id)
        .bind(status)
        .bind(searched)
        .execute(pool.write())
        .await
        .expect("a grab is seeded");
    }
    sqlx::query(
        "INSERT INTO grab_refusal (release_id, reason, refused_at, album_id)
             VALUES ('rid-refused', 'the release link answered 404', 200, ?1)",
    )
    .bind(searched)
    .execute(pool.write())
    .await
    .expect("a refusal is seeded");
    pool
}

// Every album, track, grab and refusal row by id.
async fn item_fill_rows(pool: &Pool) -> (Vec<i64>, Vec<i64>, Vec<(i64, String)>, Vec<i64>) {
    (
        sqlx::query_scalar("SELECT id FROM albums ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("album ids"),
        sqlx::query_scalar("SELECT id FROM tracks ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("track ids"),
        sqlx::query_as("SELECT id, status FROM grab_history ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("grab rows"),
        sqlx::query_scalar("SELECT id FROM grab_refusal ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("refusal ids"),
    )
}

// Each album's empty searches and each track's search stamp, by id.
async fn item_fill_counters(pool: &Pool) -> (Vec<i64>, Vec<Option<i64>>) {
    (
        sqlx::query_scalar("SELECT empty_search_cycles FROM albums ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("album counters"),
        sqlx::query_scalar("SELECT last_search_at FROM tracks ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("track stamps"),
    )
}

// Grab `grab_id` covers track `track_id` with the file it selected.
async fn cover(pool: &Pool, grab_id: i64, track_id: i64) {
    sqlx::query(
        "INSERT INTO grab_tracks (grab_id, track_id, file) VALUES (?1, ?2, '02 Paranoid.flac')",
    )
    .bind(grab_id)
    .bind(track_id)
    .execute(pool.write())
    .await
    .expect("the coverage is recorded");
}

#[tokio::test]
async fn s2_0119_starts_each_track_at_its_album_stamp_and_every_album_at_no_empty_search() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = item_fill_pool(&dir).await;
    let before = item_fill_rows(&pool).await;

    run(&pool).await.expect("0119 applies");
    let coverage: i64 = sqlx::query_scalar("SELECT count(*) FROM grab_tracks")
        .fetch_one(pool.read())
        .await
        .expect("the coverage counts");
    let refused_tracks: Vec<Option<i64>> =
        sqlx::query_scalar("SELECT track_id FROM grab_refusal ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the refusals' tracks read");

    assert_eq!(
        (
            before,
            (vec![0, 0], vec![Some(7000), Some(7000), None]),
            0,
            vec![None],
        ),
        (
            item_fill_rows(&pool).await,
            item_fill_counters(&pool).await,
            coverage,
            refused_tracks,
        ),
        "every row is kept, every album starts at no empty search, each track at its \
             album's search stamp, no grab covers a track and no refusal names one",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0119_soft_rollback_restores_the_0118_schema_and_keeps_every_row() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = item_fill_pool(&dir).await;
    let pre_item_fill_schema = schema_objects(&pool).await;
    let before = item_fill_rows(&pool).await;
    run(&pool).await.expect("0119 applies");
    sqlx::query("UPDATE albums SET empty_search_cycles = 3")
        .execute(pool.write())
        .await
        .expect("the albums count empty searches");
    sqlx::query("UPDATE grab_refusal SET track_id = 1")
        .execute(pool.write())
        .await
        .expect("the refusal names a track");

    run_soft_rollback(&pool, &soft_rollback_through(119)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        item_fill_rows(&pool).await,
    );
    run(&pool).await.expect("0119 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_ITEM_FILL_VERSION).collect::<Vec<_>>(),
                pre_item_fill_schema,
                before,
            ),
            (vec![0, 0], vec![Some(7000), Some(7000), None]),
        ),
        (rolled_back, item_fill_counters(&pool).await),
        "the rollback leaves versions 1 to 118, exactly the 0118 schema and every row, and \
             a redeploy starts the albums and tracks again",
    );
    pool.close().await;
}

#[tokio::test]
async fn the_rollback_of_0119_fails_open_item_grabs_before_dropping_their_coverage() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = item_fill_pool(&dir).await;
    run(&pool).await.expect("0119 applies");
    sqlx::query(
        "INSERT INTO grab_history
                 (release_id, title, download_client, external_id, status, grabbed_at, album_id)
             VALUES ('hash-album', 'OK Computer', 1, 'hash-album', 'grabbed', 300, 1)",
    )
    .execute(pool.write())
    .await
    .expect("an open album grab is seeded");
    // The open grab and the imported one cover track 2; the open album
    // grab covers none.
    cover(&pool, 1, 2).await;
    cover(&pool, 2, 2).await;
    let rollback_started = unix_now();

    run_soft_rollback(&pool, &soft_rollback_through(119)).await;
    let grabs: Vec<(i64, String, Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT id, status, failure_reason, finished_at FROM grab_history ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("the grabs read");
    let ended_by_the_rollback = grabs
        .iter()
        .map(|(_, _, _, finished_at)| finished_at.is_some_and(|at| rollback_started <= at))
        .collect::<Vec<_>>();
    let outcomes = grabs
        .into_iter()
        .map(|(id, status, reason, _)| (id, status, reason))
        .collect::<Vec<_>>();

    assert_eq!(
        (
            vec![
                (
                    1,
                    "failed".to_owned(),
                    Some("rolled back before item fill".to_owned()),
                ),
                (2, "imported".to_owned(), None),
                (3, "grabbed".to_owned(), None),
            ],
            vec![true, false, false],
        ),
        (outcomes, ended_by_the_rollback),
        "the open item grab ends failed at the rollback, so the older image never walks its \
             download as an album grab; the imported item grab and the open album grab stay as \
             they were",
    );
    pool.close().await;
}
