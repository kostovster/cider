//! Failed-download reconciliation policy.
//!
//! [`ReconcileSettingsRepo`] backs the singleton `reconcile_settings` row
//! the reconciliation loop re-reads each tick and the
//! `/api/reconcile-settings` surface edits. Holds no secret.
//!
//! The cadences are [`Cadence`]s, and a row stored below a cadence's floor
//! reads at the floor. The other durations and the timestamps are i64 Unix
//! seconds supplied by the caller.

use cider_common::cadence::{self, Cadence};
use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

/// The persisted reconciliation policy — the singleton `reconcile_settings` row.
///
/// Pure DTO: public fields per the DTO exception to *Encapsulate struct data*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileSettings {
    /// Master switch — whether the reconcile loop acts on its tick.
    pub reconcile_enabled: bool,
    /// Interval the loop ticks.
    pub reconcile_interval_secs: Cadence,
    /// Downloading time a grab may go without progress before it is judged
    /// stalled; time spent paused, queued or relocating does not count.
    pub stall_ttl_secs: i64,
    /// Grace a grab absent from the client queue is tolerated before it is
    /// retired as removed.
    pub removal_grace_secs: i64,
    /// Grace a Soulseek grab absent from the client queue is tolerated (far
    /// longer than [`Self::removal_grace_secs`]; a just-enqueued Soulseek batch
    /// stays absent until a peer grants a slot).
    pub soulseek_removal_grace_secs: i64,
    /// Whether a retired errored/stalled grab is removed from the download
    /// client with its partial files.
    pub remove_failed_from_client: bool,
    /// Age a `.tmp` file must reach before the orphan sweep removes it.
    pub orphan_tmp_min_age_secs: Cadence,
    /// Interval the periodic orphan sweep ticks.
    pub orphan_sweep_interval_secs: Cadence,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The editable fields of the reconciliation policy.
///
/// The `PUT /api/reconcile-settings` body, already validated at the API write
/// boundary. Excludes `updated_at`, which the repo stamps from the
/// caller-supplied write clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileSettingsUpdate {
    pub reconcile_enabled: bool,
    pub reconcile_interval_secs: Cadence,
    pub stall_ttl_secs: i64,
    pub removal_grace_secs: i64,
    pub soulseek_removal_grace_secs: i64,
    pub remove_failed_from_client: bool,
    pub orphan_tmp_min_age_secs: Cadence,
    pub orphan_sweep_interval_secs: Cadence,
}

/// Persistence for the singleton `reconcile_settings` row. The row is seeded by
/// the migration, so [`Self::get`] always resolves.
#[derive(Debug)]
pub struct ReconcileSettingsRepo<'a> {
    pool: &'a Pool,
}

impl<'a> ReconcileSettingsRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Read the current policy. The singleton row is seeded by the migration,
    /// so this always returns a value.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn get(&self) -> Result<ReconcileSettings, StorageError> {
        sqlx::query_as::<_, ReconcileRow>(
            "SELECT reconcile_enabled, reconcile_interval_secs, stall_ttl_secs,
                    removal_grace_secs, soulseek_removal_grace_secs,
                    remove_failed_from_client, orphan_tmp_min_age_secs,
                    orphan_sweep_interval_secs, updated_at
             FROM reconcile_settings WHERE id = 1",
        )
        .fetch_one(self.pool.read())
        .await
        .map(ReconcileRow::decode)
        .map_err(StorageError::from)
    }

    /// Overwrite the policy in place, stamping `updated_at`, and return the
    /// stored row.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn put(
        &self,
        update: &ReconcileSettingsUpdate,
        updated_at: i64,
    ) -> Result<ReconcileSettings, StorageError> {
        sqlx::query_as::<_, ReconcileRow>(
            "UPDATE reconcile_settings
             SET reconcile_enabled = ?1, reconcile_interval_secs = ?2,
                 stall_ttl_secs = ?3, removal_grace_secs = ?4,
                 soulseek_removal_grace_secs = ?5, remove_failed_from_client = ?6,
                 orphan_tmp_min_age_secs = ?7, orphan_sweep_interval_secs = ?8,
                 updated_at = ?9
             WHERE id = 1
             RETURNING reconcile_enabled, reconcile_interval_secs, stall_ttl_secs,
                       removal_grace_secs, soulseek_removal_grace_secs,
                       remove_failed_from_client, orphan_tmp_min_age_secs,
                       orphan_sweep_interval_secs, updated_at",
        )
        .bind(update.reconcile_enabled)
        .bind(update.reconcile_interval_secs.secs())
        .bind(update.stall_ttl_secs)
        .bind(update.removal_grace_secs)
        .bind(update.soulseek_removal_grace_secs)
        .bind(update.remove_failed_from_client)
        .bind(update.orphan_tmp_min_age_secs.secs())
        .bind(update.orphan_sweep_interval_secs.secs())
        .bind(updated_at)
        .fetch_one(self.pool.write())
        .await
        .map(ReconcileRow::decode)
        .map_err(StorageError::from)
    }
}

