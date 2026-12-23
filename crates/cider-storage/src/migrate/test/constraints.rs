use tempfile::TempDir;

use super::{migrated_pool, seed_album, seed_artist, seed_movie, seed_series};

#[tokio::test]
async fn deleting_a_movie_cascades_to_files_and_history() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let movie_id = seed_movie(&pool).await;

    sqlx::query(
        "INSERT INTO movie_files (movie_id, path, size_bytes, quality, added_at)
             VALUES (?1, '/data/movies/fc.mkv', 1, 'WebDl1080p', 1)",
    )
    .bind(movie_id)
    .execute(pool.write())
    .await
    .expect("movie file");
    sqlx::query(
        "INSERT INTO movie_history (movie_id, event, created_at)
             VALUES (?1, 'imported', 1)",
    )
    .bind(movie_id)
    .execute(pool.write())
    .await
    .expect("movie history");

    sqlx::query("DELETE FROM movies WHERE id = ?1")
        .bind(movie_id)
        .execute(pool.write())
        .await
        .expect("delete movie");

    let files: i64 = sqlx::query_scalar("SELECT count(*) FROM movie_files WHERE movie_id = ?1")
        .bind(movie_id)
        .fetch_one(pool.read())
        .await
        .expect("file count");
    let history: i64 = sqlx::query_scalar("SELECT count(*) FROM movie_history WHERE movie_id = ?1")
        .bind(movie_id)
        .fetch_one(pool.read())
        .await
        .expect("history count");
    assert_eq!(0, files, "movie_files must cascade-delete with the movie");
    assert_eq!(
        0, history,
        "movie_history must cascade-delete with the movie"
    );
    pool.close().await;
}

#[tokio::test]
async fn movie_fk_restricts_deleting_a_root_in_use() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let movie_id = seed_movie(&pool).await;
    let root_folder_id: i64 = sqlx::query_scalar("SELECT root_folder_id FROM movies WHERE id = ?1")
        .bind(movie_id)
        .fetch_one(pool.read())
        .await
        .expect("root id");
    let result = sqlx::query("DELETE FROM root_folders WHERE id = ?1")
        .bind(root_folder_id)
        .execute(pool.write())
        .await;
    assert!(
        result.is_err(),
        "a root folder referenced by a movie must not be deletable",
    );
    pool.close().await;
}

#[tokio::test]
async fn deleting_a_series_cascades_through_seasons_episodes_files_and_history() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let (series_id, season_id, episode_id) = seed_series(&pool).await;

    // One episode_file attached to the episode via the join, plus a history
    // row on the episode.
    let file_id: i64 = sqlx::query_scalar(
        "INSERT INTO episode_files (path, size_bytes, imported_at)
             VALUES ('/data/tv/s01e01.mkv', 1, 1) RETURNING id",
    )
    .fetch_one(pool.write())
    .await
    .expect("episode file");
    sqlx::query("INSERT INTO episode_file_episodes (episode_file_id, episode_id) VALUES (?1, ?2)")
        .bind(file_id)
        .bind(episode_id)
        .execute(pool.write())
        .await
        .expect("join row");
    sqlx::query(
        "INSERT INTO episode_history (episode_id, kind, created_at)
             VALUES (?1, 'imported', 1)",
    )
    .bind(episode_id)
    .execute(pool.write())
    .await
    .expect("episode history");

    sqlx::query("DELETE FROM series WHERE id = ?1")
        .bind(series_id)
        .execute(pool.write())
        .await
        .expect("delete series");

    // seasons → episodes → join → history all cascade; the standalone file
    // row stays (it has no FK to episodes), but its join row is gone.
    let seasons: i64 = sqlx::query_scalar("SELECT count(*) FROM seasons WHERE series_id = ?1")
        .bind(series_id)
        .fetch_one(pool.read())
        .await
        .expect("season count");
    let episodes: i64 = sqlx::query_scalar("SELECT count(*) FROM episodes WHERE id = ?1")
        .bind(episode_id)
        .fetch_one(pool.read())
        .await
        .expect("episode count");
    let links: i64 =
        sqlx::query_scalar("SELECT count(*) FROM episode_file_episodes WHERE episode_id = ?1")
            .bind(episode_id)
            .fetch_one(pool.read())
            .await
            .expect("link count");
    let history: i64 =
        sqlx::query_scalar("SELECT count(*) FROM episode_history WHERE episode_id = ?1")
            .bind(episode_id)
            .fetch_one(pool.read())
            .await
            .expect("history count");
    let _ = season_id;
    assert_eq!(0, seasons, "seasons must cascade-delete with the series");
    assert_eq!(0, episodes, "episodes must cascade-delete with the series");
    assert_eq!(
        0, links,
        "episode_file_episodes join rows must cascade with the episode",
    );
    assert_eq!(
        0, history,
        "episode_history must cascade-delete with the episode",
    );
    pool.close().await;
}

