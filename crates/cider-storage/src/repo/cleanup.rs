//! Watched-media cleanup policy + run-report persistence.
//!
//! All timestamps are i64 Unix seconds supplied by the caller.

use cider_core::WatchQuorumRule;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

/// One Plex account whose watches count toward the cleanup quorum, as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchAccount {
    /// Plex-local account id.
    pub id: i64,
    pub name: String,
}

/// The persisted cleanup policy — the singleton `cleanup_settings` row.
///
/// Pure DTO: public fields per the DTO exception to *Encapsulate struct data*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupSettings {
    /// Master switch — `false` leaves the daily job idle.
    pub enabled: bool,
    /// When `true`, a firing only reports what it would clean; nothing is
    /// deleted or unmonitored.
    pub report_only: bool,
    /// `daily` or `weekly` (the stored wire string).
    pub cadence: String,
    /// Local time the job fires, `HH:MM`.
    pub schedule_time: String,
    /// Weekday the job fires on when `cadence` is `weekly` (0 = Monday …
    /// 6 = Sunday); `None` for a daily cadence.
    pub weekday: Option<i64>,
    /// Hours the most recent watch must be in the past before an item is
    /// eligible.
    pub margin_hours: i64,
    /// The Plex accounts that count toward the quorum.
    pub watch_accounts: Vec<WatchAccount>,
    /// How many of those accounts must have watched an item.
    pub watch_quorum_rule: WatchQuorumRule,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The editable fields of the cleanup policy — the `PUT /api/cleanup` body,
/// already validated at the API write boundary. Excludes `updated_at`, which
/// the repo stamps from the caller-supplied write clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupSettingsUpdate {
    /// Master switch.
    pub enabled: bool,
    /// Report-only vs execute.
    pub report_only: bool,
    /// `daily` or `weekly`.
    pub cadence: String,
    /// Local fire time, `HH:MM`.
    pub schedule_time: String,
    /// Weekday (0 = Monday … 6 = Sunday) for a weekly cadence; `None` otherwise.
    pub weekday: Option<i64>,
    /// Safety margin in hours.
    pub margin_hours: i64,
    /// The accounts that count.
    pub watch_accounts: Vec<WatchAccount>,
    /// How many of those accounts must have watched an item.
    pub watch_quorum_rule: WatchQuorumRule,
}

/// One persisted cleanup run — the row `GET /api/cleanup/runs` reads.
///
/// Pure DTO. `report` is the JSON blob the API deserialises; storage reads
/// only its `movies[*].movie_id`/`title`, for the activity timeline.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct CleanupRunRecord {
    /// Surrogate primary key.
    pub id: i64,
    /// Run time, Unix seconds.
    pub ran_at: i64,
    /// `report` or `execute` (the stored wire string).
    pub mode: String,
    /// The full run report as an opaque JSON blob.
    pub report: String,
}

/// Input to [`CleanupRunRepo::record`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCleanupRun {
    /// Run time, Unix seconds.
    pub ran_at: i64,
    /// `report` or `execute`.
    pub mode: String,
    /// The full run report as an opaque JSON blob.
    pub report: String,
}

/// Persistence for the singleton `cleanup_settings` row. The row is seeded by
/// the migration, so [`Self::get`] always resolves.
#[derive(Debug)]
pub struct CleanupSettingsRepo<'a> {
    pool: &'a Pool,
}

impl<'a> CleanupSettingsRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Read the current policy. The singleton row is seeded by the migration,
    /// so this always returns a value.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure,
    /// [`StorageError::Json`] when the stored accounts are not a JSON list of
    /// `{id, name}`, or [`StorageError::MalformedData`] on an unknown stored
    /// quorum rule.
    pub async fn get(&self) -> Result<CleanupSettings, StorageError> {
        sqlx::query_as::<_, CleanupSettingsRow>(
            "SELECT enabled, report_only, cadence, schedule_time, weekday,
                    margin_hours, watch_accounts AS watch_accounts_json, watch_quorum_rule,
                    updated_at
             FROM cleanup_settings WHERE id = 1",
        )
        .fetch_one(self.pool.read())
        .await?
        .decode()
    }

    /// Overwrite the policy in place, stamping `updated_at`, and return the
    /// stored row.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure (including a CHECK
    /// violation the API's write-boundary validation failed to catch).
    pub async fn put(
        &self,
        update: &CleanupSettingsUpdate,
        updated_at: i64,
    ) -> Result<CleanupSettings, StorageError> {
        sqlx::query_as::<_, CleanupSettingsRow>(
            "UPDATE cleanup_settings
             SET enabled = ?1, report_only = ?2, cadence = ?3, schedule_time = ?4,
                 weekday = ?5, margin_hours = ?6, watch_accounts = ?7,
                 watch_quorum_rule = ?8, updated_at = ?9
             WHERE id = 1
             RETURNING enabled, report_only, cadence, schedule_time, weekday,
                       margin_hours, watch_accounts AS watch_accounts_json, watch_quorum_rule,
                       updated_at",
        )
        .bind(update.enabled)
        .bind(update.report_only)
        .bind(&update.cadence)
        .bind(&update.schedule_time)
        .bind(update.weekday)
        .bind(update.margin_hours)
        .bind(serde_json::to_string(&update.watch_accounts)?)
        .bind(update.watch_quorum_rule.as_str())
        .bind(updated_at)
        .fetch_one(self.pool.write())
        .await?
        .decode()
    }
}

