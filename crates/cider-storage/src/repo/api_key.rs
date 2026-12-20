//! API key persistence.

use std::collections::HashMap;

#[cfg(feature = "auth")]
use cider_common::auth::{LAST_USE_RESOLUTION_SECS, api_key};
use cider_core::Role;
use sqlx::{FromRow, SqliteExecutor};

use crate::error::StorageError;
use crate::pool::Pool;
#[cfg(feature = "auth")]
use crate::repo::credential;

#[cfg(all(test, feature = "auth"))]
mod verify_test;

/// A row of the `api_keys` table. Pure DTO — public fields per the DTO
/// exception to *Encapsulate struct data*.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct ApiKeyRecord {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning user id.
    pub user_id: i64,
    /// Operator-chosen label.
    pub name: String,
    /// Opaque hash of the full key (the storage layer never sees the key).
    pub key_hash: String,
    /// Non-secret leading fragment, shown in the UI for identification.
    pub prefix: String,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// Last use time, Unix seconds, or `None` if never used.
    pub last_used_at: Option<i64>,
}

/// Persistence for the `api_keys` table.
#[derive(Debug)]
pub struct ApiKeyRepo<'a> {
    pool: &'a Pool,
}

impl<'a> ApiKeyRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert an api key owned by `user_id` and return the stored row, only
    /// while `user_id` is an admin account at the write.
    ///
    /// # Errors
    /// Returns [`StorageError::KeyOwnerNotAdmin`], writing nothing, when no
    /// admin account has id `user_id`, or [`StorageError::Query`] on any query
    /// failure.
    pub async fn create(
        &self,
        user_id: i64,
        name: &str,
        key_hash: &str,
        prefix: &str,
        created_at: i64,
    ) -> Result<ApiKeyRecord, StorageError> {
        let admin = Role::Admin.as_str();
        sqlx::query_as!(
            ApiKeyRecord,
            r#"INSERT INTO api_keys (user_id, name, key_hash, prefix, created_at)
               SELECT id, ?2, ?3, ?4, ?5 FROM users WHERE id = ?1 AND role = ?6
               RETURNING
                   id AS "id!: i64",
                   user_id AS "user_id!: i64",
                   name,
                   key_hash,
                   prefix,
                   created_at AS "created_at!: i64",
                   last_used_at AS "last_used_at?: i64""#,
            user_id,
            name,
            key_hash,
            prefix,
            created_at,
            admin,
        )
        .fetch_optional(self.pool.write())
        .await?
        .ok_or(StorageError::KeyOwnerNotAdmin)
    }

    /// Fetch an api key by id, or `None` if absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<ApiKeyRecord>, StorageError> {
        let record = sqlx::query_as!(
            ApiKeyRecord,
            r#"SELECT
                   id AS "id!: i64",
                   user_id AS "user_id!: i64",
                   name,
                   key_hash,
                   prefix,
                   created_at AS "created_at!: i64",
                   last_used_at AS "last_used_at?: i64"
               FROM api_keys WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        Ok(record)
    }

    /// List every api key owned by `user_id`, oldest first.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn list_for_user(&self, user_id: i64) -> Result<Vec<ApiKeyRecord>, StorageError> {
        keys_of(self.pool.read(), user_id).await
    }

    /// Fetch every api key whose stored `prefix` equals `prefix`, oldest
    /// first.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn by_prefix(&self, prefix: &str) -> Result<Vec<ApiKeyRecord>, StorageError> {
        let records = sqlx::query_as!(
            ApiKeyRecord,
            r#"SELECT
                   id AS "id!: i64",
                   user_id AS "user_id!: i64",
                   name,
                   key_hash,
                   prefix,
                   created_at AS "created_at!: i64",
                   last_used_at AS "last_used_at?: i64"
               FROM api_keys WHERE prefix = ?1 ORDER BY id"#,
            prefix,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(records)
    }

    /// Delete an api key by id.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn delete(&self, id: i64) -> Result<(), StorageError> {
        sqlx::query!("DELETE FROM api_keys WHERE id = ?1", id)
            .execute(self.pool.write())
            .await?;
        Ok(())
    }

    /// Delete the api key `id` only when `user_id` owns it. Returns whether a
    /// row was deleted: `false` both when no key has that id and when another
    /// user owns it, so a caller cannot tell the two apart.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn delete_for_user(&self, user_id: i64, id: i64) -> Result<bool, StorageError> {
        let result = sqlx::query!(
            "DELETE FROM api_keys WHERE id = ?1 AND user_id = ?2",
            id,
            user_id
        )
        .execute(self.pool.write())
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// The number of api keys each user owns, keyed by user id. A user owning
    /// no key has no entry.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn count_by_user(&self) -> Result<HashMap<i64, i64>, StorageError> {
        let rows = sqlx::query!(
            r#"SELECT user_id AS "user_id!: i64", COUNT(*) AS "count!: i64"
               FROM api_keys GROUP BY user_id"#,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.user_id, row.count))
            .collect())
    }

    /// Whether any api key row exists.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn any_exist(&self) -> Result<bool, StorageError> {
        Ok(sqlx::query("SELECT 1 FROM api_keys LIMIT 1")
            .fetch_optional(self.pool.read())
            .await?
            .is_some())
    }
}

