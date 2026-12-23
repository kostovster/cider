#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::collections::HashMap;

use crate::error::StorageError;
use crate::migrate::preflight_api_keys_admin_only;
use crate::pool::contention::hold_write_lock;
use crate::repo::{UserUpdate, UserUpdateOutcome};
use crate::storage::Storage;
use crate::test_util::{TestStorage, storage};
use cider_core::Role;
use tempfile::TempDir;

const NOT_AN_ADMIN: &str = "api keys are admin-only: the target account is not an admin";

async fn storage_with_user() -> (Storage, TempDir, i64) {
    let TestStorage { storage, dir } = storage().await;
    let user = storage
        .users()
        .create("owner", "h", Role::Admin, 1)
        .await
        .expect("create user");
    (storage, dir, user.id)
}

#[tokio::test]
async fn create_then_round_trips_by_id() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let keys = storage.api_keys();
    let created = keys
        .create(user_id, "ci", "hash-1", "cdr_abc", 42)
        .await
        .expect("create");
    let loaded = keys.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!("cdr_abc", created.prefix);
    assert_eq!("hash-1", created.key_hash);
    assert_eq!(None, created.last_used_at);
}

#[tokio::test]
async fn create_refuses_an_owner_demoted_after_the_callers_role_read() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    users
        .create("ivan", "h", Role::Admin, 1)
        .await
        .expect("an admin who stays");
    let owner = users
        .create("ops", "h", Role::Admin, 1)
        .await
        .expect("an admin about to be demoted");
    let read_role = users
        .by_id(owner.id)
        .await
        .expect("by_id")
        .expect("the owner exists")
        .role;
    let demoted = users
        .update_guarded(
            owner.id,
            &UserUpdate {
                role: Some(Role::User),
                ..UserUpdate::default()
            },
        )
        .await
        .expect("demote");

    let created = storage
        .api_keys()
        .create(owner.id, "automation", "h-automation", "ck_auto", 1)
        .await
        .map(|record| record.id)
        .map_err(|err| err.to_string());
    let keys = storage
        .api_keys()
        .list_for_user(owner.id)
        .await
        .expect("keys");
    let preflight = preflight_api_keys_admin_only(storage.pool())
        .await
        .map_err(|err| err.to_string());

    assert_eq!(
        (
            Role::Admin,
            UserUpdateOutcome::Updated,
            Err(NOT_AN_ADMIN.to_owned()),
            Vec::new(),
            Ok(())
        ),
        (read_role, demoted, created, keys, preflight),
        "a key create after the demotion committed is refused, so the next boot's preflight passes",
    );
}

#[tokio::test]
async fn create_refuses_a_user_tier_or_missing_owner_and_writes_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let user = storage
        .users()
        .create("guest", "h", Role::User, 1)
        .await
        .expect("a user-tier account");
    let keys = storage.api_keys();

    let refusals = [
        keys.create(user.id, "k", "h-user", "ck_user", 1).await,
        keys.create(user.id + 1, "k", "h-gone", "ck_gone", 1).await,
    ]
    .map(|created| {
        created
            .map(|record| record.id)
            .map_err(|err| err.to_string())
    });

    assert_eq!(
        (
            [Err(NOT_AN_ADMIN.to_owned()), Err(NOT_AN_ADMIN.to_owned())],
            false
        ),
        (refusals, keys.any_exist().await.expect("any_exist")),
        "only an admin account's key is stored",
    );
}

#[tokio::test]
async fn create_waits_out_a_concurrent_demotion_then_refuses() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let owner = storage
        .users()
        .create("ops", "h", Role::Admin, 1)
        .await
        .expect("an admin about to be demoted");
    let mut held = hold_write_lock(storage.pool()).await;
    sqlx::query("UPDATE users SET role = ?2 WHERE id = ?1")
        .bind(owner.id)
        .bind(Role::User.as_str())
        .execute(&mut *held.holder)
        .await
        .expect("a demotion under the held writer");

    let keys = storage.api_keys();
    let created = held
        .run(async {
            Ok::<_, StorageError>(
                keys.create(owner.id, "automation", "h-automation", "ck_auto", 1)
                    .await
                    .map(|record| record.id)
                    .map_err(|err| err.to_string()),
            )
        })
        .await;
    let preflight = preflight_api_keys_admin_only(storage.pool())
        .await
        .map_err(|err| err.to_string());

    assert_eq!(
        (Err(NOT_AN_ADMIN.to_owned()), Ok(())),
        (created, preflight),
        "the create waits for the writer, then reads the role the demotion committed",
    );
}

