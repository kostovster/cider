//! Webhook-subscriber persistence — outbound CloudEvents delivery targets.
//!
//! The optional bearer token is encrypted at rest: the repo holds
//! an [`Encryptor`], encrypts the bearer on write into the `bearer_enc` BLOB
//! and decrypts it on read. Callers pass and receive plaintext and never touch
//! ciphertext. The records carry a manual redacting [`std::fmt::Debug`] (the
//! bearer is rendered `<redacted>`) and are NOT `Serialize` — a subscriber's
//! bearer must never leak into a log line or an API response; the API layer
//! exposes a presence flag, not the value.

use jiff::Timestamp;
use std::fmt;

use cider_common::config::SECRET_DISPLAY;
use cider_common::crypto::Encryptor;

use super::convert::{datetime_to_unix, unix_to_datetime};
use crate::error::StorageError;
use crate::pool::Pool;

use super::optional_secret;

/// A configured webhook subscriber with its bearer in plaintext.
///
/// Pure DTO — public fields per the DTO exception to *Encapsulate struct
/// data* — but `bearer` only ever holds the decrypted plaintext; the
/// ciphertext lives in the DB and never escapes the repo. The manual `Debug`
/// redacts it and the type is deliberately not `Serialize`.
#[derive(Clone, PartialEq, Eq)]
pub struct SubscriberRecord {
    /// Surrogate primary key.
    pub id: i64,
    /// Operator-chosen label.
    pub name: String,
    /// Delivery endpoint URL.
    pub url: String,
    /// Event-type GLOB this subscriber receives (`cider.media.*`).
    pub event_filter: String,
    /// Decrypted bearer token, or `None` when the subscriber needs no auth.
    pub bearer: Option<String>,
    /// Whether the event bus delivers to this subscriber.
    pub enabled: bool,
    /// Creation time.
    pub created_at: Timestamp,
}

impl fmt::Debug for SubscriberRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubscriberRecord")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("url", &self.url)
            .field("event_filter", &self.event_filter)
            .field("bearer", &self.bearer.as_ref().map(|_| SECRET_DISPLAY))
            .field("enabled", &self.enabled)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// Input to [`SubscriberRepo::create`]. Carries the plaintext bearer; the repo
/// encrypts it before it reaches the database.
#[derive(Clone, PartialEq, Eq)]
pub struct NewSubscriber {
    /// Operator-chosen label.
    pub name: String,
    /// Delivery endpoint URL.
    pub url: String,
    /// Event-type GLOB this subscriber receives.
    pub event_filter: String,
    /// Plaintext bearer token, or `None` for no auth.
    pub bearer: Option<String>,
    /// Whether the event bus delivers to this subscriber.
    pub enabled: bool,
    /// Creation time.
    pub created_at: Timestamp,
}

impl fmt::Debug for NewSubscriber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewSubscriber")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("event_filter", &self.event_filter)
            .field("bearer", &self.bearer.as_ref().map(|_| SECRET_DISPLAY))
            .field("enabled", &self.enabled)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// Partial update for [`SubscriberRepo::update`] (PATCH semantics).
///
/// A `None` non-secret field leaves the column unchanged; a `Some` replaces
/// it. A `None` `bearer` keeps the stored secret; a `Some` rotates it. There
/// is no "clear the bearer" operation short of delete-and-recreate.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct SubscriberUpdate {
    /// New display name, or `None` to leave unchanged.
    pub name: Option<String>,
    /// New delivery URL, or `None` to leave unchanged.
    pub url: Option<String>,
    /// New event-type GLOB, or `None` to leave unchanged.
    pub event_filter: Option<String>,
    /// New plaintext bearer to rotate to, or `None` to keep the stored one.
    pub bearer: Option<String>,
    /// New enabled flag, or `None` to leave unchanged.
    pub enabled: Option<bool>,
}

impl fmt::Debug for SubscriberUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubscriberUpdate")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("event_filter", &self.event_filter)
            .field("bearer", &self.bearer.as_ref().map(|_| SECRET_DISPLAY))
            .field("enabled", &self.enabled)
            .finish()
    }
}

struct SubscriberRow {
    id: i64,
    name: String,
    url: String,
    event_filter: String,
    bearer_enc: Option<Vec<u8>>,
    enabled: bool,
    created_at: i64,
}

/// Persistence for the `webhook_subscribers` table. Holds the [`Encryptor`] so
/// `bearer_enc` is transparently encrypted on write and decrypted on read.
pub struct SubscriberRepo<'a> {
    pool: &'a Pool,
    encryptor: &'a Encryptor,
}

impl<'a> SubscriberRepo<'a> {
    /// Bind a repo to `pool` and `encryptor`.
    #[must_use]
    pub const fn new(pool: &'a Pool, encryptor: &'a Encryptor) -> Self {
        Self { pool, encryptor }
    }

