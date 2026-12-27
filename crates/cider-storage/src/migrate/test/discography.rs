use sqlx::Row as _;
use tempfile::TempDir;

use crate::pool::Pool;

use super::super::run;
use super::{
    applied_versions, apply_through_version, review_states, run_soft_rollback, schema_objects,
    seed, seed_album, seed_artist, soft_rollback_through,
};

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
async fn s2_0117_keeps_every_deleted_release_group_as_a_delete_and_forgets_a_deleted_survivor() {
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
    let second_default = sqlx::query("UPDATE metadata_profiles SET is_default = 1 WHERE id = 1")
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

const ALBUM_GENRES_VERSION: u32 = 141;

// Votes, genres and their source of each album, by id.
async fn album_genres(pool: &Pool) -> Vec<(i64, Option<String>, Option<String>, Option<String>)> {
    sqlx::query_as("SELECT id, genre_votes, genres, genres_source FROM albums ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the albums read")
}

#[tokio::test]
async fn an_album_s_genres_come_empty_and_go_leaving_every_album() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, i64::from(ALBUM_GENRES_VERSION) - 1).await;
    seed(&pool, &SEED_TWO_ARTISTS_AND_THEIR_ALBUMS).await;
    let earlier = (applied_versions(&pool).await, schema_objects(&pool).await);

    run(&pool).await.expect("0141 applies");
    let at_first = album_genres(&pool).await;
    let mut taken = Vec::new();
    for source in ["musicbrainz", "songs", "artist", "discogs"] {
        taken.push(
            sqlx::query("UPDATE albums SET genres = '[\"house\"]', genres_source = ?1")
                .bind(source)
                .execute(pool.write())
                .await
                .is_ok(),
        );
    }
    run_soft_rollback(&pool, &soft_rollback_through(ALBUM_GENRES_VERSION)).await;

    assert_eq!(
        (
            vec![(10, None, None, None), (11, None, None, None)],
            vec![true, true, true, false],
            earlier,
            vec![(10, 1), (11, 0)],
        ),
        (
            at_first,
            taken,
            (applied_versions(&pool).await, schema_objects(&pool).await),
            album_flags(&pool).await,
        ),
        "every album starts with neither votes nor a pick, only a known source is taken, and \
             the rollback drops the columns alone",
    );
    pool.close().await;
}
