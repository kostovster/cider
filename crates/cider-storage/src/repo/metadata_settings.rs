//! Metadata-provider settings: the singleton `metadata_settings` row.
//!
//! The row holds the TMDB key and region and the MusicBrainz User-Agent; the
//! TMDB key is encrypted at rest, and callers pass and read it in plaintext.
//! The `[metadata.*].base_url` overrides stay in the TOML, not here.

use std::fmt;

use cider_common::config::SECRET_DISPLAY;
use cider_common::crypto::Encryptor;
use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

use super::optional_secret;

/// The persisted metadata settings — the singleton `metadata_settings` row with
/// its provider key decrypted.
///
/// Pure DTO — public fields per the DTO exception to *Encapsulate struct data* —
/// but the key only ever holds decrypted plaintext; the ciphertext lives in the
/// DB and never escapes the repo. The manual `Debug` redacts it and the type is
/// deliberately not `Serialize`.
#[derive(Clone, PartialEq, Eq)]
pub struct MetadataSettings {
    /// Decrypted TMDB API v3 key, or `None` when unconfigured (movie surface
    /// fails closed).
    pub tmdb_api_key: Option<String>,
    /// Region (ISO 3166-1 alpha-2) whose release dates fill the availability
    /// fields. Seeded `US`.
    pub tmdb_region: String,
    /// MusicBrainz User-Agent, or `None` when unconfigured (music surface fails
    /// closed rather than reach MusicBrainz with a banned default UA).
    pub musicbrainz_user_agent: Option<String>,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

impl MetadataSettings {
    /// The update that would store these settings as they are.
    #[must_use]
    pub fn to_update(&self) -> MetadataSettingsUpdate {
        MetadataSettingsUpdate {
            tmdb_api_key: self.tmdb_api_key.clone(),
            tmdb_region: self.tmdb_region.clone(),
            musicbrainz_user_agent: self.musicbrainz_user_agent.clone(),
        }
    }
}

impl fmt::Debug for MetadataSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetadataSettings")
            .field(
                "tmdb_api_key",
                &self.tmdb_api_key.as_ref().map(|_| SECRET_DISPLAY),
            )
            .field("tmdb_region", &self.tmdb_region)
            .field("musicbrainz_user_agent", &self.musicbrainz_user_agent)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// The editable fields of the metadata settings.
///
/// The `PUT /api/metadata-settings` body, already validated at the API write
/// boundary. Excludes `updated_at`, which the repo stamps from the
/// caller-supplied write clock. A whole-row update: a `None` key stores a NULL
/// blob (unconfigured), so the omit-keeps-stored merge is the REST layer's job,
/// not this repo's.
#[derive(Clone, PartialEq, Eq)]
pub struct MetadataSettingsUpdate {
    /// Plaintext TMDB key, or `None` to store unconfigured.
    pub tmdb_api_key: Option<String>,
    /// TMDB region.
    pub tmdb_region: String,
    /// MusicBrainz User-Agent, or `None` to store unconfigured.
    pub musicbrainz_user_agent: Option<String>,
}

impl fmt::Debug for MetadataSettingsUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetadataSettingsUpdate")
            .field(
                "tmdb_api_key",
                &self.tmdb_api_key.as_ref().map(|_| SECRET_DISPLAY),
            )
            .field("tmdb_region", &self.tmdb_region)
            .field("musicbrainz_user_agent", &self.musicbrainz_user_agent)
            .finish()
    }
}

#[derive(FromRow)]
struct MetadataSettingsRow {
    tmdb_api_key_enc: Option<Vec<u8>>,
    tmdb_region: String,
    musicbrainz_user_agent: Option<String>,
    updated_at: Option<i64>,
}

/// Persistence for the singleton `metadata_settings` row. The row is seeded by
/// the migration, so [`Self::get`] always resolves. The `_enc` column is
/// encrypted at rest via the facade's [`Encryptor`].
pub struct MetadataSettingsRepo<'a> {
    pool: &'a Pool,
    encryptor: &'a Encryptor,
}

