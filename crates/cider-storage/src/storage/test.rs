#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

#[cfg(feature = "crypto")]
use cider_common::crypto::CryptoError;
use cider_core::Role;
use tempfile::TempDir;

#[cfg(feature = "crypto")]
use crate::error::StorageError;
#[cfg(feature = "crypto")]
use crate::repo::MetadataSettingsUpdate;
use crate::repo::NewSession;
use crate::test_util::{self, TestStorage, storage};

use super::Storage;

#[tokio::test]
async fn two_queue_snapshots_taken_together_both_proceed() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let first = storage.try_settled_grabs();
    let second = storage.try_settled_grabs();

    assert_eq!(
        (true, true),
        (first.is_some(), second.is_some()),
        "with no grab registering, one import loop's snapshot never defers another's",
    );
}

#[tokio::test]
async fn an_item_one_grab_claims_is_refused_to_another_until_it_ends() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let first = storage.claim_grab("tv", &[1, 2]);
    let overlapping = storage.claim_grab("tv", &[2, 3]).is_some();
    let disjoint = storage.claim_grab("tv", &[3]).is_some();
    let other_kind = storage.claim_grab("movie", &[1]).is_some();
    drop(first);
    let after = storage.claim_grab("tv", &[2, 3]).is_some();

    assert_eq!(
        (false, true, true, true),
        (overlapping, disjoint, other_kind, after),
        "a claim refuses only the same kind's items another claim holds, until it drops",
    );
}

#[tokio::test]
async fn a_claim_waits_for_a_grab_of_its_items_and_for_every_push_to_be_recorded() {
    let TestStorage { storage, dir: _dir } = storage().await;
    tokio::time::pause();
    let grabbing = storage.claim_grab("tv", &[1, 2]);
    let registering = storage.grab_registration();
    let mut waiting = std::pin::pin!(storage.claim_when_no_grab_runs("tv", &[2, 3]));
    let mut still = async || {
        tokio::time::timeout(Duration::from_secs(1), waiting.as_mut())
            .await
            .is_err()
    };

    let while_grabbing = still().await;
    drop(grabbing);
    let while_registering = still().await;
    drop(registering);
    let claim = waiting.await;
    let refused = storage.claim_grab("tv", &[3]).is_none();
    drop(claim);

    assert_eq!(
        (true, true, true, true),
        (
            while_grabbing,
            while_registering,
            refused,
            storage.claim_grab("tv", &[3]).is_some(),
        ),
    );
}

#[tokio::test]
async fn a_queue_snapshot_defers_while_a_grab_is_registering() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let registering = storage.grab_registration();
    let during = storage.try_settled_grabs().is_some();
    drop(registering);
    let after = storage.try_settled_grabs().is_some();

    assert_eq!(
        (false, true),
        (during, after),
        "a snapshot defers only while a grab is between its push and its row",
    );
}

#[tokio::test]
async fn a_grab_registering_during_a_queue_read_voids_that_read() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let snapshot = storage.try_settled_grabs().expect("no grab is registering");

    let registering = storage.grab_registration();
    drop(registering);

    assert_eq!(
        None,
        snapshot.confirm(()),
        "a grab that registers while the queue is read voids that read",
    );
}

#[tokio::test]
async fn a_registration_that_ended_before_the_snapshot_leaves_it_valid() {
    let TestStorage { storage, dir: _dir } = storage().await;
    drop(storage.grab_registration());

    let snapshot = storage.try_settled_grabs().expect("no grab is registering");

    assert_eq!(
        Some(()),
        snapshot.confirm(()),
        "a grab whose row was written before the read began does not void it",
    );
}

#[tokio::test]
async fn open_runs_migrations_and_pings() {
    let dir = TempDir::new().expect("tempdir");
    let storage = Storage::open(&dir.path().join("cider.db"))
        .await
        .expect("open");
    storage.ping().await.expect("ping");
    // Tables exist if a create succeeds.
    storage
        .users()
        .create("probe", "h", Role::User, 1)
        .await
        .expect("create after migrate");
    storage.close().await;
}

