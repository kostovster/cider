use sqlx::Row as _;
use tempfile::TempDir;

use crate::pool::Pool;

use super::super::{MIGRATOR, run};
use super::migrated_pool;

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
        "library_settings",
        "subtitle_settings",
        "subtitle_work",
    ] {
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1")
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
        "library_settings",
        "subtitle_settings",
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
    let tv =
        sqlx::query("SELECT name, upgrade_allowed FROM quality_profiles WHERE media_type = 'tv'")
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
