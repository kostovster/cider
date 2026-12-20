//! Raw read of the `activity_event` rows a subject carries.
//!
//! A test proving an import recorded its auto-unmonitor has to read the stored
//! row back itself: production reads only the derived "stopped watching" time,
//! never the rows. That needs raw SQL, which `apps/ciderd` does not carry, so it lives here beside [`crate::file_grab_link`].

// Test-harness code: a read a test cannot perform is a test failure that must
// panic the calling test (mirrors the sibling fault / file_grab_link modules).
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_storage::{ActivitySubject, Storage};

/// One stored `activity_event` row, as written.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct StoredActivityEvent {
    /// The `at` column, Unix seconds.
    pub at: i64,
    pub kind: String,
    pub reason: String,
}

/// Every event stored for `subject`, oldest first.
///
/// # Panics
/// Panics when the read fails.
pub async fn activity_events(
    storage: &Storage,
    subject: ActivitySubject,
) -> Vec<StoredActivityEvent> {
    sqlx::query_as(
        "SELECT at, kind, reason FROM activity_event
         WHERE subject_kind = ?1 AND subject_id = ?2
         ORDER BY id",
    )
    .bind(subject.kind().as_str())
    .bind(subject.id())
    .fetch_all(storage.pool().read())
    .await
    .expect("the subject's activity events read back")
}

/// Every subject a cutoff sweep's events name, as `(subject_kind, subject_id)`
/// in the order they were written: the events whose `detail` carries
/// `sweep_id`.
///
/// # Panics
/// Panics when the read fails.
pub async fn swept_subjects(storage: &Storage, sweep_id: &str) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT subject_kind, subject_id FROM activity_event
         WHERE kind = 'auto_unmonitored' AND reason = 'cutoff_sweep'
           AND json_extract(detail, '$.sweep_id') = ?1
         ORDER BY id",
    )
    .bind(sweep_id)
    .fetch_all(storage.pool().read())
    .await
    .expect("the sweep's activity events read back")
}
