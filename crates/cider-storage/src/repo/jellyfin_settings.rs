//! The singleton Jellyfin settings row.
//!
//! [`JellyfinSettingsRepo`] reads and overwrites it. Callers pass and receive
//! the API key in plaintext; it is never stored in plaintext.
//! [`JellyfinSettings`] and [`JellyfinSettingsUpdate`] show the key as
//! `<redacted>` in `Debug` and are not `Serialize`.
//!
//! Timestamps are i64 Unix seconds.

use std::fmt;

use cider_common::config::SECRET_DISPLAY;
use cider_common::crypto::Encryptor;
use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

use super::optional_secret;

/// The stored Jellyfin settings, with the API key in plaintext.
///
/// `Debug` shows the API key as `<redacted>`.
#[derive(Clone, PartialEq, Eq)]
pub struct JellyfinSettings {
    /// Base URL of the Jellyfin server, or `None` when unconfigured.
    pub url: Option<String>,
    /// The API key, or `None` when unconfigured.
    pub api_key: Option<String>,
    /// Last write time, Unix seconds, or `None` when never written.
    pub updated_at: Option<i64>,
}

impl JellyfinSettings {
    /// The update that would store these settings as they are.
    #[must_use]
    pub fn to_update(&self) -> JellyfinSettingsUpdate {
        JellyfinSettingsUpdate {
            url: self.url.clone(),
            api_key: self.api_key.clone(),
        }
    }
}

impl fmt::Debug for JellyfinSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JellyfinSettings")
            .field("url", &self.url)
            .field("api_key", &self.api_key.as_ref().map(|_key| SECRET_DISPLAY))
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// The settings [`JellyfinSettingsRepo::put`] writes, every field as given.
///
/// `Debug` shows the API key as `<redacted>`.
#[derive(Clone, PartialEq, Eq)]
pub struct JellyfinSettingsUpdate {
    /// Base URL, or `None` to store unconfigured.
    pub url: Option<String>,
    /// The API key, or `None` to store unconfigured.
    pub api_key: Option<String>,
}

impl fmt::Debug for JellyfinSettingsUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JellyfinSettingsUpdate")
            .field("url", &self.url)
            .field("api_key", &self.api_key.as_ref().map(|_key| SECRET_DISPLAY))
            .finish()
    }
}

/// Reads and overwrites the singleton `jellyfin_settings` row.
pub struct JellyfinSettingsRepo<'pool> {
    pool: &'pool Pool,
    encryptor: &'pool Encryptor,
}

impl<'pool> JellyfinSettingsRepo<'pool> {
    /// A repo over `pool` that stores the API key under `encryptor`.
    #[must_use]
    pub const fn new(pool: &'pool Pool, encryptor: &'pool Encryptor) -> Self {
        Self { pool, encryptor }
    }

    /// The current settings.
    ///
    /// # Errors
    /// [`StorageError::Crypto`] when the stored API key does not decrypt under
    /// this instance's key or is not UTF-8, or [`StorageError::Query`] on a
    /// query failure.
    pub async fn get(&self) -> Result<JellyfinSettings, StorageError> {
        let row = sqlx::query_as::<_, JellyfinSettingsRow>(
            "SELECT url, api_key_enc, updated_at FROM jellyfin_settings WHERE id = 1",
        )
        .fetch_one(self.pool.read())
        .await?;
        self.decrypt_row(row)
    }

    /// Overwrite the settings with `update`, record `updated_at` as the write
    /// time, and return the stored settings.
    ///
    /// # Errors
    /// [`StorageError::Crypto`] on an encrypt/decrypt failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn put(
        &self,
        update: &JellyfinSettingsUpdate,
        updated_at: i64,
    ) -> Result<JellyfinSettings, StorageError> {
        let api_key_enc = optional_secret::encrypt(self.encryptor, update.api_key.as_deref())?;
        let row = sqlx::query_as::<_, JellyfinSettingsRow>(
            "UPDATE jellyfin_settings
             SET url = ?1, api_key_enc = ?2, updated_at = ?3
             WHERE id = 1
             RETURNING url, api_key_enc, updated_at",
        )
        .bind(&update.url)
        .bind(api_key_enc)
        .bind(updated_at)
        .fetch_one(self.pool.write())
        .await?;
        self.decrypt_row(row)
    }

    fn decrypt_row(&self, row: JellyfinSettingsRow) -> Result<JellyfinSettings, StorageError> {
        Ok(JellyfinSettings {
            url: row.url,
            api_key: optional_secret::decrypt(self.encryptor, row.api_key_enc)?,
            updated_at: row.updated_at,
        })
    }
}

#[derive(FromRow)]
struct JellyfinSettingsRow {
    url: Option<String>,
    api_key_enc: Option<Vec<u8>>,
    updated_at: Option<i64>,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_common::crypto::{CryptoError, Encryptor};
    use sqlx::Row as _;
    use sqlx::sqlite::SqliteRow;

    use crate::Storage;
    use crate::error::StorageError;
    use crate::test_util::{TestStorage, storage};

    use super::{JellyfinSettings, JellyfinSettingsUpdate};

    #[tokio::test]
    async fn a_fresh_database_reads_the_unconfigured_seeded_row() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let settings = storage
            .jellyfin_settings()
            .get()
            .await
            .expect("the seeded row reads");

