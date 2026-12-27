//! What cider may do with the library's files on disk.

use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

/// The persisted library settings — the singleton `library_settings` row.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct LibrarySettings {
    /// Whether the recorded songs are brought into the folders and under the
    /// names of new downloads.
    pub tidy_music_folders: bool,
    /// Whether the recorded songs are to carry cider's own names, numbers, year
    /// and ids.
    pub tag_music_files: bool,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The editable fields of the library settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibrarySettingsUpdate {
    /// Bring the recorded songs into the folders and under the names of new
    /// downloads.
    pub tidy_music_folders: bool,
    /// Write cider's own names, numbers, year and ids into the recorded songs.
    pub tag_music_files: bool,
}

/// Persistence for the singleton `library_settings` row.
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
            "SELECT tidy_music_folders, tag_music_files, updated_at
             FROM library_settings WHERE id = 1",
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
             SET tidy_music_folders = ?1, tag_music_files = ?2, updated_at = ?3
             WHERE id = 1
             RETURNING tidy_music_folders, tag_music_files, updated_at",
        )
        .bind(update.tidy_music_folders)
        .bind(update.tag_music_files)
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
    async fn the_music_is_left_alone_until_a_switch_is_stored_on_each_by_itself() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let settings = storage.library_settings();
        let fresh = settings.get().await.expect("the seeded row reads");
        let mut stored = Vec::new();
        for (at, tidy_music_folders, tag_music_files) in [(1, true, false), (2, false, true)] {
            let update = LibrarySettingsUpdate {
                tidy_music_folders,
                tag_music_files,
            };
            stored.push(
                settings
                    .put(&update, at)
                    .await
                    .expect("the switches are stored"),
            );
            stored.push(settings.get().await.expect("the row reads again"));
        }

        let untouched = LibrarySettings {
            tidy_music_folders: false,
            tag_music_files: false,
            updated_at: None,
        };
        let tidying = LibrarySettings {
            tidy_music_folders: true,
            updated_at: Some(1),
            ..untouched
        };
        let tagging = LibrarySettings {
            tag_music_files: true,
            updated_at: Some(2),
            ..untouched
        };
        assert_eq!(
            (
                untouched,
                vec![tidying.clone(), tidying, tagging.clone(), tagging]
            ),
            (fresh, stored),
        );
        storage.close().await;
    }
}
