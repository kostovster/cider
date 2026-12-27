//! The marks of the names each recorded song was last looked at with.

use std::collections::HashMap;

use super::TrackFileRepo;
use crate::error::StorageError;
use crate::repo::convert::u64_to_i64;

const MARK_BYTES: usize = 32;

/// A mark of one set of names a song can carry: equal marks stand for equal
/// names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamesMark([u8; MARK_BYTES]);

impl NamesMark {
    #[must_use]
    pub const fn new(bytes: [u8; MARK_BYTES]) -> Self {
        Self(bytes)
    }

    fn decode(stored: Vec<u8>) -> Result<Self, StorageError> {
        stored.try_into().map(Self).map_err(|stored: Vec<u8>| {
            StorageError::MalformedData(format!(
                "a track_files.names_mark of {} bytes",
                stored.len()
            ))
        })
    }
}

/// A recorded file as large as it is now, looked at with the names of `mark`;
/// `None` keeps it due another look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedFile {
    /// The `track_files` row.
    pub file_id: i64,
    /// The path the caller read in that row.
    pub path: String,
    pub size_bytes: u64,
    pub mark: Option<NamesMark>,
}

impl TrackFileRepo<'_> {
    /// The marks of the files of `album_id`, by file id; a file not looked at
    /// since its row holds it has none.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a mark of another length, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn names_marks(
        &self,
        album_id: i64,
    ) -> Result<HashMap<i64, NamesMark>, StorageError> {
        sqlx::query!(
            r#"SELECT f.id AS "file_id!: i64", f.names_mark AS "mark!: Vec<u8>"
               FROM track_files f
               JOIN tracks t ON t.id = f.track_id
               WHERE t.album_id = ?1 AND f.names_mark IS NOT NULL"#,
            album_id,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| NamesMark::decode(row.mark).map(|mark| (row.file_id, mark)))
        .collect()
    }

    /// Record the size and the mark of each of `files` whose row still has its
    /// id and path, in one transaction; any other is left out.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a size over `i64::MAX`, or
    /// [`StorageError::Query`] when a write fails; nothing is written then.
    pub async fn record_names(&self, files: &[NamedFile]) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        for file in files {
            let size_bytes = u64_to_i64(file.size_bytes)?;
            let mark = file.mark.as_ref().map(|mark| mark.0.as_slice());
            sqlx::query!(
                "UPDATE track_files SET size_bytes = ?1, names_mark = ?2
                 WHERE id = ?3 AND path = ?4",
                size_bytes,
                mark,
                file.file_id,
                file.path,
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await.map_err(StorageError::from)
    }
}
