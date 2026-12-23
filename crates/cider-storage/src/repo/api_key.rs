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
mod test;
