//! A fully migrated database for tests, built once per test process and
//! copied for each test that asks for one, the rows tests seed in it, and the
//! instants they date them with.

// allow-reason: a fixture that cannot be set up fails the test that asked for it.
#![allow(clippy::expect_used)]

use std::path::Path;
use std::sync::OnceLock;

use jiff::Timestamp;
use tempfile::TempDir;

use cider_core::{GrabTargetKind, IndexerCategory};

use crate::config::DB_FILE_NAME;
use crate::pool::Pool;
use crate::repo::GrabTarget;
use crate::storage::Storage;

pub use self::rows::{
    Placement, episode_file, metadata_of, movie_file, new_artist, new_grab, new_movie, new_series,
    quality_profile, seed_quality_profile, seed_root_folder, track_file,
};
#[cfg(feature = "crypto")]
pub use self::rows::{new_download_client, new_indexer};

// Public as a module: its items are named by their path (`grab_rows::seed`,
// `grab_rows::after_delete`), which a flat re-export would lose.
pub mod grab_rows;
mod rows;

static TEMPLATE: OnceLock<Vec<u8>> = OnceLock::new();

/// A test's own fully migrated database. `dir` holds the database file `storage`
/// has open, so it must live as long as `storage`.
pub struct TestStorage {
    pub storage: Storage,
    pub dir: TempDir,
}

/// A fresh, fully migrated database of the calling test's own.
pub async fn storage() -> TestStorage {
    let dir = TempDir::new().expect("a temporary directory is creatable");
    let path = dir.path().join(DB_FILE_NAME);
    seed_at(&path);
    let storage = Storage::open(&path)
        .await
        .expect("the seeded database opens");
    TestStorage { storage, dir }
}

/// Write a fully migrated database file at `path`, replacing any file there.
pub fn seed_at(path: &Path) {
    std::fs::write(path, template()).expect("the seeded database file is writable");
}

/// The instant `secs` seconds after the Unix epoch.
pub fn at(secs: i64) -> Timestamp {
    Timestamp::from_second(secs).expect("the seconds are within a timestamp's range")
}

/// Add the movie, series or album `target` names unless a row holds its id.
///
/// A seeded title is unmonitored, with a root folder of its own, and an album
/// an artist of its own.
pub async fn seed_title(storage: &Storage, target: GrabTarget) {
    let held = match target.kind {
        GrabTargetKind::Movie => "SELECT EXISTS (SELECT 1 FROM movies WHERE id = ?1)",
        GrabTargetKind::Series => "SELECT EXISTS (SELECT 1 FROM series WHERE id = ?1)",
        GrabTargetKind::Album => "SELECT EXISTS (SELECT 1 FROM albums WHERE id = ?1)",
    };
    let held: bool = sqlx::query_scalar(held)
        .bind(target.id)
        .fetch_one(storage.pool().write())
        .await
        .expect("the title is looked up");
    if !held {
        insert_title(storage.pool().write(), target).await;
    }
}

/// Record download `external_id` of client `download_client`, which grab
/// `grab_id` brought, as held since `held_at`.
pub async fn hold_download(
    storage: &Storage,
    download_client: i64,
    external_id: &str,
    grab_id: i64,
    held_at: i64,
) {
    sqlx::query(
        "INSERT INTO download_hold (download_client, external_id, grab_id, held_at)
         VALUES (?1, ?2, ?3, ?4)",
    )
    .bind(download_client)
    .bind(external_id)
    .bind(grab_id)
    .bind(held_at)
    .execute(storage.pool().write())
    .await
    .expect("the hold is seeded");
}

/// Store `raw` as the cleanup policy's `watch_accounts` text, unchecked.
pub async fn store_raw_watch_accounts(storage: &Storage, raw: &str) {
    sqlx::query("UPDATE cleanup_settings SET watch_accounts = ?1 WHERE id = 1")
        .bind(raw)
        .execute(storage.pool().write())
        .await
        .expect("the raw watch accounts are stored");
}

/// Store `raw` as indexer `id`'s `categories` text, unchecked.
pub async fn store_raw_indexer_categories(storage: &Storage, id: i64, raw: &str) {
    sqlx::query("UPDATE indexers SET categories = ?1 WHERE id = ?2")
        .bind(raw)
        .bind(id)
        .execute(storage.pool().write())
        .await
        .expect("the raw indexer categories are stored");
}

