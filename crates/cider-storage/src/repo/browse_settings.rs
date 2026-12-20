//! Filesystem-browse allowed-roots settings.
//!
//! All timestamps are i64 Unix seconds supplied by the caller.

use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

/// The persisted browse settings — the singleton `browse_settings` row.
///
/// Pure DTO: public fields per the DTO exception to *Encapsulate struct data*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseSettings {
    /// The absolute base directories the picker may traverse.
    pub roots: Vec<String>,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The editable fields of the browse settings.
///
/// The `PUT /api/browse-settings` body, already validated at the API write
/// boundary. Excludes `updated_at`, which the repo stamps from the
/// caller-supplied write clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseSettingsUpdate {
    /// The absolute base directories the picker may traverse.
    pub roots: Vec<String>,
}

/// Persistence for the singleton `browse_settings` row. The row is seeded by the
/// migration, so [`Self::get`] always resolves.
#[derive(Debug)]
pub struct BrowseSettingsRepo<'a> {
    pool: &'a Pool,
}

impl<'a> BrowseSettingsRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Read the current settings. The singleton row is seeded by the migration,
    /// so this always returns a value.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::Json`] when the stored roots are not a JSON list of text.
    pub async fn get(&self) -> Result<BrowseSettings, StorageError> {
        sqlx::query_as::<_, BrowseSettingsRow>(
            "SELECT roots AS roots_json, updated_at FROM browse_settings WHERE id = 1",
        )
        .fetch_one(self.pool.read())
        .await?
        .decode()
    }

    /// Overwrite the settings in place, stamping `updated_at`, and return the
    /// stored row.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn put(
        &self,
        update: &BrowseSettingsUpdate,
        updated_at: i64,
    ) -> Result<BrowseSettings, StorageError> {
        sqlx::query_as::<_, BrowseSettingsRow>(
            "UPDATE browse_settings
             SET roots = ?1, updated_at = ?2
             WHERE id = 1
             RETURNING roots AS roots_json, updated_at",
        )
        .bind(serde_json::to_string(&update.roots)?)
        .bind(updated_at)
        .fetch_one(self.pool.write())
        .await?
        .decode()
    }
}

#[derive(FromRow)]
struct BrowseSettingsRow {
    roots_json: String,
    updated_at: Option<i64>,
}

impl BrowseSettingsRow {
    fn decode(self) -> Result<BrowseSettings, StorageError> {
        Ok(BrowseSettings {
            roots: serde_json::from_str(&self.roots_json)?,
            updated_at: self.updated_at,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use crate::error::StorageError;
    use crate::test_util::{TestStorage, storage};

    use super::BrowseSettingsUpdate;

    #[tokio::test]
    async fn fresh_row_is_an_empty_roots_list() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let settings = storage.browse_settings().get().await.expect("get");
        assert_eq!(
            Vec::<String>::new(),
            settings.roots,
            "fresh install exposes no roots"
        );
        assert_eq!(None, settings.updated_at);
        storage.close().await;
    }

    #[tokio::test]
    async fn put_overwrites_in_place_and_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let stored = storage
            .browse_settings()
            .put(
                &BrowseSettingsUpdate {
                    roots: vec!["/data/movies".to_owned(), "/mnt/media".to_owned()],
                },
                1_700_000_000,
            )
            .await
            .expect("put");
        assert_eq!(vec!["/data/movies", "/mnt/media"], stored.roots);
        assert_eq!(Some(1_700_000_000), stored.updated_at);
        let reread = storage.browse_settings().get().await.expect("get");
        assert_eq!(stored, reread);
        storage.close().await;
    }

    #[tokio::test]
    async fn stored_roots_that_are_not_a_list_of_text_fail_the_read() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query("UPDATE browse_settings SET roots = '{' WHERE id = 1")
            .execute(storage.pool().write())
            .await
            .expect("the raw roots are written");
        let read = storage.browse_settings().get().await;
        assert!(
            matches!(read, Err(StorageError::Json { .. })),
            "roots that are not a JSON list fail the read: {read:?}",
        );
        storage.close().await;
    }
}