#[tokio::test]
async fn series_fk_restricts_deleting_a_root_or_profile_in_use() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let (series_id, _season_id, _episode_id) = seed_series(&pool).await;
    let root_folder_id: i64 = sqlx::query_scalar("SELECT root_folder_id FROM series WHERE id = ?1")
        .bind(series_id)
        .fetch_one(pool.read())
        .await
        .expect("root id");
    let quality_profile_id: i64 =
        sqlx::query_scalar("SELECT quality_profile_id FROM series WHERE id = ?1")
            .bind(series_id)
            .fetch_one(pool.read())
            .await
            .expect("profile id");

    let root_result = sqlx::query("DELETE FROM root_folders WHERE id = ?1")
        .bind(root_folder_id)
        .execute(pool.write())
        .await;
    assert!(
        root_result.is_err(),
        "a root folder referenced by a series must not be deletable",
    );
    let profile_result = sqlx::query("DELETE FROM quality_profiles WHERE id = ?1")
        .bind(quality_profile_id)
        .execute(pool.write())
        .await;
    assert!(
        profile_result.is_err(),
        "a quality profile referenced by a series must not be deletable",
    );
    pool.close().await;
}

#[tokio::test]
async fn deleting_an_artist_cascades_through_albums_tracks_files_history() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let artist_id = seed_artist(&pool, "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await;
    let album_id = seed_album(&pool, artist_id, "f22942a1-6f70-4f48-866e-238cb2308fbd").await;
    let track_id: i64 = sqlx::query_scalar(
        "INSERT INTO tracks (album_id, disc_number, track_number, title, duration_ms)
             VALUES (?1, 1, 5, 'Karma Police', 261000) RETURNING id",
    )
    .bind(album_id)
    .fetch_one(pool.write())
    .await
    .expect("track");
    sqlx::query(
        "INSERT INTO track_files (track_id, path, size_bytes, quality, parsed, imported_at)
             VALUES (?1, '/data/music/k.flac', 1, '\"Flac\"', '{}', 1)",
    )
    .bind(track_id)
    .execute(pool.write())
    .await
    .expect("track file");
    sqlx::query(
        "INSERT INTO track_history (track_id, kind, release_title, created_at)
             VALUES (?1, 'imported', 'OK Computer', 1)",
    )
    .bind(track_id)
    .execute(pool.write())
    .await
    .expect("track history");

    sqlx::query("DELETE FROM artists WHERE id = ?1")
        .bind(artist_id)
        .execute(pool.write())
        .await
        .expect("delete artist");

    let albums: i64 = sqlx::query_scalar("SELECT count(*) FROM albums WHERE artist_id = ?1")
        .bind(artist_id)
        .fetch_one(pool.read())
        .await
        .expect("album count");
    let tracks: i64 = sqlx::query_scalar("SELECT count(*) FROM tracks WHERE album_id = ?1")
        .bind(album_id)
        .fetch_one(pool.read())
        .await
        .expect("track count");
    let files: i64 = sqlx::query_scalar("SELECT count(*) FROM track_files WHERE track_id = ?1")
        .bind(track_id)
        .fetch_one(pool.read())
        .await
        .expect("file count");
    let history: i64 = sqlx::query_scalar("SELECT count(*) FROM track_history WHERE track_id = ?1")
        .bind(track_id)
        .fetch_one(pool.read())
        .await
        .expect("history count");
    assert_eq!(0, albums, "albums must cascade-delete with the artist");
    assert_eq!(0, tracks, "tracks must cascade-delete with the album");
    assert_eq!(0, files, "track_files must cascade-delete with the track");
    assert_eq!(
        0, history,
        "track_history must cascade-delete with the track"
    );
    pool.close().await;
}

