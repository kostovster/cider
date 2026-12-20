//! Webhook event-bus + background-loop cadence settings.
//!
//! [`WebhooksSettingsRepo`] backs the singleton `webhooks_settings` row the
//! event bus and background loops re-read and `/api/webhooks-settings` edits.
//! Holds no secret. A [`Cadence`] stored below its floor reads at the floor.

use cider_common::cadence::{self, Cadence};
use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

/// The persisted webhook settings — the singleton `webhooks_settings` row.
///
/// Pure DTO: public fields per the DTO exception to *Encapsulate struct data*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhooksSettings {
    /// Concurrent delivery-attempt count for the event bus.
    pub workers: i64,
    /// Permit private (RFC 1918 / ULA / CGN) webhook targets; loopback /
    /// link-local / cloud-metadata stay rejected regardless. `false` is
    /// default-deny.
    pub allow_private: bool,
    /// Interval the import loop polls the download client for completed
    /// downloads.
    pub import_poll_secs: Cadence,
    /// Interval the TV RSS sync loop runs.
    pub rss_sync_secs: Cadence,
    /// Minimum gap between two full RSS re-searches of one series.
    pub rss_min_recheck_secs: i64,
    /// Minimum gap between two scheduled episode-list syncs of one series.
    pub episode_sync_horizon_secs: i64,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The editable fields of the webhook settings.
///
/// The `PUT /api/webhooks-settings` body, already validated at the API write
/// boundary. Excludes `updated_at`, which the repo stamps from the
/// caller-supplied write clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhooksSettingsUpdate {
    /// Concurrent delivery-attempt count.
    pub workers: i64,
    /// Private-target policy (default-deny when `false`).
    pub allow_private: bool,
    /// Import-loop poll cadence.
    pub import_poll_secs: Cadence,
    /// RSS-sync loop cadence.
    pub rss_sync_secs: Cadence,
    /// Per-series RSS re-search floor.
    pub rss_min_recheck_secs: i64,
    /// Per-series episode-sync horizon.
    pub episode_sync_horizon_secs: i64,
}

/// Persistence for the singleton `webhooks_settings` row. The row is seeded by
/// the migration, so [`Self::get`] always resolves.
#[derive(Debug)]
pub struct WebhooksSettingsRepo<'a> {
    pool: &'a Pool,
}

impl<'a> WebhooksSettingsRepo<'a> {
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
    pub async fn get(&self) -> Result<WebhooksSettings, StorageError> {
        sqlx::query_as::<_, WebhooksRow>(
            "SELECT workers, allow_private, import_poll_secs, rss_sync_secs,
                    rss_min_recheck_secs, episode_sync_horizon_secs, updated_at
             FROM webhooks_settings WHERE id = 1",
        )
        .fetch_one(self.pool.read())
        .await
        .map(WebhooksRow::decode)
        .map_err(StorageError::from)
    }

    /// Overwrite the settings in place, stamping `updated_at`, and return the
    /// stored row.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn put(
        &self,
        update: &WebhooksSettingsUpdate,
        updated_at: i64,
    ) -> Result<WebhooksSettings, StorageError> {
        sqlx::query_as::<_, WebhooksRow>(
            "UPDATE webhooks_settings
             SET workers = ?1, allow_private = ?2, import_poll_secs = ?3,
                 rss_sync_secs = ?4, rss_min_recheck_secs = ?5,
                 episode_sync_horizon_secs = ?6, updated_at = ?7
             WHERE id = 1
             RETURNING workers, allow_private, import_poll_secs, rss_sync_secs,
                       rss_min_recheck_secs, episode_sync_horizon_secs, updated_at",
        )
        .bind(update.workers)
        .bind(update.allow_private)
        .bind(update.import_poll_secs.secs())
        .bind(update.rss_sync_secs.secs())
        .bind(update.rss_min_recheck_secs)
        .bind(update.episode_sync_horizon_secs)
        .bind(updated_at)
        .fetch_one(self.pool.write())
        .await
        .map(WebhooksRow::decode)
        .map_err(StorageError::from)
    }
}

