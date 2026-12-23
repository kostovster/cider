use tempfile::TempDir;

use crate::pool::Pool;

use super::super::run;
use super::{
    apply_through_version, insert_file, insert_track, seed_album, seed_artist, seed_track_library,
    track_tuples,
};

// Migration 0080: a track outside its album's standard edition can be
// optional (`tracks.edition_extra`), and an album records when the track
// refresh compared it with that edition (`albums.edition_judged_at`).

const PRE_EDITION_EXTRA_VERSION: i64 = 79;

async fn edition_columns(pool: &Pool) -> (Vec<Option<String>>, Vec<Option<i64>>) {
    (
        sqlx::query_scalar("SELECT edition_extra FROM tracks ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("track edition marks"),
        sqlx::query_scalar("SELECT edition_judged_at FROM albums ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("album edition stamps"),
    )
}

async fn pre_edition_extra_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_EDITION_EXTRA_VERSION).await;
    seed_track_library(&pool).await;
    pool
}

#[tokio::test]
async fn s2_0080_leaves_every_track_unmarked_and_every_album_unjudged() {
    let dir = TempDir::new().expect("tempdir");
    let pool = pre_edition_extra_pool(&dir).await;
    let before = track_tuples(&pool).await;
    let albums: i64 = sqlx::query_scalar("SELECT count(*) FROM albums")
        .fetch_one(pool.read())
        .await
        .expect("album count");

    run(&pool).await.expect("0080 applies");

    assert_eq!(
        (
            before.clone(),
            (
                vec![None; before.len()],
                vec![None; usize::try_from(albums).expect("album count")],
            ),
        ),
        (track_tuples(&pool).await, edition_columns(&pool).await),
        "0080 changes no track, marks none and stamps no album",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0080_accepts_only_optional_and_wanted_as_an_edition_mark() {
    let dir = TempDir::new().expect("tempdir");
    let pool = pre_edition_extra_pool(&dir).await;
    run(&pool).await.expect("0080 applies");
    let track_id: i64 = sqlx::query_scalar("SELECT min(id) FROM tracks")
        .fetch_one(pool.read())
        .await
        .expect("a track");

    let mut outcomes = Vec::new();
    for mark in ["optional", "wanted", "maybe"] {
        outcomes.push(
            sqlx::query("UPDATE tracks SET edition_extra = ?1 WHERE id = ?2")
                .bind(mark)
                .bind(track_id)
                .execute(pool.write())
                .await
                .map_err(|err| err.to_string())
                .is_ok(),
        );
    }

    assert_eq!(
        vec![true, true, false],
        outcomes,
        "the CHECK constraint takes the two marks and refuses anything else",
    );
    pool.close().await;
}

// Migration 0088: an album records the release its tracklist came from
// (`albums.release_mb_id`), NULL for the release group's standard edition.

const PRE_ALBUM_RELEASE_VERSION: i64 = 87;

#[tokio::test]
async fn s2_0088_keeps_every_album_on_its_standard_edition() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_ALBUM_RELEASE_VERSION).await;
    seed_track_library(&pool).await;
    let before = track_tuples(&pool).await;

    run(&pool).await.expect("0088 applies");

    assert_eq!(
        (
            before,
            vec![("release_mb_id".to_owned(), "TEXT".to_owned(), 0)],
            true,
        ),
        (
            track_tuples(&pool).await,
            album_release_column(&pool).await,
            album_releases(&pool).await.iter().all(Option::is_none),
        ),
        "0088 adds a nullable TEXT release_mb_id, NULL on every album, and changes no track",
    );
    pool.close().await;
}

async fn album_release_column(pool: &Pool) -> Vec<(String, String, i64)> {
    sqlx::query_as(
        "SELECT name, type, \"notnull\" FROM pragma_table_info('albums')
             WHERE name = 'release_mb_id'",
    )
    .fetch_all(pool.read())
    .await
    .expect("pragma_table_info reads the albums columns")
}

async fn album_releases(pool: &Pool) -> Vec<Option<String>> {
    sqlx::query_scalar("SELECT release_mb_id FROM albums ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the album releases read")
}

// Migration 0090: the track refresh compares an album with its standard
// edition again where a second unmarked track can take a file-less one's
// listed position (`albums.edition_judged_at` cleared).

const PRE_EDITION_REJUDGE_VERSION: i64 = 89;