#[tokio::test]
async fn duplicate_album_disc_track_violates_unique() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let artist_id = seed_artist(&pool, "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await;
    let album_id = seed_album(&pool, artist_id, "f22942a1-6f70-4f48-866e-238cb2308fbd").await;
    sqlx::query(
        "INSERT INTO tracks (album_id, disc_number, track_number, title)
             VALUES (?1, 1, 5, 'Karma Police')",
    )
    .bind(album_id)
    .execute(pool.write())
    .await
    .expect("first track");
    let dup = sqlx::query(
        "INSERT INTO tracks (album_id, disc_number, track_number, title)
             VALUES (?1, 1, 5, 'Different Title')",
    )
    .bind(album_id)
    .execute(pool.write())
    .await;
    assert!(
        dup.is_err(),
        "a second track at the same (album_id, disc_number, track_number) must \
             violate the UNIQUE constraint",
    );
    pool.close().await;
}

#[tokio::test]
async fn duplicate_artist_mb_id_violates_unique() {
    const MB: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    seed_artist(&pool, MB).await;
    // A second artist with the same mb_id (different root path to avoid the
    // root_folders UNIQUE getting in the way first).
    let metadata: i64 =
        sqlx::query_scalar("SELECT id FROM metadata_profiles WHERE name = 'Standard'")
            .fetch_one(pool.read())
            .await
            .expect("metadata profile");
    let quality: i64 =
        sqlx::query_scalar("SELECT id FROM quality_profiles WHERE media_type = 'music'")
            .fetch_one(pool.read())
            .await
            .expect("quality profile");
    let root: i64 = sqlx::query_scalar(
        "INSERT INTO root_folders (path, media_type, created_at)
             VALUES ('/data/music2', 'music', 1) RETURNING id",
    )
    .fetch_one(pool.write())
    .await
    .expect("second root folder");
    let dup = sqlx::query(
        "INSERT INTO artists
                 (mb_id, name, sort_name, metadata_profile_id,
                  quality_profile_id, root_folder_id, added_at)
             VALUES (?1, 'Dup', 'Dup', ?2, ?3, ?4, 1)",
    )
    .bind(MB)
    .bind(metadata)
    .bind(quality)
    .bind(root)
    .execute(pool.write())
    .await;
    assert!(
        dup.is_err(),
        "a duplicate artist mb_id must violate the UNIQUE constraint",
    );
    pool.close().await;
}

#[tokio::test]
async fn duplicate_album_mb_id_violates_unique() {
    const MB: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    let artist_id = seed_artist(&pool, "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await;
    seed_album(&pool, artist_id, MB).await;
    let dup = sqlx::query(
        "INSERT INTO albums (artist_id, mb_id, title, release_type, monitored)
             VALUES (?1, ?2, 'Different Album', 'Album', 1)",
    )
    .bind(artist_id)
    .bind(MB)
    .execute(pool.write())
    .await;
    assert!(
        dup.is_err(),
        "a duplicate album mb_id must violate the UNIQUE constraint",
    );
    pool.close().await;
}
