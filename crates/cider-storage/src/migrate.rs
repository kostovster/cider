//! Migration runner.
//!
//! Wraps `sqlx::migrate!()` to embed the SQL files under
//! `crates/cider-storage/migrations/` into the compiled binary.
//! Migrations apply on `ciderd` startup; failure is fatal; once a migration is
//! merged it is frozen.

use cider_core::Role;

use crate::error::StorageError;
use crate::pool::Pool;

/// Embedded migrator. The path is resolved at compile time relative to
/// this crate's manifest dir.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Apply every embedded migration that has not yet been recorded in
/// `_sqlx_migrations`.
///
/// # Errors
/// Returns [`StorageError::Migrate`] with the offending migration's
/// description when an apply fails.
pub async fn run(pool: &Pool) -> Result<(), StorageError> {
    MIGRATOR
        .run(pool.write())
        .await
        .map_err(|e| StorageError::Migrate(e.to_string()))?;
    tracing::info!("migrations applied");
    Ok(())
}

/// Data-integrity preflight: fail LOUDLY if any `api_keys` row is owned by a
/// non-admin `users` account.
///
/// API keys are admin-only. The identity-unification migrations
/// fold request users (role `user`) into `users`, and a `user`-owned key that
/// slipped through must halt startup rather than silently downgrade a
/// privilege boundary.
///
/// # Errors
/// Returns [`StorageError`] when any `api_keys` row's owner has a role other
/// than `admin`.
pub async fn preflight_api_keys_admin_only(pool: &Pool) -> Result<(), StorageError> {
    let offenders = sqlx::query!(
        r#"SELECT
               k.id     AS "key_id!: i64",
               k.prefix AS "prefix!",
               u.id     AS "owner_id!: i64",
               u.role   AS "role!"
           FROM api_keys k
           JOIN users u ON u.id = k.user_id
           WHERE u.role <> ?1
           ORDER BY k.id"#,
        Role::Admin.as_str(),
    )
    .fetch_all(pool.read())
    .await?;
    if offenders.is_empty() {
        return Ok(());
    }
    let detail = offenders
        .iter()
        .map(|row| {
            format!(
                "key #{} (prefix {}) owned by user #{} role={}",
                row.key_id, row.prefix, row.owner_id, row.role,
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    Err(StorageError::Migrate(format!(
        "api keys are admin-only, but {} non-admin-owned key(s) remain: {detail}",
        offenders.len(),
    )))
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use cider_core::QualityTier;

    use super::{MIGRATOR, run};
    use crate::pool::Pool;
    use crate::repo::RequestRepo;
    use sqlx::Error as SqlxError;
    use sqlx::Row as _;
    use tempfile::TempDir;

    // A bare pool on the fully migrated template, not `Storage`: these tests read
    // the schema every migration leaves; the ones that run migrations set up their own.
    async fn migrated_pool(dir: &TempDir) -> Pool {
        let path = dir.path().join("c.db");
        crate::test_util::seed_at(&path);
        Pool::open(path).await.expect("open")
    }

    #[tokio::test]
    async fn forward_apply_on_empty_db_succeeds() {
        let dir = TempDir::new().expect("tempdir");
        let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
        run(&pool).await.expect("migrate");
        pool.close().await;
    }

    #[tokio::test]
    async fn round_trip_apply_is_idempotent() {
        let dir = TempDir::new().expect("tempdir");
        let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
        run(&pool).await.expect("first apply");
        // Second run must be a no-op.
        run(&pool).await.expect("second apply");
        pool.close().await;
    }

    #[test]
    fn migrator_carries_at_least_one_migration() {
        assert!(
            !MIGRATOR.migrations.is_empty(),
            "MIGRATOR must contain at least one embedded migration",
        );
    }

    #[tokio::test]
    async fn every_phase4_table_exists_after_migrate() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        for table in [
            "root_folders",
            "quality_profiles",
            "movies",
            "movie_files",
            "movie_history",
            "webhook_subscribers",
            "series",
            "seasons",
            "episodes",
            "episode_files",
            "episode_file_episodes",
            "episode_history",
            "requests",
            "metadata_profiles",
            "artists",
            "albums",
            "tracks",
            "track_files",
            "track_history",
            "cleanup_settings",
            "cleanup_runs",
            "metadata_settings",
            "plex_settings",
            "jellyfin_settings",
            "webhooks_settings",
            "reconcile_settings",
            "indexer_health_settings",
            "browse_settings",
        ] {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
            )
            .bind(table)
            .fetch_one(pool.read())
            .await
            .expect("table lookup");
            assert_eq!(1, count, "migrations must create the {table} table");
        }
        pool.close().await;
    }

    #[tokio::test]
    async fn every_settings_table_seeds_its_singleton_row() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        for table in [
            "metadata_settings",
            "plex_settings",
            "jellyfin_settings",
            "webhooks_settings",
            "reconcile_settings",
            "indexer_health_settings",
            "browse_settings",
        ] {
            let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT count(*) FROM {table} WHERE id = 1"
            )))
            .fetch_one(pool.read())
            .await
            .unwrap_or_else(|e| panic!("seed lookup for {table}: {e}"));
            assert_eq!(1, count, "{table} must seed its singleton id=1 row");
        }
        pool.close().await;
    }

    #[tokio::test]
    async fn migrations_leave_no_calendar_settings_table() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='calendar_settings'",
        )
        .fetch_one(pool.read())
        .await
        .expect("table lookup");
        assert_eq!(
            0, count,
            "calendar-feed links take no default expiry, so its settings table is dropped"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn fresh_db_seeds_a_movie_tv_and_music_quality_profile() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let movie = sqlx::query(
            "SELECT name, upgrade_allowed FROM quality_profiles WHERE media_type = 'movies'",
        )
        .fetch_one(pool.read())
        .await
        .expect("movie seed row");
        assert_eq!("HD English", movie.get::<String, _>("name"));
        assert_eq!(1_i64, movie.get::<i64, _>("upgrade_allowed"));
        let tv = sqlx::query(
            "SELECT name, upgrade_allowed FROM quality_profiles WHERE media_type = 'tv'",
        )
        .fetch_one(pool.read())
        .await
        .expect("tv seed row");
        assert_eq!("HD English", tv.get::<String, _>("name"));
        assert_eq!(1_i64, tv.get::<i64, _>("upgrade_allowed"));
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM quality_profiles")
            .fetch_one(pool.read())
            .await
            .expect("count");
        assert_eq!(
            3, count,
            "fresh DB seeds one movie, one TV, and one music profile",
        );
        pool.close().await;
    }

    async fn json_array_len(pool: &Pool, json: &str) -> i64 {
        sqlx::query_scalar("SELECT json_array_length(?1)")
            .bind(json)
            .fetch_one(pool.read())
            .await
            .unwrap_or_else(|e| panic!("json_array_length over {json}: {e}"))
    }

    async fn json_array_contains(pool: &Pool, json: &str, needle: &str) -> bool {
        let hits: i64 =
            sqlx::query_scalar("SELECT count(*) FROM json_each(?1) WHERE json_each.value = ?2")
                .bind(json)
                .bind(needle)
                .fetch_one(pool.read())
                .await
                .unwrap_or_else(|e| panic!("json_each over {json}: {e}"));
        0 < hits
    }

    #[tokio::test]
    async fn fresh_db_seeds_the_music_quality_profile_with_its_tier_ladder() {
        // The allowed set + preference order are JSON arrays of the
        // `QualityTier` serde discriminants: the frozen seed, FLAC > MP3 320 >
        // Vorbis high, with the MP3 V0 last resort 0100 appends.
        const TIER_LADDER: &str = r#"["Flac","Mp3_320","Vorbis_High","Mp3_V0"]"#;
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let music = sqlx::query(
            "SELECT name, media_type, allowed, preferred_order FROM quality_profiles \
             WHERE media_type = 'music'",
        )
        .fetch_one(pool.read())
        .await
        .expect("music seed row");
        assert_eq!("High Quality", music.get::<String, _>("name"));
        assert_eq!("music", music.get::<String, _>("media_type"));
        assert_eq!(
            TIER_LADDER,
            music.get::<String, _>("allowed"),
            "the music profile allows FLAC / MP3 320 / Vorbis high / MP3 V0",
        );
        assert_eq!(
            TIER_LADDER,
            music.get::<String, _>("preferred_order"),
            "preferred order is FLAC > MP3 320 > Vorbis high > MP3 V0",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn fresh_db_seeds_the_four_metadata_profiles() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM metadata_profiles")
            .fetch_one(pool.read())
            .await
            .expect("count");
        assert_eq!(4, count, "fresh DB seeds the four metadata profiles");

        // "Albums only" — kind AlbumsOnly, albums alone, the one default, listed
        // last of the seeds.
        let seeds: Vec<(String, String, String, i64, i64)> = sqlx::query_as(
            "SELECT name, kind, allowed_release_types, created_at, is_default
               FROM metadata_profiles ORDER BY created_at, id",
        )
        .fetch_all(pool.read())
        .await
        .expect("the seeded profiles");
        assert_eq!(
            vec![
                ("Standard".to_owned(), 0),
                ("None".to_owned(), 0),
                ("Compilations".to_owned(), 0),
                ("Albums only".to_owned(), 1),
            ],
            seeds
                .iter()
                .map(|(name, _, _, _, is_default)| (name.clone(), *is_default))
                .collect::<Vec<_>>(),
            "the seeds list in this order and only Albums only is the default",
        );
        assert_eq!(
            Some(&(
                "Albums only".to_owned(),
                "AlbumsOnly".to_owned(),
                r#"["Album"]"#.to_owned(),
                0,
                1,
            )),
            seeds.last(),
            "Albums only is kind AlbumsOnly, allows Album alone and was created at 0",
        );

        // "Standard" — kind Standard, substantive releases (Album/EP/Live/
        // Soundtrack) but not Singles or Compilations.
        let standard = sqlx::query(
            "SELECT kind, allowed_release_types FROM metadata_profiles WHERE name = 'Standard'",
        )
        .fetch_one(pool.read())
        .await
        .expect("standard profile row");
        assert_eq!("Standard", standard.get::<String, _>("kind"));
        let standard_allowed = standard.get::<String, _>("allowed_release_types");
        for allowed in ["Album", "Ep", "Live", "Soundtrack"] {
            assert!(
                json_array_contains(&pool, &standard_allowed, allowed).await,
                "Standard must allow {allowed}, got {standard_allowed}",
            );
        }
        for excluded in ["Single", "Compilation", "Other"] {
            assert!(
                !json_array_contains(&pool, &standard_allowed, excluded).await,
                "Standard must exclude {excluded}, got {standard_allowed}",
            );
        }

        // "None" — kind None, empty allowed list.
        let none = sqlx::query(
            "SELECT kind, allowed_release_types FROM metadata_profiles WHERE name = 'None'",
        )
        .fetch_one(pool.read())
        .await
        .expect("none profile row");
        assert_eq!("None", none.get::<String, _>("kind"));
        let none_allowed = none.get::<String, _>("allowed_release_types");
        assert_eq!(
            0,
            json_array_len(&pool, &none_allowed).await,
            "None allows no release types, got {none_allowed}",
        );

        // "Compilations" — kind Compilations, Standard's set plus Compilation.
        let compilations = sqlx::query(
            "SELECT kind, allowed_release_types FROM metadata_profiles \
             WHERE name = 'Compilations'",
        )
        .fetch_one(pool.read())
        .await
        .expect("compilations profile row");
        assert_eq!("Compilations", compilations.get::<String, _>("kind"));
        let compilations_allowed = compilations.get::<String, _>("allowed_release_types");
        for allowed in ["Album", "Ep", "Live", "Soundtrack", "Compilation"] {
            assert!(
                json_array_contains(&pool, &compilations_allowed, allowed).await,
                "Compilations must allow {allowed}, got {compilations_allowed}",
            );
        }
        assert!(
            !json_array_contains(&pool, &compilations_allowed, "Single").await,
            "Compilations excludes Single, got {compilations_allowed}",
        );
        pool.close().await;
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
        let history: i64 =
            sqlx::query_scalar("SELECT count(*) FROM movie_history WHERE movie_id = ?1")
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
        let root_folder_id: i64 =
            sqlx::query_scalar("SELECT root_folder_id FROM movies WHERE id = ?1")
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
        sqlx::query(
            "INSERT INTO episode_file_episodes (episode_file_id, episode_id) VALUES (?1, ?2)",
        )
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
        let root_folder_id: i64 =
            sqlx::query_scalar("SELECT root_folder_id FROM series WHERE id = ?1")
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

    #[tokio::test]
    async fn tmdb_lookup_uses_an_index_not_a_scan() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let plan = query_plan(&pool, "SELECT id FROM movies WHERE tmdb_id = 550").await;
        // SQLite renders an index lookup as `SEARCH ... USING [COVERING] INDEX`
        // (here the `tmdb_id UNIQUE` auto-index `sqlite_autoindex_movies_1`); a
        // full-table read is a bare `SCAN movies` with no index.
        assert!(
            plan.contains("USING") && plan.contains("INDEX") && !plan.contains("SCAN movies"),
            "tmdb_id point lookup must use the UNIQUE index, got plan: {plan}",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn list_monitored_uses_the_monitored_index() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let plan = query_plan(
            &pool,
            "SELECT id FROM movies WHERE monitored = 1 ORDER BY last_search_at, id",
        )
        .await;
        assert!(
            plan.contains("idx_movies_monitored"),
            "list-monitored must use idx_movies_monitored, got plan: {plan}",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn recent_history_uses_the_movie_created_index() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let plan = query_plan(
            &pool,
            "SELECT id FROM movie_history WHERE movie_id = 1 ORDER BY created_at DESC, id DESC",
        )
        .await;
        assert!(
            plan.contains("idx_movie_history_movie_created"),
            "per-movie recent history must use idx_movie_history_movie_created, got plan: {plan}",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn calendar_query_uses_aired_at_index() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        // The exact statement `EpisodeRepo::for_calendar` issues — the enriched
        // projection (the `seasons` join plus the two correlated file-presence
        // subqueries), the same half-open `aired_at` window plus the
        // `monitored_only` disjunct, and the same `ORDER BY aired_at, id` — with
        // its `?1/?2/?3` placeholders filled by representative bound values and
        // the sqlx `"col!: type"` annotations reduced to plain aliases so it is
        // valid raw SQLite. The main `episodes` access must be served by
        // `idx_episodes_aired_at`, never a full `SCAN episodes`; the correlated
        // subqueries scan their own tables and never touch `episodes`.
        let plan = query_plan(
            &pool,
            "SELECT \
                 episodes.id AS id, \
                 episodes.series_id AS series_id, \
                 episodes.season_id AS season_id, \
                 episodes.number AS number, \
                 episodes.absolute_number AS absolute_number, \
                 episodes.title AS title, \
                 episodes.aired_at AS aired_at, \
                 episodes.monitored AS monitored, \
                 s.number AS season_number, \
                 EXISTS ( \
                     SELECT 1 FROM episode_file_episodes efe \
                     WHERE efe.episode_id = episodes.id \
                 ) AS has_file, \
                 ( \
                     SELECT SUM(ef.size_bytes) \
                     FROM episode_file_episodes efe \
                     JOIN episode_files ef ON ef.id = efe.episode_file_id \
                     WHERE efe.episode_id = episodes.id \
                 ) AS size_bytes \
             FROM episodes \
             JOIN seasons s ON s.id = episodes.season_id \
             WHERE episodes.aired_at >= 100 AND episodes.aired_at < 200 \
               AND (FALSE = FALSE OR episodes.monitored = TRUE OR EXISTS ( \
                   SELECT 1 FROM episode_file_episodes efe \
                   WHERE efe.episode_id = episodes.id \
               )) \
             ORDER BY episodes.aired_at, episodes.id",
        )
        .await;
        assert!(
            plan.contains("SEARCH episodes USING INDEX idx_episodes_aired_at"),
            "the calendar range scan must serve `episodes` from idx_episodes_aired_at, got plan: {plan}",
        );
        assert!(
            !plan.contains("SCAN episodes"),
            "the calendar range scan must not full-scan episodes, got plan: {plan}",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn pending_queue_uses_the_status_created_index() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let plan = query_plan(
            &pool,
            "SELECT id FROM requests WHERE status = 'pending' ORDER BY created_at, id",
        )
        .await;
        assert!(
            plan.contains("idx_requests_status_created"),
            "the pending-queue scan must use idx_requests_status_created, got plan: {plan}",
        );
        pool.close().await;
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
        let history: i64 =
            sqlx::query_scalar("SELECT count(*) FROM track_history WHERE track_id = ?1")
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

    // The data migrations (0046 request_users->users, 0047 requests FK repoint)
    // cannot use the usual "full-migrate then seed" harness — the rows must exist
    // at the intermediate schema BEFORE the transform. `apply_through_version`
    // applies migrations up to a version, so a test seeds at that point, then
    // `run` (or `unify_after_seed_through`) applies the remainder.

    // Highest migration version that still has both `request_users` and the post-0045 `users` shape.
    const PRE_UNIFY_VERSION: i64 = 45;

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
            if migration.migration_type.is_down_migration() || applied.contains(&migration.version)
            {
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

    async fn unify_after_seed<F, Fut>(dir: &TempDir, seed: F) -> Pool
    where
        F: FnOnce(Pool) -> Fut,
        Fut: std::future::Future<Output = Pool>,
    {
        let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
        apply_through_version(&pool, PRE_UNIFY_VERSION).await;
        let pool = seed(pool).await;
        run(&pool).await.expect("unification migrations apply");
        // Precondition shared by every unification test: the invariant/safety
        // assertions below are trivially satisfied by an UNMIGRATED DB (nothing
        // changed ⇒ nothing broken), so they cannot be red on their own. Gating
        // on "the unification actually ran" (request_users is gone) makes them
        // fail until 0046–0048 exist, then exercises the real post-migration
        // state.
        assert_eq!(
            0,
            table_count(&pool, "request_users").await,
            "unification precondition: request_users must be dropped after 0046–0048 run",
        );
        pool
    }

    // Some post-0046 state is transient — the `migrated_from_request_user_id` provenance column is populated by 0046 and dropped by 0048 — so a test that observes it must read at an intermediate version (e.g. 47) before the drop.
    async fn unify_after_seed_through<F, Fut>(dir: &TempDir, max_version: i64, seed: F) -> Pool
    where
        F: FnOnce(Pool) -> Fut,
        Fut: std::future::Future<Output = Pool>,
    {
        use sqlx::migrate::Migrate;
        let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
        apply_through_version(&pool, PRE_UNIFY_VERSION).await;
        let pool = seed(pool).await;
        let mut conn = pool.write().acquire().await.expect("acquire");
        for migration in MIGRATOR.iter() {
            if migration.migration_type.is_down_migration() {
                continue;
            }
            if migration.version <= PRE_UNIFY_VERSION || migration.version > max_version {
                continue;
            }
            conn.apply(&MIGRATOR.table_name, migration)
                .await
                .expect("apply unification migration");
        }
        drop(conn);
        pool
    }

    async fn seed_ru(pool: &Pool, plex_user_id: i64, plex_username: &str) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO request_users (plex_user_id, plex_username, first_seen_at, last_seen_at)
             VALUES (?1, ?2, 1, 1) RETURNING id",
        )
        .bind(plex_user_id)
        .bind(plex_username)
        .fetch_one(pool.write())
        .await
        .expect("request user")
    }

    async fn seed_req(pool: &Pool, request_user_id: i64, decided_by: Option<i64>) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO requests
                 (request_user_id, target_kind, target_tmdb_id, status, created_at, decided_by)
             VALUES (?1, 'movie', 550, 'pending', 1, ?2) RETURNING id",
        )
        .bind(request_user_id)
        .bind(decided_by)
        .fetch_one(pool.write())
        .await
        .expect("request")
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

    #[tokio::test]
    async fn s2_0045_users_gain_identity_columns_defaulting_additively() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO users (username, password_hash, role, created_at)
             VALUES ('op', 'h', 'admin', 1) RETURNING id",
        )
        .fetch_one(pool.write())
        .await
        .expect("user");
        let row = sqlx::query(
            "SELECT email, thumb_url, auto_approve, plex_user_id FROM users WHERE id = ?1",
        )
        .bind(id)
        .fetch_one(pool.read())
        .await
        .expect("0045 columns must exist on users");
        assert_eq!(None, row.get::<Option<String>, _>("email"));
        assert_eq!(None, row.get::<Option<String>, _>("thumb_url"));
        assert_eq!(0, row.get::<i64, _>("auto_approve"));
        assert_eq!(None, row.get::<Option<i64>, _>("plex_user_id"));
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0045_users_duplicate_non_null_plex_id_violates_partial_unique() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        sqlx::query(
            "INSERT INTO users (username, password_hash, role, created_at, plex_user_id)
             VALUES ('a', 'h', 'user', 1, 7)",
        )
        .execute(pool.write())
        .await
        .expect("first plex-linked user");
        let dup = sqlx::query(
            "INSERT INTO users (username, password_hash, role, created_at, plex_user_id)
             VALUES ('b', 'h', 'user', 1, 7)",
        )
        .execute(pool.write())
        .await;
        assert!(
            dup.is_err(),
            "a duplicate non-null plex_user_id must violate the partial UNIQUE index",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0046_request_users_migrate_one_to_one() {
        let dir = TempDir::new().expect("tempdir");
        let pool = unify_after_seed(&dir, |pool| async move {
            seed_ru(&pool, 1, "ivan").await;
            seed_ru(&pool, 2, "sam").await;
            seed_ru(&pool, 3, "lena").await;
            pool
        })
        .await;
        let user_tier: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE role = 'user'")
            .fetch_one(pool.read())
            .await
            .expect("user count");
        assert_eq!(
            3, user_tier,
            "each request_users row must become one role=user users row",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0046_migrated_user_carries_profile_provenance_and_sentinel_hash() {
        let dir = TempDir::new().expect("tempdir");
        // Observe at v47: the migrated_from_request_user_id provenance column is
        // populated by 0046 and dropped by 0048, so this test reads it after the
        // repoint but before the drop (0048 is verified separately by
        // s2_0048_provenance_column_is_dropped).
        let pool = unify_after_seed_through(&dir, 47, |pool| async move {
            sqlx::query(
                "INSERT INTO request_users
                     (plex_user_id, plex_username, email, thumb_url, auto_approve,
                      first_seen_at, last_seen_at)
                 VALUES (42, 'ivan', 'ivan@example.com', 'http://img/i.png', 1, 1, 1)",
            )
            .execute(pool.write())
            .await
            .expect("request user");
            pool
        })
        .await;
        let row = sqlx::query(
            "SELECT username, role, password_hash, email, thumb_url, auto_approve,
                    plex_user_id, migrated_from_request_user_id
             FROM users WHERE plex_user_id = 42",
        )
        .fetch_one(pool.read())
        .await
        .expect("migrated user row");
        assert_eq!("user", row.get::<String, _>("role"));
        assert_eq!(
            Some("ivan@example.com".to_owned()),
            row.get::<Option<String>, _>("email")
        );
        assert_eq!(1, row.get::<i64, _>("auto_approve"));
        assert!(
            row.get::<String, _>("password_hash").starts_with('!'),
            "a migrated user gets a non-argon2 sentinel hash (admin sets a real one later)",
        );
        assert!(
            row.get::<Option<i64>, _>("migrated_from_request_user_id")
                .is_some(),
            "the provenance column must record the source request_users id",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0046_username_collision_with_existing_user_is_disambiguated() {
        let dir = TempDir::new().expect("tempdir");
        let pool = unify_after_seed(&dir, |pool| async move {
            // An operator already named `ivan`; the incoming request user shares
            // the name and must be suffixed with its plex_user_id to stay unique.
            seed_operator(&pool, "ivan", "admin").await;
            seed_ru(&pool, 42, "ivan").await;
            pool
        })
        .await;
        let named_ivan: i64 =
            sqlx::query_scalar("SELECT count(*) FROM users WHERE username LIKE 'ivan%'")
                .fetch_one(pool.read())
                .await
                .expect("count");
        assert_eq!(
            2, named_ivan,
            "the colliding migrated user must be disambiguated, not dropped or merged",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0046_intra_request_users_duplicate_username_is_disambiguated() {
        let dir = TempDir::new().expect("tempdir");
        let pool = unify_after_seed(&dir, |pool| async move {
            // Two DISTINCT Plex accounts sharing a plex_username — both migrate,
            // disambiguated by their distinct plex_user_id suffix.
            seed_ru(&pool, 10, "sam").await;
            seed_ru(&pool, 20, "sam").await;
            pool
        })
        .await;
        let distinct_usernames: i64 =
            sqlx::query_scalar("SELECT count(DISTINCT username) FROM users WHERE role = 'user'")
                .fetch_one(pool.read())
                .await
                .expect("count");
        assert_eq!(
            2, distinct_usernames,
            "two same-named request users must yield two distinct usernames",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0047_request_count_is_preserved() {
        let dir = TempDir::new().expect("tempdir");
        let pool = unify_after_seed(&dir, |pool| async move {
            let a = seed_ru(&pool, 1, "ivan").await;
            let b = seed_ru(&pool, 2, "sam").await;
            for _ in 0..3 {
                seed_req(&pool, a, None).await;
            }
            seed_req(&pool, b, None).await;
            seed_req(&pool, b, None).await;
            pool
        })
        .await;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM requests")
            .fetch_one(pool.read())
            .await
            .expect("request count");
        assert_eq!(
            5, count,
            "COUNT(requests) must be identical pre and post repoint"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0047_every_request_resolves_to_a_users_row() {
        let dir = TempDir::new().expect("tempdir");
        let pool = unify_after_seed(&dir, |pool| async move {
            let a = seed_ru(&pool, 1, "ivan").await;
            seed_req(&pool, a, None).await;
            seed_req(&pool, a, None).await;
            pool
        })
        .await;
        let orphans: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM requests r
             LEFT JOIN users u ON u.id = r.request_user_id
             WHERE u.id IS NULL",
        )
        .fetch_one(pool.read())
        .await
        .expect("orphan count");
        assert_eq!(
            0, orphans,
            "every request_user_id must repoint to a users row"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0047_decided_by_is_repointed_to_the_deciding_users_row() {
        let dir = TempDir::new().expect("tempdir");
        let pool = unify_after_seed(&dir, |pool| async move {
            let requester = seed_ru(&pool, 1, "ivan").await;
            let admin = seed_ru(&pool, 2, "sam").await;
            seed_req(&pool, requester, Some(admin)).await;
            pool
        })
        .await;
        let dangling: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM requests r
             WHERE r.decided_by IS NOT NULL
               AND r.decided_by NOT IN (SELECT id FROM users)",
        )
        .fetch_one(pool.read())
        .await
        .expect("dangling decided_by count");
        assert_eq!(
            0, dangling,
            "a non-null decided_by must repoint to a users row"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0047_foreign_key_check_is_empty_after_repoint() {
        let dir = TempDir::new().expect("tempdir");
        let pool = unify_after_seed(&dir, |pool| async move {
            let a = seed_ru(&pool, 1, "ivan").await;
            seed_req(&pool, a, None).await;
            pool
        })
        .await;
        assert!(
            fk_check_is_empty(&pool).await,
            "PRAGMA foreign_key_check must be empty after the STRICT rebuild",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0047_leaves_no_scratch_table() {
        let dir = TempDir::new().expect("tempdir");
        let pool = unify_after_seed(&dir, |pool| async move {
            let a = seed_ru(&pool, 1, "ivan").await;
            seed_req(&pool, a, None).await;
            pool
        })
        .await;
        assert_eq!(
            0,
            table_count(&pool, "requests_new").await,
            "the STRICT rebuild must drop its `requests_new` scratch table (re-runnable state)",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0048_request_tables_are_dropped() {
        let dir = TempDir::new().expect("tempdir");
        let pool = unify_after_seed(&dir, |pool| async move {
            seed_ru(&pool, 1, "ivan").await;
            pool
        })
        .await;
        assert_eq!(0, table_count(&pool, "request_users").await);
        assert_eq!(0, table_count(&pool, "request_sessions").await);
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0048_users_row_count_is_stable_across_the_drop() {
        let dir = TempDir::new().expect("tempdir");
        let pool = unify_after_seed(&dir, |pool| async move {
            seed_ru(&pool, 1, "ivan").await;
            seed_ru(&pool, 2, "sam").await;
            pool
        })
        .await;
        let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
            .fetch_one(pool.read())
            .await
            .expect("user count");
        assert_eq!(
            2, users,
            "dropping the request tables must not touch migrated users"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0048_provenance_column_is_dropped() {
        let dir = TempDir::new().expect("tempdir");
        let pool = unify_after_seed(&dir, |pool| async move {
            seed_ru(&pool, 1, "ivan").await;
            pool
        })
        .await;
        let still_present = sqlx::query("SELECT migrated_from_request_user_id FROM users")
            .fetch_all(pool.read())
            .await;
        assert!(
            still_present.is_err(),
            "0048 must drop the transient provenance column once the repoint is done",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0048_no_dangling_fk_after_drop() {
        let dir = TempDir::new().expect("tempdir");
        let pool = unify_after_seed(&dir, |pool| async move {
            let a = seed_ru(&pool, 1, "ivan").await;
            seed_req(&pool, a, None).await;
            pool
        })
        .await;
        assert!(
            fk_check_is_empty(&pool).await,
            "no dangling foreign key may remain after the request tables are dropped",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_preflight_fails_on_a_non_admin_api_key_owner() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let owner = seed_operator(&pool, "bob", "user").await;
        sqlx::query(
            "INSERT INTO api_keys (user_id, name, key_hash, prefix, created_at)
             VALUES (?1, 'k', 'h', 'pfx12345', 1)",
        )
        .bind(owner)
        .execute(pool.write())
        .await
        .expect("api key");
        let result = super::preflight_api_keys_admin_only(&pool).await;
        assert!(
            result.is_err(),
            "a user-tier account owning an api key must fail the startup preflight loudly",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn migration_0056_creates_the_blocklist_table() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        assert_eq!(
            1,
            table_count(&pool, "download_blocklist").await,
            "0056 must create the download_blocklist table",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn migration_0056_backfills_grab_links_and_freezes_only_live_grabs() {
        const GRAB_SQL: &str = "INSERT INTO grab_history
                 (release_id, title, download_client, target_kind, target_id, status, grabbed_at)
             VALUES (?1, 'Ep1 Release', 1, 'series', ?2, 'grabbed', ?3) RETURNING id";
        const EH_SQL: &str =
            "INSERT INTO episode_history (episode_id, kind, release_title, created_at)
             VALUES (?1, ?2, ?3, 1) RETURNING id";

        async fn grab_id_of(pool: &Pool, eh_id: i64) -> Option<i64> {
            sqlx::query_scalar("SELECT grab_id FROM episode_history WHERE id = ?1")
                .bind(eh_id)
                .fetch_one(pool.read())
                .await
                .expect("grab_id lookup")
        }

        let dir = TempDir::new().expect("tempdir");
        let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
        // Seed at the pre-0056 schema: episode_history has no `grab_id` column yet.
        apply_through_version(&pool, 55).await;
        let (series_id, _season_id, episode_id) = seed_series(&pool).await;

        // Two grabs for the series share the release title — the backfill must
        // pick the newest.
        let _older: i64 = sqlx::query_scalar(GRAB_SQL)
            .bind("rid-older")
            .bind(series_id)
            .bind(100)
            .fetch_one(pool.write())
            .await
            .expect("older grab");
        let newest: i64 = sqlx::query_scalar(GRAB_SQL)
            .bind("rid-newest")
            .bind(series_id)
            .bind(200)
            .fetch_one(pool.write())
            .await
            .expect("newest grab");

        // Three legacy episode_history rows, inserted without the not-yet-existing
        // `grab_id` column: a matching grabbed row, a grabbed row whose title
        // matches no grab, and a non-grabbed row.
        let matched: i64 = sqlx::query_scalar(EH_SQL)
            .bind(episode_id)
            .bind("grabbed")
            .bind("Ep1 Release")
            .fetch_one(pool.write())
            .await
            .expect("matched grabbed row");
        let unmatched: i64 = sqlx::query_scalar(EH_SQL)
            .bind(episode_id)
            .bind("grabbed")
            .bind("No Such Grab")
            .fetch_one(pool.write())
            .await
            .expect("unmatched grabbed row");
        let imported: i64 = sqlx::query_scalar(EH_SQL)
            .bind(episode_id)
            .bind("imported")
            .bind("Ep1 Release")
            .fetch_one(pool.write())
            .await
            .expect("imported row");

        // Apply 0056 — adds `grab_id` and runs the one-time backfill.
        run(&pool).await.expect("0056 applies");

        assert_eq!(
            Some(newest),
            grab_id_of(&pool, matched).await,
            "a grabbed row links to the newest grab sharing its release title",
        );
        assert_eq!(
            None,
            grab_id_of(&pool, unmatched).await,
            "a grabbed row with no matching grab stays unlinked and re-opens",
        );
        assert_eq!(
            None,
            grab_id_of(&pool, imported).await,
            "a non-grabbed row is never linked",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn migration_0056_grandfathers_pre_existing_grabs_as_imported() {
        // Every grab made before the lifecycle existed is status='grabbed' (the
        // old code never flipped it). 0056 must grandfather them terminal so the
        // reconciler never sweeps the pre-existing library, and their episodes
        // must un-freeze (the derived "still waiting" read excludes a grab that
        // is no longer 'grabbed').
        let dir = TempDir::new().expect("tempdir");
        let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
        // Seed at the pre-0056 schema: episode_history has no `grab_id` column yet.
        apply_through_version(&pool, 55).await;
        let (series_id, _season_id, episode_id) = seed_series(&pool).await;

        let legacy_grab: i64 = sqlx::query_scalar(
            "INSERT INTO grab_history
                 (release_id, title, download_client, target_kind, target_id, status, grabbed_at)
             VALUES ('rid-legacy', 'Legacy Release', 1, 'series', ?1, 'grabbed', 100)
             RETURNING id",
        )
        .bind(series_id)
        .fetch_one(pool.write())
        .await
        .expect("legacy grab");
        sqlx::query(
            "INSERT INTO episode_history (episode_id, kind, release_title, created_at)
             VALUES (?1, 'grabbed', 'Legacy Release', 1)",
        )
        .bind(episode_id)
        .execute(pool.write())
        .await
        .expect("legacy grabbed history");

        // Apply 0056 — links the grab_id then grandfathers the grab terminal.
        run(&pool).await.expect("0056 applies");

        let status: String = sqlx::query_scalar("SELECT status FROM grab_history WHERE id = ?1")
            .bind(legacy_grab)
            .fetch_one(pool.read())
            .await
            .expect("grab status");
        assert_eq!(
            "imported", status,
            "a pre-existing 'grabbed' grab is grandfathered to 'imported'",
        );

        // The `open_grabbed_episode_ids` shape (raw SQL):
        // an episode is still frozen only if its grabbed history row links to a
        // grab that is STILL 'grabbed'. After grandfathering, none are.
        let still_frozen: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT eh.episode_id)
             FROM episode_history eh
             JOIN episodes e ON e.id = eh.episode_id
             JOIN grab_history gh ON gh.id = eh.grab_id
             WHERE e.series_id = ?1 AND eh.kind = 'grabbed' AND gh.status = 'grabbed'",
        )
        .bind(series_id)
        .fetch_one(pool.read())
        .await
        .expect("open-grabbed count");
        assert_eq!(
            0, still_frozen,
            "a legacy grab's episodes un-freeze once the grab is grandfathered terminal",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn scan_tables_exist_after_migrate() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        for table in ["scan_run", "scan_review_item"] {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
            )
            .bind(table)
            .fetch_one(pool.read())
            .await
            .expect("table lookup");
            assert_eq!(1, count, "migration 0071 must create the {table} table");
        }
        pool.close().await;
    }

    #[tokio::test]
    async fn scan_run_seeds_its_idle_singleton() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let state: String = sqlx::query_scalar("SELECT state FROM scan_run WHERE id = 1")
            .fetch_one(pool.read())
            .await
            .expect("scan_run singleton");
        assert_eq!("idle", state, "0071 seeds one idle scan_run row");
        pool.close().await;
    }

    #[tokio::test]
    async fn scan_run_singleton_rejects_a_second_row() {
        // `CHECK (id = 1)` makes the row a singleton — this IS the single-flight
        // guard: the schema itself forbids a second scan row.
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let second = sqlx::query("INSERT INTO scan_run (id) VALUES (2)")
            .execute(pool.write())
            .await;
        assert!(
            second.is_err(),
            "scan_run CHECK(id = 1) forbids a second row"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn scan_run_rejects_an_unknown_state() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let bad = sqlx::query("UPDATE scan_run SET state = 'bogus' WHERE id = 1")
            .execute(pool.write())
            .await;
        assert!(
            bad.is_err(),
            "the scan_run state CHECK enum rejects an unknown state"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn scan_review_item_path_is_unique() {
        // One review row per match unit: the UNIQUE(path)
        // constraint is what makes a re-scan idempotent at the unit grain.
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        sqlx::query(
            "INSERT INTO scan_review_item (media_type, path, candidates, created_at)
             VALUES ('series', '/tv/Show (2019)', '[]', 1)",
        )
        .execute(pool.write())
        .await
        .expect("first row");
        let dup = sqlx::query(
            "INSERT INTO scan_review_item (media_type, path, candidates, created_at)
             VALUES ('series', '/tv/Show (2019)', '[]', 2)",
        )
        .execute(pool.write())
        .await;
        assert!(
            dup.is_err(),
            "UNIQUE(path) blocks a duplicate review row for one unit"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn scan_review_item_rejects_an_unknown_media_type() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let bad = sqlx::query(
            "INSERT INTO scan_review_item (media_type, path, candidates, created_at)
             VALUES ('podcast', '/x', '[]', 1)",
        )
        .execute(pool.write())
        .await;
        assert!(
            bad.is_err(),
            "the media_type CHECK enum rejects an unknown media type"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn scan_review_item_rejects_an_unknown_state() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let bad = sqlx::query(
            "INSERT INTO scan_review_item (media_type, path, candidates, state, created_at)
             VALUES ('movie', '/y', '[]', 'bogus', 1)",
        )
        .execute(pool.write())
        .await;
        assert!(
            bad.is_err(),
            "the review-item state CHECK enum rejects an unknown state"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn scan_review_item_defaults_state_to_pending_and_candidates_to_empty() {
        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        sqlx::query(
            "INSERT INTO scan_review_item (media_type, path, created_at)
             VALUES ('movie', '/movies/Film (2020).mkv', 1)",
        )
        .execute(pool.write())
        .await
        .expect("insert");
        let state: String =
            sqlx::query_scalar("SELECT state FROM scan_review_item WHERE path = ?1")
                .bind("/movies/Film (2020).mkv")
                .fetch_one(pool.read())
                .await
                .expect("state");
        assert_eq!("pending", state, "a fresh review row defaults to pending");
        pool.close().await;
    }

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

    // The rows carry real production state (credentials, path mappings, health), so the drop must leave every surviving field intact on an upgraded row.
    #[tokio::test]
    async fn s2_0074_drops_the_category_column_and_preserves_the_client_row() {
        use sqlx::migrate::Migrate as _;

        const PRE_CATEGORY_DROP_VERSION: i64 = 73;

        let dir = TempDir::new().expect("tempdir");
        let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
        apply_through_version(&pool, PRE_CATEGORY_DROP_VERSION).await;

        // A non-'cider' category is the interesting case: the value is the one
        // thing the drop discards, so everything beside it must survive.
        sqlx::query(
            "INSERT INTO download_clients
                 (name, kind, url, auth_kind, username, password_enc, category,
                  path_mappings, enabled, created_at, downloads_dir)
             VALUES ('qbit', 'qbittorrent', 'http://127.0.0.1:8080', 'password',
                     'op', ?1, 'tv-sonarr', ?2, 1, 7, '/downloads')",
        )
        .bind(vec![9_u8, 9, 9])
        .bind(r#"[{"remote":"/downloads","local":"/mnt/dl"}]"#)
        .execute(pool.write())
        .await
        .expect("seed a pre-0074 download client");

        let mut conn = pool.write().acquire().await.expect("acquire");
        for migration in MIGRATOR.iter() {
            if migration.migration_type.is_down_migration()
                || migration.version <= PRE_CATEGORY_DROP_VERSION
            {
                continue;
            }
            conn.apply(&MIGRATOR.table_name, migration)
                .await
                .expect("apply 0074 and later");
        }
        drop(conn);

        let retired = sqlx::query("SELECT category FROM download_clients")
            .fetch_all(pool.read())
            .await;
        assert!(
            retired.is_err(),
            "0074 must drop the retired category column"
        );

        let row = sqlx::query(
            "SELECT name, kind, url, auth_kind, username, password_enc, path_mappings,
                    enabled, created_at, downloads_dir
             FROM download_clients WHERE name = 'qbit'",
        )
        .fetch_one(pool.read())
        .await
        .expect("the client row survives the drop");
        assert_eq!("qbittorrent", row.get::<String, _>("kind"));
        assert_eq!("http://127.0.0.1:8080", row.get::<String, _>("url"));
        assert_eq!("password", row.get::<String, _>("auth_kind"));
        assert_eq!(
            Some("op".to_owned()),
            row.get::<Option<String>, _>("username")
        );
        assert_eq!(
            Some(vec![9_u8, 9, 9]),
            row.get::<Option<Vec<u8>>, _>("password_enc"),
            "the encrypted credential must survive a column drop untouched",
        );
        assert_eq!(
            r#"[{"remote":"/downloads","local":"/mnt/dl"}]"#,
            row.get::<String, _>("path_mappings"),
        );
        assert_eq!(1_i64, row.get::<i64, _>("enabled"));
        assert_eq!(7_i64, row.get::<i64, _>("created_at"));
        assert_eq!(
            Some("/downloads".to_owned()),
            row.get::<Option<String>, _>("downloads_dir"),
        );
        pool.close().await;
    }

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

    // Migration 0075: `tracks.mb_id` is the MusicBrainz *recording* id and
    // must not be globally UNIQUE — two albums can share a recording. Track
    // identity is the `(album_id, disc_number, track_number)` slot. Dropping the
    // column constraint needs a STRICT rebuild of `tracks`, the first rebuilt
    // table with FK children (`track_files`, `track_history`, both ON DELETE
    // CASCADE), so every test below seeds at the pre-rebuild schema and checks
    // the children survive.

    const PRE_TRACK_REBUILD_VERSION: i64 = 74;

    const TRACK_REBUILD_VERSION: i64 = 75;

    // A `tracks` row as `(id, album_id, mb_id, disc_number, track_number, title, duration_ms)`.
    type TrackTuple = (i64, i64, Option<String>, i64, i64, String, Option<i64>);

    // A `track_files` row as `(id, track_id, path, size_bytes, quality, parsed, imported_at)`.
    type TrackFileTuple = (i64, i64, String, i64, Option<String>, Option<String>, i64);

    // A `track_history` row as `(id, track_id, kind, release_title, created_at)`.
    type TrackHistoryTuple = (i64, i64, String, Option<String>, i64);

    struct SeededTrackLibrary {
        // The first album; its slot `(1, 1)` is taken.
        album_id: i64,
        // A track backed by two files and two history rows.
        multi_file_track_id: i64,
    }

    #[tokio::test]
    async fn s2_0075_same_recording_on_two_albums_is_accepted() {
        const RECORDING: &str = "a1b2c3d4-0000-4000-8000-000000000001";

        let dir = TempDir::new().expect("tempdir");
        let pool = migrated_pool(&dir).await;
        let artist_id = seed_artist(&pool, "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await;
        let first_album =
            seed_album(&pool, artist_id, "f22942a1-6f70-4f48-866e-238cb2308fbd").await;
        let second_album =
            seed_album(&pool, artist_id, "a1111111-2222-4333-8444-555555555555").await;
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
        let missing_first =
            seed_album(&pool, artist_id, "f0000000-0000-4000-8000-00000000000f").await;
        let missing_disc =
            seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a1").await;
        let starts_on_disc_two =
            seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a2").await;
        let pregap_gapped =
            seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a5").await;
        let pregap_whole =
            seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a6").await;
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
        let surplus_owner =
            seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a3").await;
        let surplus_home =
            seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a4").await;
        let lodger = seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a7").await;
        let lodging_home =
            seed_album(&pool, artist_id, "a0000000-0000-4000-8000-0000000000a8").await;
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
            outcomes.push(first_failure_after_pre_rebuild(&pool).await.map(
                |(version, message)| (version, message.contains("tracks_rebuild_schema_shape")),
            ));
            pool.close().await;
        }

        assert_eq!(
            vec![Some((TRACK_REBUILD_VERSION, true)); 3],
            outcomes,
            "an extra index, a trigger on a rebuilt table, or another table referencing \
             tracks must each fail 0075 on the schema-shape guard",
        );
    }

    // Migration 0077: every library file row records the grab it landed from
    // (`grab_id`), added by ALTER TABLE on the three STRICT tables, so every
    // existing row keeps its values and starts unlinked.

    const PRE_FILE_GRAB_LINK_VERSION: i64 = 76;

    const FILE_GRAB_LINK_VERSION: i64 = 77;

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
                        Detach::Kept => {
                            (*id, kind.clone(), *target, status.clone(), reason.clone())
                        }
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
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM _sqlx_migrations WHERE version = 78 AND success",
        )
        .fetch_one(pool.read())
        .await
        .expect("migration lookup");
        count == 1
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

    async fn applied_versions(pool: &Pool) -> Vec<i64> {
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(pool.read())
            .await
            .expect("applied migrations")
    }

    fn shipped_versions() -> Vec<i64> {
        MIGRATOR.iter().map(|migration| migration.version).collect()
    }

    const PRE_MATCHER_VERSION: i64 = 78;

    // The reason the music import loop writes on an unmatched blocklist entry.
    const UNMATCHED_REASON: &str = "completed download matched no track of its album";

    async fn pre_matcher_version_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
        apply_through_version(&pool, PRE_MATCHER_VERSION).await;
        sqlx::query(
            "INSERT INTO grab_history
                 (release_id, title, download_client, external_id, status, grabbed_at)
             VALUES ('rid-imported', 'Imported', 1, 'hash-imported', 'imported', 1),
                    ('rid-unmatched', 'Unmatched', 1, 'hash-unmatched', 'failed', 2)",
        )
        .execute(pool.write())
        .await
        .expect("seed grabs");
        sqlx::query(
            "INSERT INTO download_blocklist (release_id, title, reason, blocklisted_at)
             VALUES ('rid-unmatched', 'Unmatched', ?1, 3),
                    ('rid-stalled', 'Stalled', 'stalled past the TTL', 4),
                    ('rid-deleted', 'Deleted', 'deleted by the operator', 5)",
        )
        .bind(UNMATCHED_REASON)
        .execute(pool.write())
        .await
        .expect("seed blocklist entries");
        pool
    }

    // Every blocklist entry as `(release_id, reason, matcher_version)`.
    async fn blocklist_matcher_versions(pool: &Pool) -> Vec<(String, String, Option<i64>)> {
        sqlx::query_as(
            "SELECT release_id, reason, matcher_version FROM download_blocklist ORDER BY id",
        )
        .fetch_all(pool.read())
        .await
        .expect("blocklist matcher versions")
    }

    // Every grab as `(release_id, status, matcher_version)`.
    async fn grab_matcher_versions(pool: &Pool) -> Vec<(String, String, Option<i64>)> {
        sqlx::query_as("SELECT release_id, status, matcher_version FROM grab_history ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("grab matcher versions")
    }

    #[tokio::test]
    async fn s2_0079_stamps_only_the_unmatched_blocklist_entries_as_older_than_any_matcher() {
        let dir = TempDir::new().expect("tempdir");
        let pool = pre_matcher_version_pool(&dir).await;

        run(&pool).await.expect("0079 applies");

        assert_eq!(
            (
                vec![
                    (
                        "rid-unmatched".to_owned(),
                        UNMATCHED_REASON.to_owned(),
                        Some(0)
                    ),
                    (
                        "rid-stalled".to_owned(),
                        "stalled past the TTL".to_owned(),
                        None
                    ),
                    (
                        "rid-deleted".to_owned(),
                        "deleted by the operator".to_owned(),
                        None
                    ),
                ],
                vec![
                    ("rid-imported".to_owned(), "imported".to_owned(), None),
                    ("rid-unmatched".to_owned(), "failed".to_owned(), None),
                ],
            ),
            (
                blocklist_matcher_versions(&pool).await,
                grab_matcher_versions(&pool).await,
            ),
            "the unmatched entry reads as judged by matcher 0, every other entry and every \
             grab carries no matcher verdict, and no row is lost",
        );
        pool.close().await;
    }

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

    // Migration 0082: `activity_event` keeps what cider changed on its own;
    // triggers record a remonitor and drop a deleted subject's events.

    const PRE_ACTIVITY_EVENT_VERSION: i64 = 81;

    // No migration before it creates any.
    const ACTIVITY_EVENT_TRIGGERS: [&str; 8] = [
        "activity_event_album_deleted",
        "activity_event_album_remonitored",
        "activity_event_episode_deleted",
        "activity_event_episode_remonitored",
        "activity_event_movie_deleted",
        "activity_event_movie_remonitored",
        "activity_event_season_deleted",
        "activity_event_season_remonitored",
    ];

    async fn trigger_names(pool: &Pool) -> Vec<String> {
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'trigger' ORDER BY name")
            .fetch_all(pool.read())
            .await
            .expect("trigger names")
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

    async fn activity_event_count(pool: &Pool) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM activity_event")
            .fetch_one(pool.read())
            .await
            .expect("activity event count")
    }

    // With every movie, season, episode and album unmonitored, as v0.39.0 leaves an item an import brought to its cutoff.
    async fn pre_activity_event_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
        apply_through_version(&pool, PRE_ACTIVITY_EVENT_VERSION).await;
        seed_file_library(&pool).await;
        for statement in [
            "UPDATE movies SET monitored = 0",
            "UPDATE seasons SET monitored = 0",
            "UPDATE episodes SET monitored = 0",
            "UPDATE albums SET monitored = 0",
        ] {
            sqlx::query(statement)
                .execute(pool.write())
                .await
                .expect("unmonitor a seeded table");
        }
        pool
    }

    #[tokio::test]
    async fn s2_0082_creates_the_triggers_and_records_nothing_for_items_already_unmonitored() {
        let dir = TempDir::new().expect("tempdir");
        let pool = pre_activity_event_pool(&dir).await;

        run(&pool).await.expect("0082 applies");

        assert_eq!(
            (ACTIVITY_EVENT_TRIGGERS.map(str::to_owned).to_vec(), 0),
            (
                trigger_names(&pool).await,
                activity_event_count(&pool).await
            ),
            "0082 creates its eight triggers and backfills no event for an item an \
             earlier release unmonitored",
        );
        pool.close().await;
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

    // Migration 0085: the release language each quality profile admits
    // (`quality_profiles.language`). The seeded video profiles read
    // English, every other profile `any`.

    const PRE_PROFILE_LANGUAGE_VERSION: i64 = 84;

    async fn profile_languages(pool: &Pool) -> Vec<(i64, String)> {
        sqlx::query_as("SELECT id, language FROM quality_profiles ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("profile languages")
    }

    #[tokio::test]
    async fn s2_0085_sets_the_seeded_video_profiles_to_english_and_every_other_profile_to_any() {
        let dir = TempDir::new().expect("tempdir");
        let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
        apply_through_version(&pool, PRE_PROFILE_LANGUAGE_VERSION).await;
        sqlx::query(
            "INSERT INTO quality_profiles
                 (id, name, media_type, allowed, preferred_order, upgrade_allowed, cutoff,
                  created_at)
             VALUES (4, 'Remux', 'movies', '[\"BluRay2160p\"]', '[\"BluRay2160p\"]', 1,
                     '\"BluRay2160p\"', 5)",
        )
        .execute(pool.write())
        .await
        .expect("seed a custom movies profile");
        run(&pool).await.expect("0085 applies");
        let upgraded = profile_languages(&pool).await;
        let fresh_dir = TempDir::new().expect("tempdir");
        let fresh = migrated_pool(&fresh_dir).await;

        assert_eq!(
            (
                vec![
                    (1, "en".to_owned()),
                    (2, "en".to_owned()),
                    (3, "any".to_owned()),
                    (4, "any".to_owned()),
                ],
                vec![
                    (1, "en".to_owned()),
                    (2, "en".to_owned()),
                    (3, "any".to_owned()),
                ],
            ),
            (upgraded, profile_languages(&fresh).await),
            "0085 sets the seeded movies and tv profiles to English and leaves the music \
             profile and every operator profile on any, on an upgraded and a fresh database",
        );
        pool.close().await;
        fresh.close().await;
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

    const PRE_REVIEW_REFUSAL_VERSION: i64 = 88;

    #[tokio::test]
    async fn s2_0089_starts_every_review_row_without_a_refusal_and_keeps_the_pair_together() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_REVIEW_REFUSAL_VERSION).await;
        seed_review_rows(&pool).await;
        let before = review_rows(&pool).await;

        apply_through_version(&pool, PRE_REVIEW_REFUSAL_VERSION + 1).await;
        let applied = (
            review_refusal_columns(&pool).await,
            review_rows(&pool).await,
            refusal_pairs(&pool).await,
        );
        let half_set = sqlx::query("UPDATE scan_review_item SET last_refusal = 'refused'")
            .execute(pool.write())
            .await;
        let both_set = sqlx::query(
            "UPDATE scan_review_item SET last_refusal = 'refused', last_refusal_at = 9",
        )
        .execute(pool.write())
        .await;

        assert_eq!(
            (
                (
                    vec![
                        ("last_refusal".to_owned(), "TEXT".to_owned(), 0),
                        ("last_refusal_at".to_owned(), "INTEGER".to_owned(), 0),
                    ],
                    before.clone(),
                    vec![(None, None); before.len()],
                ),
                (true, true),
            ),
            (applied, (half_set.is_err(), both_set.is_ok())),
            "0089 adds two nullable refusal columns, NULL on every row, keeps every row, and \
             takes a refusal only with its time",
        );
        pool.close().await;
    }

    async fn seed_review_rows(pool: &Pool) {
        sqlx::query(
            "INSERT INTO scan_review_item (media_type, path, candidates, state, created_at)
             VALUES ('music', '/music/Artist/Album', '[]', 'pending', 1),
                    ('movie', '/movies/Film.mkv', '[]', 'skipped', 2)",
        )
        .execute(pool.write())
        .await
        .expect("two review rows are seeded");
    }

    async fn review_rows(pool: &Pool) -> Vec<(i64, String, String)> {
        sqlx::query_as("SELECT id, path, state FROM scan_review_item ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the review rows read")
    }

    async fn refusal_pairs(pool: &Pool) -> Vec<(Option<String>, Option<i64>)> {
        sqlx::query_as("SELECT last_refusal, last_refusal_at FROM scan_review_item ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the refusal columns read")
    }

    async fn review_refusal_columns(pool: &Pool) -> Vec<(String, String, i64)> {
        sqlx::query_as(
            "SELECT name, type, \"notnull\" FROM pragma_table_info('scan_review_item')
             WHERE name LIKE 'last_refusal%' ORDER BY cid",
        )
        .fetch_all(pool.read())
        .await
        .expect("pragma_table_info reads the scan_review_item columns")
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

    const PRE_MIXTAPE_REMOVAL_VERSION: i64 = 91;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct IndexerRows {
        indexers: Vec<(i64, String)>,
        session_indexer_ids: Vec<i64>,
        grab_labels: Vec<(String, Option<String>)>,
        blocklist_labels: Vec<(String, Option<String>)>,
    }

    async fn mixtape_removal_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_MIXTAPE_REMOVAL_VERSION).await;
        sqlx::query(
            "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (10, 'MixtapeTorrent', 'mixtape_torrent', 'http://www.mixtapetorrent.com/',
                     '[\"3010\"]', 1, 30, 1),
                    (11, 'Mixtape spare', 'mixtape_torrent', 'http://mt.example/',
                     '[\"3010\"]', 0, 40, 2),
                    (12, 'RuTracker', 'rutracker', 'https://rutracker.org/',
                     '[\"2040\"]', 1, 20, 3)",
        )
        .execute(pool.write())
        .await
        .expect("the indexers are seeded");
        sqlx::query(
            "INSERT INTO tracker_sessions (indexer_id, session_enc, updated_at)
             VALUES (10, x'01', 4), (12, x'02', 5)",
        )
        .execute(pool.write())
        .await
        .expect("the tracker sessions are seeded");
        sqlx::query(
            "INSERT INTO grab_history (release_id, title, indexer, download_client, status, grabbed_at)
             VALUES ('rid-mixtape', 'DJ Drama - Dedication 3', 'MixtapeTorrent', 1, 'failed', 6)",
        )
        .execute(pool.write())
        .await
        .expect("the grab is seeded");
        sqlx::query(
            "INSERT INTO download_blocklist (release_id, title, reason, indexer, blocklisted_at)
             VALUES ('rid-mixtape', 'DJ Drama - Dedication 3', 'stalled past the TTL',
                     'MixtapeTorrent', 7)",
        )
        .execute(pool.write())
        .await
        .expect("the blocklist entry is seeded");
        pool
    }

    async fn indexer_rows(pool: &Pool) -> IndexerRows {
        IndexerRows {
            indexers: sqlx::query_as("SELECT id, kind FROM indexers ORDER BY id")
                .fetch_all(pool.read())
                .await
                .expect("the indexers read"),
            session_indexer_ids: sqlx::query_scalar(
                "SELECT indexer_id FROM tracker_sessions ORDER BY indexer_id",
            )
            .fetch_all(pool.read())
            .await
            .expect("the tracker sessions read"),
            grab_labels: sqlx::query_as("SELECT release_id, indexer FROM grab_history ORDER BY id")
                .fetch_all(pool.read())
                .await
                .expect("the grabs read"),
            blocklist_labels: sqlx::query_as(
                "SELECT release_id, indexer FROM download_blocklist ORDER BY id",
            )
            .fetch_all(pool.read())
            .await
            .expect("the blocklist entries read"),
        }
    }

    #[tokio::test]
    async fn s2_0092_deletes_every_mixtape_torrent_indexer_with_its_session_and_keeps_its_label_rows()
     {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = mixtape_removal_pool(&dir).await;

        run(&pool).await.expect("0092 applies");

        let label_rows = vec![("rid-mixtape".to_owned(), Some("MixtapeTorrent".to_owned()))];
        assert_eq!(
            (
                IndexerRows {
                    indexers: vec![(12, "rutracker".to_owned())],
                    session_indexer_ids: vec![12],
                    grab_labels: label_rows.clone(),
                    blocklist_labels: label_rows,
                },
                true,
            ),
            (indexer_rows(&pool).await, fk_check_is_empty(&pool).await),
            "0092 deletes both mixtape_torrent indexers and the first one's session, and \
             keeps the other indexer, its session, and the grab and blocklist entry that \
             name the deleted indexer by its label",
        );
        pool.close().await;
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

    const PRE_WAITING_AND_RETRY_VERSION: i64 = 93;

    #[tokio::test]
    async fn s2_0094_adds_two_nullable_grab_columns_null_on_every_grab() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_WAITING_AND_RETRY_VERSION).await;
        seed_waiting_grabs(&pool).await;
        let before = waiting_grab_rows(&pool).await;

        run(&pool).await.expect("0094 applies");

        assert_eq!(
            (
                vec![
                    ("last_waiting_at".to_owned(), "INTEGER".to_owned(), 0),
                    ("timeout_retry_at".to_owned(), "INTEGER".to_owned(), 0),
                ],
                before.clone(),
                vec![(None, None); before.len()],
            ),
            (
                waiting_and_retry_columns(&pool).await,
                waiting_grab_rows(&pool).await,
                waiting_and_retry_values(&pool).await,
            ),
            "0094 adds two nullable INTEGER grab_history columns, NULL on every grab, and keeps \
             every grab with its progress stamp",
        );
        pool.close().await;
    }

    async fn seed_waiting_grabs(pool: &Pool) {
        sqlx::query(
            "INSERT INTO grab_history
                 (release_id, title, download_client, external_id, status, grabbed_at,
                  last_progress_at)
             VALUES ('rid-open', 'Artist - Album', 1, 'slsk://peer/Album', 'grabbed', 1, 5),
                    ('rid-done', 'Artist - Other', 1, 'slsk://peer/Other', 'failed', 2, NULL)",
        )
        .execute(pool.write())
        .await
        .expect("two grabs are seeded");
    }

    async fn waiting_grab_rows(pool: &Pool) -> Vec<(i64, String, String, Option<i64>)> {
        sqlx::query_as(
            "SELECT id, release_id, status, last_progress_at FROM grab_history ORDER BY id",
        )
        .fetch_all(pool.read())
        .await
        .expect("the grabs read")
    }

    async fn waiting_and_retry_values(pool: &Pool) -> Vec<(Option<i64>, Option<i64>)> {
        sqlx::query_as("SELECT last_waiting_at, timeout_retry_at FROM grab_history ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the waiting and retry columns read")
    }

    async fn waiting_and_retry_columns(pool: &Pool) -> Vec<(String, String, i64)> {
        sqlx::query_as(
            "SELECT name, type, \"notnull\" FROM pragma_table_info('grab_history')
             WHERE name IN ('last_waiting_at', 'timeout_retry_at') ORDER BY cid",
        )
        .fetch_all(pool.read())
        .await
        .expect("pragma_table_info reads the grab_history columns")
    }

    const PRE_REMOVE_IMPORTED_DROP_VERSION: i64 = 94;

    const POST_REMOVE_IMPORTED_DROP_COLUMNS: [&str; 3] =
        ["id", "updated_at", "unmonitor_at_cutoff"];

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

    const PRE_BLOCKLIST_KIND_VERSION: i64 = 95;

    // The entries 0096 sorts, one per reason a writer has left: a stall, a
    // transfer error, a vanished download (v0.14.0) and a twice-refused copy
    // (kept through a soft rollback) are temporary, a matcher's refusal stays
    // the matcher's, an operator's delete, a wrong-content verdict and a reason
    // no writer is known to write are permanent.
    async fn blocklist_kind_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_BLOCKLIST_KIND_VERSION).await;
        sqlx::query(
            "INSERT INTO download_blocklist (release_id, reason, blocklisted_at, matcher_version)
             VALUES ('rid-stalled', 'stalled: no download progress within the stall TTL', 1, NULL),
                    ('rid-errored', 'download client reported an error: unregistered torrent', 2, NULL),
                    ('rid-batch', 'a file in the album batch failed to transfer', 3, NULL),
                    ('rid-partly', '2 of 12 files did not transfer: 1 rejected by the peer, 1 timed out', 4, NULL),
                    ('rid-none', 'no file transferred: 12 still waiting in the peer''s queue', 5, NULL),
                    ('rid-vanished', 'download vanished from the client before completing', 6, NULL),
                    ('rid-refused', 'grab refused twice: the soulseek peer did not answer the folder listing', 7, NULL),
                    ('rid-unmatched', 'completed download matched no track of its album', 8, 3),
                    ('rid-operator', 'deleted by operator', 9, NULL),
                    ('rid-wrong-show', 'completed download matched no wanted episode in the library', 10, NULL),
                    ('rid-unknown', 'a reason no writer is known to write', 11, NULL)",
        )
        .execute(pool.write())
        .await
        .expect("the blocklist entries are seeded");
        pool
    }

    async fn blocklist_kinds(pool: &Pool) -> Vec<(String, String)> {
        sqlx::query_as("SELECT release_id, kind FROM download_blocklist ORDER BY blocklisted_at")
            .fetch_all(pool.read())
            .await
            .expect("every entry has a kind")
    }

    fn sorted_kinds() -> Vec<(String, String)> {
        [
            ("rid-stalled", "temporary"),
            ("rid-errored", "temporary"),
            ("rid-batch", "temporary"),
            ("rid-partly", "temporary"),
            ("rid-none", "temporary"),
            ("rid-vanished", "temporary"),
            ("rid-refused", "temporary"),
            ("rid-unmatched", "matcher"),
            ("rid-operator", "permanent"),
            ("rid-wrong-show", "permanent"),
            ("rid-unknown", "permanent"),
        ]
        .map(|(release_id, kind)| (release_id.to_owned(), kind.to_owned()))
        .to_vec()
    }

    #[tokio::test]
    async fn s2_0096_sorts_every_blocklist_entry_into_its_kind() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = blocklist_kind_pool(&dir).await;

        run(&pool).await.expect("0096 applies");

        assert_eq!(
            sorted_kinds(),
            blocklist_kinds(&pool).await,
            "each entry is sorted into the kind its reason stands for",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0096_records_refusals_with_their_target_and_checks_the_kind() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = blocklist_kind_pool(&dir).await;
        apply_through_version(&pool, PRE_BLOCKLIST_KIND_VERSION + 1).await;

        let refusals = sqlx::query(
            "INSERT INTO grab_refusal (release_id, target_kind, target_id, reason, refused_at)
             VALUES ('rid-a', 'album', 7, 'the peer folder holds no audio files to enqueue', 1),
                    ('rid-b', NULL, NULL, 'NZBGet refused the NZB: it is empty or it is not an NZB', 2)",
        )
        .execute(pool.write())
        .await
        .map(|done| done.rows_affected());
        let bad_kind = sqlx::query("UPDATE download_blocklist SET kind = 'forever'")
            .execute(pool.write())
            .await
            .is_err();

        assert_eq!(
            (Ok(2), true),
            (refusals.map_err(|err| err.to_string()), bad_kind),
            "a refusal records its target or none, and a kind outside the three is refused",
        );
        pool.close().await;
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

    async fn search_resumed(pool: &Pool) -> Vec<(i64, Option<i64>)> {
        sqlx::query_as("SELECT id, search_resumed_at FROM albums ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("every album has a search_resumed_at")
    }

    fn unix_now() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok())
            .expect("the clock reads after the epoch")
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

    async fn columns(pool: &Pool, table: &str) -> Vec<String> {
        sqlx::query_scalar("SELECT name FROM pragma_table_info(?1) ORDER BY cid")
            .bind(table)
            .fetch_all(pool.read())
            .await
            .expect("the columns read")
    }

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

    const PRE_COPY_SETTLED_VERSION: i64 = 115;

    async fn activity_events(pool: &Pool) -> Vec<(i64, i64, String, i64, String, String)> {
        sqlx::query_as(
            "SELECT id, at, subject_kind, subject_id, kind, reason FROM activity_event ORDER BY id",
        )
        .fetch_all(pool.read())
        .await
        .expect("the events read")
    }

    async fn every_trigger(pool: &Pool) -> Vec<(String, String, Option<String>)> {
        sqlx::query_as(
            "SELECT name, tbl_name, sql FROM sqlite_master WHERE type = 'trigger' ORDER BY name",
        )
        .fetch_all(pool.read())
        .await
        .expect("the triggers read")
    }

    async fn insert_album_event(pool: &Pool, kind: &str) -> bool {
        sqlx::query(
            "INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason, detail)
             VALUES (500, 'album', 1, ?1, 'removed_copy', '{\"from\":\"/a\",\"kept\":\"/b\"}')",
        )
        .bind(kind)
        .execute(pool.write())
        .await
        .is_ok()
    }

    #[tokio::test]
    async fn s2_0116_keeps_every_event_and_trigger_and_takes_the_copy_settled_kind() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = search_resume_pool(&dir).await;
        apply_through_version(&pool, PRE_COPY_SETTLED_VERSION).await;
        sqlx::query("UPDATE albums SET monitored = 0")
            .execute(pool.write())
            .await
            .expect("the albums are unmonitored");
        sqlx::query("UPDATE albums SET monitored = 1 WHERE id IN (2, 4)")
            .execute(pool.write())
            .await
            .expect("two albums are monitored again, which the trigger records");
        let events_before = activity_events(&pool).await;
        let triggers_before = every_trigger(&pool).await;

        run(&pool).await.expect("0116 applies");
        let events_after = activity_events(&pool).await;
        for statement in [
            "UPDATE albums SET monitored = 0 WHERE id = 2",
            "UPDATE albums SET monitored = 1 WHERE id = 2",
            "DELETE FROM albums WHERE id = 4",
        ] {
            sqlx::query(statement)
                .execute(pool.write())
                .await
                .expect("an album is monitored again, then another deleted");
        }
        let kept_and_triggered: Vec<(i64, String)> =
            sqlx::query_as("SELECT subject_id, kind FROM activity_event ORDER BY id")
                .fetch_all(pool.read())
                .await
                .expect("the events read");

        assert_eq!(
            (
                (2, events_before),
                triggers_before,
                vec![(2, "remonitored".to_owned()), (2, "remonitored".to_owned())],
                (true, false),
            ),
            (
                (events_after.len(), events_after),
                every_trigger(&pool).await,
                kept_and_triggered,
                (
                    insert_album_event(&pool, "copy_settled").await,
                    insert_album_event(&pool, "unknown_kind").await,
                ),
            ),
            "the two events stay, the eight triggers are the ones 0082 wrote and still \
             record a remonitor and drop a deleted album's events, and only the new kind \
             joins the list",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0116_soft_rollback_restores_the_0115_schema_and_keeps_every_other_event() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = search_resume_pool(&dir).await;
        apply_through_version(&pool, PRE_COPY_SETTLED_VERSION).await;
        sqlx::query("UPDATE albums SET monitored = 0")
            .execute(pool.write())
            .await
            .expect("the albums are unmonitored");
        sqlx::query("UPDATE albums SET monitored = 1 WHERE id = 2")
            .execute(pool.write())
            .await
            .expect("an album is monitored again, which the trigger records");
        let schema_before = schema_objects(&pool).await;
        let events_before = activity_events(&pool).await;
        run(&pool).await.expect("0116 applies");
        assert!(
            insert_album_event(&pool, "copy_settled").await,
            "a settle event lands"
        );

        run_soft_rollback(&pool, &soft_rollback_through(116)).await;
        let rolled_back = (
            applied_versions(&pool).await.contains(&116),
            schema_objects(&pool).await,
            activity_events(&pool).await,
        );
        run(&pool).await.expect("0116 applies again");

        assert_eq!(
            ((false, schema_before, events_before), true),
            (rolled_back, insert_album_event(&pool, "copy_settled").await),
            "the rollback leaves the earlier schema and every event but the settle's, and a \
             redeploy takes the kind again",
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

    #[tokio::test]
    async fn s2_0097_an_albums_grabs_are_read_through_the_target_index() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_SEARCH_RESUME_VERSION + 1).await;

        let plan = query_plan(
            &pool,
            "SELECT id FROM grab_history WHERE target_kind = 'album' AND target_id = 7",
        )
        .await;

        assert!(
            plan.contains("idx_grab_history_target"),
            "an album's grabs are read through idx_grab_history_target, got plan: {plan}",
        );
        pool.close().await;
    }

    const PRE_GRAB_FINISHED_VERSION: i64 = 97;

    async fn grab_finished_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_GRAB_FINISHED_VERSION).await;
        sqlx::query(
            "INSERT INTO grab_history
                 (id, release_id, title, download_client, status, grabbed_at, failure_reason)
             VALUES (1, 'rid-1', 'Imported.Release', 1, 'imported', 1000, NULL),
                    (2, 'rid-2', 'Failed.Release', 1, 'failed', 2000, 'stalled'),
                    (3, 'rid-3', 'Open.Release', 1, 'grabbed', 3000, NULL),
                    (4, 'rid-4', 'Deleted.Title.Release', 1, 'failed', 4000,
                     'its library title was deleted')",
        )
        .execute(pool.write())
        .await
        .expect("the grabs are seeded");
        pool
    }

    #[tokio::test]
    async fn s2_grab_finished_dates_every_ended_grab_at_its_grab_time() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = grab_finished_pool(&dir).await;

        run(&pool)
            .await
            .expect("the grab-finished migration applies");
        let finished: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT id, finished_at FROM grab_history ORDER BY id")
                .fetch_all(pool.read())
                .await
                .expect("every grab has a finished_at");

        assert_eq!(
            vec![(1, Some(1000)), (2, Some(2000)), (3, None), (4, None)],
            finished,
            "an imported or failed grab that predates the column ends at its grab time; \
             an open grab and one retired for its title's delete have no end",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_indexer_search_outcomes_go_with_their_indexer() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = migrated_pool(&dir).await;
        sqlx::query(
            "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (1, 'The Pirate Bay', 'the_pirate_bay', 'https://thepiratebay.org/',
                     '[\"2040\"]', 1, 10, 1),
                    (2, 'RuTracker', 'rutracker', 'https://rutracker.org/',
                     '[\"2040\"]', 1, 20, 2)",
        )
        .execute(pool.write())
        .await
        .expect("the indexers are seeded");
        sqlx::query(
            "INSERT INTO indexer_search_outcome
                 (indexer_id, searched_at, outcome, duration_ms, via)
             VALUES (1, 100, 'answered', 840, 'search'), (2, 100, 'timed_out', 15000, 'search'),
                    (2, 200, 'failed', 120, 'search')",
        )
        .execute(pool.write())
        .await
        .expect("the outcomes are recorded");
        let unknown_outcome = sqlx::query(
            "INSERT INTO indexer_search_outcome
                 (indexer_id, searched_at, outcome, duration_ms, via)
             VALUES (1, 300, 'slow', 10, 'search')",
        )
        .execute(pool.write())
        .await
        .is_err();

        sqlx::query("DELETE FROM indexers WHERE id = 2")
            .execute(pool.write())
            .await
            .expect("the indexer is deleted");
        let kept: Vec<(i64, String)> =
            sqlx::query_as("SELECT indexer_id, outcome FROM indexer_search_outcome ORDER BY id")
                .fetch_all(pool.read())
                .await
                .expect("the outcomes read");

        assert_eq!(
            (true, vec![(1, "answered".to_owned())]),
            (unknown_outcome, kept),
            "an outcome outside the stored vocabulary is refused, and a deleted \
             indexer's outcomes go with it",
        );
        pool.close().await;
    }

    // An operator runs this file through `sqlite3 -bail`: the statement before
    // `BEGIN;`, then the transaction, one statement per line.
    const SOFT_ROLLBACK_RECIPE: &str =
        include_str!("../../../examples/sql/soft-rollback-to-v0.50.0.sql");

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

    type ProfileRow = (i64, String, String, i64);

    async fn profile_rows(pool: &Pool) -> Vec<ProfileRow> {
        sqlx::query_as(
            "SELECT id, allowed, preferred_order, upgrade_allowed FROM quality_profiles ORDER BY id",
        )
        .fetch_all(pool.read())
        .await
        .expect("the profiles read")
    }

    // The seeded music profile as production holds it (no Vorbis), a
    // hand-made one listing MP3 V0 first, and a hand-made FLAC-only one.
    async fn music_last_resort_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_MUSIC_LAST_RESORT_VERSION).await;
        sqlx::query(
            "UPDATE quality_profiles SET allowed = '[\"Flac\",\"Mp3_320\"]',
                 preferred_order = '[\"Flac\",\"Mp3_320\"]' WHERE id = 3",
        )
        .execute(pool.write())
        .await
        .expect("the seeded music profile takes production's tiers");
        sqlx::query(
            "INSERT INTO quality_profiles
                 (id, name, media_type, allowed, preferred_order, upgrade_allowed, cutoff,
                  created_at)
             VALUES (4, 'Any MP3', 'music', '[\"Mp3_V0\",\"Flac\"]',
                     '[\"Mp3_V0\",\"Flac\"]', 1, '\"Flac\"', 1),
                    (5, 'Lossless only', 'music', '[\"Flac\"]', '[\"Flac\"]', 1,
                     '\"Flac\"', 1)",
        )
        .execute(pool.write())
        .await
        .expect("two hand-made music profiles are seeded");
        pool
    }

    fn profile(id: i64, allowed: &str, preferred_order: &str, upgrade_allowed: i64) -> ProfileRow {
        (
            id,
            allowed.to_owned(),
            preferred_order.to_owned(),
            upgrade_allowed,
        )
    }

    #[tokio::test]
    async fn s2_0100_gives_the_seeded_music_profile_mp3_v0_last_and_turns_music_upgrades_off() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = music_last_resort_pool(&dir).await;
        let video_before: Vec<ProfileRow> = profile_rows(&pool).await[..2].to_vec();

        run(&pool).await.expect("0100 applies");

        let mut expected = video_before;
        expected.extend([
            profile(
                3,
                r#"["Flac","Mp3_320","Mp3_V0"]"#,
                r#"["Flac","Mp3_320","Mp3_V0"]"#,
                0,
            ),
            profile(4, r#"["Mp3_V0","Flac"]"#, r#"["Flac","Mp3_V0"]"#, 0),
            profile(5, r#"["Flac"]"#, r#"["Flac"]"#, 0),
        ]);
        assert_eq!(
            expected,
            profile_rows(&pool).await,
            "the seeded music profile gains MP3 V0 last, a hand-made one keeps its tiers with \
             MP3 V0 moved last, every music profile's upgrades go off, and the video \
             profiles are untouched",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0100_soft_rollback_keeps_the_profiles_and_a_redeploy_changes_nothing() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = music_last_resort_pool(&dir).await;
        let pre_last_resort_schema = schema_objects(&pool).await;
        run(&pool).await.expect("0100 to the newest apply");
        let profiles = profile_rows(&pool).await;

        run_soft_rollback(&pool, &soft_rollback_through(100)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            profile_rows(&pool).await,
        );
        run(&pool).await.expect("0100 to the newest apply again");

        assert_eq!(
            (
                (
                    (1..=PRE_MUSIC_LAST_RESORT_VERSION).collect::<Vec<_>>(),
                    pre_last_resort_schema,
                    profiles.clone(),
                ),
                profiles,
            ),
            (rolled_back, profile_rows(&pool).await),
            "the rollback leaves versions 1 to 99, the 0099 schema and every profile as 0100 \
             left it, and a redeploy changes nothing",
        );
        pool.close().await;
    }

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

    const PRE_REFUSAL_CAUSES_VERSION: i64 = 100;

    #[tokio::test]
    async fn s2_0101_clears_the_refusals_kept_before_it_and_keeps_every_review_row() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_REFUSAL_CAUSES_VERSION).await;
        seed_review_rows(&pool).await;
        sqlx::query("UPDATE scan_review_item SET last_refusal = 'refused', last_refusal_at = 9")
            .execute(pool.write())
            .await
            .expect("every review row takes a refusal");
        let before = review_rows(&pool).await;

        run(&pool).await.expect("0101 applies");

        assert_eq!(
            (before.clone(), vec![(None, None); before.len()]),
            (review_rows(&pool).await, refusal_pairs(&pool).await),
            "0101 keeps every review row and clears the refusals kept before it",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0101_keeps_a_refusals_candidate_and_files_set_together_with_it() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_REFUSAL_CAUSES_VERSION).await;
        seed_review_rows(&pool).await;

        apply_through_version(&pool, PRE_REFUSAL_CAUSES_VERSION + 1).await;
        let columns = review_refusal_columns(&pool).await;
        let without_causes = sqlx::query(
            "UPDATE scan_review_item SET last_refusal = 'refused', last_refusal_at = 9",
        )
        .execute(pool.write())
        .await;
        let causes_alone = sqlx::query(
            "UPDATE scan_review_item SET last_refusal_candidate = 'mbid:a:b', \
             last_refusal_files = '[]'",
        )
        .execute(pool.write())
        .await;
        let all_four = sqlx::query(
            "UPDATE scan_review_item SET last_refusal = 'refused', last_refusal_at = 9, \
             last_refusal_candidate = 'mbid:a:b', last_refusal_files = '[]'",
        )
        .execute(pool.write())
        .await;

        assert_eq!(
            (
                vec![
                    ("last_refusal".to_owned(), "TEXT".to_owned(), 0),
                    ("last_refusal_at".to_owned(), "INTEGER".to_owned(), 0),
                    ("last_refusal_candidate".to_owned(), "TEXT".to_owned(), 0),
                    ("last_refusal_files".to_owned(), "TEXT".to_owned(), 0),
                ],
                (true, true, true),
            ),
            (
                columns,
                (
                    without_causes.is_err(),
                    causes_alone.is_err(),
                    all_four.is_ok(),
                ),
            ),
            "0101 adds the refused candidate and files as nullable columns, and a refusal is \
             kept only with all four set",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0101_soft_rollback_restores_the_0100_schema_and_keeps_every_refusal_sentence() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_REFUSAL_CAUSES_VERSION).await;
        seed_review_rows(&pool).await;
        let pre_causes_schema = schema_objects(&pool).await;
        let before = review_rows(&pool).await;
        run(&pool).await.expect("0101 applies");
        sqlx::query(
            "UPDATE scan_review_item SET last_refusal = 'refused', last_refusal_at = 9, \
             last_refusal_candidate = 'mbid:a:b', last_refusal_files = '[]'",
        )
        .execute(pool.write())
        .await
        .expect("every review row takes a refusal");

        run_soft_rollback(&pool, &soft_rollback_through(101)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            review_rows(&pool).await,
            refusal_pairs(&pool).await,
        );
        run(&pool).await.expect("0101 applies again");

        assert_eq!(
            (
                (
                    (1..=PRE_REFUSAL_CAUSES_VERSION).collect::<Vec<_>>(),
                    pre_causes_schema,
                    before.clone(),
                    vec![(Some("refused".to_owned()), Some(9)); before.len()],
                ),
                vec![(None, None); before.len()],
            ),
            (rolled_back, refusal_pairs(&pool).await),
            "the rollback leaves versions 1 to 100, exactly the 0100 schema, every review row \
             and its refusal sentence, and a redeploy clears the refusals again",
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
        let seed: Vec<(i64, Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT id, default_token_expiry_secs, updated_at FROM calendar_settings",
        )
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

    const PRE_GRAB_INDEXER_ID_VERSION: i64 = 106;

    async fn grab_indexer_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_GRAB_INDEXER_ID_VERSION).await;
        sqlx::query(
            "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (7, 'The Pirate Bay', 'the_pirate_bay', 'https://thepiratebay.org/',
                     '[\"2040\"]', 1, 10, 1),
                    (8, 'Mirror', 'torznab', 'http://a.example/', '[\"2040\"]', 1, 20, 2),
                    (9, 'Mirror', 'torznab', 'http://b.example/', '[\"2040\"]', 1, 30, 3)",
        )
        .execute(pool.write())
        .await
        .expect("the indexers are seeded");
        sqlx::query(
            "INSERT INTO grab_history (release_id, title, indexer, download_client, status, grabbed_at)
             VALUES ('r1', 'Heat', 'The Pirate Bay', 1, 'imported', 10),
                    ('r2', 'Ronin', 'Mirror', 1, 'imported', 11),
                    ('r3', 'Thief', 'MixtapeTorrent', 1, 'failed', 12),
                    ('r4', 'Collateral', NULL, 1, 'imported', 13)",
        )
        .execute(pool.write())
        .await
        .expect("the grabs are seeded");
        pool
    }

    async fn grab_indexer_rows(pool: &Pool) -> Vec<(String, Option<String>, String)> {
        sqlx::query_as("SELECT release_id, indexer, status FROM grab_history ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the grabs read")
    }

    #[tokio::test]
    async fn s2_0107_records_a_grabs_indexer_when_one_indexer_carries_its_label() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = grab_indexer_pool(&dir).await;

        run(&pool).await.expect("0107 applies");
        let recorded: Vec<Option<i64>> =
            sqlx::query_scalar("SELECT indexer_id FROM grab_history ORDER BY id")
                .fetch_all(pool.read())
                .await
                .expect("the indexer ids read");
        sqlx::query("DELETE FROM indexers WHERE id = 7")
            .execute(pool.write())
            .await
            .expect("an indexer is deleted");
        let after_delete: Vec<Option<i64>> =
            sqlx::query_scalar("SELECT indexer_id FROM grab_history ORDER BY id")
                .fetch_all(pool.read())
                .await
                .expect("the indexer ids read");

        assert_eq!(
            (vec![Some(7), None, None, None], vec![None; 4]),
            (recorded, after_delete),
            "only the grab whose label one indexer carries records that indexer, and \
             deleting the indexer clears it",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0107_soft_rollback_restores_the_0106_schema_and_keeps_every_grab() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = grab_indexer_pool(&dir).await;
        let pre_indexer_id_schema = schema_objects(&pool).await;
        let grabs = grab_indexer_rows(&pool).await;
        run(&pool).await.expect("0107 and 0108 apply");

        run_soft_rollback(&pool, &soft_rollback_through(107)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            grab_indexer_rows(&pool).await,
        );
        run(&pool).await.expect("0107 and 0108 apply again");

        assert_eq!(
            (
                (1..=PRE_GRAB_INDEXER_ID_VERSION).collect::<Vec<_>>(),
                pre_indexer_id_schema,
                grabs,
            ),
            rolled_back,
            "the rollback leaves versions 1 to 106, exactly the 0106 schema and every grab",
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
    async fn s2_0110_soft_rollback_restores_the_0109_schema_and_keeps_every_grab_entry_and_refusal()
    {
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

    const PRE_REFUSAL_RETRYABLE_VERSION: i64 = 110;

    const RETRYABLE_SENTENCES: [&str; 5] = [
        "an upstream service failed",
        "internal server error",
        "movie library disabled: set a TMDB API key in Settings → Media servers",
        "tv library disabled: set a TMDB API key in Settings → Media servers",
        "music library disabled: set a MusicBrainz contact email in Settings → Media servers",
    ];

    // At 0110: one review row per 5xx sentence, one kept from a 4xx, one
    // resolved row kept from a 5xx, and one with no refusal.
    async fn refusal_retryable_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_REFUSAL_RETRYABLE_VERSION).await;
        let refusals = RETRYABLE_SENTENCES
            .iter()
            .map(|sentence| (Some(*sentence), "pending"))
            .chain([
                (Some("the chosen album lists no tracks"), "pending"),
                (Some("an upstream service failed"), "adopted"),
                (None, "pending"),
            ]);
        for (at, (refusal, state)) in (1_i64..).zip(refusals) {
            sqlx::query(
                "INSERT INTO scan_review_item
                     (media_type, path, candidates, state, created_at, last_refusal,
                      last_refusal_at, last_refusal_candidate, last_refusal_files)
                 VALUES ('music', ?1, '[]', ?2, ?3, ?4,
                         CASE WHEN ?4 IS NULL THEN NULL ELSE ?3 END,
                         CASE WHEN ?4 IS NULL THEN NULL ELSE 'mbid:a:b' END,
                         CASE WHEN ?4 IS NULL THEN NULL ELSE '[]' END)",
            )
            .bind(format!("/music/Artist/Album {at}"))
            .bind(state)
            .bind(at)
            .bind(refusal)
            .execute(pool.write())
            .await
            .expect("a review row is seeded");
        }
        pool
    }

    async fn retryable_flags(pool: &Pool) -> Vec<i64> {
        sqlx::query_scalar("SELECT last_refusal_retryable FROM scan_review_item ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the retryable flags read")
    }

    #[tokio::test]
    async fn s2_0111_marks_the_refusals_a_5xx_kept_retryable_and_keeps_every_review_row() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = refusal_retryable_pool(&dir).await;
        let before = (review_rows(&pool).await, refusal_pairs(&pool).await);

        run(&pool).await.expect("0111 applies");

        assert_eq!(
            (before, vec![1, 1, 1, 1, 1, 0, 1, 0]),
            (
                (review_rows(&pool).await, refusal_pairs(&pool).await),
                retryable_flags(&pool).await,
            ),
            "0111 keeps every review row and its refusal, and marks retryable exactly the \
             refusals kept with a 5xx sentence, a resolved row's included",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0111_allows_a_retryable_mark_only_beside_a_kept_refusal() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = refusal_retryable_pool(&dir).await;
        run(&pool).await.expect("0111 applies");

        let without_refusal = sqlx::query(
            "UPDATE scan_review_item SET last_refusal_retryable = 1 WHERE last_refusal IS NULL",
        )
        .execute(pool.write())
        .await;
        let out_of_range = sqlx::query("UPDATE scan_review_item SET last_refusal_retryable = 2")
            .execute(pool.write())
            .await;
        let cleared_with_it = sqlx::query(
            "UPDATE scan_review_item SET last_refusal = NULL, last_refusal_at = NULL, \
             last_refusal_candidate = NULL, last_refusal_files = NULL, \
             last_refusal_retryable = 0 WHERE id = 1",
        )
        .execute(pool.write())
        .await;

        assert_eq!(
            (
                ("last_refusal_retryable".to_owned(), "INTEGER".to_owned(), 1),
                (true, true, true),
            ),
            (
                review_refusal_columns(&pool)
                    .await
                    .pop()
                    .expect("the refusal columns read"),
                (
                    without_refusal.is_err(),
                    out_of_range.is_err(),
                    cleared_with_it.is_ok(),
                ),
            ),
            "0111 adds a NOT NULL 0-or-1 mark that is 1 only beside a kept refusal",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0111_soft_rollback_restores_the_0110_schema_and_keeps_every_refusal() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = refusal_retryable_pool(&dir).await;
        let pre_retryable_schema = schema_objects(&pool).await;
        let kept = (review_rows(&pool).await, refusal_pairs(&pool).await);
        run(&pool).await.expect("0111 applies");

        run_soft_rollback(&pool, &soft_rollback_through(111)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            (review_rows(&pool).await, refusal_pairs(&pool).await),
        );
        run(&pool).await.expect("0111 applies again");

        assert_eq!(
            (
                (
                    (1..=PRE_REFUSAL_RETRYABLE_VERSION).collect::<Vec<_>>(),
                    pre_retryable_schema,
                    kept,
                ),
                vec![1, 1, 1, 1, 1, 0, 1, 0],
            ),
            (rolled_back, retryable_flags(&pool).await),
            "the rollback leaves versions 1 to 110, exactly the 0110 schema and every review \
             row with its refusal, and a redeploy marks the 5xx refusals again",
        );
        pool.close().await;
    }

    const PRE_AUTO_JUDGED_VERSION: i64 = 111;

    // At 0111: a pending and an adopted music review row.
    async fn auto_judged_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_AUTO_JUDGED_VERSION).await;
        for (at, state) in [(1_i64, "pending"), (2, "adopted")] {
            sqlx::query(
                "INSERT INTO scan_review_item (media_type, path, candidates, state, created_at)
                 VALUES ('music', ?1, '[]', ?2, ?3)",
            )
            .bind(format!("/music/Artist/Album {at}"))
            .bind(state)
            .bind(at)
            .execute(pool.write())
            .await
            .expect("a review row is seeded");
        }
        pool
    }

    async fn auto_judged_stamps(pool: &Pool) -> Vec<Option<i64>> {
        sqlx::query_scalar("SELECT auto_judged_at FROM scan_review_item ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the judgement stamps read")
    }

    #[tokio::test]
    async fn s2_0112_keeps_every_review_row_and_leaves_it_unjudged() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = auto_judged_pool(&dir).await;
        let before = review_rows(&pool).await;

        run(&pool).await.expect("0112 applies");

        assert_eq!(
            (before, vec![None, None]),
            (review_rows(&pool).await, auto_judged_stamps(&pool).await),
            "0112 keeps every review row and leaves each one for the next automatic judgement",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0112_soft_rollback_restores_the_0111_schema_and_keeps_every_review_row() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = auto_judged_pool(&dir).await;
        let pre_judged_schema = schema_objects(&pool).await;
        let kept = review_rows(&pool).await;
        run(&pool).await.expect("0112 applies");
        sqlx::query("UPDATE scan_review_item SET auto_judged_at = 9")
            .execute(pool.write())
            .await
            .expect("every row is judged");

        run_soft_rollback(&pool, &soft_rollback_through(112)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            review_rows(&pool).await,
        );
        run(&pool).await.expect("0112 applies again");

        assert_eq!(
            (
                (
                    (1..=PRE_AUTO_JUDGED_VERSION).collect::<Vec<_>>(),
                    pre_judged_schema,
                    kept,
                ),
                vec![None, None],
            ),
            (rolled_back, auto_judged_stamps(&pool).await),
            "the rollback leaves versions 1 to 111, exactly the 0111 schema and every review \
             row, and a redeploy leaves every row for the next automatic judgement",
        );
        pool.close().await;
    }

    const PRE_THROTTLE_VERSION: i64 = 114;
    const THROTTLE_VERSION: i64 = 115;

    async fn throttle_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_THROTTLE_VERSION).await;
        sqlx::query(
            "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (7, 'The Pirate Bay', 'the_pirate_bay', 'https://thepiratebay.org/',
                     '[\"2040\"]', 1, 10, 1)",
        )
        .execute(pool.write())
        .await
        .expect("an indexer is seeded");
        pool
    }

    async fn indexer_names(pool: &Pool) -> Vec<(i64, String)> {
        sqlx::query_as("SELECT id, name FROM indexers ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the indexers read")
    }

    #[tokio::test]
    async fn s2_0115_starts_every_indexer_unthrottled_and_keeps_its_columns_paired() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = throttle_pool(&dir).await;

        apply_through_version(&pool, THROTTLE_VERSION).await;

        let throttles: Vec<(Option<i64>, Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT throttled_since, throttled_until, last_passed_test_at FROM indexers",
        )
        .fetch_all(pool.read())
        .await
        .expect("the throttles read");
        assert_eq!(vec![(None, None, None)], throttles);
        let half = sqlx::query("UPDATE indexers SET throttled_until = 50 WHERE id = 7")
            .execute(pool.write())
            .await;
        assert!(half.is_err(), "a throttle end needs its start: {half:?}");
        sqlx::query("UPDATE indexers SET throttled_since = 10, throttled_until = 50 WHERE id = 7")
            .execute(pool.write())
            .await
            .expect("a whole throttle is stored");
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0115_soft_rollback_restores_the_0114_schema_and_keeps_every_indexer() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = throttle_pool(&dir).await;
        let pre_throttle_schema = schema_objects(&pool).await;
        let indexers = indexer_names(&pool).await;
        apply_through_version(&pool, THROTTLE_VERSION).await;
        sqlx::query(
            "UPDATE indexers SET throttled_since = 10, throttled_until = 50, last_passed_test_at = 40",
        )
            .execute(pool.write())
            .await
            .expect("an indexer is throttled");
        run(&pool).await.expect("0116 to the newest apply");

        run_soft_rollback(&pool, &soft_rollback_through(115)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            indexer_names(&pool).await,
        );
        run(&pool).await.expect("0115 applies again");

        assert_eq!(
            (
                (1..=PRE_THROTTLE_VERSION).collect::<Vec<_>>(),
                pre_throttle_schema,
                indexers,
            ),
            rolled_back,
            "the rollback leaves the earlier versions, exactly their schema and every indexer",
        );
        pool.close().await;
    }

    const PRE_MERGED_VERSION: i64 = 116;

    // At 0116: an artist with two albums and one deleted release group.
    async fn merged_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_MERGED_VERSION).await;
        let artist = seed_artist(&pool, "83d91898-7763-47d7-b03b-b92132375c47").await;
        for mb_id in [
            "f22942a1-6f70-4f48-866e-238cb2308fb1",
            "f22942a1-6f70-4f48-866e-238cb2308fb2",
        ] {
            seed_album(&pool, artist, mb_id).await;
        }
        sqlx::query(
            "INSERT INTO deleted_release_groups (artist_id, mb_id)
             VALUES (?1, '2e3c1a6d-6b9f-4a59-9b0a-3f0c2f1d4e01')",
        )
        .bind(artist)
        .execute(pool.write())
        .await
        .expect("a deleted release group is seeded");
        pool
    }

    async fn deleted_groups(pool: &Pool) -> Vec<(i64, String)> {
        sqlx::query_as("SELECT artist_id, mb_id FROM deleted_release_groups ORDER BY mb_id")
            .fetch_all(pool.read())
            .await
            .expect("the deleted release groups read")
    }

    async fn merged_into(pool: &Pool) -> Vec<Option<i64>> {
        sqlx::query_scalar("SELECT merged_into FROM deleted_release_groups ORDER BY mb_id")
            .fetch_all(pool.read())
            .await
            .expect("the merged albums read")
    }

    #[tokio::test]
    async fn s2_0117_keeps_every_deleted_release_group_as_a_delete_and_forgets_a_deleted_survivor()
    {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = merged_pool(&dir).await;
        let before = deleted_groups(&pool).await;

        run(&pool).await.expect("0117 applies");
        let fresh = merged_into(&pool).await;
        sqlx::query(
            "INSERT INTO deleted_release_groups (artist_id, mb_id, merged_into)
             SELECT artist_id, 'f22942a1-6f70-4f48-866e-238cb2308fb2', 1 FROM albums WHERE id = 2",
        )
        .execute(pool.write())
        .await
        .expect("a merged release group is recorded");
        let merged = merged_into(&pool).await;
        sqlx::query("DELETE FROM albums WHERE id = 1")
            .execute(pool.write())
            .await
            .expect("the album kept in its place is deleted");

        assert_eq!(
            (before, vec![None], vec![None, Some(1)], vec![None, None],),
            (
                deleted_groups(&pool).await[..1].to_vec(),
                fresh,
                merged,
                merged_into(&pool).await,
            ),
            "every recorded group stays an operator's delete, a merged group names the album \
             kept in its place, and that album's delete turns it into a plain delete",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0117_soft_rollback_restores_the_0116_schema_and_keeps_every_deleted_group() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = merged_pool(&dir).await;
        let pre_merged_schema = schema_objects(&pool).await;
        run(&pool).await.expect("0117 applies");
        sqlx::query("UPDATE deleted_release_groups SET merged_into = 1")
            .execute(pool.write())
            .await
            .expect("the group is merged");
        let groups = deleted_groups(&pool).await;

        run_soft_rollback(&pool, &soft_rollback_through(117)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            deleted_groups(&pool).await,
        );
        run(&pool).await.expect("0117 applies again");

        assert_eq!(
            (
                (
                    (1..=PRE_MERGED_VERSION).collect::<Vec<_>>(),
                    pre_merged_schema,
                    groups,
                ),
                vec![None],
            ),
            (rolled_back, merged_into(&pool).await),
            "the rollback leaves versions 1 to 116, exactly the 0116 schema and every deleted \
             group, and a redeploy reads each as a delete",
        );
        pool.close().await;
    }

    const PRE_REOPEN_VERSION: i64 = 117;

    // At 0117: music rows skipped, adopted and pending, and a skipped series row.
    async fn reopen_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_REOPEN_VERSION).await;
        for (at, media_type, state, resolved_at, judged_at) in [
            (1_i64, "music", "skipped", Some(10_i64), Some(9_i64)),
            (2, "music", "skipped", Some(20), None),
            (3, "music", "adopted", Some(30), Some(29)),
            (4, "music", "pending", None, Some(39)),
            (5, "series", "skipped", Some(50), Some(49)),
        ] {
            sqlx::query(
                "INSERT INTO scan_review_item
                     (media_type, path, candidates, state, created_at, resolved_at, auto_judged_at)
                 VALUES (?1, ?2, '[]', ?3, ?4, ?5, ?6)",
            )
            .bind(media_type)
            .bind(format!("/library/Folder {at}"))
            .bind(state)
            .bind(at)
            .bind(resolved_at)
            .bind(judged_at)
            .execute(pool.write())
            .await
            .expect("a review row is seeded");
        }
        sqlx::query(
            "UPDATE scan_review_item
                SET last_refusal = 'refused', last_refusal_at = 11,
                    last_refusal_candidate = 'mbid:a:b', last_refusal_files = '[]'
              WHERE id = 1",
        )
        .execute(pool.write())
        .await
        .expect("a refusal is kept");
        pool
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

    #[tokio::test]
    async fn s2_0118_reopens_every_skipped_music_row_unjudged_and_leaves_every_other_row() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = reopen_pool(&dir).await;
        let before = review_states(&pool).await;

        apply_through_version(&pool, PRE_REOPEN_VERSION + 1).await;

        let pending =
            |refusal: Option<&str>| ("pending".to_owned(), None, None, refusal.map(str::to_owned));
        assert_eq!(
            vec![
                pending(Some("refused")),
                pending(None),
                before[2].clone(),
                before[3].clone(),
                before[4].clone(),
            ],
            review_states(&pool).await,
            "each skipped music row is pending, unresolved and unjudged, its refusal kept; an \
             adopted, a pending and a series row stay as they were",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0118_soft_rollback_restores_the_0117_schema_and_keeps_every_review_row() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = reopen_pool(&dir).await;
        let pre_reopen_schema = schema_objects(&pool).await;
        let rows = review_rows(&pool).await;
        run(&pool).await.expect("0118 applies");
        let reopened = review_states(&pool).await;

        run_soft_rollback(&pool, &soft_rollback_through(118)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            review_rows(&pool).await.len(),
            review_states(&pool).await,
        );

        assert_eq!(
            (
                (1..=PRE_REOPEN_VERSION).collect::<Vec<_>>(),
                pre_reopen_schema,
                rows.len(),
                reopened,
            ),
            rolled_back,
            "the rollback leaves versions 1 to 117 and exactly the 0117 schema, and every \
             re-opened row stays pending, since nothing records which rows were skipped",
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

    const PRE_DELETED_ARTISTS_VERSION: i64 = 119;

    // At 0119: music rows pending (judged and not), adopted and skipped, and a
    // pending series row.
    async fn deleted_artists_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_DELETED_ARTISTS_VERSION).await;
        for (at, media_type, state, resolved_at, judged_at) in [
            (1_i64, "music", "pending", None, Some(9_i64)),
            (2, "music", "pending", None, None),
            (3, "music", "adopted", Some(30), Some(29)),
            (4, "music", "skipped", Some(40), Some(39)),
            (5, "series", "pending", None, Some(49)),
        ] {
            sqlx::query(
                "INSERT INTO scan_review_item
                     (media_type, path, candidates, state, created_at, resolved_at, auto_judged_at)
                 VALUES (?1, ?2, '[]', ?3, ?4, ?5, ?6)",
            )
            .bind(media_type)
            .bind(format!("/library/Folder {at}"))
            .bind(state)
            .bind(at)
            .bind(resolved_at)
            .bind(judged_at)
            .execute(pool.write())
            .await
            .expect("a review row is seeded");
        }
        let artist = seed_artist(&pool, "83928527-eeb1-4625-98df-0cfbcc5c07ec").await;
        sqlx::query(
            "INSERT INTO deleted_release_groups (artist_id, mb_id)
             VALUES (?1, '2f100bc2-c7c7-4041-a359-7bf2114edc41')",
        )
        .bind(artist)
        .execute(pool.write())
        .await
        .expect("a deleted release group is recorded");
        pool
    }

    async fn operator_marks(pool: &Pool) -> Vec<i64> {
        sqlx::query_scalar("SELECT by_operator FROM deleted_release_groups ORDER BY mb_id")
            .fetch_all(pool.read())
            .await
            .expect("the operator marks read")
    }

    async fn deleted_artists(pool: &Pool) -> Vec<String> {
        sqlx::query_scalar("SELECT mb_id FROM deleted_artists ORDER BY mb_id")
            .fetch_all(pool.read())
            .await
            .expect("the deleted artists read")
    }

    #[tokio::test]
    async fn s2_0120_clears_every_pending_music_judgement_and_starts_no_deleted_artist() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = deleted_artists_pool(&dir).await;
        let before = review_states(&pool).await;

        run(&pool).await.expect("0120 applies");

        let unjudged = |row: &(String, Option<i64>, Option<i64>, Option<String>)| {
            (row.0.clone(), row.1, None, row.3.clone())
        };
        assert_eq!(
            (
                vec![
                    unjudged(&before[0]),
                    before[1].clone(),
                    before[2].clone(),
                    before[3].clone(),
                    before[4].clone(),
                ],
                Vec::<String>::new(),
                vec![0],
            ),
            (
                review_states(&pool).await,
                deleted_artists(&pool).await,
                operator_marks(&pool).await,
            ),
            "every pending music row reads unjudged; a resolved music row and a series row keep \
             their judgement, no artist is recorded as deleted, and the release group recorded \
             before the upgrade is not marked as the operator's",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0120_soft_rollback_restores_the_0119_schema_and_keeps_every_review_row() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = deleted_artists_pool(&dir).await;
        let pre_deleted_artists_schema = schema_objects(&pool).await;
        run(&pool).await.expect("0120 applies");
        sqlx::query(
            "INSERT INTO deleted_artists (mb_id) VALUES ('83928527-eeb1-4625-98df-0cfbcc5c07ec')",
        )
        .execute(pool.write())
        .await
        .expect("a deleted artist is recorded");
        sqlx::query("UPDATE deleted_release_groups SET by_operator = 1")
            .execute(pool.write())
            .await
            .expect("the release group is marked as the operator's");
        let cleared = review_states(&pool).await;
        let groups = deleted_groups(&pool).await;

        run_soft_rollback(&pool, &soft_rollback_through(120)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            review_states(&pool).await,
            deleted_groups(&pool).await,
        );
        run(&pool).await.expect("0120 applies again");

        assert_eq!(
            (
                (
                    (1..=PRE_DELETED_ARTISTS_VERSION).collect::<Vec<_>>(),
                    pre_deleted_artists_schema,
                    cleared,
                    groups,
                ),
                (Vec::<String>::new(), vec![0]),
            ),
            (
                rolled_back,
                (deleted_artists(&pool).await, operator_marks(&pool).await),
            ),
            "the rollback leaves versions 1 to 119, exactly the 0119 schema, every review row \
             as 0120 left it and every recorded release group, and a redeploy starts with no \
             deleted artist and no group marked as the operator's",
        );
        pool.close().await;
    }

    const PRE_OUTCOME_CAUSES_VERSION: i64 = 120;

    type SearchOutcomeRow = (i64, i64, i64, String, i64);

    async fn outcome_causes_pool(dir: &TempDir) -> Pool {
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_OUTCOME_CAUSES_VERSION).await;
        sqlx::query(
            "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (1, 'The Pirate Bay', 'the_pirate_bay', 'https://thepiratebay.org/',
                     '[\"2040\"]', 1, 10, 1),
                    (2, 'slskd', 'soulseek', 'http://slskd.example/', '[]', 1, 20, 2)",
        )
        .execute(pool.write())
        .await
        .expect("the indexers are seeded");
        sqlx::query(
            "INSERT INTO indexer_search_outcome (id, indexer_id, searched_at, outcome, duration_ms)
             VALUES (1, 1, 100, 'answered', 840), (2, 1, 200, 'timed_out', 28000),
                    (3, 2, 300, 'rate_limited', 500), (4, 2, 400, 'failed', 120)",
        )
        .execute(pool.write())
        .await
        .expect("the outcomes are recorded");
        pool
    }

    async fn search_outcome_rows(pool: &Pool) -> Vec<SearchOutcomeRow> {
        sqlx::query_as(
            "SELECT id, indexer_id, searched_at, outcome, duration_ms
               FROM indexer_search_outcome ORDER BY id",
        )
        .fetch_all(pool.read())
        .await
        .expect("the outcomes read")
    }

    async fn outcome_origins(pool: &Pool) -> Vec<(i64, String, Option<String>)> {
        sqlx::query_as("SELECT id, via, cache FROM indexer_search_outcome ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the outcome origins read")
    }

    async fn record_outcome(
        pool: &Pool,
        id: i64,
        outcome: &str,
        via: &str,
        cache: Option<&str>,
    ) -> Result<(), SqlxError> {
        sqlx::query(
            "INSERT INTO indexer_search_outcome
                 (id, indexer_id, searched_at, outcome, duration_ms, via, cache)
             VALUES (?1, 1, ?1 * 100, ?2, 10, ?3, ?4)",
        )
        .bind(id)
        .bind(outcome)
        .bind(via)
        .bind(cache)
        .execute(pool.write())
        .await
        .map(|_done| ())
    }

    #[tokio::test]
    async fn s2_0121_keeps_every_outcome_as_a_search_and_admits_the_typed_causes() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = outcome_causes_pool(&dir).await;
        let before = search_outcome_rows(&pool).await;

        run(&pool).await.expect("0121 applies");
        let kept = (
            search_outcome_rows(&pool).await,
            outcome_origins(&pool).await,
        );
        let mut admitted = Vec::new();
        for (id, outcome, via, cache) in [
            (5, "cut", "search", None),
            (6, "challenged", "search", None),
            (7, "auth_refused", "search", None),
            (8, "unreachable", "search", None),
            (9, "malformed", "search", None),
            (10, "answered", "search", Some("hit")),
            (11, "answered", "probe", Some("miss")),
        ] {
            admitted.push(record_outcome(&pool, id, outcome, via, cache).await.is_ok());
        }
        let mut refused = Vec::new();
        for (id, outcome, via, cache) in [
            (12, "slow", "search", None),
            (13, "answered", "loop", None),
            (14, "answered", "search", Some("stale")),
        ] {
            refused.push(
                record_outcome(&pool, id, outcome, via, cache)
                    .await
                    .is_err(),
            );
        }
        let indexed = schema_objects(&pool)
            .await
            .iter()
            .any(|(kind, name, _sql)| {
                kind == "index" && name == "idx_indexer_search_outcome_indexer"
            });

        assert_eq!(
            (
                (
                    before,
                    (1..=4)
                        .map(|id| (id, "search".to_owned(), None))
                        .collect::<Vec<_>>(),
                ),
                vec![true; 7],
                vec![true; 3],
                true,
            ),
            (kept, admitted, refused, indexed),
            "every outcome keeps its id and columns and reads as a search with no cache \
             status; the typed causes, a cut, a probe and a cache status are admitted, \
             anything else is refused, and the index stands again",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0121_soft_rollback_restores_the_0120_schema_and_records_each_cause_failed() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = outcome_causes_pool(&dir).await;
        let pre_outcome_causes_schema = schema_objects(&pool).await;
        run(&pool).await.expect("0121 applies");
        for (id, outcome, via, cache) in [
            (5, "cut", "search", None),
            (6, "challenged", "search", None),
            (7, "auth_refused", "search", None),
            (8, "unreachable", "search", None),
            (9, "malformed", "search", None),
            (10, "answered", "probe", None),
            (11, "answered", "search", Some("hit")),
        ] {
            record_outcome(&pool, id, outcome, via, cache)
                .await
                .expect("an outcome 0121 admits is recorded");
        }

        run_soft_rollback(&pool, &soft_rollback_through(121)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            search_outcome_rows(&pool).await,
        );
        run(&pool).await.expect("0121 applies again");

        let row = |id: i64, indexer_id: i64, outcome: &str, duration_ms: i64| {
            (id, indexer_id, id * 100, outcome.to_owned(), duration_ms)
        };
        let expected = vec![
            row(1, 1, "answered", 840),
            row(2, 1, "timed_out", 28_000),
            row(3, 2, "rate_limited", 500),
            row(4, 2, "failed", 120),
            row(6, 1, "failed", 10),
            row(7, 1, "failed", 10),
            row(8, 1, "failed", 10),
            row(9, 1, "failed", 10),
            row(11, 1, "answered", 10),
        ];
        assert_eq!(
            (
                (
                    (1..=PRE_OUTCOME_CAUSES_VERSION).collect::<Vec<_>>(),
                    pre_outcome_causes_schema,
                    expected.clone(),
                ),
                expected,
            ),
            (rolled_back, search_outcome_rows(&pool).await),
            "the rollback leaves versions 1 to 120 and exactly the 0120 schema, deletes the cut \
             searches and the probes, records every typed cause as failed and keeps every other \
             outcome with its id, and a redeploy changes no row",
        );
        pool.close().await;
    }

    const PRE_SIT_OUT_VERSION: i64 = 121;
    const SEEDED_AT: i64 = 1_000_000;
    // Production's stored reason for its challenged RuTracker row, verbatim.
    const PRODUCTION_CHALLENGE: &str = "indexer auth failed: RuTracker is behind a Cloudflare bot challenge for this server's IP, which cider cannot pass; a bb_session cookie will not help while the site itself is challenged — try another mirror URL (rutracker.net, rutracker.nl) or disable the indexer";
    const BLOCKED_REASON: &str = "indexer url host must not be a loopback or private address \
                                  unless Allow local-network addresses is turned on in \
                                  Settings → Network";

    // `(id, cause, since, until, strikes, detail length, judge)` of a row's run.
    type RunRow = (
        i64,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<String>,
    );

    // `(id, health, last_error, throttled_since, throttled_until, last_passed_test_at)`.
    type HealthRow = (
        i64,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    );

    struct Seeded {
        id: i64,
        name: &'static str,
        auth_kind: &'static str,
        health: Option<&'static str>,
        last_error: Option<String>,
        checked_at: Option<i64>,
        throttle: Option<(i64, i64)>,
    }

    fn seeded(id: i64, name: &'static str, health: &'static str, last_error: &str) -> Seeded {
        Seeded {
            id,
            name,
            auth_kind: "none",
            health: Some(health),
            last_error: (!last_error.is_empty() || health == "unhealthy")
                .then(|| last_error.to_owned()),
            checked_at: Some(SEEDED_AT),
            throttle: None,
        }
    }

    fn sit_out_fixtures() -> Vec<Seeded> {
        vec![
            Seeded {
                throttle: Some((SEEDED_AT - 50, SEEDED_AT + 550)),
                checked_at: Some(SEEDED_AT - 100),
                ..seeded(1, "The Pirate Bay", "healthy", "")
            },
            Seeded {
                throttle: Some((SEEDED_AT - 10, SEEDED_AT + 110)),
                ..seeded(2, "Probe throttled", "healthy", "")
            },
            Seeded {
                checked_at: Some(SEEDED_AT - 5),
                ..seeded(
                    3,
                    "Slow",
                    "unhealthy",
                    "indexer timed out 3 searches in a row",
                )
            },
            Seeded {
                auth_kind: "form_login",
                checked_at: Some(1_795_326_601),
                ..seeded(4, "RuTracker", "unhealthy", PRODUCTION_CHALLENGE)
            },
            seeded(5, "Refused", "unhealthy", "indexer auth failed: bad key"),
            Seeded {
                throttle: Some((SEEDED_AT - 10, SEEDED_AT + 500)),
                ..seeded(
                    6,
                    "Both",
                    "unhealthy",
                    "indexer unreachable: connection refused",
                )
            },
            Seeded {
                checked_at: None,
                ..seeded(
                    7,
                    "Never checked",
                    "unhealthy",
                    "indexer parse error (MissingField): caps",
                )
            },
            seeded(8, "Long", "unhealthy", &"x".repeat(600)),
            seeded(9, "Blocked", "unhealthy", BLOCKED_REASON),
            seeded(10, "Healthy", "healthy", ""),
            seeded(11, "Empty", "unhealthy", ""),
        ]
    }

    // At 0121: the fixtures, their search outcomes, a tracker session and a grab of one of them.
    async fn sit_out_pool(path: &Path, form_login_secret: Option<Vec<u8>>) -> Pool {
        let pool = Pool::open(path).await.expect("the database opens");
        apply_through_version(&pool, PRE_SIT_OUT_VERSION).await;
        for row in sit_out_fixtures() {
            sqlx::query(
                "INSERT INTO indexers
                     (id, name, kind, url, auth_kind, auth_secret_enc, categories, enabled,
                      priority, created_at, last_health_check_at, health, last_error,
                      throttled_since, throttled_until)
                 VALUES (?1, ?2, 'torznab', 'https://indexer.example/api', ?3, ?4, '[]', 1, 10,
                         1, ?5, ?6, ?7, ?8, ?9)",
            )
            .bind(row.id)
            .bind(row.name)
            .bind(row.auth_kind)
            .bind(
                (row.auth_kind == "form_login")
                    .then(|| form_login_secret.clone())
                    .flatten(),
            )
            .bind(row.checked_at)
            .bind(row.health)
            .bind(row.last_error)
            .bind(row.throttle.map(|(since, _)| since))
            .bind(row.throttle.map(|(_, until)| until))
            .execute(pool.write())
            .await
            .expect("an indexer is seeded");
        }
        for (indexer, at, outcome) in [
            (1, SEEDED_AT - 60, "rate_limited"),
            (1, SEEDED_AT - 40, "rate_limited"),
            (1, SEEDED_AT - 30, "rate_limited"),
            (3, SEEDED_AT - 30, "timed_out"),
            (3, SEEDED_AT - 20, "timed_out"),
            (3, SEEDED_AT - 10, "timed_out"),
            (6, SEEDED_AT - 10, "timed_out"),
        ] {
            sqlx::query(
                "INSERT INTO indexer_search_outcome
                     (indexer_id, searched_at, outcome, duration_ms, via)
                 VALUES (?1, ?2, ?3, 10, 'search')",
            )
            .bind(indexer)
            .bind(at)
            .bind(outcome)
            .execute(pool.write())
            .await
            .expect("an outcome is recorded");
        }
        sqlx::query(
            "INSERT INTO tracker_sessions (indexer_id, session_enc, expires_at, updated_at)
             VALUES (4, x'00', NULL, 1)",
        )
        .execute(pool.write())
        .await
        .expect("a session is stored");
        sqlx::query(
            "INSERT INTO grab_history
                 (release_id, title, indexer, download_client, status, grabbed_at, indexer_id)
             VALUES ('rid', 'Release', 'The Pirate Bay', 1, 'imported', 1, 1)",
        )
        .execute(pool.write())
        .await
        .expect("a grab is recorded");
        pool
    }

    // Every child an indexer row has: its sessions, its outcomes and the grabs naming it.
    async fn indexer_children(pool: &Pool) -> (Vec<(i64, i64)>, Vec<(i64, i64)>, Vec<Option<i64>>) {
        let sessions = sqlx::query_as("SELECT indexer_id, updated_at FROM tracker_sessions")
            .fetch_all(pool.read())
            .await
            .expect("the sessions read");
        let outcomes =
            sqlx::query_as("SELECT id, indexer_id FROM indexer_search_outcome ORDER BY id")
                .fetch_all(pool.read())
                .await
                .expect("the outcomes read");
        let grabs = sqlx::query_scalar("SELECT indexer_id FROM grab_history ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the grabs read");
        (sessions, outcomes, grabs)
    }

    async fn run_rows(pool: &Pool) -> Vec<RunRow> {
        sqlx::query_as(
            "SELECT id, sit_out_cause, sit_out_since, sit_out_until, sit_out_strikes,
                    length(sit_out_detail), sit_out_judge
               FROM indexers ORDER BY id",
        )
        .fetch_all(pool.read())
        .await
        .expect("the runs read")
    }

    async fn health_rows(pool: &Pool) -> Vec<HealthRow> {
        sqlx::query_as(
            "SELECT id, health, last_error, throttled_since, throttled_until, last_passed_test_at
               FROM indexers ORDER BY id",
        )
        .fetch_all(pool.read())
        .await
        .expect("the stored health reads")
    }

    #[tokio::test]
    async fn s2_0122_keeps_every_session_outcome_and_grab_of_an_indexer() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = sit_out_pool(&dir.path().join("c.db"), None).await;
        let before = indexer_children(&pool).await;

        run(&pool).await.expect("0122 applies");

        assert_eq!(
            before,
            indexer_children(&pool).await,
            "0122 never rebuilds indexers, so its sessions, outcomes and grabs stay as they \
             were",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0122_folds_health_and_throttle_into_one_run_and_drops_their_columns() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = sit_out_pool(&dir.path().join("c.db"), None).await;
        let started = unix_now();

        run(&pool).await.expect("0122 applies");
        let runs = run_rows(&pool).await;
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('indexers')")
                .fetch_all(pool.read())
                .await
                .expect("the columns read");
        let unchecked_since = runs[6].2.expect("a run of the never-checked row");

        assert_eq!(
            backfilled_runs(unchecked_since),
            runs,
            "each throttle and stored unhealthy row becomes its run: a throttle keeps its times \
             and counts its rate limits, at least one; a bench by its three timeouts; a \
             challenge before its refused-login prefix, held 6 h on a form login; unhealthy \
             wins over a throttle; a reason is cut to 500 characters and never empty",
        );
        assert!(
            (started..=unix_now()).contains(&unchecked_since),
            "a row never checked starts its run at the upgrade",
        );
        assert!(
            !columns.iter().any(|column| matches!(
                column.as_str(),
                "health"
                    | "last_error"
                    | "throttled_since"
                    | "throttled_until"
                    | "last_passed_test_at"
            )),
            "{columns:?}"
        );
        pool.close().await;
    }

    fn backfilled_runs(unchecked_since: i64) -> Vec<RunRow> {
        let run = |id, cause: &str, since, until, strikes, length, judge: &str| {
            (
                id,
                Some(cause.to_owned()),
                Some(since),
                Some(until),
                Some(strikes),
                Some(length),
                Some(judge.to_owned()),
            )
        };
        let challenge_length =
            i64::try_from(PRODUCTION_CHALLENGE.chars().count()).expect("a length");
        let blocked_length = i64::try_from(BLOCKED_REASON.chars().count()).expect("a length");
        vec![
            run(
                1,
                "rate_limited",
                SEEDED_AT - 50,
                SEEDED_AT + 550,
                2,
                20,
                "search",
            ),
            run(
                2,
                "rate_limited",
                SEEDED_AT - 10,
                SEEDED_AT + 110,
                1,
                20,
                "search",
            ),
            run(
                3,
                "timed_out",
                SEEDED_AT - 5,
                SEEDED_AT + 115,
                1,
                37,
                "search",
            ),
            run(
                4,
                "challenged",
                1_795_326_601,
                1_795_326_601 + 21_600,
                1,
                challenge_length,
                "probe",
            ),
            run(
                5,
                "auth_refused",
                SEEDED_AT,
                SEEDED_AT + 900,
                1,
                28,
                "probe",
            ),
            run(6, "unreachable", SEEDED_AT, SEEDED_AT + 900, 1, 39, "probe"),
            run(
                7,
                "malformed",
                unchecked_since,
                unchecked_since + 900,
                1,
                40,
                "probe",
            ),
            run(8, "failed", SEEDED_AT, SEEDED_AT + 900, 1, 500, "probe"),
            run(
                9,
                "blocked",
                SEEDED_AT,
                SEEDED_AT,
                1,
                blocked_length,
                "probe",
            ),
            (10, None, None, None, None, None, None),
            run(11, "failed", SEEDED_AT, SEEDED_AT + 900, 1, 18, "probe"),
        ]
    }

    #[cfg(feature = "crypto")]
    #[tokio::test]
    async fn s2_0122_backfilled_runs_read_back_through_the_indexer_list() {
        use cider_common::crypto::Encryptor;
        use cider_core::{FormLoginCredential, IndexerAuth};

        use crate::repo::SourceCause;
        use crate::storage::Storage;

        let dir = TempDir::new().expect("a temp dir is created");
        let path = dir.path().join(crate::config::DB_FILE_NAME);
        let secret = Encryptor::load(dir.path())
            .expect("a key is made")
            .encrypt(
                &serde_json::to_vec(&IndexerAuth::FormLogin(FormLoginCredential::new(
                    "alice".to_owned(),
                    "hunter2".to_owned(),
                )))
                .expect("the credential encodes"),
            )
            .expect("the credential encrypts");
        sit_out_pool(&path, Some(secret)).await.close().await;

        let storage = Storage::open(&path).await.expect("0122 applies");
        let listed = storage
            .indexers()
            .list()
            .await
            .expect("every backfilled row decodes");

        assert_eq!(
            vec![
                Some(SourceCause::RateLimited),
                Some(SourceCause::RateLimited),
                Some(SourceCause::TimedOut),
                Some(SourceCause::Challenged),
                Some(SourceCause::AuthRefused),
                Some(SourceCause::Unreachable),
                Some(SourceCause::Malformed),
                Some(SourceCause::Failed),
                Some(SourceCause::Blocked),
                None,
                Some(SourceCause::Failed),
            ],
            listed
                .iter()
                .map(|record| record.sit_out.as_ref().map(crate::repo::SitOut::cause))
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            (PRODUCTION_CHALLENGE, "no reason recorded"),
            (
                listed[3]
                    .sit_out
                    .as_ref()
                    .map(|run| run.detail().as_str())
                    .expect("RuTracker's run"),
                listed[10]
                    .sit_out
                    .as_ref()
                    .map(|run| run.detail().as_str())
                    .expect("the empty reason's run"),
            ),
            "production's challenge text reads back verbatim",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn s2_0122_soft_rollback_restores_0121_and_a_redeploy_changes_no_run() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = sit_out_pool(&dir.path().join("c.db"), None).await;
        let pre_sit_out_schema = schema_objects(&pool).await;
        let children = indexer_children(&pool).await;
        run(&pool).await.expect("0122 applies");
        let deployed = run_rows(&pool).await;
        sqlx::query(
            "UPDATE indexers SET sit_out_cause = 'challenged', sit_out_judge = 'probe',
                    sit_out_detail = 'indexer behind a bot challenge (403 Forbidden)'
              WHERE id = 5",
        )
        .execute(pool.write())
        .await
        .expect("a challenge in the new wording");
        sqlx::query("UPDATE indexers SET auth_kind = 'form_login' WHERE id = 5")
            .execute(pool.write())
            .await
            .expect("a form login");

        run_soft_rollback(&pool, &soft_rollback_through(122)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            indexer_children(&pool).await,
        );
        let health = health_rows(&pool).await;
        sqlx::query("UPDATE indexers SET auth_kind = 'none' WHERE id = 5")
            .execute(pool.write())
            .await
            .expect("back to no login");
        run(&pool).await.expect("0122 applies again");

        let unhealthy = |id, reason: &str| {
            (
                id,
                Some("unhealthy".to_owned()),
                Some(reason.to_owned()),
                None,
                None,
                None,
            )
        };
        assert_eq!(
            (
                (
                    (1..=PRE_SIT_OUT_VERSION).collect::<Vec<_>>(),
                    pre_sit_out_schema,
                    children,
                ),
                vec![
                    (
                        1,
                        None,
                        None,
                        Some(SEEDED_AT - 50),
                        Some(SEEDED_AT + 550),
                        None
                    ),
                    (
                        2,
                        None,
                        None,
                        Some(SEEDED_AT - 10),
                        Some(SEEDED_AT + 110),
                        None
                    ),
                    unhealthy(3, "indexer timed out 3 searches in a row"),
                    unhealthy(4, PRODUCTION_CHALLENGE),
                    unhealthy(
                        5,
                        "indexer auth failed: indexer behind a bot challenge (403 Forbidden)"
                    ),
                ],
            ),
            (rolled_back, health[..5].to_vec()),
            "the rollback leaves versions 1 to 121 and exactly the 0121 table with its \
             children; a rate limit is a throttle again, any other run stored unhealthy with its \
             reason, a form login's challenge under the refused-login prefix 0121's hold reads",
        );
        assert_eq!(
            deployed
                .iter()
                .map(|row| (row.0, row.1.clone(), row.4))
                .collect::<Vec<_>>()[..4]
                .to_vec(),
            run_rows(&pool)
                .await
                .iter()
                .map(|row| (row.0, row.1.clone(), row.4))
                .collect::<Vec<_>>()[..4]
                .to_vec(),
            "a redeploy folds the rolled-back rows into the same runs",
        );
        pool.close().await;
    }

    const PRE_MISSED_SOURCES_VERSION: i64 = 122;

    async fn search_outcome_reasons(pool: &Pool) -> Vec<(i64, String)> {
        sqlx::query_as(
            "SELECT subject_id, reason FROM activity_event
              WHERE kind = 'search_outcome' ORDER BY subject_id",
        )
        .fetch_all(pool.read())
        .await
        .expect("the stored outcomes read")
    }

    #[tokio::test]
    async fn s2_0123_soft_rollback_drops_the_missed_counts_and_what_0122_cannot_read() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_MISSED_SOURCES_VERSION).await;
        let pre_missed_schema = schema_objects(&pool).await;
        run(&pool).await.expect("0123 applies");
        for (subject_id, reason) in [(1, "sources_unavailable"), (2, "no_results")] {
            sqlx::query(
                "INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason, detail)
                 VALUES (1, 'movie', ?1, 'search_outcome', ?2, NULL)",
            )
            .bind(subject_id)
            .bind(reason)
            .execute(pool.write())
            .await
            .expect("a search outcome is stored");
        }

        run_soft_rollback(&pool, &soft_rollback_through(123)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            search_outcome_reasons(&pool).await,
        );
        run(&pool).await.expect("0123 applies again");

        assert_eq!(
            (
                (
                    (1..=PRE_MISSED_SOURCES_VERSION).collect::<Vec<_>>(),
                    pre_missed_schema,
                    vec![(2, "no_results".to_owned())],
                ),
                vec![(2, "no_results".to_owned())],
            ),
            (rolled_back, search_outcome_reasons(&pool).await),
            "the rollback leaves versions 1 to 122 and the 0122 schema, drops only the outcome \
             no source could answer, and a redeploy changes nothing",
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

    async fn seed(pool: &Pool, statements: &[&'static str]) {
        for statement in statements {
            sqlx::query(sqlx::AssertSqlSafe(*statement))
                .execute(pool.write())
                .await
                .expect("the seed statement applies");
        }
    }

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

    const PRE_ALBUMS_ONLY_VERSION: i64 = 124;

    // Production on 2026-11-29 in small: every artist on Standard, plus one on
    // None and one on a custom profile (which takes id 4, so the seeded row
    // does not); monitored and unmonitored releases of each type, with and
    // without a file.
    const SEED_MUSIC_LIBRARY: [&str; 6] = [
        "INSERT INTO root_folders (id, path, media_type, created_at) VALUES (1, '/music', 'music', 1)",
        "INSERT INTO metadata_profiles (name, kind, allowed_release_types, created_at)
         VALUES ('Mine', 'Standard', '[\"Album\",\"Single\"]', 5)",
        "INSERT INTO artists (id, mb_id, name, sort_name, metadata_profile_id, quality_profile_id,
                              root_folder_id, added_at)
         VALUES (1, 'a0000000-0000-4000-8000-000000000001', 'Standard', 'Standard', 1,
                 (SELECT id FROM quality_profiles WHERE media_type = 'music'), 1, 1),
                (2, 'a0000000-0000-4000-8000-000000000002', 'Nothing', 'Nothing', 2,
                 (SELECT id FROM quality_profiles WHERE media_type = 'music'), 1, 1),
                (3, NULL, 'Custom', 'Custom', 4,
                 (SELECT id FROM quality_profiles WHERE media_type = 'music'), 1, 1)",
        "INSERT INTO albums (id, artist_id, title, release_type, monitored)
         VALUES (10, 1, 'Monitored album', 'Album', 1),
                (11, 1, 'Monitored EP', 'Ep', 1),
                (12, 1, 'Monitored single holding a file', 'Single', 1),
                (13, 1, 'Unmonitored EP', 'Ep', 0),
                (14, 2, 'Monitored live record with tracks and no file', 'Live', 1),
                (15, 3, 'Monitored compilation', 'Compilation', 1),
                (16, 3, 'Monitored soundtrack', 'Soundtrack', 1),
                (17, 3, 'Monitored other release', 'Other', 1),
                (18, 3, 'Unmonitored album', 'Album', 0)",
        "INSERT INTO tracks (id, album_id, disc_number, track_number, title)
         VALUES (100, 12, 1, 1, 'A'), (101, 14, 1, 1, 'B'), (102, 14, 1, 2, 'C')",
        "INSERT INTO track_files (track_id, path, size_bytes, quality, imported_at)
         VALUES (100, '/music/Standard/Single/01 A.flac', 1, 'Flac', 1)",
    ];

    async fn album_flags(pool: &Pool) -> Vec<(i64, i64)> {
        sqlx::query_as("SELECT id, monitored FROM albums ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the albums read")
    }

    async fn artist_profiles(pool: &Pool) -> Vec<(i64, i64)> {
        sqlx::query_as("SELECT id, metadata_profile_id FROM artists ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the artists read")
    }

    async fn default_profile_id(pool: &Pool) -> i64 {
        sqlx::query_scalar("SELECT id FROM metadata_profiles WHERE is_default = 1")
            .fetch_one(pool.read())
            .await
            .expect("the default profile")
    }

    #[tokio::test]
    async fn s2_0125_moves_every_artist_and_unmonitors_only_the_monitored_no_file_non_albums() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_ALBUMS_ONLY_VERSION).await;
        seed(&pool, &SEED_MUSIC_LIBRARY).await;

        run(&pool).await.expect("0125 applies");
        let albums_only = default_profile_id(&pool).await;

        assert_eq!(
            (
                5,
                vec![(1, albums_only), (2, albums_only), (3, albums_only)],
                vec![
                    (10, 1),
                    (11, 0),
                    (12, 1),
                    (13, 0),
                    (14, 0),
                    (15, 0),
                    (16, 0),
                    (17, 0),
                    (18, 0),
                ],
            ),
            (
                albums_only,
                artist_profiles(&pool).await,
                album_flags(&pool).await,
            ),
            "the seeded row follows the custom profile, every artist moves to it whatever its \
             profile, the monitored EP, live record, compilation, soundtrack and other release \
             holding no file are unmonitored, and the album, the single holding a file and the \
             unmonitored releases keep their flags",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0125_keeps_one_default_and_an_older_images_profile_insert_works() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        run(&pool).await.expect("every migration applies");

        let older_insert = sqlx::query(
            "INSERT INTO metadata_profiles (name, kind, allowed_release_types, created_at)
             VALUES ('Older image', 'Standard', '[]', 9) RETURNING is_default",
        )
        .fetch_one(pool.write())
        .await
        .map(|row| row.get::<i64, _>("is_default"));
        let second_default =
            sqlx::query("UPDATE metadata_profiles SET is_default = 1 WHERE id = 1")
                .execute(pool.write())
                .await;
        let out_of_range = sqlx::query("UPDATE metadata_profiles SET is_default = 2 WHERE id = 2")
            .execute(pool.write())
            .await;

        assert_eq!(
            (Some(0), true, true),
            (
                older_insert.ok(),
                second_default.is_err(),
                out_of_range.is_err()
            ),
            "a profile inserted without the mark is not the default, a second default is \
             refused and the mark is 0 or 1",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0125_soft_rollback_restores_the_0124_schema_and_leaves_artists_on_the_row() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_ALBUMS_ONLY_VERSION).await;
        let pre_albums_only_schema = schema_objects(&pool).await;
        seed(&pool, &SEED_MUSIC_LIBRARY).await;
        run(&pool).await.expect("0125 applies");
        let albums_only = default_profile_id(&pool).await;
        let flags = album_flags(&pool).await;

        run_soft_rollback(&pool, &soft_rollback_through(125)).await;
        let row: (String, String, String) = sqlx::query_as(
            "SELECT name, kind, allowed_release_types FROM metadata_profiles WHERE id = ?1",
        )
        .bind(albums_only)
        .fetch_one(pool.read())
        .await
        .expect("the row stays");

        assert_eq!(
            (
                (1..=PRE_ALBUMS_ONLY_VERSION).collect::<Vec<_>>(),
                pre_albums_only_schema,
                (
                    "Albums only".to_owned(),
                    "Standard".to_owned(),
                    r#"["Album"]"#.to_owned()
                ),
                vec![(1, albums_only), (2, albums_only), (3, albums_only)],
                flags,
            ),
            (
                applied_versions(&pool).await,
                schema_objects(&pool).await,
                row,
                artist_profiles(&pool).await,
                album_flags(&pool).await,
            ),
            "the rollback leaves versions 1 to 124 and the 0124 schema, the row keeps its name \
             and albums under a kind the older image reads, every artist stays on it and no \
             album is monitored again",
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

    const PRE_RETRY_AT_ONCE_VERSION: i64 = 126;

    const SEED_AN_OPEN_AND_A_FAILED_GRAB: [&str; 1] = [
        "INSERT INTO grab_history (id, release_id, title, download_client, status, grabbed_at,
                                   finished_at, failure_reason)
         VALUES (1, 'rid-open', 'Open', 1, 'grabbed', 1, NULL, NULL),
                (2, 'rid-failed', 'Failed', 1, 'failed', 1, 2, 'Aborted, cannot be completed')",
    ];

    async fn retries_at_once(pool: &Pool) -> Vec<(i64, i64)> {
        sqlx::query_as("SELECT id, retry_at_once FROM grab_history ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the grabs read")
    }

    #[tokio::test]
    async fn s2_0127_starts_every_grab_asking_for_no_retry_and_takes_only_a_yes_or_no() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_RETRY_AT_ONCE_VERSION).await;
        seed(&pool, &SEED_AN_OPEN_AND_A_FAILED_GRAB).await;

        run(&pool).await.expect("0127 applies");
        let third_value = sqlx::query("UPDATE grab_history SET retry_at_once = 2")
            .execute(pool.write())
            .await;

        assert_eq!(
            (vec![(1, 0), (2, 0)], true),
            (retries_at_once(&pool).await, third_value.is_err()),
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0127_soft_rollback_keeps_every_grab_and_drops_what_it_asked() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_RETRY_AT_ONCE_VERSION).await;
        let pre_retry_schema = schema_objects(&pool).await;
        seed(&pool, &SEED_AN_OPEN_AND_A_FAILED_GRAB).await;
        run(&pool).await.expect("0127 applies");
        sqlx::query("UPDATE grab_history SET retry_at_once = 1 WHERE id = 2")
            .execute(pool.write())
            .await
            .expect("the failed grab asks for a retry");

        run_soft_rollback(&pool, &soft_rollback_through(127)).await;
        let rolled_back = (applied_versions(&pool).await, schema_objects(&pool).await);
        run(&pool).await.expect("0127 applies again");

        assert_eq!(
            (
                (
                    (1..=PRE_RETRY_AT_ONCE_VERSION).collect::<Vec<_>>(),
                    pre_retry_schema,
                ),
                vec![(1, 0), (2, 0)],
            ),
            (rolled_back, retries_at_once(&pool).await),
            "the rollback leaves versions 1 to 126, the 0126 schema and both grabs, and after \
             a redeploy neither asks for a retry",
        );
        pool.close().await;
    }

    const PRE_LEFT_OUT_VERSION: i64 = 127;

    // One artist whose discography was checked and one never checked, each
    // holding an album.
    const SEED_TWO_ARTISTS_AND_THEIR_ALBUMS: [&str; 3] = [
        "INSERT INTO root_folders (id, path, media_type, created_at) VALUES (1, '/music', 'music', 1)",
        "INSERT INTO artists (id, mb_id, name, sort_name, metadata_profile_id, quality_profile_id,
                              root_folder_id, added_at, discography_checked_at)
         VALUES (1, 'a0000000-0000-4000-8000-000000000001', 'Checked', 'Checked', 1,
                 (SELECT id FROM quality_profiles WHERE media_type = 'music'), 1, 1, 50),
                (2, 'a0000000-0000-4000-8000-000000000002', 'Unchecked', 'Unchecked', 1,
                 (SELECT id FROM quality_profiles WHERE media_type = 'music'), 1, 1, NULL)",
        "INSERT INTO albums (id, artist_id, mb_id, title, release_type, monitored)
         VALUES (10, 1, 'b0000000-0000-4000-8000-000000000010', 'Listed', 'Album', 1),
                (11, 2, 'b0000000-0000-4000-8000-000000000011', 'Bootleg', 'Album', 0)",
    ];

    async fn albums_left_out(pool: &Pool) -> Vec<(i64, i64)> {
        sqlx::query_as("SELECT id, left_out_of_discography FROM albums ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the albums read")
    }

    async fn discography_checks(pool: &Pool) -> Vec<(i64, Option<i64>)> {
        sqlx::query_as("SELECT id, discography_checked_at FROM artists ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the artists read")
    }

    #[tokio::test]
    async fn s2_0128_starts_every_album_listed_and_every_artist_due_a_recheck() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_LEFT_OUT_VERSION).await;
        seed(&pool, &SEED_TWO_ARTISTS_AND_THEIR_ALBUMS).await;

        run(&pool).await.expect("0128 applies");
        let third_value = sqlx::query("UPDATE albums SET left_out_of_discography = 2")
            .execute(pool.write())
            .await;

        assert_eq!(
            (vec![(10, 0), (11, 0)], vec![(1, None), (2, None)], true),
            (
                albums_left_out(&pool).await,
                discography_checks(&pool).await,
                third_value.is_err(),
            ),
            "every album starts listed, every artist's discography check is cleared, and the \
             mark takes only a yes or no",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0128_soft_rollback_keeps_every_album_and_drops_what_it_marked() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_LEFT_OUT_VERSION).await;
        let pre_left_out_schema = schema_objects(&pool).await;
        seed(&pool, &SEED_TWO_ARTISTS_AND_THEIR_ALBUMS).await;
        run(&pool).await.expect("0128 applies");
        sqlx::query("UPDATE albums SET left_out_of_discography = 1 WHERE id = 11")
            .execute(pool.write())
            .await
            .expect("the re-check marks the bootleg left out");

        run_soft_rollback(&pool, &soft_rollback_through(128)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            album_flags(&pool).await,
            discography_checks(&pool).await,
        );
        run(&pool).await.expect("0128 applies again");

        assert_eq!(
            (
                (
                    (1..=PRE_LEFT_OUT_VERSION).collect::<Vec<_>>(),
                    pre_left_out_schema,
                    vec![(10, 1), (11, 0)],
                    vec![(1, None), (2, None)],
                ),
                vec![(10, 0), (11, 0)],
            ),
            (rolled_back, albums_left_out(&pool).await),
            "the rollback leaves versions 1 to 127, the 0127 schema and both albums with their \
             flags, the checks still cleared, and a redeploy starts every album listed",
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

    const PRE_MATCH_FOLDERS_VERSION: i64 = 129;

    const SEED_TWO_EXPECTATIONS: [&str; 1] = [
        "INSERT INTO soulseek_match_expectations (release_id, expected_audio_count, matched_at)
         VALUES ('album', 23, 100), ('item', 1, 100)",
    ];

    const SEED_THEIR_FOLDERS: [&str; 3] = [
        "INSERT INTO soulseek_match_folders (release_id, folder) VALUES ('album', 'Music\\Album\\Disc 1')",
        "INSERT INTO soulseek_match_folders (release_id, folder) VALUES ('album', 'Music\\Album\\Disc 2')",
        "INSERT INTO soulseek_match_folders (release_id, folder) VALUES ('item', 'Music\\Compilation')",
    ];

    async fn expectations(pool: &Pool) -> Vec<(String, i64)> {
        sqlx::query_as(
            "SELECT release_id, expected_audio_count FROM soulseek_match_expectations ORDER BY 1",
        )
        .fetch_all(pool.read())
        .await
        .expect("the expectations read")
    }

    async fn match_folders(pool: &Pool) -> Vec<(String, String)> {
        sqlx::query_as("SELECT release_id, folder FROM soulseek_match_folders ORDER BY 1, 2")
            .fetch_all(pool.read())
            .await
            .expect("the match folders read")
    }

    #[tokio::test]
    async fn s2_0130_an_empty_match_folder_is_refused() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        run(&pool).await.expect("0130 applies");
        seed(&pool, &SEED_TWO_EXPECTATIONS).await;

        let refusal = sqlx::query(
            "INSERT INTO soulseek_match_folders (release_id, folder) VALUES ('item', '')",
        )
        .execute(pool.write())
        .await
        .expect_err("the empty folder is refused")
        .to_string();

        assert!(
            refusal.contains("CHECK constraint failed"),
            "the table's CHECK refuses the empty folder: {refusal}"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0130_deleting_an_expectation_deletes_its_folders() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        run(&pool).await.expect("0130 applies");
        seed(&pool, &SEED_TWO_EXPECTATIONS).await;
        seed(&pool, &SEED_THEIR_FOLDERS).await;

        sqlx::query("DELETE FROM soulseek_match_expectations WHERE release_id = 'album'")
            .execute(pool.write())
            .await
            .expect("the album's expectation is deleted");

        assert_eq!(
            vec![("item".to_owned(), r"Music\Compilation".to_owned())],
            match_folders(&pool).await,
            "the deleted expectation's folders went with it, the other's stayed",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0130_soft_rollback_keeps_every_expectation_and_drops_the_folders() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_MATCH_FOLDERS_VERSION).await;
        let pre_folders = (applied_versions(&pool).await, schema_objects(&pool).await);
        seed(&pool, &SEED_TWO_EXPECTATIONS).await;
        run(&pool).await.expect("0130 applies");
        seed(&pool, &SEED_THEIR_FOLDERS).await;

        run_soft_rollback(&pool, &soft_rollback_through(130)).await;
        let rolled_back = (applied_versions(&pool).await, schema_objects(&pool).await);
        let kept = expectations(&pool).await;
        run(&pool).await.expect("0130 applies again");

        assert_eq!(
            (
                pre_folders,
                vec![("album".to_owned(), 23), ("item".to_owned(), 1)],
                Vec::<(String, String)>::new(),
            ),
            (rolled_back, kept, match_folders(&pool).await),
            "the rollback leaves the versions and schema 0129 left and every expectation's \
             count, and a redeploy makes the table again with no folder",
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

    const PRE_PICKED_BY_HAND_VERSION: i64 = 131;

    async fn picked_by_hand(pool: &Pool) -> Vec<(i64, i64)> {
        sqlx::query_as("SELECT id, picked_by_hand FROM grab_history ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the grabs read")
    }

    #[tokio::test]
    async fn s2_0132_an_older_grab_is_not_picked_by_hand() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_PICKED_BY_HAND_VERSION).await;
        seed(&pool, &SEED_AN_OPEN_AND_A_FAILED_GRAB).await;

        run(&pool).await.expect("0132 applies");
        let third_value = sqlx::query("UPDATE grab_history SET picked_by_hand = 2")
            .execute(pool.write())
            .await;
        let an_episode_of_no_pick = sqlx::query("UPDATE grab_history SET picked_episode_id = 1")
            .execute(pool.write())
            .await;

        assert_eq!(
            (vec![(1, 0), (2, 0)], true, true),
            (
                picked_by_hand(&pool).await,
                third_value.is_err(),
                an_episode_of_no_pick.is_err_and(|err| err.to_string().contains("CHECK")),
            ),
            "a grab stored before the upgrade, one still downloading included, keeps the rule it \
             was grabbed under; the mark takes only a yes or a no, and only a pick names an episode",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn s2_0132_soft_rollback_keeps_every_grab_and_drops_who_picked_it() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, PRE_PICKED_BY_HAND_VERSION).await;
        let pre_pick_schema = schema_objects(&pool).await;
        seed(&pool, &SEED_AN_OPEN_AND_A_FAILED_GRAB).await;
        run(&pool).await.expect("0132 applies");
        sqlx::query("UPDATE grab_history SET picked_by_hand = 1 WHERE id = 1")
            .execute(pool.write())
            .await
            .expect("the operator picked the open grab");

        run_soft_rollback(&pool, &soft_rollback_through(132)).await;
        let rolled_back = (applied_versions(&pool).await, schema_objects(&pool).await);
        run(&pool).await.expect("0132 applies again");

        assert_eq!(
            (
                (
                    (1..=PRE_PICKED_BY_HAND_VERSION).collect::<Vec<_>>(),
                    pre_pick_schema,
                ),
                vec![(1, 0), (2, 0)],
            ),
            (rolled_back, picked_by_hand(&pool).await),
            "the rollback leaves versions 1 to 131, the 0131 schema and both grabs, and after a \
             redeploy neither reads as picked",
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

    fn request_monitoring_version() -> i64 {
        MIGRATOR
            .iter()
            .find(|migration| migration.description == "request approval monitoring")
            .expect("the migration of what an approval changed")
            .version
    }

    // Two approved requests whose titles are as old as their decisions, a movie
    // and a series, and two whose titles were there before.
    async fn approved_requests_pool(dir: &TempDir) -> Pool {
        let pool = whole_series_request_pool(dir).await;
        apply_through_version(&pool, request_monitoring_version() - 1).await;
        seed(
            &pool,
            &[
                "UPDATE requests SET decided_at = 100",
                "UPDATE activity_event SET at = 102",
                "UPDATE series SET added_at = 100 WHERE tvdb_id = 81189",
                "UPDATE series SET monitors_new_seasons = 1",
                "UPDATE seasons SET monitored = 1
                  WHERE series_id = (SELECT id FROM series WHERE tvdb_id = 318970)",
                "INSERT INTO movies
                     (tmdb_id, title, genres, monitored, quality_profile_id, root_folder_id, added_at)
                 SELECT ids.tmdb_id, 'A movie', '[]', 1, series.quality_profile_id,
                        series.root_folder_id, ids.added_at
                   FROM series, (SELECT 550 AS tmdb_id, 100 AS added_at UNION ALL SELECT 551, 1) ids
                  WHERE series.tvdb_id = 81189",
                "INSERT INTO requests
                     (request_user_id, target_kind, target_tmdb_id, status, created_at,
                      decided_at, target_title)
                 SELECT request_user_id, 'movie', ids.tmdb_id, 'approved', 1, 100, 'title'
                   FROM requests, (SELECT 550 AS tmdb_id UNION ALL SELECT 551) ids
                  WHERE requests.target_tvdb_id = 81189",
            ],
        )
        .await;
        pool
    }

    type ApprovalRow = (i64, bool, bool, i64, i64, i64);

    // Per request: its external id, whether it added its title and turned New
    // seasons on, and how many movies, seasons and episodes it switched on.
    async fn approvals(pool: &Pool) -> Vec<ApprovalRow> {
        sqlx::query_as(
            "SELECT coalesce(target_tmdb_id, target_tvdb_id) AS target,
                    coalesce(added_movie_id, added_series_id) IS NOT NULL,
                    turned_on_new_seasons,
                    count(movie_id), count(season_id), count(episode_id)
               FROM requests
               LEFT JOIN request_monitoring
                 ON request_id = requests.id
              GROUP BY requests.id ORDER BY target",
        )
        .fetch_all(pool.read())
        .await
        .expect("the approvals read")
    }

    // Each request's id, requester, external id, status and decision time.
    async fn stored_requests(pool: &Pool) -> Vec<(i64, i64, i64, String, Option<i64>)> {
        sqlx::query_as(
            "SELECT id, request_user_id, coalesce(target_tmdb_id, target_tvdb_id), status,
                    decided_at
               FROM requests ORDER BY id",
        )
        .fetch_all(pool.read())
        .await
        .expect("the requests read")
    }

    const APPROVALS_AT_THE_UPGRADE: [ApprovalRow; 5] = [
        (550, true, false, 1, 0, 0),
        (551, false, false, 0, 0, 0),
        (81189, true, true, 0, 1, 1),
        (305_288, false, false, 0, 0, 0),
        (318_970, false, false, 0, 0, 0),
    ];

    #[tokio::test]
    async fn an_approved_request_starts_with_the_title_it_added_and_what_it_switched_on() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = approved_requests_pool(&dir).await;
        let (before, _events) = season_monitoring(&pool).await;

        run(&pool).await.expect("the migration applies");

        let (after, _events) = season_monitoring(&pool).await;
        assert_eq!(
            (APPROVALS_AT_THE_UPGRADE.to_vec(), before),
            (approvals(&pool).await, after),
            "a title older than the decision was there before, a season monitored before the \
             decision is not the request's, and no flag changes",
        );
        pool.close().await;
    }

    // Off and on again long after the decision: a movie and a season that arrived
    // monitored, and one the approval had switched on.
    #[tokio::test]
    async fn what_the_operator_switched_on_before_the_upgrade_is_no_approvals() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = approved_requests_pool(&dir).await;
        seed(
            &pool,
            &[
                "UPDATE movies SET monitored = 0 WHERE tmdb_id = 550",
                "UPDATE movies SET monitored = 1 WHERE tmdb_id = 550",
                "UPDATE seasons SET monitored = 0
                  WHERE series_id = (SELECT id FROM series WHERE tvdb_id = 81189)",
                "UPDATE seasons SET monitored = 1 WHERE number <> 0
                    AND series_id = (SELECT id FROM series WHERE tvdb_id = 81189)",
            ],
        )
        .await;
        run(&pool).await.expect("the migration applies");
        let recorded = approvals(&pool).await;

        for request in sqlx::query_as::<_, (i64, i64)>(
            "SELECT id, request_user_id FROM requests WHERE target_tmdb_id = 550 OR target_tvdb_id = 81189",
        )
        .fetch_all(pool.read())
        .await
        .expect("the requests")
        {
            RequestRepo::new(&pool)
                .take_back(request.0, request.1)
                .await
                .expect("the request is taken back");
        }

        let kept: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM movies WHERE tmdb_id = 550 AND monitored = 1),
                    (SELECT count(*) FROM seasons JOIN series ON series.id = seasons.series_id
                      WHERE series.tvdb_id = 81189 AND seasons.monitored = 1)",
        )
        .fetch_one(pool.read())
        .await
        .expect("the flags");
        assert_eq!(
            ((550, true, false, 0, 0, 0), (1, 2)),
            (recorded[0], kept),
            "taking the request back leaves what the operator switched on",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn a_request_for_chosen_seasons_that_added_its_series_takes_it_back_out() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = approved_requests_pool(&dir).await;
        seed(
            &pool,
            &[
                "UPDATE requests SET season_partial = '[2]' WHERE target_tvdb_id = 81189",
                "UPDATE seasons SET monitored = 0 WHERE number = 1
                    AND series_id = (SELECT id FROM series WHERE tvdb_id = 81189)",
                "UPDATE episodes SET monitored = 0
                  WHERE season_id = (SELECT seasons.id FROM seasons
                                       JOIN series ON series.id = seasons.series_id
                                      WHERE series.tvdb_id = 81189 AND seasons.number = 1)",
            ],
        )
        .await;

        run(&pool).await.expect("the migration applies");
        let recorded = approvals(&pool).await[2];
        let (id, requester): (i64, i64) =
            sqlx::query_as("SELECT id, request_user_id FROM requests WHERE target_tvdb_id = 81189")
                .fetch_one(pool.read())
                .await
                .expect("the request");
        RequestRepo::new(&pool)
            .take_back(id, requester)
            .await
            .expect("the request is taken back");

        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM series WHERE tvdb_id = 81189")
            .fetch_one(pool.read())
            .await
            .expect("the series count");
        assert_eq!(
            ((81189, true, true, 0, 1, 1), 0),
            (recorded, left),
            "New seasons is the approval's too, so nothing keeps the series in the library",
        );
        pool.close().await;
    }

    // Season 1 was on beside the one asked for, or season 2 itself was switched
    // on again after the approval.
    #[tokio::test]
    async fn a_season_somebody_else_monitors_keeps_new_seasons_from_a_request_for_chosen_ones() {
        for theirs in [
            vec![],
            vec![
                "UPDATE seasons SET monitored = 0
                  WHERE series_id = (SELECT id FROM series WHERE tvdb_id = 81189)",
                "UPDATE seasons SET monitored = 1 WHERE number = 2
                    AND series_id = (SELECT id FROM series WHERE tvdb_id = 81189)",
            ],
        ] {
            let dir = TempDir::new().expect("a temp dir is created");
            let pool = approved_requests_pool(&dir).await;
            seed(
                &pool,
                &["UPDATE requests SET season_partial = '[2]' WHERE target_tvdb_id = 81189"],
            )
            .await;
            seed(&pool, &theirs).await;

            run(&pool).await.expect("the migration applies");
            let turned_on = approvals(&pool).await[2].2;
            let (id, requester): (i64, i64) = sqlx::query_as(
                "SELECT id, request_user_id FROM requests WHERE target_tvdb_id = 81189",
            )
            .fetch_one(pool.read())
            .await
            .expect("the request");
            RequestRepo::new(&pool)
                .take_back(id, requester)
                .await
                .expect("the request is taken back");

            let follows: Option<bool> =
                sqlx::query_scalar("SELECT monitors_new_seasons FROM series WHERE tvdb_id = 81189")
                    .fetch_optional(pool.read())
                    .await
                    .expect("the switch reads");
            assert_eq!(
                (false, Some(true)),
                (turned_on, follows),
                "the switch is not the request's to take along: {theirs:?}",
            );
            pool.close().await;
        }
    }

    #[tokio::test]
    async fn every_request_keeps_its_id_and_no_later_one_is_given_the_id_of_another() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = approved_requests_pool(&dir).await;
        let kept = "SELECT id, coalesce(target_tmdb_id, target_tvdb_id) FROM requests ORDER BY id";
        let before: Vec<(i64, i64)> = sqlx::query_as(kept)
            .fetch_all(pool.read())
            .await
            .expect("the requests");
        let newest = before.last().expect("a request").0;

        run(&pool).await.expect("the migration applies");
        let after: Vec<(i64, i64)> = sqlx::query_as(kept)
            .fetch_all(pool.read())
            .await
            .expect("the requests");
        sqlx::query("DELETE FROM requests WHERE id = ?1")
            .bind(newest)
            .execute(pool.write())
            .await
            .expect("the newest request goes");
        let next: i64 = sqlx::query_scalar(
            "INSERT INTO requests (request_user_id, target_kind, target_tmdb_id, status, created_at)
             SELECT id, 'movie', 552, 'pending', 1 FROM users LIMIT 1 RETURNING id",
        )
        .fetch_one(pool.write())
        .await
        .expect("a new request");

        assert_eq!((before, newest + 1), (after, next));
        pool.close().await;
    }

    #[tokio::test]
    async fn the_soft_rollback_of_what_an_approval_changed_keeps_every_request() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = approved_requests_pool(&dir).await;
        let before = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            season_monitoring(&pool).await.0,
            stored_requests(&pool).await,
        );
        run(&pool).await.expect("the migration applies");

        let version = u32::try_from(request_monitoring_version()).expect("a small version");
        run_soft_rollback(&pool, &soft_rollback_through(version)).await;
        let rolled_back = (
            applied_versions(&pool).await,
            schema_objects(&pool).await,
            season_monitoring(&pool).await.0,
            stored_requests(&pool).await,
        );
        run(&pool).await.expect("the migration applies again");

        assert_eq!(
            (before, APPROVALS_AT_THE_UPGRADE.to_vec()),
            (rolled_back, approvals(&pool).await),
            "the rollback leaves the versions, the schema, every flag and every request under its \
             id as they were, and a redeploy reads the same approvals again",
        );
        pool.close().await;
    }

    fn unread_since_version() -> i64 {
        MIGRATOR
            .iter()
            .find(|migration| migration.description == "download client unread since")
            .expect("the migration ships")
            .version
    }

    const SEED_CLIENTS_OF_EVERY_VERDICT: [&str; 1] = [
        "INSERT INTO download_clients
             (id, name, kind, url, auth_kind, enabled, created_at, last_health_check_at, health,
              last_error)
         VALUES
             (1, 'private', 'qbittorrent', 'http://192.168.1.10:8080', 'subnet', 1, 1, 9,
              'unhealthy', 'download-client url host must not be a loopback or private address unless Allow local-network addresses is turned on in Settings → Network'),
             (2, 'private once', 'qbittorrent', 'http://192.168.1.10:8080', 'subnet', 0, 1, 9,
              'unhealthy', 'download-client url host must not be a loopback or private address unless Allow local-network addresses is turned on in Settings → Network & security'),
             (3, 'refused', 'qbittorrent', 'https://a.example', 'subnet', 1, 1, 9, 'unhealthy',
              'download client unreachable: connection refused'),
             (4, 'role', 'soulseek', 'https://b.example', 'api_key', 1, 1, 9, 'unhealthy',
              'slskd refused to reconnect to the Soulseek network'),
             (5, 'healthy', 'sabnzbd', 'https://c.example', 'api_key', 1, 1, 9, 'healthy', NULL),
             (6, 'new', 'nzbget', 'https://d.example', 'password', 1, 1, NULL, NULL, NULL)",
    ];

    async fn verdicts(pool: &Pool) -> Vec<(i64, Option<String>, Option<String>)> {
        sqlx::query_as("SELECT id, health, last_error FROM download_clients ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the clients read")
    }

    #[tokio::test]
    async fn unread_since_starts_empty_and_only_a_refused_address_loses_its_verdict() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        apply_through_version(&pool, unread_since_version() - 1).await;
        seed(&pool, &SEED_CLIENTS_OF_EVERY_VERDICT).await;
        let before = verdicts(&pool).await;

        run(&pool).await.expect("the migration applies");

        let since: Vec<Option<i64>> =
            sqlx::query_scalar("SELECT unread_since FROM download_clients")
                .fetch_all(pool.read())
                .await
                .expect("the starts read");
        let expected: Vec<_> = before
            .into_iter()
            .map(|(id, health, error)| match id {
                1 | 2 => (id, None, None),
                _ => (id, health, error),
            })
            .collect();
        assert_eq!(
            (vec![None; 6], expected),
            (since, verdicts(&pool).await),
            "a client refused for its address is judged anew, in either wording; every verdict \
             a Test or slskd's own refusal gave stays",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn the_unread_since_rollback_clears_what_only_a_test_would_clear_there() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = Pool::open(dir.path().join("c.db"))
            .await
            .expect("the database opens");
        let version = unread_since_version();
        apply_through_version(&pool, version - 1).await;
        let earlier_schema = schema_objects(&pool).await;
        seed(&pool, &SEED_CLIENTS_OF_EVERY_VERDICT).await;
        run(&pool).await.expect("the migration applies");
        sqlx::query(
            "UPDATE download_clients
                SET health = 'unhealthy', last_error = 'timed out', unread_since = 100
              WHERE id = 5",
        )
        .execute(pool.write())
        .await
        .expect("a client stops answering");
        let before = verdicts(&pool).await;

        let oldest = u32::try_from(version).expect("a version is small");
        run_soft_rollback(&pool, &soft_rollback_through(oldest)).await;
        let rolled_back = (applied_versions(&pool).await, schema_objects(&pool).await);
        let kept = verdicts(&pool).await;
        run(&pool).await.expect("the migration applies again");

        let expected: Vec<_> = before
            .into_iter()
            .map(|(id, health, error)| match id {
                5 => (id, None, None),
                _ => (id, health, error),
            })
            .collect();
        assert_eq!(
            (
                ((1..version).collect::<Vec<_>>(), earlier_schema),
                expected,
                shipped_versions(),
            ),
            (rolled_back, kept, applied_versions(&pool).await),
            "the rollback leaves the schema before it and every other verdict, and a redeploy \
             applies the migration again",
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn the_newest_outcome_index_comes_and_goes_and_every_outcome_stays() {
        let dir = TempDir::new().expect("a temp dir is created");
        let pool = outcome_causes_pool(&dir).await;
        let version = MIGRATOR
            .iter()
            .find(|migration| migration.description == "newest outcome index")
            .expect("the migration ships")
            .version;
        apply_through_version(&pool, version - 1).await;
        let earlier = (applied_versions(&pool).await, schema_objects(&pool).await);
        let outcomes = search_outcome_rows(&pool).await;

        run(&pool).await.expect("the migration applies");
        let migrated = (
            schema_objects(&pool).await,
            search_outcome_rows(&pool).await,
        );
        let oldest = u32::try_from(version).expect("a version is small");
        run_soft_rollback(&pool, &soft_rollback_through(oldest)).await;
        let rolled_back = (applied_versions(&pool).await, schema_objects(&pool).await);
        let kept = search_outcome_rows(&pool).await;
        run(&pool).await.expect("the migration applies again");

        let index = (
            "index".to_owned(),
            "idx_indexer_search_outcome_newest".to_owned(),
        );
        assert_eq!(
            (
                vec![index],
                outcomes.clone(),
                earlier.clone(),
                outcomes,
                true
            ),
            (
                migrated
                    .0
                    .iter()
                    .filter(|object| !earlier.1.contains(object))
                    .map(|(kind, name, _sql)| (kind.clone(), name.clone()))
                    .collect(),
                migrated.1,
                rolled_back,
                kept,
                schema_objects(&pool).await == migrated.0,
            ),
            "the migration adds one index and changes no outcome, the rollback takes that index \
             back alone, and a redeploy builds it again",
        );
        pool.close().await;
    }
}