#[derive(FromRow)]
struct ReconcileRow {
    reconcile_enabled: bool,
    reconcile_interval_secs: i64,
    stall_ttl_secs: i64,
    removal_grace_secs: i64,
    soulseek_removal_grace_secs: i64,
    remove_failed_from_client: bool,
    orphan_tmp_min_age_secs: i64,
    orphan_sweep_interval_secs: i64,
    updated_at: Option<i64>,
}

impl ReconcileRow {
    fn decode(self) -> ReconcileSettings {
        ReconcileSettings {
            reconcile_enabled: self.reconcile_enabled,
            reconcile_interval_secs: Cadence::from_row(
                self.reconcile_interval_secs,
                cadence::RECONCILE_INTERVAL,
            ),
            stall_ttl_secs: self.stall_ttl_secs,
            removal_grace_secs: self.removal_grace_secs,
            soulseek_removal_grace_secs: self.soulseek_removal_grace_secs,
            remove_failed_from_client: self.remove_failed_from_client,
            orphan_tmp_min_age_secs: Cadence::from_row(
                self.orphan_tmp_min_age_secs,
                cadence::ORPHAN_TMP_MIN_AGE,
            ),
            orphan_sweep_interval_secs: Cadence::from_row(
                self.orphan_sweep_interval_secs,
                cadence::ORPHAN_SWEEP_INTERVAL,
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

    use super::{ReconcileSettings, ReconcileSettingsUpdate};

    #[tokio::test]
    async fn fresh_row_carries_the_shipped_defaults() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let settings = storage.reconcile_settings().get().await.expect("get");
        assert!(settings.reconcile_enabled);
        assert_eq!(60, settings.reconcile_interval_secs.secs());
        assert_eq!(3_600, settings.stall_ttl_secs);
        assert_eq!(300, settings.removal_grace_secs);
        assert_eq!(21_600, settings.soulseek_removal_grace_secs);
        assert!(settings.remove_failed_from_client);
        assert_eq!(3_600, settings.orphan_tmp_min_age_secs.secs());
        assert_eq!(3_600, settings.orphan_sweep_interval_secs.secs());
        assert_eq!(None, settings.updated_at);
        storage.close().await;
    }

    #[tokio::test]
    async fn put_overwrites_in_place_and_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let stored = storage
            .reconcile_settings()
            .put(
                &ReconcileSettingsUpdate {
                    reconcile_enabled: false,
                    reconcile_interval_secs: request(120, cadence::RECONCILE_INTERVAL),
                    stall_ttl_secs: 1_800,
                    removal_grace_secs: 600,
                    soulseek_removal_grace_secs: 43_200,
                    remove_failed_from_client: false,
                    orphan_tmp_min_age_secs: request(7_200, cadence::ORPHAN_TMP_MIN_AGE),
                    orphan_sweep_interval_secs: request(1_800, cadence::ORPHAN_SWEEP_INTERVAL),
                },
                1_700_000_000,
            )
            .await
            .expect("put");
        assert!(!stored.reconcile_enabled);
        assert_eq!(120, stored.reconcile_interval_secs.secs());
        assert_eq!(1_800, stored.stall_ttl_secs);
        assert_eq!(600, stored.removal_grace_secs);
        assert_eq!(43_200, stored.soulseek_removal_grace_secs);
        assert!(!stored.remove_failed_from_client);
        assert_eq!(7_200, stored.orphan_tmp_min_age_secs.secs());
        assert_eq!(1_800, stored.orphan_sweep_interval_secs.secs());
        assert_eq!(Some(1_700_000_000), stored.updated_at);
        let reread = storage.reconcile_settings().get().await.expect("get");
        assert_eq!(stored, reread);
        storage.close().await;
    }

    #[tokio::test]
    async fn get_floors_a_row_stored_below_its_floors() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query(
            "UPDATE reconcile_settings
             SET reconcile_interval_secs = 1, orphan_tmp_min_age_secs = 1,
                 orphan_sweep_interval_secs = 0
             WHERE id = 1",
        )
        .execute(storage.pool().write())
        .await
        .expect("a sub-floor row is stored around the API");
        assert_eq!(
            ReconcileSettings {
                reconcile_enabled: true,
                reconcile_interval_secs: cadence::RECONCILE_INTERVAL.floor(),
                stall_ttl_secs: 3_600,
                removal_grace_secs: 300,
                soulseek_removal_grace_secs: 21_600,
                remove_failed_from_client: true,
                orphan_tmp_min_age_secs: cadence::ORPHAN_TMP_MIN_AGE.floor(),
                orphan_sweep_interval_secs: cadence::ORPHAN_SWEEP_INTERVAL.floor(),
                updated_at: None,
            },
            storage.reconcile_settings().get().await.expect("get"),
            "the reconcile interval, the orphan min age and the sweep interval read at their floors",
        );
        storage.close().await;
    }

    fn request(secs: u64, field: cadence::CadenceField) -> Cadence {
        Cadence::from_request(secs, field).expect("a valid cadence")
    }
}
