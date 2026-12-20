//! Persisted tracker-session store.
//!
//! Holds one live authenticated session per indexer, an opaque cookie jar,
//! encrypted at rest via
//! the [`Encryptor`]. Storage treats the jar as **opaque bytes**:
//! it does not depend on `cider-indexers` and knows nothing of the jar's
//! structure. `ON DELETE CASCADE` on the FK ties a session's lifetime to its
//! indexer.

use std::fmt;

use cider_common::config::SECRET_DISPLAY;
use cider_common::crypto::Encryptor;

use crate::error::StorageError;
use crate::pool::Pool;

/// A decrypted tracker session: opaque session bytes plus an optional expiry.
///
/// Pure DTO — public fields per the DTO exception to *Encapsulate struct
/// data* — but `session` only ever holds the decrypted opaque jar; the
/// ciphertext lives in the DB and never escapes the repo. A live jar is
/// sensitive, so `Debug` redacts the bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct TrackerSession {
    /// Owning indexer id (the table's primary key).
    pub indexer_id: i64,
    /// Decrypted opaque session bytes (the serialized cookie jar).
    pub session: Vec<u8>,
    /// Expiry, Unix seconds, or `None` if no known expiry.
    pub expires_at: Option<i64>,
}

impl fmt::Debug for TrackerSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrackerSession")
            .field("indexer_id", &self.indexer_id)
            .field("session", &SECRET_DISPLAY)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

struct TrackerSessionRow {
    indexer_id: i64,
    session_enc: Vec<u8>,
    expires_at: Option<i64>,
}

/// Persistence for the `tracker_sessions` table. Holds the [`Encryptor`] so
/// `session_enc` is transparently encrypted on write and decrypted on read.
pub struct TrackerSessionRepo<'a> {
    pool: &'a Pool,
    encryptor: &'a Encryptor,
}

