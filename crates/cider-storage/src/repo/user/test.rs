#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use super::{KEY_OWNER_PASSWORD_HASH, Role, UserUpdate, UserUpdateOutcome};
use crate::pool::contention::{self, run_against_a_held_write_lock};
use crate::test_util::{TestStorage, storage};

#[tokio::test]
async fn create_then_round_trips_by_id_and_username() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    let created = users
        .create("alice", "hash-a", Role::Admin, 1_000)
        .await
        .expect("create");

    let by_id = users.by_id(created.id).await.expect("by_id").expect("some");
    let by_username = users
        .by_username("alice")
        .await
        .expect("by_username")
        .expect("some");

    assert_eq!(created, by_id);
    assert_eq!(created, by_username);
    assert_eq!("alice", created.username);
    assert_eq!(Role::Admin, created.role);
    assert_eq!(1_000, created.created_at);
    assert_eq!(None, created.last_login_at);
}

#[tokio::test]
async fn a_stored_role_outside_the_check_reads_as_malformed_data() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let pool = storage.pool();
    sqlx::query("PRAGMA ignore_check_constraints = ON")
        .execute(pool.write())
        .await
        .expect("the CHECK is lifted");
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, role, created_at)
             VALUES ('root', 'h', 'superuser', 1) RETURNING id",
    )
    .fetch_one(pool.write())
    .await
    .expect("a row outside the CHECK is written");
    sqlx::query("PRAGMA ignore_check_constraints = OFF")
        .execute(pool.write())
        .await
        .expect("the CHECK is restored");

    let read = storage
        .users()
        .by_id(id)
        .await
        .map_err(|err| err.to_string());

    assert_eq!(
        Err(format!(
            "malformed stored data: users row {id} holds unknown role \"superuser\""
        )),
        read,
        "a stored role is decoded once, and an unknown one fails the read",
    );
}

#[tokio::test]
async fn profiles_mark_only_the_key_owners_as_service_accounts() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    let person = users
        .create(
            "person",
            "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA",
            Role::User,
            1,
        )
        .await
        .expect("a password account is created");
    // Migration 0046 folds request-portal users in with this hash: no
    // password yet, but a household member, not a service account.
    let household = users
        .create("plex-household", "!plex-migrated-no-login", Role::User, 1)
        .await
        .expect("a migrated household member is created");
    let machine = users
        .create("apikey-admin", KEY_OWNER_PASSWORD_HASH, Role::Admin, 1)
        .await
        .expect("a key owner is created");

    let listed: Vec<(i64, bool)> = users
        .list()
        .await
        .expect("the users list reads")
        .into_iter()
        .map(|profile| (profile.id, profile.service_account))
        .collect();
    assert_eq!(
        vec![
            (person.id, false),
            (household.id, false),
            (machine.id, true)
        ],
        listed,
        "only the key owner lists as a service account",
    );
    let profile = users
        .profile_by_id(household.id)
        .await
        .expect("the household member's profile reads")
        .expect("the household member's profile exists");
    assert!(
        !profile.service_account,
        "a migrated household member is not a service account",
    );
    let profile = users
        .profile_by_id(machine.id)
        .await
        .expect("the key owner's profile reads")
        .expect("the key owner's profile exists");
    assert!(
        profile.service_account,
        "the key owner is a service account"
    );
}

#[tokio::test]
async fn duplicate_username_is_an_error() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    users
        .create("bob", "hash-b", Role::User, 1)
        .await
        .expect("first create");
    let dup = users.create("bob", "hash-b2", Role::User, 2).await;
    assert!(dup.is_err(), "duplicate username must violate UNIQUE");
}

#[tokio::test]
async fn touch_last_login_updates_the_field() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    let created = users.create("c", "h", Role::User, 1).await.expect("create");
    users
        .touch_last_login(created.id, 4_242)
        .await
        .expect("touch");
    let reloaded = users.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(Some(4_242), reloaded.last_login_at);
}

#[tokio::test]
async fn delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    let created = users.create("d", "h", Role::User, 1).await.expect("create");
    users.delete(created.id).await.expect("delete");
    assert_eq!(None, users.by_id(created.id).await.expect("by_id"));
}

#[tokio::test]
async fn delete_guarded_blocks_a_key_owner_without_confirmation() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    let owner = users
        .create("k", "h", Role::Admin, 1)
        .await
        .expect("create");
    storage
        .api_keys()
        .create(owner.id, "op", "h-op", "cdr_op", 1)
        .await
        .expect("key");
    let outcome = users
        .delete_guarded(owner.id, false)
        .await
        .expect("guarded");
    assert_eq!(super::UserDeletion::BlockedByKeys(1), outcome);
    assert!(
        users.by_id(owner.id).await.expect("by_id").is_some(),
        "a blocked delete must leave the user in place",
    );
    assert_eq!(
        1,
        storage
            .api_keys()
            .list_for_user(owner.id)
            .await
            .expect("keys")
            .len(),
        "a blocked delete must leave the keys in place",
    );
}

#[tokio::test]
async fn delete_guarded_with_confirmation_deletes_and_cascades_keys() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    let owner = users
        .create("k", "h", Role::Admin, 1)
        .await
        .expect("create");
    storage
        .api_keys()
        .create(owner.id, "op", "h-op", "cdr_op", 1)
        .await
        .expect("key");
    let outcome = users.delete_guarded(owner.id, true).await.expect("guarded");
    assert_eq!(super::UserDeletion::Deleted, outcome);
    assert!(users.by_id(owner.id).await.expect("by_id").is_none());
    assert!(
        storage
            .api_keys()
            .list_for_user(owner.id)
            .await
            .expect("keys")
            .is_empty(),
        "the cascade must revoke the owner's keys",
    );
}

