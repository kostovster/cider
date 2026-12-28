//! Plex library-refresh settings.
//!
//! [`PlexSettingsRepo`] backs the singleton `plex_settings` row — the Plex URL,
//! token, and section names the post-import refresh reads and the
//! `/api/plex-settings` surface edits.
//!
//! The token is encrypted at rest: the repo holds an [`Encryptor`],
//! encrypts it on write into the `token_enc` BLOB and decrypts it on read.
//! Callers pass and receive plaintext and never touch ciphertext. The records
//! carry a manual redacting [`std::fmt::Debug`] (the token renders `<redacted>`)
//! and are NOT `Serialize` — the token must never leak into a log line or an API
//! response; the API layer exposes a presence flag, not the value.
//!
//! All timestamps are i64 Unix seconds supplied by the caller.

use std::fmt;

use cider_common::config::SECRET_DISPLAY;
use cider_common::crypto::Encryptor;
use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

use super::optional_secret;

/// The persisted Plex settings — the singleton `plex_settings` row with its
/// token decrypted.
///
/// Pure DTO — public fields per the DTO exception to *Encapsulate struct data* —
/// but `token` only ever holds decrypted plaintext; the ciphertext lives in the
/// DB and never escapes the repo. The manual `Debug` redacts it and the type is
/// deliberately not `Serialize`.
#[derive(Clone, PartialEq, Eq)]
pub struct PlexSettings {
    /// Base URL of the Plex server, or `None` when unconfigured (post-import
    /// refresh skipped).
    pub url: Option<String>,
    /// Decrypted Plex authentication token, or `None` when unconfigured.
    pub token: Option<String>,
    /// Movies library section id to refresh after an import.
    pub movies_section: Option<String>,
    /// TV-series library section id.
    pub series_section: Option<String>,
    /// Music library section id.
    pub music_section: Option<String>,
    /// Whether cider writes the albums' genres into Plex and gives them sharper
    /// covers.
    pub genres_and_covers: bool,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

impl PlexSettings {
    /// The update that would store these settings as they are.
    #[must_use]
    pub fn to_update(&self) -> PlexSettingsUpdate {
        PlexSettingsUpdate {
            url: self.url.clone(),
            token: self.token.clone(),
            movies_section: self.movies_section.clone(),
            series_section: self.series_section.clone(),
            music_section: self.music_section.clone(),
            genres_and_covers: self.genres_and_covers,
        }
    }
}

impl fmt::Debug for PlexSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlexSettings")
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| SECRET_DISPLAY))
            .field("movies_section", &self.movies_section)
            .field("series_section", &self.series_section)
            .field("music_section", &self.music_section)
            .field("genres_and_covers", &self.genres_and_covers)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// The editable fields of the Plex settings.
///
/// The `PUT /api/plex-settings` body, already validated at the API write
/// boundary. Excludes `updated_at`, which the repo stamps from the
/// caller-supplied write clock. A whole-row update: a `None` token stores a NULL
/// blob (unconfigured), so the omit-keeps-stored merge is the REST layer's job,
/// not this repo's.
#[derive(Clone, PartialEq, Eq)]
pub struct PlexSettingsUpdate {
    /// Base URL, or `None` to store unconfigured.
    pub url: Option<String>,
    /// Plaintext token, or `None` to store unconfigured.
    pub token: Option<String>,
    /// Movies section id.
    pub movies_section: Option<String>,
    /// Series section id.
    pub series_section: Option<String>,
    /// Music section id.
    pub music_section: Option<String>,
    /// Write the albums' genres into Plex and give them sharper covers.
    pub genres_and_covers: bool,
}

impl fmt::Debug for PlexSettingsUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlexSettingsUpdate")
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| SECRET_DISPLAY))
            .field("movies_section", &self.movies_section)
            .field("series_section", &self.series_section)
            .field("music_section", &self.music_section)
            .field("genres_and_covers", &self.genres_and_covers)
            .finish()
    }
}

