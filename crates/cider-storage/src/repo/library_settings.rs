//! What cider may do with the library's files on disk.
//!
//! [`LibrarySettingsRepo`] backs the singleton `library_settings` row, which
//! the `/api/library-settings` surface edits. Holds no secret. Timestamps are
//! i64 Unix seconds supplied by the caller.

use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

/// The persisted library settings — the singleton `library_settings` row.
///
/// Pure DTO: public fields per the DTO exception to *Encapsulate struct data*.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct LibrarySettings {
    /// Whether the recorded songs are brought into the folders and under the
    /// names of new downloads.
    pub tidy_music_folders: bool,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The editable fields of the library settings.
///
/// The `PUT /api/library-settings` body. Excludes `updated_at`, which the repo
/// stamps from the caller-supplied write clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibrarySettingsUpdate {
    /// Bring the recorded songs into the folders and under the names of new
    /// downloads.
    pub tidy_music_folders: bool,
}

/// Persistence for the singleton `library_settings` row. The row is seeded by
/// the migration, so [`Self::get`] always resolves.
#[derive(Debug)]
pub struct LibrarySettingsRepo<'a> {
    pool: &'a Pool,
}

impl<'a> LibrarySettingsRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Read the current settings.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn get(&self) -> Result<LibrarySettings, StorageError> {
        sqlx::query_as::<_, LibrarySettings>(
            "SELECT tidy_music_folders, updated_at FROM library_settings WHERE id = 1",
        )
        .fetch_one(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// Overwrite the settings in place, stamping `updated_at`, and return the
    /// stored row.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn put(
        &self,
        update: &LibrarySettingsUpdate,
        updated_at: i64,
    ) -> Result<LibrarySettings, StorageError> {
        sqlx::query_as::<_, LibrarySettings>(
            "UPDATE library_settings
             SET tidy_music_folders = ?1, updated_at = ?2
             WHERE id = 1
             RETURNING tidy_music_folders, updated_at",
        )
        .bind(update.tidy_music_folders)
        .bind(updated_at)
        .fetch_one(self.pool.write())
        .await
        .map_err(StorageError::from)
    }
}

#[cfg(test)]
mod tests {
    use crate::test_util::{TestStorage, storage};

    use super::{LibrarySettings, LibrarySettingsUpdate};

    #[tokio::test]
    async fn the_music_folders_are_left_alone_until_the_switch_is_stored_on() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let settings = storage.library_settings();
        let fresh = settings.get().await.expect("the seeded row reads");
        let stored = settings
            .put(
                &LibrarySettingsUpdate {
                    tidy_music_folders: true,
                },
                1_700_000_000,
            )
            .await
            .expect("the switch is stored");
        let reread = settings.get().await.expect("the row reads again");

        let on = LibrarySettings {
            tidy_music_folders: true,
            updated_at: Some(1_700_000_000),
        };
        assert_eq!(
            (
                LibrarySettings {
                    tidy_music_folders: false,
                    updated_at: None,
                },
                on.clone(),
                on,
            ),
            (fresh, stored, reread),
        );
        storage.close().await;
    }
}