#[tokio::test]
async fn list_for_user_returns_all_owned_keys() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let keys = storage.api_keys();
    let first = keys
        .create(user_id, "a", "h-a", "cdr_a", 1)
        .await
        .expect("a");
    let second = keys
        .create(user_id, "b", "h-b", "cdr_b", 2)
        .await
        .expect("b");
    let listed = keys.list_for_user(user_id).await.expect("list");
    assert_eq!(vec![first, second], listed);
}

#[tokio::test]
async fn by_prefix_returns_only_matching_prefix_rows() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let keys = storage.api_keys();
    let first = keys
        .create(user_id, "a", "h-a", "AAAAAAAA", 1)
        .await
        .expect("a");
    let second = keys
        .create(user_id, "b", "h-b", "AAAAAAAA", 2)
        .await
        .expect("b");
    keys.create(user_id, "c", "h-c", "BBBBBBBB", 3)
        .await
        .expect("c");

    let matched = keys.by_prefix("AAAAAAAA").await.expect("by_prefix");
    assert_eq!(vec![first, second], matched);

    let other = keys.by_prefix("BBBBBBBB").await.expect("by_prefix other");
    assert_eq!(1, other.len());
    assert_eq!("BBBBBBBB", other[0].prefix);

    let none = keys.by_prefix("ZZZZZZZZ").await.expect("by_prefix miss");
    assert!(none.is_empty(), "absent prefix yields no rows");
}

#[tokio::test]
async fn delete_removes_the_row() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let keys = storage.api_keys();
    let created = keys
        .create(user_id, "k", "h", "cdr_k", 1)
        .await
        .expect("create");
    keys.delete(created.id).await.expect("delete");
    assert_eq!(None, keys.by_id(created.id).await.expect("by_id"));
}

#[tokio::test]
async fn delete_for_user_removes_only_the_owners_key() {
    let (storage, _dir, owner) = storage_with_user().await;
    let other = storage
        .users()
        .create("other", "h", Role::Admin, 1)
        .await
        .expect("create other user")
        .id;
    let keys = storage.api_keys();
    let record = keys
        .create(owner, "k", "h", "cdr_k", 1)
        .await
        .expect("create");

    assert!(
        !keys
            .delete_for_user(other, record.id)
            .await
            .expect("cross-user"),
        "another user's id must not delete the key",
    );
    assert_eq!(
        Some(record.clone()),
        keys.by_id(record.id).await.expect("by_id after cross-user"),
    );
    assert!(
        keys.delete_for_user(owner, record.id).await.expect("owner"),
        "the owner's id deletes the key",
    );
    assert_eq!(
        None,
        keys.by_id(record.id).await.expect("by_id after delete")
    );
    assert!(
        !keys
            .delete_for_user(owner, record.id)
            .await
            .expect("absent"),
        "an absent key reports no deletion",
    );
}

#[tokio::test]
async fn count_by_user_counts_each_owners_keys() {
    let (storage, _dir, owner) = storage_with_user().await;
    let users = storage.users();
    let other = users
        .create("other", "h", Role::Admin, 1)
        .await
        .expect("create other user")
        .id;
    let keyless = users
        .create("keyless", "h", Role::Admin, 1)
        .await
        .expect("create keyless user")
        .id;
    let keys = storage.api_keys();
    for (user_id, prefix) in [(owner, "cdr_a"), (owner, "cdr_b"), (other, "cdr_c")] {
        keys.create(user_id, "k", "h", prefix, 1)
            .await
            .expect("create");
    }

    let counts = keys.count_by_user().await.expect("count_by_user");
    assert_eq!(HashMap::from([(owner, 2), (other, 1)]), counts);
    assert_eq!(None, counts.get(&keyless), "a keyless user has no entry");
}

#[tokio::test]
async fn any_exist_reflects_presence_of_keys() {
    let (storage, _dir, user_id) = storage_with_user().await;
    let keys = storage.api_keys();
    assert!(
        !keys.any_exist().await.expect("any_exist empty"),
        "a fresh DB has no api keys",
    );
    keys.create(user_id, "k", "h", "cdr_k", 1)
        .await
        .expect("create");
    assert!(
        keys.any_exist().await.expect("any_exist after create"),
        "any_exist is true once a key is stored",
    );
}