#[derive(FromRow)]
struct PlexSettingsRow {
    url: Option<String>,
    token_enc: Option<Vec<u8>>,
    movies_section: Option<String>,
    series_section: Option<String>,
    music_section: Option<String>,
    genres_and_covers: bool,
    updated_at: Option<i64>,
}

/// Persistence for the singleton `plex_settings` row. The row is seeded by the
/// migration, so [`Self::get`] always resolves. The `token_enc` column is
/// encrypted at rest via the facade's [`Encryptor`].
pub struct PlexSettingsRepo<'a> {
    pool: &'a Pool,
    encryptor: &'a Encryptor,
}

impl<'a> PlexSettingsRepo<'a> {
    /// Bind a repo to `pool` and the at-rest `encryptor`.
    #[must_use]
    pub const fn new(pool: &'a Pool, encryptor: &'a Encryptor) -> Self {
        Self { pool, encryptor }
    }

    /// Read the current settings with the token decrypted. The singleton row is
    /// seeded by the migration, so this always returns a value.
    ///
    /// # Errors
    /// [`StorageError::Crypto`] on a decrypt failure, or [`StorageError::Query`]
    /// on a query failure.
    pub async fn get(&self) -> Result<PlexSettings, StorageError> {
        let row = sqlx::query_as::<_, PlexSettingsRow>(
            "SELECT url, token_enc, movies_section, series_section, music_section,
                    genres_and_covers, updated_at
             FROM plex_settings WHERE id = 1",
        )
        .fetch_one(self.pool.read())
        .await?;
        self.decrypt_row(row)
    }