#[derive(FromRow)]
struct WebhooksRow {
    workers: i64,
    allow_private: bool,
    import_poll_secs: i64,
    rss_sync_secs: i64,
    rss_min_recheck_secs: i64,
    episode_sync_horizon_secs: i64,
    updated_at: Option<i64>,
}

impl WebhooksRow {
    fn decode(self) -> WebhooksSettings {
        WebhooksSettings {
            workers: self.workers,
            allow_private: self.allow_private,
            import_poll_secs: Cadence::from_row(self.import_poll_secs, cadence::IMPORT_POLL),
            rss_sync_secs: Cadence::from_row(self.rss_sync_secs, cadence::RSS_SYNC),
            rss_min_recheck_secs: self.rss_min_recheck_secs,
            episode_sync_horizon_secs: self.episode_sync_horizon_secs,
            updated_at: self.updated_at,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_common::cadence::{self, Cadence};

    use crate::test_util::{TestStorage, storage};

    use super::{WebhooksSettings, WebhooksSettingsUpdate};

    #[tokio::test]
    async fn fresh_row_carries_the_shipped_defaults() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let settings = storage.webhooks_settings().get().await.expect("get");
        assert_eq!(4, settings.workers);
        assert!(!settings.allow_private, "private targets default-deny");
        assert_eq!(15, settings.import_poll_secs.secs());
        assert_eq!(900, settings.rss_sync_secs.secs());
        assert_eq!(14_400, settings.rss_min_recheck_secs);
        assert_eq!(86_400, settings.episode_sync_horizon_secs);
        assert_eq!(None, settings.updated_at);
        storage.close().await;
    }

    #[tokio::test]
    async fn put_overwrites_in_place_and_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let stored = storage
            .webhooks_settings()
            .put(
                &WebhooksSettingsUpdate {
                    workers: 8,
                    allow_private: true,
                    import_poll_secs: Cadence::from_request(5, cadence::IMPORT_POLL)
                        .expect("a valid cadence"),
                    rss_sync_secs: Cadence::from_request(120, cadence::RSS_SYNC)
                        .expect("a valid cadence"),
                    rss_min_recheck_secs: 600,
                    episode_sync_horizon_secs: 3_600,
                },
                1_700_000_000,
            )
            .await
            .expect("put");
        assert_eq!(8, stored.workers);
        assert!(stored.allow_private);
        assert_eq!(5, stored.import_poll_secs.secs());
        assert_eq!(120, stored.rss_sync_secs.secs());
        assert_eq!(600, stored.rss_min_recheck_secs);
        assert_eq!(3_600, stored.episode_sync_horizon_secs);
        assert_eq!(Some(1_700_000_000), stored.updated_at);
        let reread = storage.webhooks_settings().get().await.expect("get");
        assert_eq!(stored, reread);
        storage.close().await;
    }

    #[tokio::test]
    async fn get_floors_cadences_stored_below_their_floors() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query(
            "UPDATE webhooks_settings SET import_poll_secs = 1, rss_sync_secs = 1 WHERE id = 1",
        )
        .execute(storage.pool().write())
        .await
        .expect("a sub-floor row is stored around the API");
        assert_eq!(
            WebhooksSettings {
                workers: 4,
                allow_private: false,
                import_poll_secs: cadence::IMPORT_POLL.floor(),
                rss_sync_secs: cadence::RSS_SYNC.floor(),
                rss_min_recheck_secs: 14_400,
                episode_sync_horizon_secs: 86_400,
                updated_at: None,
            },
            storage.webhooks_settings().get().await.expect("get"),
            "the import-poll and RSS-sync cadences read at their floors",
        );
        storage.close().await;
    }
}