#[tokio::test]
async fn a_copy_holds_what_was_committed_while_a_writer_holds_its_lock() {
    let TestStorage { storage, dir } = storage().await;
    storage
        .users()
        .create("kept", "h", Role::User, 1)
        .await
        .expect("create");
    let mut writing = storage.pool().begin_immediate().await.expect("the lock");
    sqlx::query("DELETE FROM users")
        .execute(&mut *writing)
        .await
        .expect("a write not yet committed");
    let folder = TempDir::new().expect("tempdir");

    let copy = Storage::open_copy(&dir.path().join("cider.db"), folder.path())
        .await
        .expect("the copy opens beside the writer");
    let copied = usernames(&copy).await;
    copy.users()
        .create("in the copy", "h", Role::User, 2)
        .await
        .expect("the copy is a database of its own");
    copy.close().await;
    writing.rollback().await.expect("release the lock");

    assert_eq!(
        (vec!["kept".to_owned()], vec!["kept".to_owned()]),
        (copied, usernames(&storage).await),
        "the copy holds the committed row, and a write to it reaches the original's rows \
             in no way",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_copy_of_a_symlinked_database_in_use_holds_what_was_committed() {
    let dir = TempDir::new().expect("tempdir");
    let (real, data) = (dir.path().join("real"), dir.path().join("data"));
    for folder in [&real, &data] {
        std::fs::create_dir(folder).expect("mkdir");
    }
    let path = data.join("cider.db");
    test_util::seed_at(&real.join("cider.db"));
    std::os::unix::fs::symlink(real.join("cider.db"), &path).expect("the link");
    let storage = Storage::open(&path).await.expect("open through the link");
    storage
        .users()
        .create("kept", "h", Role::User, 1)
        .await
        .expect("create");
    let folder = TempDir::new().expect("tempdir");

    let copy = Storage::open_copy(&path, folder.path())
        .await
        .expect("the copy opens, its key read beside the link");
    let copied = usernames(&copy).await;
    copy.close().await;
    storage.close().await;

    assert_eq!(
        vec!["kept".to_owned()],
        copied,
        "the copy holds the row the running database keeps in the WAL beside its own file",
    );
}

#[tokio::test]
async fn a_copy_runs_the_pending_migrations_and_leaves_the_original_s_folder_as_it_was() {
    let TestStorage { storage, dir } = storage().await;
    let shipped = migrations_applied(&storage).await;
    for statement in [
        "DROP INDEX idx_grab_history_picked_episode",
        "ALTER TABLE grab_history DROP COLUMN picked_episode_id",
        "ALTER TABLE grab_history DROP COLUMN picked_by_hand",
        "DELETE FROM _sqlx_migrations WHERE version = 132",
        "ALTER TABLE cleanup_settings DROP COLUMN watch_quorum_rule",
        "DELETE FROM _sqlx_migrations WHERE version = 131",
        "DELETE FROM _sqlx_migrations WHERE version = 130",
        "DROP TABLE soulseek_match_folders",
        "DELETE FROM _sqlx_migrations WHERE version = 129",
        "ALTER TABLE albums DROP COLUMN left_out_of_discography",
        "DELETE FROM _sqlx_migrations WHERE version = 128",
    ] {
        sqlx::query(statement)
            .execute(storage.pool().write())
            .await
            .expect("take five migrations back");
    }
    assert_eq!(
        shipped - 5,
        migrations_applied(&storage).await,
        "five are pending",
    );
    storage.close().await;
    let before = files_in(dir.path());
    let folder = TempDir::new().expect("tempdir");

    let copy = Storage::open_copy(&dir.path().join("cider.db"), folder.path())
        .await
        .expect("the copy opens");
    let applied = migrations_applied(&copy).await;
    copy.close().await;

    assert_eq!(shipped, applied, "the copy is migrated");
    assert!(
        before == files_in(dir.path()),
        "no file beside the original is changed, added or gone: {:?}",
        files_in(dir.path()).keys(),
    );
}

#[cfg(feature = "crypto")]
#[tokio::test]
async fn a_copy_reads_its_secrets_with_the_original_s_key_and_never_creates_one() {
    let TestStorage { storage, dir } = storage().await;
    let settings = MetadataSettingsUpdate {
        tmdb_api_key: Some("a-tmdb-key".to_owned()),
        tmdb_region: "US".to_owned(),
        musicbrainz_user_agent: None,
    };
    storage
        .metadata_settings()
        .put(&settings, 1)
        .await
        .expect("store a secret");
    storage.close().await;
    let path = dir.path().join("cider.db");
    let folder = TempDir::new().expect("tempdir");

    let copy = Storage::open_copy(&path, folder.path())
        .await
        .expect("the copy opens");
    let read = copy
        .metadata_settings()
        .get()
        .await
        .map(|row| row.to_update());
    copy.close().await;
    let key = dir.path().join("instance_key");
    std::fs::remove_file(&key).expect("the key goes");
    let another = TempDir::new().expect("tempdir");
    let keyless = Storage::open_copy(&path, another.path()).await;

    assert_eq!(
        settings,
        read.expect("the copy's secret decrypts"),
        "the key beside the original opens the copy's secret",
    );
    assert!(
        matches!(&keyless, Err(StorageError::Crypto { source: CryptoError::KeyIo { path, .. } })
            if *path == key.display().to_string()),
        "a database with no key beside it is refused, naming the key's path",
    );
    assert_eq!(
        (false, BTreeMap::new()),
        (key.exists(), files_in(another.path())),
        "no key is created, and no copy is made that nothing could read",
    );
}

async fn usernames(storage: &Storage) -> Vec<String> {
    storage
        .users()
        .list()
        .await
        .expect("users")
        .into_iter()
        .map(|user| user.username)
        .collect()
}

async fn migrations_applied(storage: &Storage) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
        .fetch_one(storage.pool().read())
        .await
        .expect("the applied migrations")
}

fn files_in(folder: &Path) -> BTreeMap<OsString, Vec<u8>> {
    std::fs::read_dir(folder)
        .expect("the folder")
        .map(|entry| {
            let entry = entry.expect("an entry");
            let bytes = std::fs::read(entry.path()).expect("the file");
            (entry.file_name(), bytes)
        })
        .collect()
}

#[tokio::test]
async fn deleting_a_user_cascades_to_sessions_and_api_keys() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let user = storage
        .users()
        .create("cascade", "h", Role::Admin, 1)
        .await
        .expect("create user");
    storage
        .sessions()
        .create(&NewSession {
            id: "s-cascade".to_owned(),
            user_id: user.id,
            created_at: 1,
            last_seen_at: 1,
            expires_at: 9_999,
            csrf_token: "csrf".to_owned(),
            user_agent: None,
            ip: None,
        })
        .await
        .expect("create session");
    let key = storage
        .api_keys()
        .create(user.id, "k", "h", "cdr_x", 1)
        .await
        .expect("create api key");

    storage.users().delete(user.id).await.expect("delete user");

    // foreign_keys=ON must have cascaded the child rows away.
    assert_eq!(
        None,
        storage
            .sessions()
            .by_id("s-cascade")
            .await
            .expect("session lookup"),
        "session must cascade-delete with its user",
    );
    assert_eq!(
        None,
        storage.api_keys().by_id(key.id).await.expect("key lookup"),
        "api key must cascade-delete with its user",
    );
    storage.close().await;
}