    /// Overwrite the settings in place, encrypting the token, stamping
    /// `updated_at`, and return the stored (decrypted) row. With another server
    /// or music section, what cider did to the albums in the one before is
    /// forgotten.
    ///
    /// # Errors
    /// [`StorageError::Crypto`] on an encrypt/decrypt failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn put(
        &self,
        update: &PlexSettingsUpdate,
        updated_at: i64,
    ) -> Result<PlexSettings, StorageError> {
        let token_enc = optional_secret::encrypt(self.encryptor, update.token.as_deref())?;
        let mut tx = self.pool.begin_immediate().await?;
        sqlx::query!(
            "DELETE FROM plex_looks
              WHERE EXISTS (SELECT 1 FROM plex_settings
                             WHERE id = 1 AND (url IS NOT ?1 OR music_section IS NOT ?2))",
            update.url,
            update.music_section,
        )
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query_as::<_, PlexSettingsRow>(
            "UPDATE plex_settings
             SET url = ?1, token_enc = ?2, movies_section = ?3,
                 series_section = ?4, music_section = ?5, genres_and_covers = ?6,
                 updated_at = ?7
             WHERE id = 1
             RETURNING url, token_enc, movies_section, series_section,
                       music_section, genres_and_covers, updated_at",
        )
        .bind(&update.url)
        .bind(token_enc)
        .bind(&update.movies_section)
        .bind(&update.series_section)
        .bind(&update.music_section)
        .bind(update.genres_and_covers)
        .bind(updated_at)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        self.decrypt_row(row)
    }

    fn decrypt_row(&self, row: PlexSettingsRow) -> Result<PlexSettings, StorageError> {
        Ok(PlexSettings {
            url: row.url,
            token: optional_secret::decrypt(self.encryptor, row.token_enc)?,
            movies_section: row.movies_section,
            series_section: row.series_section,
            music_section: row.music_section,
            genres_and_covers: row.genres_and_covers,
            updated_at: row.updated_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use sqlx::Row as _;

    use crate::test_util::{TestStorage, storage};

    use super::PlexSettingsUpdate;

    #[tokio::test]
    async fn fresh_row_is_unconfigured() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let settings = storage.plex_settings().get().await.expect("get");
        assert_eq!(None, settings.url, "post-import refresh skipped");
        assert_eq!(None, settings.token);
        assert_eq!(None, settings.movies_section);
        assert_eq!(None, settings.series_section);
        assert_eq!(None, settings.music_section);
        assert!(!settings.genres_and_covers, "nothing is written into Plex");
        assert_eq!(None, settings.updated_at);
        storage.close().await;
    }

    #[tokio::test]
    async fn put_overwrites_in_place_and_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let stored = storage
            .plex_settings()
            .put(
                &PlexSettingsUpdate {
                    url: Some("http://127.0.0.1:32400".to_owned()),
                    token: Some("plex-secret".to_owned()),
                    movies_section: Some("1".to_owned()),
                    series_section: Some("2".to_owned()),
                    music_section: Some("3".to_owned()),
                    genres_and_covers: true,
                },
                1_700_000_000,
            )
            .await
            .expect("put");
        assert_eq!(Some("http://127.0.0.1:32400".to_owned()), stored.url);
        assert_eq!(Some("plex-secret".to_owned()), stored.token);
        assert_eq!(Some("1".to_owned()), stored.movies_section);
        assert_eq!(Some("2".to_owned()), stored.series_section);
        assert_eq!(Some("3".to_owned()), stored.music_section);
        assert!(stored.genres_and_covers);
        assert_eq!(Some(1_700_000_000), stored.updated_at);
        let reread = storage.plex_settings().get().await.expect("get");
        assert_eq!(stored, reread);
        storage.close().await;
    }

    #[tokio::test]
    async fn stored_token_is_ciphertext_not_plaintext() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .plex_settings()
            .put(
                &PlexSettingsUpdate {
                    url: Some("http://127.0.0.1:32400".to_owned()),
                    token: Some("plex-secret".to_owned()),
                    movies_section: None,
                    series_section: None,
                    music_section: None,
                    genres_and_covers: false,
                },
                1,
            )
            .await
            .expect("put");
        let blob: Vec<u8> = sqlx::query("SELECT token_enc FROM plex_settings WHERE id = 1")
            .map(|row: sqlx::sqlite::SqliteRow| row.get::<Vec<u8>, _>("token_enc"))
            .fetch_one(storage.pool().read())
            .await
            .expect("raw select");
        assert!(
            !blob
                .windows(b"plex-secret".len())
                .any(|w| w == b"plex-secret"),
            "plaintext token must not appear in the stored blob",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn whole_row_update_with_none_token_stores_null() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .plex_settings()
            .put(
                &PlexSettingsUpdate {
                    url: Some("http://127.0.0.1:32400".to_owned()),
                    token: Some("plex-secret".to_owned()),
                    movies_section: None,
                    series_section: None,
                    music_section: None,
                    genres_and_covers: false,
                },
                1,
            )
            .await
            .expect("put with token");
        let cleared = storage
            .plex_settings()
            .put(
                &PlexSettingsUpdate {
                    url: None,
                    token: None,
                    movies_section: None,
                    series_section: None,
                    music_section: None,
                    genres_and_covers: false,
                },
                2,
            )
            .await
            .expect("put clearing the token");
        assert_eq!(None, cleared.token);
        let blob: Option<Vec<u8>> = sqlx::query("SELECT token_enc FROM plex_settings WHERE id = 1")
            .map(|row: sqlx::sqlite::SqliteRow| row.get::<Option<Vec<u8>>, _>("token_enc"))
            .fetch_one(storage.pool().read())
            .await
            .expect("raw select");
        assert_eq!(None, blob, "a None token must store a NULL blob");
        storage.close().await;
    }

    #[tokio::test]
    async fn debug_redacts_the_token() {
        let update = PlexSettingsUpdate {
            url: Some("http://127.0.0.1:32400".to_owned()),
            token: Some("plex-secret".to_owned()),
            movies_section: None,
            series_section: None,
            music_section: None,
            genres_and_covers: false,
        };
        let rendered = format!("{update:?}");
        assert!(!rendered.contains("plex-secret"), "update leaked the token");
        assert!(rendered.contains("<redacted>"));

        let TestStorage { storage, dir: _dir } = storage().await;
        let stored = storage.plex_settings().put(&update, 1).await.expect("put");
        let rendered = format!("{stored:?}");
        assert!(!rendered.contains("plex-secret"), "record leaked the token");
        assert!(rendered.contains("<redacted>"));
        storage.close().await;
    }
}