#[tokio::test]
async fn delete_guarded_deletes_a_keyless_user_without_confirmation() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    let user = users.create("k", "h", Role::User, 1).await.expect("create");
    let outcome = users.delete_guarded(user.id, false).await.expect("guarded");
    assert_eq!(super::UserDeletion::Deleted, outcome);
    assert!(users.by_id(user.id).await.expect("by_id").is_none());
}

#[tokio::test]
async fn update_guarded_refuses_to_demote_an_admin_who_owns_api_keys() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    users
        .create("ivan", "h", Role::Admin, 1)
        .await
        .expect("an admin who stays");
    let owner = users
        .create("ops", "h", Role::Admin, 1)
        .await
        .expect("an admin who owns a key");
    let key = storage
        .api_keys()
        .create(owner.id, "automation", "h-automation", "ck_auto", 1)
        .await
        .expect("key");

    let outcome = users
        .update_guarded(owner.id, &demotion())
        .await
        .expect("guarded");
    let role = users
        .by_id(owner.id)
        .await
        .expect("by_id")
        .expect("the owner exists")
        .role;
    let preflight = crate::migrate::preflight_api_keys_admin_only(storage.pool())
        .await
        .map_err(|err| err.to_string());

    assert_eq!(
        (
            UserUpdateOutcome::OwnsApiKeys(vec![key]),
            Role::Admin,
            Ok(())
        ),
        (outcome, role, preflight),
        "a key owner's demotion is refused, so the next boot's preflight still passes",
    );
}

#[tokio::test]
async fn update_guarded_sees_a_key_a_concurrent_writer_adds_before_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    users
        .create("ivan", "h", Role::Admin, 1)
        .await
        .expect("an admin who stays");
    let owner = users
        .create("ops", "h", Role::Admin, 1)
        .await
        .expect("an admin about to own a key");
    let mut held = contention::hold_write_lock(storage.pool()).await;
    let key_id: i64 = sqlx::query_scalar(
        "INSERT INTO api_keys (user_id, name, key_hash, prefix, created_at)
             VALUES (?1, 'automation', 'h-automation', 'ck_auto', 1) RETURNING id",
    )
    .bind(owner.id)
    .fetch_one(&mut *held.holder)
    .await
    .expect("a key is added under the held writer");

    let outcome = held.run(users.update_guarded(owner.id, &demotion())).await;
    let key = storage
        .api_keys()
        .by_id(key_id)
        .await
        .expect("by_id")
        .expect("the committed key exists");
    let role = users
        .by_id(owner.id)
        .await
        .expect("by_id")
        .expect("the owner exists")
        .role;

    assert_eq!(
        (UserUpdateOutcome::OwnsApiKeys(vec![key]), Role::Admin),
        (outcome, role),
        "the demotion waits for the writer, then sees the key it committed",
    );
}

#[tokio::test]
async fn update_guarded_demotes_a_keyless_admin_while_another_admin_owns_keys() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    let owner = users
        .create("ops", "h", Role::Admin, 1)
        .await
        .expect("an admin who owns a key");
    storage
        .api_keys()
        .create(owner.id, "automation", "h-automation", "ck_auto", 1)
        .await
        .expect("key");
    let keyless = users
        .create("maria", "h", Role::Admin, 1)
        .await
        .expect("an admin who owns no key");

    let outcome = users
        .update_guarded(keyless.id, &demotion())
        .await
        .expect("guarded");
    let role = users
        .by_id(keyless.id)
        .await
        .expect("by_id")
        .expect("the demoted admin exists")
        .role;

    assert_eq!(
        (UserUpdateOutcome::Updated, Role::User),
        (outcome, role),
        "a keyless admin is demoted even while another admin owns keys",
    );
}

#[tokio::test]
async fn update_guarded_keeps_a_key_owners_other_edits_when_its_role_stays_admin() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    let owner = users
        .create("ops", "h", Role::Admin, 1)
        .await
        .expect("an admin who owns a key");
    storage
        .api_keys()
        .create(owner.id, "automation", "h-automation", "ck_auto", 1)
        .await
        .expect("key");

    let outcome = users
        .update_guarded(
            owner.id,
            &UserUpdate {
                username: Some("ops2".to_owned()),
                role: Some(Role::Admin),
                ..UserUpdate::default()
            },
        )
        .await
        .expect("guarded");
    let stored = users
        .by_id(owner.id)
        .await
        .expect("by_id")
        .expect("the owner exists");

    assert_eq!(
        (UserUpdateOutcome::Updated, "ops2", Role::Admin),
        (outcome, stored.username.as_str(), stored.role),
        "a PATCH that names the owner's own role is not a demotion",
    );
}

#[tokio::test]
async fn delete_guarded_waits_out_a_concurrent_writer() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let users = storage.users();
    let user = users.create("k", "h", Role::User, 1).await.expect("create");
    let outcome =
        run_against_a_held_write_lock(storage.pool(), users.delete_guarded(user.id, false)).await;
    assert_eq!(super::UserDeletion::Deleted, outcome);
    assert!(users.by_id(user.id).await.expect("by_id").is_none());
}

fn demotion() -> UserUpdate {
    UserUpdate {
        role: Some(Role::User),
        ..UserUpdate::default()
    }
}