#[cfg(feature = "auth")]
impl ApiKeyRepo<'_> {
    const KIND: &'static str = "api key";

    /// Verify a presented plaintext key under `hmac_key` at wall-clock `now`
    /// (Unix seconds), returning the matched key or `None`.
    ///
    /// A match records its use at most once a minute; a failed record is
    /// logged and never fails the verify. A malformed key is rejected without
    /// a DB round-trip.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] when the candidate keys cannot be read.
    pub async fn verify(
        &self,
        presented: &str,
        hmac_key: &[u8],
        now: i64,
    ) -> Result<Option<ApiKeyRecord>, StorageError> {
        let Some(prefix) = api_key::lookup_prefix(presented) else {
            return Ok(None);
        };
        let candidates = self.by_prefix(&prefix).await?;
        let matched = credential::verified(
            candidates,
            |candidate| api_key::verify_api_key(presented, &candidate.key_hash, hmac_key),
            |_candidate| true,
        );
        match matched {
            Some(key) if credential::last_use_due(key.last_used_at, now) => {
                let recorded = self.touch_last_used(key.id, now).await;
                Ok(Some(ApiKeyRecord {
                    last_used_at: credential::last_used_at(
                        recorded,
                        now,
                        key.last_used_at,
                        credential::Identity {
                            kind: Self::KIND,
                            id: key.id,
                        },
                    ),
                    ..key
                }))
            }
            Some(key) => Ok(Some(key)),
            None => Ok(None),
        }
    }

    async fn touch_last_used(&self, id: i64, at: i64) -> Result<bool, StorageError> {
        let result = sqlx::query!(
            "UPDATE api_keys SET last_used_at = ?2
              WHERE id = ?1 AND (last_used_at IS NULL OR last_used_at <= ?2 - ?3)",
            id,
            at,
            LAST_USE_RESOLUTION_SECS,
        )
        .execute(self.pool.write())
        .await?;
        Ok(result.rows_affected() != 0)
    }
}

pub(super) async fn keys_of<'executor, E>(
    executor: E,
    user_id: i64,
) -> Result<Vec<ApiKeyRecord>, StorageError>
where
    E: SqliteExecutor<'executor>,
{
    let records = sqlx::query_as!(
        ApiKeyRecord,
        r#"SELECT
                   id AS "id!: i64",
                   user_id AS "user_id!: i64",
                   name,
                   key_hash,
                   prefix,
                   created_at AS "created_at!: i64",
                   last_used_at AS "last_used_at?: i64"
               FROM api_keys WHERE user_id = ?1 ORDER BY id"#,
        user_id,
    )
    .fetch_all(executor)
    .await?;
    Ok(records)
}

#[cfg(test)]
mod test {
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
}