impl<'a> TrackerSessionRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool, encryptor: &'a Encryptor) -> Self {
        Self { pool, encryptor }
    }

    /// Insert or replace the session for `indexer_id`. The opaque
    /// `session_plain` bytes are encrypted into `session_enc`; `now` is the
    /// caller-supplied write time (Unix seconds).
    ///
    /// # Errors
    /// Returns [`StorageError::Crypto`] if encryption fails, or
    /// [`StorageError::Query`] on any query failure (e.g. an FK violation
    /// when `indexer_id` does not exist).
    pub async fn upsert(
        &self,
        indexer_id: i64,
        session_plain: &[u8],
        expires_at: Option<i64>,
        now: i64,
    ) -> Result<(), StorageError> {
        let session_enc = self.encryptor.encrypt(session_plain)?;
        sqlx::query!(
            "INSERT INTO tracker_sessions (indexer_id, session_enc, expires_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(indexer_id) DO UPDATE
                 SET session_enc = ?2, expires_at = ?3, updated_at = ?4",
            indexer_id,
            session_enc,
            expires_at,
            now,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Fetch the session for `indexer_id`, or `None` if absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Crypto`] if decryption fails, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn get(&self, indexer_id: i64) -> Result<Option<TrackerSession>, StorageError> {
        let row = sqlx::query_as!(
            TrackerSessionRow,
            r#"SELECT
                   indexer_id AS "indexer_id!: i64",
                   session_enc AS "session_enc!: Vec<u8>",
                   expires_at AS "expires_at?: i64"
               FROM tracker_sessions WHERE indexer_id = ?1"#,
            indexer_id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(|row| self.decrypt_row(&row)).transpose()
    }

    /// Delete the session for `indexer_id` (no-op if absent).
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn delete(&self, indexer_id: i64) -> Result<(), StorageError> {
        sqlx::query!(
            "DELETE FROM tracker_sessions WHERE indexer_id = ?1",
            indexer_id
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    fn decrypt_row(&self, row: &TrackerSessionRow) -> Result<TrackerSession, StorageError> {
        let session = self.encryptor.decrypt(&row.session_enc)?.to_vec();
        Ok(TrackerSession {
            indexer_id: row.indexer_id,
            session,
            expires_at: row.expires_at,
        })
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::TrackerSession;
    use crate::repo::NewIndexer;
    use crate::storage::Storage;
    use crate::test_util::{self, TestStorage, storage};
    use cider_core::{IndexerAuth, TrackerKind};
    use sqlx::Row as _;
    use tempfile::TempDir;

    async fn storage_with_indexer() -> (Storage, TempDir, i64) {
        let TestStorage { storage, dir } = storage().await;
        let indexer = storage
            .indexers()
            .create(&NewIndexer {
                name: "tracker".to_owned(),
                kind: TrackerKind::Newznab,
                url: "https://t.example".to_owned(),
                auth: IndexerAuth::None,
                categories: test_util::categories(&[2040]),
                enabled: true,
                priority: 1,
                timeout_secs: None,
                created_at: 1,
            })
            .await
            .expect("create indexer");
        (storage, dir, indexer.id)
    }

    #[tokio::test]
    async fn upsert_then_get_round_trips() {
        let (storage, _dir, id) = storage_with_indexer().await;
        let repo = storage.tracker_sessions();
        repo.upsert(id, b"cookie-jar-bytes", Some(9_999), 100)
            .await
            .expect("upsert");
        let loaded = repo.get(id).await.expect("get").expect("some");
        assert_eq!(
            TrackerSession {
                indexer_id: id,
                session: b"cookie-jar-bytes".to_vec(),
                expires_at: Some(9_999),
            },
            loaded,
        );
    }

    #[tokio::test]
    async fn stored_session_is_ciphertext_not_plaintext() {
        let (storage, _dir, id) = storage_with_indexer().await;
        let repo = storage.tracker_sessions();
        repo.upsert(id, b"secret-jar", None, 100)
            .await
            .expect("upsert");
        let blob: Vec<u8> =
            sqlx::query("SELECT session_enc FROM tracker_sessions WHERE indexer_id = ?1")
                .bind(id)
                .map(|row: sqlx::sqlite::SqliteRow| row.get::<Vec<u8>, _>("session_enc"))
                .fetch_one(storage.pool().read())
                .await
                .expect("raw select");
        assert!(
            !blob
                .windows(b"secret-jar".len())
                .any(|w| w == b"secret-jar"),
            "plaintext must not appear in the stored blob",
        );
    }

    #[tokio::test]
    async fn upsert_replaces_existing() {
        let (storage, _dir, id) = storage_with_indexer().await;
        let repo = storage.tracker_sessions();
        repo.upsert(id, b"first", Some(1), 100)
            .await
            .expect("first upsert");
        repo.upsert(id, b"second", Some(2), 200)
            .await
            .expect("second upsert");
        let loaded = repo.get(id).await.expect("get").expect("some");
        assert_eq!(b"second".to_vec(), loaded.session);
        assert_eq!(Some(2), loaded.expires_at);
    }

    #[tokio::test]
    async fn expiry_persisted_as_supplied() {
        let (storage, _dir, id) = storage_with_indexer().await;
        let repo = storage.tracker_sessions();
        repo.upsert(id, b"x", None, 100).await.expect("upsert");
        let loaded = repo.get(id).await.expect("get").expect("some");
        assert_eq!(None, loaded.expires_at);
    }

    #[tokio::test]
    async fn delete_removes_the_session() {
        let (storage, _dir, id) = storage_with_indexer().await;
        let repo = storage.tracker_sessions();
        repo.upsert(id, b"x", None, 100).await.expect("upsert");
        repo.delete(id).await.expect("delete");
        assert_eq!(None, repo.get(id).await.expect("get"));
    }

    #[tokio::test]
    async fn get_missing_returns_none() {
        let (storage, _dir, _id) = storage_with_indexer().await;
        let repo = storage.tracker_sessions();
        assert_eq!(None, repo.get(424_242).await.expect("get"));
    }

    #[tokio::test]
    async fn debug_redacts_session_bytes() {
        let session = TrackerSession {
            indexer_id: 1,
            session: b"super-secret-jar".to_vec(),
            expires_at: Some(5),
        };
        let rendered = format!("{session:?}");
        assert!(
            !rendered.contains("super-secret-jar"),
            "TrackerSession Debug leaked the jar: {rendered}"
        );
        assert!(rendered.contains("<redacted>"));
    }

    #[tokio::test]
    async fn session_cascades_when_indexer_deleted() {
        let (storage, _dir, id) = storage_with_indexer().await;
        storage
            .tracker_sessions()
            .upsert(id, b"x", None, 100)
            .await
            .expect("upsert");
        storage.indexers().delete(id).await.expect("delete indexer");
        assert_eq!(
            None,
            storage.tracker_sessions().get(id).await.expect("get"),
            "session must cascade-delete with its indexer",
        );
    }
}