/// Leave every library-scan review row as if no automatic judgement had seen
/// it.
pub async fn forget_scan_judgements(storage: &Storage) {
    sqlx::query("UPDATE scan_review_item SET auto_judged_at = NULL")
        .execute(storage.pool().write())
        .await
        .expect("the review rows' judgements are forgotten");
}

/// Re-open every skipped music review row as the upgrade's migration does.
pub async fn reopen_skipped_music_reviews(storage: &Storage) {
    sqlx::raw_sql(include_str!(
        "../migrations/0118_reopen_skipped_music_reviews.sql"
    ))
    .execute(storage.pool().write())
    .await
    .expect("the skipped music review rows are re-opened");
}

/// An indexer's categories naming the Newznab `codes`, in order.
pub fn categories(codes: &[u16]) -> Vec<IndexerCategory> {
    codes.iter().copied().map(IndexerCategory::from).collect()
}

async fn insert_title(pool: &sqlx::SqlitePool, target: GrabTarget) {
    let (kind, media_type) = match target.kind {
        GrabTargetKind::Movie => ("movie", "movies"),
        GrabTargetKind::Series => ("series", "tv"),
        GrabTargetKind::Album => ("album", "music"),
    };
    let root: i64 = sqlx::query_scalar(
        "INSERT INTO root_folders (path, media_type, created_at)
         VALUES ('/seeded-titles/' || ?1 || '-' || ?2, ?3, 1) RETURNING id",
    )
    .bind(kind)
    .bind(target.id)
    .bind(media_type)
    .fetch_one(pool)
    .await
    .expect("the title's root folder is seeded");
    let title = format!("Seeded {kind} {}", target.id);
    // Far past any fixture's own, so a seeded provider id never collides.
    let provider_id = target.id.strict_add(900_000_000);
    let seeded = match target.kind {
        GrabTargetKind::Movie => {
            sqlx::query(
                "INSERT INTO movies
                 (id, tmdb_id, title, genres, monitored, root_folder_id, quality_profile_id,
                  added_at)
             VALUES (?1, ?2, ?3, '[]', 0, ?4, 1, 1)",
            )
            .bind(target.id)
            .bind(provider_id)
            .bind(title)
            .bind(root)
            .execute(pool)
            .await
        }
        GrabTargetKind::Series => {
            sqlx::query(
                "INSERT INTO series
                 (id, tvdb_id, title, status, quality_profile_id, root_folder_id, added_at)
             VALUES (?1, ?2, ?3, 'ended', 2, ?4, 1)",
            )
            .bind(target.id)
            .bind(provider_id)
            .bind(title)
            .bind(root)
            .execute(pool)
            .await
        }
        GrabTargetKind::Album => {
            let artist: i64 = sqlx::query_scalar(
                "INSERT INTO artists
                     (name, sort_name, metadata_profile_id, quality_profile_id, root_folder_id,
                      added_at)
                 VALUES (?1, ?1, 1, 3, ?2, 1) RETURNING id",
            )
            .bind(&title)
            .bind(root)
            .fetch_one(pool)
            .await
            .expect("the album's artist is seeded");
            sqlx::query(
                "INSERT INTO albums (id, artist_id, title, release_type, monitored)
                 VALUES (?1, ?2, ?3, 'Album', 0)",
            )
            .bind(target.id)
            .bind(artist)
            .bind(title)
            .execute(pool)
            .await
        }
    };
    seeded.expect("the title is seeded");
}

fn template() -> &'static [u8] {
    TEMPLATE.get_or_init(|| {
        // Built on a thread and runtime of its own, so no pool or connection
        // outlives the build or is tied to the runtime of the test that asked first.
        std::thread::spawn(migrated_bytes)
            .join()
            .expect("the template database builds")
    })
}