impl<'a> MetadataSettingsRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool, encryptor: &'a Encryptor) -> Self {
        Self { pool, encryptor }
    }

    /// Read the current settings with the provider key decrypted. The singleton
    /// row is seeded by the migration, so this always returns a value.
    ///
    /// # Errors
    /// [`StorageError::Crypto`] on a decrypt failure, or [`StorageError::Query`]
    /// on a query failure.
    pub async fn get(&self) -> Result<MetadataSettings, StorageError> {
        let row = sqlx::query_as::<_, MetadataSettingsRow>(
            "SELECT tmdb_api_key_enc, tmdb_region, musicbrainz_user_agent, updated_at
             FROM metadata_settings WHERE id = 1",
        )
        .fetch_one(self.pool.read())
        .await?;
        self.decrypt_row(row)
    }

    /// Overwrite the settings in place, encrypting the provider key, stamping
    /// `updated_at`, and return the stored (decrypted) row.
    ///
    /// # Errors
    /// [`StorageError::Crypto`] on an encrypt/decrypt failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn put(
        &self,
        update: &MetadataSettingsUpdate,
        updated_at: i64,
    ) -> Result<MetadataSettings, StorageError> {
        let row = sqlx::query_as::<_, MetadataSettingsRow>(
            "UPDATE metadata_settings
             SET tmdb_api_key_enc = ?1, tmdb_region = ?2, musicbrainz_user_agent = ?3,
                 updated_at = ?4
             WHERE id = 1
             RETURNING tmdb_api_key_enc, tmdb_region, musicbrainz_user_agent, updated_at",
        )
        .bind(optional_secret::encrypt(
            self.encryptor,
            update.tmdb_api_key.as_deref(),
        )?)
        .bind(&update.tmdb_region)
        .bind(&update.musicbrainz_user_agent)
        .bind(updated_at)
        .fetch_one(self.pool.write())
        .await?;
        self.decrypt_row(row)
    }

    fn decrypt_row(&self, row: MetadataSettingsRow) -> Result<MetadataSettings, StorageError> {
        Ok(MetadataSettings {
            tmdb_api_key: optional_secret::decrypt(self.encryptor, row.tmdb_api_key_enc)?,
            tmdb_region: row.tmdb_region,
            musicbrainz_user_agent: row.musicbrainz_user_agent,
            updated_at: row.updated_at,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use sqlx::Row as _;

    use crate::test_util::{TestStorage, storage};

    use super::MetadataSettingsUpdate;

    #[tokio::test]
    async fn fresh_row_is_unconfigured_with_us_region() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let settings = storage.metadata_settings().get().await.expect("get");
        assert_eq!(None, settings.tmdb_api_key, "movie surface fails closed");
        assert_eq!("US", settings.tmdb_region);
        assert_eq!(None, settings.musicbrainz_user_agent);
        assert_eq!(None, settings.updated_at);
        storage.close().await;
    }

    #[tokio::test]
    async fn put_overwrites_in_place_and_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let stored = storage
            .metadata_settings()
            .put(
                &MetadataSettingsUpdate {
                    tmdb_api_key: Some("tmdb-secret".to_owned()),
                    tmdb_region: "GB".to_owned(),
                    musicbrainz_user_agent: Some("cider/0.1 (you@example.com)".to_owned()),
                },
                1_700_000_000,
            )
            .await
            .expect("put");
        assert_eq!(Some("tmdb-secret".to_owned()), stored.tmdb_api_key);
        assert_eq!("GB", stored.tmdb_region);
        assert_eq!(
            Some("cider/0.1 (you@example.com)".to_owned()),
            stored.musicbrainz_user_agent,
        );
        assert_eq!(Some(1_700_000_000), stored.updated_at);
        let reread = storage.metadata_settings().get().await.expect("get");
        assert_eq!(stored, reread);
        storage.close().await;
    }

    #[tokio::test]
    async fn the_stored_key_is_ciphertext_not_plaintext() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .metadata_settings()
            .put(
                &MetadataSettingsUpdate {
                    tmdb_api_key: Some("tmdb-secret".to_owned()),
                    tmdb_region: "US".to_owned(),
                    musicbrainz_user_agent: None,
                },
                1,
            )
            .await
            .expect("put");
        let blob: Vec<u8> =
            sqlx::query("SELECT tmdb_api_key_enc FROM metadata_settings WHERE id = 1")
                .map(|row: sqlx::sqlite::SqliteRow| row.get::<Vec<u8>, _>("tmdb_api_key_enc"))
                .fetch_one(storage.pool().read())
                .await
                .expect("raw select");
        assert!(
            !blob
                .windows(b"tmdb-secret".len())
                .any(|w| w == b"tmdb-secret"),
            "plaintext TMDB key must not appear in the stored blob",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn whole_row_update_with_none_key_stores_null() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .metadata_settings()
            .put(
                &MetadataSettingsUpdate {
                    tmdb_api_key: Some("tmdb-secret".to_owned()),
                    tmdb_region: "US".to_owned(),
                    musicbrainz_user_agent: None,
                },
                1,
            )
            .await
            .expect("put with key");
        let cleared = storage
            .metadata_settings()
            .put(
                &MetadataSettingsUpdate {
                    tmdb_api_key: None,
                    tmdb_region: "US".to_owned(),
                    musicbrainz_user_agent: None,
                },
                2,
            )
            .await
            .expect("put clearing the key");
        assert_eq!(None, cleared.tmdb_api_key);
        let blob: Option<Vec<u8>> =
            sqlx::query("SELECT tmdb_api_key_enc FROM metadata_settings WHERE id = 1")
                .map(|row: sqlx::sqlite::SqliteRow| {
                    row.get::<Option<Vec<u8>>, _>("tmdb_api_key_enc")
                })
                .fetch_one(storage.pool().read())
                .await
                .expect("raw select");
        assert_eq!(None, blob, "a None key must store a NULL blob");
        storage.close().await;
    }

    #[tokio::test]
    async fn debug_redacts_the_provider_key() {
        let update = MetadataSettingsUpdate {
            tmdb_api_key: Some("tmdb-secret".to_owned()),
            tmdb_region: "US".to_owned(),
            musicbrainz_user_agent: None,
        };
        let rendered = format!("{update:?}");
        assert!(!rendered.contains("tmdb-secret"), "update leaked TMDB key");
        assert!(rendered.contains("<redacted>"));

        let TestStorage { storage, dir: _dir } = storage().await;
        let stored = storage
            .metadata_settings()
            .put(&update, 1)
            .await
            .expect("put");
        let rendered = format!("{stored:?}");
        assert!(!rendered.contains("tmdb-secret"), "record leaked TMDB key");
        assert!(rendered.contains("<redacted>"));
        storage.close().await;
    }
}