/// Persistence for the `cleanup_runs` report log.
#[derive(Debug)]
pub struct CleanupRunRepo<'a> {
    pool: &'a Pool,
}

impl<'a> CleanupRunRepo<'a> {
    /// How many run reports are retained; older rows are pruned on
    /// [`Self::record`].
    pub const KEEP: i64 = 20;

    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Append a run report, then prune to the newest [`Self::KEEP`] rows.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure; the run is then not
    /// recorded.
    pub async fn record(&self, run: &NewCleanupRun) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        sqlx::query("INSERT INTO cleanup_runs (ran_at, mode, report) VALUES (?1, ?2, ?3)")
            .bind(run.ran_at)
            .bind(&run.mode)
            .bind(&run.report)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "DELETE FROM cleanup_runs
             WHERE id NOT IN (
                 SELECT id FROM cleanup_runs ORDER BY ran_at DESC, id DESC LIMIT ?1
             )",
        )
        .bind(Self::KEEP)
        .execute(&mut *tx)
        .await?;
        tx.commit().await.map_err(StorageError::from)
    }

    /// The newest `limit` run reports, most recent first.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn recent(&self, limit: i64) -> Result<Vec<CleanupRunRecord>, StorageError> {
        sqlx::query_as::<_, CleanupRunRecord>(
            "SELECT id, ran_at, mode, report
             FROM cleanup_runs ORDER BY ran_at DESC, id DESC LIMIT ?1",
        )
        .bind(limit)
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
    }
}

#[derive(FromRow)]
struct CleanupSettingsRow {
    enabled: bool,
    report_only: bool,
    cadence: String,
    schedule_time: String,
    weekday: Option<i64>,
    margin_hours: i64,
    watch_accounts_json: String,
    watch_quorum_rule: String,
    updated_at: Option<i64>,
}