fn migrated_bytes() -> Vec<u8> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the template runtime starts");
    runtime.block_on(async {
        let dir = TempDir::new().expect("a temporary directory is creatable");
        let pool = Pool::open(dir.path().join("migrating.db"))
            .await
            .expect("the template database opens");
        crate::migrate::run(&pool)
            .await
            .expect("every migration applies to an empty database");
        let copy = dir.path().join(DB_FILE_NAME);
        // One standalone file: a WAL database's committed pages may still sit in
        // its -wal file, which a plain file copy would miss.
        sqlx::query("VACUUM INTO ?1")
            .bind(copy.to_str().expect("the temporary path is UTF-8"))
            .execute(pool.write())
            .await
            .expect("the migrated database copies");
        pool.close().await;
        std::fs::read(&copy).expect("the copied database reads back")
    })
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_core::Role;
    use tempfile::TempDir;

    use super::{TestStorage, seed_at, storage};
    use crate::config::DB_FILE_NAME;
    use crate::migrate::MIGRATOR;
    use crate::pool::Pool;
    use crate::storage::Storage;

    #[derive(Debug, PartialEq, Eq)]
    struct Pragmas {
        auto_vacuum: i64,
        journal_mode: String,
        foreign_keys: i64,
    }

    #[tokio::test]
    async fn a_copy_has_every_migration_applied_and_opening_it_applies_none() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join(DB_FILE_NAME);
        seed_at(&path);
        let pool = Pool::open(&path).await.expect("open the copy unmigrated");
        let seeded = applied_migrations(&pool).await;
        pool.close().await;

        let storage = Storage::open(&path).await.expect("open the copy");
        let opened = applied_migrations(storage.pool()).await;

        let every: Vec<i64> = MIGRATOR.iter().map(|m| m.version).collect();
        let seeded_versions: Vec<i64> = seeded.iter().map(|(version, _)| *version).collect();
        assert_eq!(every, seeded_versions, "the copy carries every migration");
        assert_eq!(seeded, opened, "opening the copy applies no migration");
    }

    #[tokio::test]
    async fn two_copies_are_independent() {
        let TestStorage {
            storage: first,
            dir: _first_dir,
        } = storage().await;
        let TestStorage {
            storage: second,
            dir: _second_dir,
        } = storage().await;

        first
            .users()
            .create("only-in-first", "h", Role::User, 1)
            .await
            .expect("create a user in the first copy");

        assert!(
            first
                .users()
                .by_username("only-in-first")
                .await
                .expect("look up in the first copy")
                .is_some(),
            "the first copy holds its own write",
        );
        assert!(
            second
                .users()
                .by_username("only-in-first")
                .await
                .expect("look up in the second copy")
                .is_none(),
            "a write to one copy never reaches another",
        );
    }

    #[tokio::test]
    async fn a_copy_matches_a_fresh_open_in_pragmas_and_schema() {
        let fresh_dir = TempDir::new().expect("tempdir");
        let fresh = Storage::open(&fresh_dir.path().join(DB_FILE_NAME))
            .await
            .expect("open a fresh database");
        let TestStorage {
            storage: copy,
            dir: _dir,
        } = storage().await;

        let fresh_pragmas = pragmas(&fresh).await;
        assert_eq!(
            Pragmas {
                auto_vacuum: 2,
                journal_mode: "wal".to_owned(),
                foreign_keys: 1,
            },
            fresh_pragmas,
            "a fresh open is incremental auto-vacuum, WAL, foreign keys on",
        );
        assert_eq!(fresh_pragmas, pragmas(&copy).await, "the copy's PRAGMAs");
        assert_eq!(
            schema(&fresh).await,
            schema(&copy).await,
            "the copy's schema"
        );
    }

    async fn applied_migrations(pool: &Pool) -> Vec<(i64, String)> {
        sqlx::query_as(
            "SELECT version, CAST(installed_on AS TEXT) FROM _sqlx_migrations \
             WHERE success ORDER BY version",
        )
        .fetch_all(pool.read())
        .await
        .expect("the applied migrations read")
    }

    async fn pragmas(storage: &Storage) -> Pragmas {
        let pool = storage.pool().read();
        let auto_vacuum = sqlx::query_scalar("PRAGMA auto_vacuum")
            .fetch_one(pool)
            .await
            .expect("auto_vacuum reads");
        let journal_mode = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(pool)
            .await
            .expect("journal_mode reads");
        let foreign_keys = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(pool)
            .await
            .expect("foreign_keys reads");
        Pragmas {
            auto_vacuum,
            journal_mode,
            foreign_keys,
        }
    }

    async fn schema(storage: &Storage) -> Vec<(String, String, Option<String>)> {
        sqlx::query_as("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")
            .fetch_all(storage.pool().read())
            .await
            .expect("the schema reads")
    }
}