    /// Insert a subscriber and return the stored row with its bearer
    /// decrypted.
    ///
    /// # Errors
    /// [`StorageError::Crypto`] if encryption fails,
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn create(&self, sub: &NewSubscriber) -> Result<SubscriberRecord, StorageError> {
        let bearer_enc = optional_secret::encrypt(self.encryptor, sub.bearer.as_deref())?;
        let created_at = datetime_to_unix(sub.created_at);
        let row = sqlx::query_as!(
            SubscriberRow,
            r#"INSERT INTO webhook_subscribers
                   (name, url, event_filter, bearer_enc, enabled, created_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6)
               RETURNING
                   id AS "id!: i64",
                   name,
                   url,
                   event_filter,
                   bearer_enc AS "bearer_enc?: Vec<u8>",
                   enabled AS "enabled!: bool",
                   created_at AS "created_at!: i64""#,
            sub.name,
            sub.url,
            sub.event_filter,
            bearer_enc,
            sub.enabled,
            created_at,
        )
        .fetch_one(self.pool.write())
        .await?;
        self.decrypt_row(row)
    }

    /// Fetch a subscriber by id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::Crypto`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<SubscriberRecord>, StorageError> {
        let row = sqlx::query_as!(
            SubscriberRow,
            r#"SELECT
                   id AS "id!: i64",
                   name,
                   url,
                   event_filter,
                   bearer_enc AS "bearer_enc?: Vec<u8>",
                   enabled AS "enabled!: bool",
                   created_at AS "created_at!: i64"
               FROM webhook_subscribers WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(|row| self.decrypt_row(row)).transpose()
    }

    /// List every subscriber, oldest first then by id.
    ///
    /// # Errors
    /// [`StorageError::Crypto`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn list(&self) -> Result<Vec<SubscriberRecord>, StorageError> {
        let rows = sqlx::query_as!(
            SubscriberRow,
            r#"SELECT
                   id AS "id!: i64",
                   name,
                   url,
                   event_filter,
                   bearer_enc AS "bearer_enc?: Vec<u8>",
                   enabled AS "enabled!: bool",
                   created_at AS "created_at!: i64"
               FROM webhook_subscribers ORDER BY created_at, id"#,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(|row| self.decrypt_row(row)).collect()
    }

    /// Apply a partial update and return the stored row with its bearer
    /// decrypted, or `None` if no row has `id`.
    ///
    /// The current ciphertext is read first so an unchanged bearer is
    /// rewritten verbatim — never decrypted-then-reencrypted — and a `None`
    /// rotation can never blank a stored secret.
    ///
    /// # Errors
    /// [`StorageError::Crypto`] if encryption fails,
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn update(
        &self,
        id: i64,
        update: &SubscriberUpdate,
    ) -> Result<Option<SubscriberRecord>, StorageError> {
        let Some(current) = self.row(id).await? else {
            return Ok(None);
        };
        let bearer_enc = match update.bearer.as_deref() {
            Some(plain) => optional_secret::encrypt(self.encryptor, Some(plain))?,
            None => current.bearer_enc,
        };
        let name = update.name.as_ref().unwrap_or(&current.name);
        let url = update.url.as_ref().unwrap_or(&current.url);
        let event_filter = update
            .event_filter
            .as_ref()
            .unwrap_or(&current.event_filter);
        let enabled = update.enabled.unwrap_or(current.enabled);
        let row = sqlx::query_as!(
            SubscriberRow,
            r#"UPDATE webhook_subscribers
                   SET name = ?2, url = ?3, event_filter = ?4, bearer_enc = ?5,
                       enabled = ?6
                 WHERE id = ?1
               RETURNING
                   id AS "id!: i64",
                   name,
                   url,
                   event_filter,
                   bearer_enc AS "bearer_enc?: Vec<u8>",
                   enabled AS "enabled!: bool",
                   created_at AS "created_at!: i64""#,
            id,
            name,
            url,
            event_filter,
            bearer_enc,
            enabled,
        )
        .fetch_optional(self.pool.write())
        .await?;
        row.map(|row| self.decrypt_row(row)).transpose()
    }

