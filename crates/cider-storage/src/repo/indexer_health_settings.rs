//! Background indexer health-reprobe cadence.
//!
//! [`IndexerHealthSettingsRepo`] backs the singleton `indexer_health_settings`
//! row — the cadence the background health re-probe loop re-reads and the
//! `/api/indexer-settings` surface edits. Holds no secret.
//!
//! The cadence is a [`Cadence`], and a row stored below its floor reads at the
//! floor. Timestamps are i64 Unix seconds supplied by the caller.

use cider_common::cadence::{self, Cadence};
use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

/// The persisted indexer-health settings — the singleton
/// `indexer_health_settings` row.
///
/// Pure DTO: public fields per the DTO exception to *Encapsulate struct data*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerHealthSettings {
    /// Interval the background health re-probe loop runs.
    pub health_reprobe_secs: Cadence,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The editable fields of the indexer-health settings.
///
/// The `PUT /api/indexer-settings` body, already validated at the API write
/// boundary. Excludes `updated_at`, which the repo stamps from the
/// caller-supplied write clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerHealthSettingsUpdate {
    /// Health re-probe interval.
    pub health_reprobe_secs: Cadence,
}

/// Persistence for the singleton `indexer_health_settings` row. The row is
/// seeded by the migration, so [`Self::get`] always resolves.
#[derive(Debug)]
pub struct IndexerHealthSettingsRepo<'a> {
    pool: &'a Pool,
}

impl<'a> IndexerHealthSettingsRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Read the current settings. The singleton row is seeded by the migration,
    /// so this always returns a value.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn get(&self) -> Result<IndexerHealthSettings, StorageError> {
        sqlx::query_as::<_, IndexerHealthRow>(
            "SELECT health_reprobe_secs, updated_at
             FROM indexer_health_settings WHERE id = 1",
        )
        .fetch_one(self.pool.read())
        .await
        .map(IndexerHealthRow::decode)
        .map_err(StorageError::from)
    }

    /// Overwrite the settings in place, stamping `updated_at`, and return the
    /// stored row.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn put(
        &self,
        update: &IndexerHealthSettingsUpdate,
        updated_at: i64,
    ) -> Result<IndexerHealthSettings, StorageError> {
        sqlx::query_as::<_, IndexerHealthRow>(
            "UPDATE indexer_health_settings
             SET health_reprobe_secs = ?1, updated_at = ?2
             WHERE id = 1
             RETURNING health_reprobe_secs, updated_at",
        )
        .bind(update.health_reprobe_secs.secs())
        .bind(updated_at)
        .fetch_one(self.pool.write())
        .await
        .map(IndexerHealthRow::decode)
        .map_err(StorageError::from)
    }
}

#[derive(FromRow)]
struct IndexerHealthRow {
    health_reprobe_secs: i64,
    updated_at: Option<i64>,
}

impl IndexerHealthRow {
    fn decode(self) -> IndexerHealthSettings {
        IndexerHealthSettings {
            health_reprobe_secs: Cadence::from_row(
                self.health_reprobe_secs,
                cadence::HEALTH_REPROBE,
            ),
            updated_at: self.updated_at,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_common::cadence::{self, Cadence};

    use crate::test_util::{TestStorage, storage};

    use super::{IndexerHealthSettings, IndexerHealthSettingsUpdate};

    #[tokio::test]
    async fn fresh_row_carries_the_shipped_default() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let settings = storage.indexer_health_settings().get().await.expect("get");
        assert_eq!(900, settings.health_reprobe_secs.secs());
        assert_eq!(None, settings.updated_at);
        storage.close().await;
    }

    #[tokio::test]
    async fn put_overwrites_in_place_and_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let stored = storage
            .indexer_health_settings()
            .put(
                &IndexerHealthSettingsUpdate {
                    health_reprobe_secs: Cadence::from_request(300, cadence::HEALTH_REPROBE)
                        .expect("a valid cadence"),
                },
                1_700_000_000,
            )
            .await
            .expect("put");
        assert_eq!(300, stored.health_reprobe_secs.secs());
        assert_eq!(Some(1_700_000_000), stored.updated_at);
        let reread = storage.indexer_health_settings().get().await.expect("get");
        assert_eq!(stored, reread);
        storage.close().await;
    }

    #[tokio::test]
    async fn get_floors_a_row_stored_below_its_floor() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query("UPDATE indexer_health_settings SET health_reprobe_secs = 1 WHERE id = 1")
            .execute(storage.pool().write())
            .await
            .expect("a sub-floor row is stored around the API");
        assert_eq!(
            IndexerHealthSettings {
                health_reprobe_secs: cadence::HEALTH_REPROBE.floor(),
                updated_at: None,
            },
            storage.indexer_health_settings().get().await.expect("get"),
            "the re-probe cadence reads at its floor"
        );
        storage.close().await;
    }
}
