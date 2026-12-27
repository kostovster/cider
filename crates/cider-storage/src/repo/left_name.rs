//! The old names of albums' files that are still to go from the disk.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

use sqlx::SqliteConnection;

use crate::error::StorageError;
use crate::pool::Pool;

/// What an old name is beside the name that stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftBy {
    /// Its file moved: the two are names of one file.
    Move,
    /// Its file's equal stood already: the two hold the same bytes, as two files
    /// or as names of one.
    Copy,
}

/// A name a file of an album left, still to go from the disk, and the name its
/// content stands under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftName {
    pub name: PathBuf,
    pub stands: PathBuf,
    pub by: LeftBy,
}

/// Persistence for the `left_names` table.
pub struct LeftNameRepo<'pool> {
    pool: &'pool Pool,
}

impl<'pool> LeftNameRepo<'pool> {
    #[must_use]
    pub const fn new(pool: &'pool Pool) -> Self {
        Self { pool }
    }

    /// The albums a name is still to go of, by id.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn albums(&self) -> Result<Vec<i64>, StorageError> {
        sqlx::query_scalar("SELECT DISTINCT album_id FROM left_names ORDER BY album_id")
            .fetch_all(self.pool.read())
            .await
            .map_err(StorageError::from)
    }

    /// Every name still to go of album `album_id`, in the order recorded.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn of_album(&self, album_id: i64) -> Result<Vec<LeftName>, StorageError> {
        sqlx::query_as::<_, (Vec<u8>, Vec<u8>, bool)>(
            "SELECT name, stands, equal_copy FROM left_names WHERE album_id = ?1 ORDER BY id",
        )
        .bind(album_id)
        .fetch_all(self.pool.read())
        .await
        .map(|rows| {
            rows.into_iter()
                .map(|(name, stands, equal_copy)| LeftName {
                    name: path_of(name),
                    stands: path_of(stands),
                    by: if equal_copy {
                        LeftBy::Copy
                    } else {
                        LeftBy::Move
                    },
                })
                .collect()
        })
        .map_err(StorageError::from)
    }

    /// Forget each name of `gone`, all of them or none: none is to go any more.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn forget(&self, gone: &[LeftName]) -> Result<(), StorageError> {
        if gone.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin_immediate().await?;
        for each in gone {
            forget_with(&mut tx, &each.name).await?;
        }
        tx.commit().await.map_err(StorageError::from)
    }
}

/// Record on the caller's transaction that album `album_id` left each name of
/// `left`. A name that stands now is none to go any more, whichever album left
/// it, and an earlier one that waited on a name left now waits on the new one.
pub(super) async fn record_with(
    conn: &mut SqliteConnection,
    album_id: i64,
    left: &[LeftName],
) -> Result<(), StorageError> {
    for each in left {
        forget_with(&mut *conn, &each.stands).await?;
    }
    for LeftName { name, stands, by } in left {
        let equal_copy = matches!(by, LeftBy::Copy);
        sqlx::query(
            "UPDATE left_names SET stands = ?1, equal_copy = max(equal_copy, ?2)
             WHERE stands = ?3",
        )
        .bind(bytes_of(stands))
        .bind(equal_copy)
        .bind(bytes_of(name))
        .execute(&mut *conn)
        .await?;
        sqlx::query(
            "INSERT OR REPLACE INTO left_names (album_id, name, stands, equal_copy)
             VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(album_id)
        .bind(bytes_of(name))
        .bind(bytes_of(stands))
        .bind(equal_copy)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

async fn forget_with(conn: &mut SqliteConnection, name: &Path) -> Result<(), StorageError> {
    sqlx::query("DELETE FROM left_names WHERE name = ?1")
        .bind(bytes_of(name))
        .execute(conn)
        .await
        .map(|_deleted| ())
        .map_err(StorageError::from)
}

fn bytes_of(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

fn path_of(bytes: Vec<u8>) -> PathBuf {
    OsString::from_vec(bytes).into()
}