    /// Delete a subscriber by id.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn delete(&self, id: i64) -> Result<(), StorageError> {
        sqlx::query!("DELETE FROM webhook_subscribers WHERE id = ?1", id)
            .execute(self.pool.write())
            .await?;
        Ok(())
    }

    // Preserve a bearer the caller did not rotate without round-tripping it through decryption.
    async fn row(&self, id: i64) -> Result<Option<SubscriberRow>, StorageError> {
        let row = sqlx::query_as!(
            SubscriberRow,
            r#"SELECT
                   id AS "id!: i64",
                   name,
                   url,
                   event_filter,
                   bearer_enc AS "bearer_enc?: Vec<u8>",
                   enabled AS "enabled!: bool",
                   created_at AS "created_at!: i64"
               FROM webhook_subscribers WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        Ok(row)
    }

    fn decrypt_row(&self, row: SubscriberRow) -> Result<SubscriberRecord, StorageError> {
        Ok(SubscriberRecord {
            id: row.id,
            name: row.name,
            url: row.url,
            event_filter: row.event_filter,
            bearer: optional_secret::decrypt(self.encryptor, row.bearer_enc)?,
            enabled: row.enabled,
            created_at: unix_to_datetime(row.created_at, "created_at")?,
        })
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use crate::test_util::{TestStorage, at, storage};

    use super::{NewSubscriber, SubscriberUpdate};
    use sqlx::Row as _;

    fn sample(name: &str) -> NewSubscriber {
        NewSubscriber {
            name: name.to_owned(),
            url: "https://hook.example/cider".to_owned(),
            event_filter: "cider.media.*".to_owned(),
            bearer: Some("super-secret-bearer".to_owned()),
            enabled: true,
            created_at: at(100),
        }
    }

    #[tokio::test]
    async fn create_round_trips_with_plaintext_bearer() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.subscribers();
        let created = repo.create(&sample("hook")).await.expect("create");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(created, loaded);
        assert_eq!(Some("super-secret-bearer".to_owned()), loaded.bearer);
        assert_eq!("cider.media.*", loaded.event_filter);
        assert_eq!(at(100), loaded.created_at);
    }

    #[tokio::test]
    async fn no_bearer_round_trips_with_null_blob() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.subscribers();
        let mut input = sample("noauth");
        input.bearer = None;
        let created = repo.create(&input).await.expect("create");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(None, loaded.bearer);

        let blob: Option<Vec<u8>> =
            sqlx::query("SELECT bearer_enc FROM webhook_subscribers WHERE id = ?1")
                .bind(created.id)
                .map(|row: sqlx::sqlite::SqliteRow| row.get::<Option<Vec<u8>>, _>("bearer_enc"))
                .fetch_one(storage.pool().read())
                .await
                .expect("raw select");
        assert_eq!(
            None, blob,
            "no-auth subscriber must store a NULL bearer blob"
        );
    }

    #[tokio::test]
    async fn stored_bearer_is_ciphertext_not_plaintext() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.subscribers();
        let created = repo.create(&sample("enc")).await.expect("create");
        let blob: Vec<u8> = sqlx::query("SELECT bearer_enc FROM webhook_subscribers WHERE id = ?1")
            .bind(created.id)
            .map(|row: sqlx::sqlite::SqliteRow| row.get::<Vec<u8>, _>("bearer_enc"))
            .fetch_one(storage.pool().read())
            .await
            .expect("raw select");
        assert!(
            !blob
                .windows(b"super-secret-bearer".len())
                .any(|w| w == b"super-secret-bearer"),
            "plaintext bearer must not appear in the stored blob",
        );
    }

    #[tokio::test]
    async fn debug_redacts_bearer_on_input_and_record() {
        let input = sample("redaction");
        let rendered = format!("{input:?}");
        assert!(
            !rendered.contains("super-secret-bearer"),
            "NewSubscriber Debug leaked the bearer: {rendered}"
        );
        assert!(rendered.contains("<redacted>"));

        let TestStorage { storage, dir: _dir } = storage().await;
        let created = storage.subscribers().create(&input).await.expect("create");
        let rendered = format!("{created:?}");
        assert!(
            !rendered.contains("super-secret-bearer"),
            "SubscriberRecord Debug leaked the bearer: {rendered}"
        );
        assert!(rendered.contains("<redacted>"));
    }

    #[tokio::test]
    async fn update_with_none_bearer_keeps_the_stored_bearer() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.subscribers();
        let created = repo.create(&sample("keep")).await.expect("create");
        let updated = repo
            .update(
                created.id,
                &SubscriberUpdate {
                    name: Some("renamed".to_owned()),
                    enabled: Some(false),
                    ..SubscriberUpdate::default()
                },
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!("renamed", updated.name);
        assert!(!updated.enabled);
        assert_eq!(Some("super-secret-bearer".to_owned()), updated.bearer);
    }

    #[tokio::test]
    async fn update_with_some_bearer_rotates_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.subscribers();
        let created = repo.create(&sample("rotate")).await.expect("create");
        let updated = repo
            .update(
                created.id,
                &SubscriberUpdate {
                    bearer: Some("rotated-bearer".to_owned()),
                    ..SubscriberUpdate::default()
                },
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!(Some("rotated-bearer".to_owned()), updated.bearer);
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(Some("rotated-bearer".to_owned()), loaded.bearer);
    }

    #[tokio::test]
    async fn update_debug_redacts_rotated_bearer() {
        let update = SubscriberUpdate {
            bearer: Some("super-secret-bearer".to_owned()),
            ..SubscriberUpdate::default()
        };
        let rendered = format!("{update:?}");
        assert!(
            !rendered.contains("super-secret-bearer"),
            "SubscriberUpdate Debug leaked the bearer: {rendered}"
        );
        assert!(rendered.contains("<redacted>"));
    }

    #[tokio::test]
    async fn update_missing_row_returns_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let result = storage
            .subscribers()
            .update(9_999, &SubscriberUpdate::default())
            .await
            .expect("update");
        assert_eq!(None, result);
    }

    #[tokio::test]
    async fn delete_removes_the_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.subscribers();
        let created = repo.create(&sample("d")).await.expect("create");
        repo.delete(created.id).await.expect("delete");
        assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
    }
}
