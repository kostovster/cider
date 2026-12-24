use tempfile::TempDir;

use crate::pool::Pool;

use super::super::run;
use super::{
    PRE_MUSIC_LAST_RESORT_VERSION, applied_versions, apply_through_version, migrated_pool,
    run_soft_rollback, schema_objects, soft_rollback_through,
};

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