// A compared album, stamped 7, holding `tracks` as `(edition_extra, filed)`.
async fn seed_judged_album(
    pool: &Pool,
    artist_id: i64,
    mb_id: &str,
    tracks: &[(Option<&str>, bool)],
) -> i64 {
    let album_id = seed_album(pool, artist_id, mb_id).await;
    for (number, (mark, filed)) in (1_i64..).zip(tracks) {
        let track_id = insert_track(pool, album_id, None, 1, number, "Smoke").await;
        sqlx::query("UPDATE tracks SET edition_extra = ?1 WHERE id = ?2")
            .bind(*mark)
            .bind(track_id)
            .execute(pool.write())
            .await
            .expect("the track takes its edition mark");
        if *filed {
            insert_file(
                pool,
                track_id,
                &format!("/data/music/{mb_id}/{number}.flac"),
            )
            .await;
        }
    }
    sqlx::query("UPDATE albums SET edition_judged_at = 7 WHERE id = ?1")
        .bind(album_id)
        .execute(pool.write())
        .await
        .expect("the album is compared");
    album_id
}

// Six compared albums, in id order: two unmarked tracks, one file-less
// (re-compared); every unmarked track filed; one unmarked file-less track
// beside an optional and a wanted one; the first shape filled from another
// edition; the first shape not compared yet; the first shape unmonitored
// (re-compared).
async fn seed_rejudge_library(pool: &Pool) {
    let artist_id = seed_artist(pool, "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await;
    let repeat = [(None, false), (None, true)];
    seed_judged_album(
        pool,
        artist_id,
        "a0000000-0000-4000-8000-000000000001",
        &repeat,
    )
    .await;
    seed_judged_album(
        pool,
        artist_id,
        "a0000000-0000-4000-8000-000000000002",
        &[(None, true), (None, true), (Some("optional"), false)],
    )
    .await;
    seed_judged_album(
        pool,
        artist_id,
        "a0000000-0000-4000-8000-000000000003",
        &[
            (None, false),
            (Some("optional"), false),
            (Some("wanted"), true),
        ],
    )
    .await;
    let other_edition = seed_judged_album(
        pool,
        artist_id,
        "a0000000-0000-4000-8000-000000000004",
        &repeat,
    )
    .await;
    let unjudged = seed_judged_album(
        pool,
        artist_id,
        "a0000000-0000-4000-8000-000000000005",
        &repeat,
    )
    .await;
    let unmonitored = seed_judged_album(
        pool,
        artist_id,
        "a0000000-0000-4000-8000-000000000006",
        &repeat,
    )
    .await;
    for (statement, album_id) in [
        (
            "UPDATE albums SET release_mb_id = '24036e7c-ef22-40db-a688-d30f2b9f4b44' \
                 WHERE id = ?1",
            other_edition,
        ),
        (
            "UPDATE albums SET edition_judged_at = NULL WHERE id = ?1",
            unjudged,
        ),
        ("UPDATE albums SET monitored = 0 WHERE id = ?1", unmonitored),
    ] {
        sqlx::query(statement)
            .bind(album_id)
            .execute(pool.write())
            .await
            .expect("the album takes its shape");
    }
}

async fn edition_marks_and_files(pool: &Pool) -> Vec<(i64, Option<String>, i64)> {
    sqlx::query_as(
        "SELECT t.id, t.edition_extra,
                    (SELECT count(*) FROM track_files f WHERE f.track_id = t.id)
               FROM tracks t ORDER BY t.id",
    )
    .fetch_all(pool.read())
    .await
    .expect("the track marks and files read")
}

async fn rejudge_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_EDITION_REJUDGE_VERSION).await;
    seed_rejudge_library(&pool).await;
    pool
}

#[tokio::test]
async fn s2_0090_clears_the_stamp_only_where_a_second_unmarked_track_can_take_a_position() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = rejudge_pool(&dir).await;
    let before = (
        track_tuples(&pool).await,
        edition_marks_and_files(&pool).await,
    );

    run(&pool).await.expect("0090 applies");

    assert_eq!(
        (before, vec![None, Some(7), Some(7), Some(7), None, None],),
        (
            (
                track_tuples(&pool).await,
                edition_marks_and_files(&pool).await
            ),
            edition_columns(&pool).await.1,
        ),
        "0090 leaves every track, mark and file, and clears the stamp of the compared \
             standard-edition albums, monitored or not, where a file-less unmarked track has \
             an unmarked rival",
    );
    pool.close().await;
}