        assert_eq!(
            JellyfinSettings {
                url: None,
                api_key: None,
                updated_at: None,
            },
            settings,
            "the seeded row has no URL, no API key and was never written",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn put_round_trips_the_url_and_the_api_key() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let stored = storage
            .jellyfin_settings()
            .put(&connected(), 1_700_000_000)
            .await
            .expect("the put is stored");
        let reread = storage
            .jellyfin_settings()
            .get()
            .await
            .expect("the stored row reads back");

        assert_eq!(
            (
                JellyfinSettings {
                    url: Some("http://127.0.0.1:8096".to_owned()),
                    api_key: Some("jellyfin-secret".to_owned()),
                    updated_at: Some(1_700_000_000),
                },
                stored.clone(),
            ),
            (stored, reread),
            "put returns the plaintext URL and API key, and a re-read matches it",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_api_key_is_stored_encrypted() {
        let TestStorage { storage, dir } = storage().await;
        storage
            .jellyfin_settings()
            .put(&connected(), 1)
            .await
            .expect("the put is stored");

        let blob = stored_api_key_blob(&storage)
            .await
            .expect("the stored row holds an api_key_enc blob");
        let instance = Encryptor::load(dir.path()).expect("the instance key loads");
        let decrypted = instance
            .decrypt(&blob)
            .expect("the blob decrypts under the instance key")
            .to_vec();

        assert_eq!(
            (false, b"jellyfin-secret".to_vec()),
            (
                blob.windows(b"jellyfin-secret".len())
                    .any(|window| window == b"jellyfin-secret"),
                decrypted,
            ),
            "the stored api_key_enc carries no plaintext and decrypts to the key under the \
             instance Encryptor",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_none_api_key_stores_null() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .jellyfin_settings()
            .put(&connected(), 1)
            .await
            .expect("the put with a key is stored");

        let cleared = storage
            .jellyfin_settings()
            .put(
                &JellyfinSettingsUpdate {
                    url: None,
                    api_key: None,
                },
                2,
            )
            .await
            .expect("the put clearing the key is stored");

        assert_eq!(
            (
                JellyfinSettings {
                    url: None,
                    api_key: None,
                    updated_at: Some(2),
                },
                None,
            ),
            (cleared, stored_api_key_blob(&storage).await),
            "a whole-row update with no URL and no key stores NULL for both",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn debug_redacts_the_api_key() {
        let update = connected();
        let TestStorage { storage, dir: _dir } = storage().await;
        let stored = storage
            .jellyfin_settings()
            .put(&update, 1)
            .await
            .expect("the put is stored");

        let rendered = [format!("{update:?}"), format!("{stored:?}")];

        assert_eq!(
            [(false, true, true), (false, true, true)],
            rendered.map(|text| (
                text.contains("jellyfin-secret"),
                text.contains("<redacted>"),
                text.contains("http://127.0.0.1:8096"),
            )),
            "the update and the record show the URL and redact the API key",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn put_stamps_updated_at_from_the_write_clock() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let first = storage
            .jellyfin_settings()
            .put(&connected(), 1_700_000_000)
            .await
            .expect("the first put is stored");
        let second = storage
            .jellyfin_settings()
            .put(&connected(), 1_700_000_060)
            .await
            .expect("the second put is stored");

        // Only `updated_at` is under test; the URL and key are the same in both
        // puts and covered by `put_round_trips_the_url_and_the_api_key`.
        assert_eq!(
            (Some(1_700_000_000), Some(1_700_000_060)),
            (first.updated_at, second.updated_at),
            "each put stamps updated_at with the caller's write clock",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn get_reports_a_crypto_error_for_a_blob_that_does_not_decrypt() {
        let TestStorage { storage, dir: _dir } = storage().await;
        write_api_key_blob(&storage, vec![0; 64]).await;

        let read = storage.jellyfin_settings().get().await;

        assert!(
            matches!(
                read,
                Err(StorageError::Crypto {
                    source: CryptoError::Decryption
                })
            ),
            "a stored api_key_enc that fails authentication reads as a decryption error, \
             got {read:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn get_reports_a_crypto_error_for_a_key_that_is_not_utf8() {
        let TestStorage { storage, dir } = storage().await;
        let instance = Encryptor::load(dir.path()).expect("the instance key loads");
        let blob = instance
            .encrypt(&[0xff, 0xfe])
            .expect("the non-UTF-8 bytes encrypt");
        write_api_key_blob(&storage, blob).await;

        let read = storage.jellyfin_settings().get().await;

        assert!(
            matches!(
                read,
                Err(StorageError::Crypto {
                    source: CryptoError::Decryption
                })
            ),
            "a stored api_key_enc that decrypts to bytes that are not UTF-8 reads as a \
             decryption error, got {read:?}",
        );
        storage.close().await;
    }

    fn connected() -> JellyfinSettingsUpdate {
        JellyfinSettingsUpdate {
            url: Some("http://127.0.0.1:8096".to_owned()),
            api_key: Some("jellyfin-secret".to_owned()),
        }
    }

    async fn stored_api_key_blob(storage: &Storage) -> Option<Vec<u8>> {
        sqlx::query("SELECT api_key_enc FROM jellyfin_settings WHERE id = 1")
            .map(|row: SqliteRow| row.get::<Option<Vec<u8>>, _>("api_key_enc"))
            .fetch_one(storage.pool().read())
            .await
            .expect("the singleton row reads raw")
    }

    async fn write_api_key_blob(storage: &Storage, blob: Vec<u8>) {
        sqlx::query("UPDATE jellyfin_settings SET api_key_enc = ?1 WHERE id = 1")
            .bind(blob)
            .execute(storage.pool().write())
            .await
            .expect("the raw blob is written");
    }
}