impl CleanupSettingsRow {
    fn decode(self) -> Result<CleanupSettings, StorageError> {
        let watch_quorum_rule =
            WatchQuorumRule::parse(&self.watch_quorum_rule).ok_or_else(|| {
                StorageError::MalformedData(format!(
                    "cleanup_settings holds unknown watch_quorum_rule {:?}",
                    self.watch_quorum_rule
                ))
            })?;
        Ok(CleanupSettings {
            enabled: self.enabled,
            report_only: self.report_only,
            cadence: self.cadence,
            schedule_time: self.schedule_time,
            weekday: self.weekday,
            margin_hours: self.margin_hours,
            watch_accounts: serde_json::from_str(&self.watch_accounts_json)?,
            watch_quorum_rule,
            updated_at: self.updated_at,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_core::WatchQuorumRule;

    use crate::error::StorageError;
    use crate::test_util::{TestStorage, storage, store_raw_watch_accounts};

    use super::{CleanupSettingsUpdate, NewCleanupRun, WatchAccount};

    fn update() -> CleanupSettingsUpdate {
        CleanupSettingsUpdate {
            enabled: true,
            report_only: false,
            cadence: "weekly".to_owned(),
            schedule_time: "04:30".to_owned(),
            weekday: Some(6),
            margin_hours: 72,
            watch_accounts: vec![WatchAccount {
                id: 1,
                name: "kostovster".to_owned(),
            }],
            watch_quorum_rule: WatchQuorumRule::AtLeastHalf,
        }
    }

    #[tokio::test]
    async fn put_and_get_round_trip_the_quorum_rule() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let fresh = storage.cleanup_settings().get().await.expect("get");
        storage
            .cleanup_settings()
            .put(
                &CleanupSettingsUpdate {
                    watch_quorum_rule: WatchQuorumRule::AnyTwo,
                    ..update()
                },
                1_700_000_000,
            )
            .await
            .expect("put");
        let reread = storage.cleanup_settings().get().await.expect("get");
        assert_eq!(
            (WatchQuorumRule::AtLeastHalf, WatchQuorumRule::AnyTwo),
            (fresh.watch_quorum_rule, reread.watch_quorum_rule),
            "a fresh policy is at least half, and the operator's any two is read back",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_stored_quorum_rule_outside_the_check_reads_as_malformed_data() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let pool = storage.pool();
        sqlx::query("PRAGMA ignore_check_constraints = ON")
            .execute(pool.write())
            .await
            .expect("the CHECK is lifted");
        sqlx::query("UPDATE cleanup_settings SET watch_quorum_rule = 'three' WHERE id = 1")
            .execute(pool.write())
            .await
            .expect("a rule outside the CHECK is written");
        sqlx::query("PRAGMA ignore_check_constraints = OFF")
            .execute(pool.write())
            .await
            .expect("the CHECK is restored");

        let read = storage
            .cleanup_settings()
            .get()
            .await
            .map_err(|err| err.to_string());

        assert_eq!(
            Err(
                "malformed stored data: cleanup_settings holds unknown watch_quorum_rule \"three\""
                    .to_owned()
            ),
            read,
            "a stored rule is decoded once, and an unknown one fails the read",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn fresh_row_is_disabled_and_report_only() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let settings = storage.cleanup_settings().get().await.expect("get");
        assert!(!settings.enabled, "fresh install is disabled");
        assert!(settings.report_only, "fresh install is report-only");
        assert_eq!("daily", settings.cadence);
        assert_eq!("05:00", settings.schedule_time);
        assert_eq!(None, settings.weekday);
        assert_eq!(48, settings.margin_hours);
        assert_eq!(Vec::<WatchAccount>::new(), settings.watch_accounts);
        assert_eq!(WatchQuorumRule::AtLeastHalf, settings.watch_quorum_rule);
        assert_eq!(None, settings.updated_at);
        storage.close().await;
    }

    #[tokio::test]
    async fn put_overwrites_in_place_and_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let stored = storage
            .cleanup_settings()
            .put(&update(), 1_700_000_000)
            .await
            .expect("put");
        assert_eq!(update().watch_accounts, stored.watch_accounts);
        assert_eq!(Some(1_700_000_000), stored.updated_at);
        // A re-read returns the same row (in-place update, no second row).
        let reread = storage.cleanup_settings().get().await.expect("get");
        assert_eq!(stored, reread);
        assert!(reread.enabled);
        assert!(!reread.report_only);
        assert_eq!("weekly", reread.cadence);
        assert_eq!(Some(6), reread.weekday);
        assert_eq!(72, reread.margin_hours);
        storage.close().await;
    }

    #[tokio::test]
    async fn stored_watch_accounts_read_as_their_accounts() {
        let TestStorage { storage, dir: _dir } = storage().await;
        store_raw_watch_accounts(&storage, r#"[{"id":1,"name":"kostovster"}]"#).await;
        let settings = storage.cleanup_settings().get().await.expect("get");
        assert_eq!(update().watch_accounts, settings.watch_accounts);
        storage.close().await;
    }

    #[tokio::test]
    async fn stored_watch_accounts_that_are_not_a_list_of_accounts_fail_the_read() {
        let TestStorage { storage, dir: _dir } = storage().await;
        store_raw_watch_accounts(&storage, "[1]").await;
        let read = storage.cleanup_settings().get().await;
        assert!(
            matches!(read, Err(StorageError::Json { .. })),
            "accounts that are not a list of {{id, name}} fail the read: {read:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn runs_are_recorded_newest_first_and_pruned_to_keep() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let runs = storage.cleanup_runs();
        for i in 0..25_i64 {
            runs.record(&NewCleanupRun {
                ran_at: 1_000 + i,
                mode: "report".to_owned(),
                report: format!("{{\"n\":{i}}}"),
            })
            .await
            .expect("record");
        }
        let recent = runs.recent(50).await.expect("recent");
        assert_eq!(20, recent.len(), "pruned to KEEP");
        assert_eq!(1_024, recent[0].ran_at, "newest first");
        assert_eq!(1_005, recent[19].ran_at, "oldest kept is the 6th insert");
        let limited = runs.recent(3).await.expect("recent limited");
        assert_eq!(3, limited.len());
        storage.close().await;
    }

    #[tokio::test]
    async fn a_run_whose_record_fails_is_not_among_the_runs() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let runs = storage.cleanup_runs();
        let run = |ran_at| NewCleanupRun {
            ran_at,
            mode: "report".to_owned(),
            report: "{}".to_owned(),
        };
        for ran_at in 1..=20 {
            runs.record(&run(ran_at)).await.expect("record");
        }
        sqlx::query(
            "CREATE TRIGGER refuse_prune BEFORE DELETE ON cleanup_runs
             BEGIN SELECT RAISE(ABORT, 'prune refused'); END",
        )
        .execute(storage.pool().write())
        .await
        .expect("fail every later prune");

        let recorded = runs.record(&run(21)).await;

        let newest = runs.recent(1).await.expect("recent")[0].ran_at;
        assert_eq!(
            (true, 20),
            (recorded.is_err(), newest),
            "a record that fails leaves nothing behind",
        );
        storage.close().await;
    }
}
