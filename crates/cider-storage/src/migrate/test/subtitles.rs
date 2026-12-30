use tempfile::TempDir;

use crate::pool::Pool;

use super::super::run;
use super::{
    applied_versions, apply_through_version, run_soft_rollback, schema_objects, seed_movie,
    seed_series, soft_rollback_through,
};

const SUBTITLES_VERSION: u32 = 143;

// Movie file 1 and episode file 2 are in the library.
const REFUSED: [&str; 13] = [
    "INSERT INTO subtitle_settings (id) VALUES (2)",
    "UPDATE subtitle_settings SET make_subtitles = 2",
    "UPDATE subtitle_settings
        SET make_subtitles = 1, translating_model = 'm', languages = '[\"es\"]'",
    "UPDATE subtitle_settings
        SET make_subtitles = 1, url = 'http://192.0.2.10/v1', languages = '[\"es\"]'",
    "UPDATE subtitle_settings
        SET make_subtitles = 1, url = 'http://192.0.2.10/v1', translating_model = 'm'",
    "INSERT INTO subtitle_work (movie_file_id, episode_file_id) VALUES (1, 2)",
    "INSERT INTO subtitle_work (movie_file_id) VALUES (NULL)",
    "INSERT INTO subtitle_work (movie_file_id) VALUES (3)",
    "INSERT INTO subtitle_work (movie_file_id, seen, in_file, english, beside, english_beside, own)
        VALUES (1, '1 1', '[]', 'picture', '[]', 0, '[]')",
    "INSERT INTO subtitle_work
            (movie_file_id, seen, in_file, beside, english_beside, own, draft)
        VALUES (1, '1 1', '[]', '[]', 0, '[]', '{}')",
    "INSERT INTO subtitle_work (movie_file_id, in_file) VALUES (1, '[]')",
    "INSERT INTO subtitle_work (movie_file_id, script) VALUES (1, '{}')",
    "INSERT INTO subtitle_work (movie_file_id, seen) VALUES (1, '1 1')",
];

const TAKEN: [&str; 4] = [
    "UPDATE subtitle_settings
        SET make_subtitles = 1, url = 'http://192.0.2.10/v1', translating_model = 'm',
            languages = '[\"es\"]'",
    "INSERT INTO subtitle_work (episode_file_id) VALUES (2)",
    "INSERT INTO subtitle_work (movie_file_id, seen, in_file, english, beside, english_beside, own)
        VALUES (1, '1 1', '[]', 'sound', '[]', 0, '[]')",
    "UPDATE subtitle_work SET script = '{}', draft_language = 'es', draft = '{}'
      WHERE movie_file_id = 1",
];

#[tokio::test]
async fn subtitles_come_switched_off_and_empty_and_go_leaving_the_library() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, i64::from(SUBTITLES_VERSION) - 1).await;
    seed_a_movie_and_an_episode_file(&pool).await;
    let earlier = (applied_versions(&pool).await, schema_objects(&pool).await);
    let library = files(&pool).await;

    run(&pool).await.expect("0143 applies");
    let at_first: (i64, String, Option<String>, Option<i64>, i64) = sqlx::query_as(
        "SELECT make_subtitles, languages, url, updated_at,
                (SELECT count(*) FROM subtitle_work)
           FROM subtitle_settings",
    )
    .fetch_one(pool.read())
    .await
    .expect("the one row");
    assert_eq!((0, "[]".to_owned(), None, None, 0), at_first);

    for refused in REFUSED {
        assert!(
            !applies(&pool, refused).await,
            "the schema refuses {refused}"
        );
    }
    for taken in TAKEN {
        assert!(applies(&pool, taken).await, "the schema takes {taken}");
    }

    run_soft_rollback(&pool, &soft_rollback_through(SUBTITLES_VERSION)).await;
    assert_eq!(
        (earlier, library),
        (
            (applied_versions(&pool).await, schema_objects(&pool).await),
            files(&pool).await,
        ),
        "the rollback takes the two tables alone",
    );
    pool.close().await;
}

async fn seed_a_movie_and_an_episode_file(pool: &Pool) {
    let movie = seed_movie(pool).await;
    let (_series, _season, episode) = seed_series(pool).await;
    sqlx::query(
        "INSERT INTO movie_files (id, movie_id, path, size_bytes, quality, added_at)
         VALUES (1, ?1, '/data/movies/Harbor Lights.mkv', 1, 'WebDl1080p', 1)",
    )
    .bind(movie)
    .execute(pool.write())
    .await
    .expect("a movie file");
    sqlx::query(
        "INSERT INTO episode_files (id, path, size_bytes, imported_at)
         VALUES (2, '/data/tv/Northbound S01E01.mkv', 1, 1)",
    )
    .execute(pool.write())
    .await
    .expect("an episode file");
    sqlx::query("INSERT INTO episode_file_episodes (episode_file_id, episode_id) VALUES (2, ?1)")
        .bind(episode)
        .execute(pool.write())
        .await
        .expect("the episode's file");
}

async fn applies(pool: &Pool, statement: &'static str) -> bool {
    sqlx::query(statement).execute(pool.write()).await.is_ok()
}

async fn files(pool: &Pool) -> Vec<(i64, String)> {
    sqlx::query_as(
        "SELECT id, path FROM movie_files UNION ALL SELECT id, path FROM episode_files ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("the library's files read")
}
