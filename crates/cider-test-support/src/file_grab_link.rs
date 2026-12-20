//! Raw access to the landing-grab link a library file row carries: the
//! `grab_id` column of `movie_files`, `episode_files` and `track_files`.
//!
//! A test proving an import linked the grab it landed from has to read the
//! stored column back itself, never the struct the insert returned: the writer
//! and the decoder are both code under test. A delete-resolution test has to
//! seed rows the production writers never produce (an unlinked legacy row, a
//! link to a grab row that is gone). Both need raw SQL, which `apps/ciderd` and
//! `cider-api` do not carry, so it lives here.

// Test-harness code: a read or seed a test cannot perform is a test failure that
// must panic the calling test (mirrors the sibling fault / fake_* modules).
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_storage::Storage;

/// A library file table that records the grab its file landed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileTable {
    /// `movie_files`, stamped by `added_at`.
    Movie,
    /// `episode_files`, stamped by `imported_at`.
    Episode,
    /// `track_files`, stamped by `imported_at`.
    Track,
}

impl FileTable {
    const fn name(self) -> &'static str {
        match self {
            Self::Movie => "movie_files",
            Self::Episode => "episode_files",
            Self::Track => "track_files",
        }
    }

    const fn stamp_column(self) -> &'static str {
        match self {
            Self::Movie => "added_at",
            Self::Episode | Self::Track => "imported_at",
        }
    }
}

/// One file row's landing-grab link, read in the same statement as the row's own
/// landing time, so a writer that swapped the two binds cannot pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileGrabLink {
    /// The file row's id.
    pub file_id: i64,
    /// The `grab_history` row the file landed from, or `None` for an unlinked row.
    pub grab_id: Option<i64>,
    /// The row's `added_at` (movies) or `imported_at` (episodes, tracks), Unix
    /// seconds.
    pub stamped_at: i64,
}

/// Every row of `table` with its stored grab link, in id order.
///
/// # Panics
/// Panics when the read fails, including on a schema with no `grab_id` column.
pub async fn file_grab_links(storage: &Storage, table: FileTable) -> Vec<FileGrabLink> {
    let rows: Vec<(i64, Option<i64>, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT id, grab_id, {} FROM {} ORDER BY id",
        table.stamp_column(),
        table.name(),
    )))
    .fetch_all(storage.pool().read())
    .await
    .expect("the file rows and their grab links read back");
    rows.into_iter()
        .map(|(file_id, grab_id, stamped_at)| FileGrabLink {
            file_id,
            grab_id,
            stamped_at,
        })
        .collect()
}

/// Set the stored grab link of file `file_id` in `table` to `grab_id`; `None`
/// makes it an unlinked row, as every row written before the link existed is.
///
/// # Panics
/// Panics unless exactly one row is updated.
pub async fn link_file_to_grab(
    storage: &Storage,
    table: FileTable,
    file_id: i64,
    grab_id: Option<i64>,
) {
    let updated = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE {} SET grab_id = ?1 WHERE id = ?2",
        table.name()
    )))
    .bind(grab_id)
    .bind(file_id)
    .execute(storage.pool().write())
    .await
    .expect("the file row's grab link is set")
    .rows_affected();
    assert_eq!(1, updated, "exactly one file row carries id {file_id}");
}

/// Link file `file_id` in `table` to `grab_id`, an id no grab row carries.
///
/// The foreign key refuses that write, so it runs on one connection with
/// enforcement switched off for that statement alone.
///
/// # Panics
/// Panics when a grab row with `grab_id` exists, or unless exactly one file row
/// is updated.
pub async fn link_file_to_missing_grab(
    storage: &Storage,
    table: FileTable,
    file_id: i64,
    grab_id: i64,
) {
    let present = storage
        .grab_history()
        .by_id(grab_id)
        .await
        .expect("grab lookup");
    assert!(present.is_none(), "grab {grab_id} must be absent");
    let mut conn = storage
        .pool()
        .write()
        .acquire()
        .await
        .expect("acquire a write connection");
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *conn)
        .await
        .expect("foreign keys switch off");
    let updated = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE {} SET grab_id = ?1 WHERE id = ?2",
        table.name()
    )))
    .bind(grab_id)
    .bind(file_id)
    .execute(&mut *conn)
    .await
    .map(|done| done.rows_affected());
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut *conn)
        .await
        .expect("foreign keys switch back on");
    assert_eq!(
        1,
        updated.expect("the dangling grab link is set"),
        "exactly one file row carries id {file_id}",
    );
}

/// Delete file row `file_id` from `table` and nothing else: the file stays on
/// disk, as after an operator's manual database cleanup.
///
/// # Panics
/// Panics unless exactly one row is deleted.
pub async fn forget_file_row(storage: &Storage, table: FileTable, file_id: i64) {
    let deleted = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM {} WHERE id = ?1",
        table.name()
    )))
    .bind(file_id)
    .execute(storage.pool().write())
    .await
    .expect("the file row deletes")
    .rows_affected();
    assert_eq!(1, deleted, "exactly one file row carries id {file_id}");
}
