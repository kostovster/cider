//! Download-handling policy.
//!
//! [`DownloadSettingsRepo`] backs the singleton `download_settings` row — the
//! policy the import loops re-read each tick and the `/api/download-settings`
//! surface edits: whether an item a grab's import brings to its quality
//! profile's cutoff is unmonitored, on by default.
//!
//! All timestamps are i64 Unix seconds supplied by the caller.

use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

/// The persisted download policy — the singleton `download_settings` row.
///
/// Pure DTO: public fields per the DTO exception to *Encapsulate struct data*.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct DownloadSettings {
    /// Whether a movie, episode or album a grab's import brings to its quality
    /// profile's cutoff is unmonitored.
    pub unmonitor_at_cutoff: bool,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The editable fields of the download policy.
///
/// The `PUT /api/download-settings` body, already validated at the API write
/// boundary. Excludes `updated_at`, which the repo stamps from the
/// caller-supplied write clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadSettingsUpdate {
    /// Unmonitor what a grab's import brings to its quality profile's cutoff.
    pub unmonitor_at_cutoff: bool,
}

/// Persistence for the singleton `download_settings` row. The row is seeded by
/// the migration, so [`Self::get`] always resolves.
#[derive(Debug)]
pub struct DownloadSettingsRepo<'a> {
    pool: &'a Pool,
}

impl<'a> DownloadSettingsRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Read the current policy. The singleton row is seeded by the migration,
    /// so this always returns a value.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn get(&self) -> Result<DownloadSettings, StorageError> {
        sqlx::query_as::<_, DownloadSettings>(
            "SELECT unmonitor_at_cutoff, updated_at FROM download_settings WHERE id = 1",
        )
        .fetch_one(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// Overwrite the policy in place, stamping `updated_at`, and return the
    /// stored row.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn put(
        &self,
        update: &DownloadSettingsUpdate,
        updated_at: i64,
    ) -> Result<DownloadSettings, StorageError> {
        sqlx::query_as::<_, DownloadSettings>(
            "UPDATE download_settings
             SET unmonitor_at_cutoff = ?1, updated_at = ?2
             WHERE id = 1
             RETURNING unmonitor_at_cutoff, updated_at",
        )
        .bind(update.unmonitor_at_cutoff)
        .bind(updated_at)
        .fetch_one(self.pool.write())
        .await
        .map_err(StorageError::from)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use crate::test_util::{TestStorage, storage};

    use super::{DownloadSettings, DownloadSettingsUpdate};

    #[tokio::test]
    async fn a_fresh_row_unmonitors_at_cutoff() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let settings = storage.download_settings().get().await.expect("get");
        assert_eq!(
            DownloadSettings {
                unmonitor_at_cutoff: true,
                updated_at: None,
            },
            settings,
            "a fresh install unmonitors what reaches its cutoff",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn put_overwrites_in_place_and_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let stored = storage
            .download_settings()
            .put(
                &DownloadSettingsUpdate {
                    unmonitor_at_cutoff: false,
                },
                1_700_000_000,
            )
            .await
            .expect("put");
        assert_eq!(
            DownloadSettings {
                unmonitor_at_cutoff: false,
                updated_at: Some(1_700_000_000),
            },
            stored,
        );
        // A re-read returns the same row (in-place update, no second row).
        let reread = storage.download_settings().get().await.expect("get");
        assert_eq!(stored, reread);
        storage.close().await;
    }
}
