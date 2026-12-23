//! Movie-file persistence — the imported files backing a movie.
//!
//! The repo maps the domain [`MovieFile`] (`Timestamp` `added_at`, `u64`
//! `size_bytes`, [`QualityTier`]) to/from SQLite scalar columns; the quality
//! tier is stored as its bare word. A `movie_files` row's
//! `movie_id` is `ON DELETE CASCADE`, so deleting a movie removes its file
//! rows (the on-disk files are removed by the import/delete pipeline).

use std::collections::BTreeSet;

use cider_core::{MovieFile, MovieHistoryKind, QualityTier};
use jiff::Timestamp;
use sqlx::{Executor, Sqlite};

use super::activity_event::{self, ActivitySubject, CopySettled, LostFile};
use super::convert::{
    datetime_to_unix, i64_to_u64, refuse_unrecorded_name, str_to_quality, u64_to_i64,
    unix_to_datetime, write_error,
};
use super::movie;
use super::movie_history::{self, NewMovieHistory};
use super::on_delete::OnDelete;
use crate::error::StorageError;
use crate::pool::Pool;

/// Input to [`MovieFileRepo::insert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMovieFile {
    /// Owning movie.
    pub movie_id: i64,
    /// Absolute path of the imported file.
    pub path: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Quality tier the import resolved to.
    pub quality: QualityTier,
    /// When the file was imported.
    pub added_at: Timestamp,
    /// The `grab_history` row whose download the file landed from, or `None`
    /// when no grab produced it (a library scan, a manual import recorded before
    /// the path-import route was removed, an untargeted download).
    pub grab_id: Option<i64>,
}

/// A landed movie file and what its landing changes beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMovieImport<'file> {
    /// The landed file.
    pub file: NewMovieFile,
    /// The held files the landing replaces, as the caller read them; empty for a
    /// fresh landing.
    pub replaced: &'file [MovieFile],
    /// Whether the movie's history reads upgraded rather than imported.
    pub is_upgrade: bool,
    /// The history row's detail.
    pub detail: Option<String>,
    /// Whether the landing monitors the movie.
    pub monitors_movie: bool,
    /// What the landing did beside the movie's files, each kept as an event of
    /// the movie; written only while every replaced row still matched.
    pub settled: &'file [CopySettled],
}

/// A recorded movie import: the stored file, and the replaced rows deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedMovieImport {
    /// The stored file.
    pub file: MovieFile,
    /// The replaced files whose rows still matched and were deleted.
    pub removed_replaced_ids: BTreeSet<i64>,
}

/// A recorded movie file moved to `path`, its row as the caller read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovieRelocation {
    pub file: MovieFile,
    pub path: String,
    pub size_bytes: u64,
    pub quality: QualityTier,
}

/// One settled copy of a movie's file.
#[derive(Debug, Clone, Copy)]
pub struct SettledMovieCopy<'unit> {
    pub movie_id: i64,
    pub change: MovieCopyChange<'unit>,
    /// What the settle did on disk, each kept as an event of the movie.
    pub settled: &'unit [CopySettled],
    /// When the settle happened.
    pub at: Timestamp,
}

/// The rows a settled movie copy changes; a landed file monitors the movie.
#[derive(Debug, Clone, Copy)]
pub enum MovieCopyChange<'unit> {
    /// Recorded files moved, as the caller read them; no file lands.
    Relocated(&'unit [MovieRelocation]),
    /// `landed` replaces the recorded file `replaced`, as the caller read it.
    Replaced {
        landed: &'unit NewMovieFile,
        replaced: &'unit MovieFile,
    },
    /// `landed` is recorded beside the movie's files.
    Kept(&'unit NewMovieFile),
}

struct MovieFileRow {
    id: i64,
    movie_id: i64,
    path: String,
    size_bytes: i64,
    quality: String,
    added_at: i64,
    grab_id: Option<i64>,
}

/// Persistence for the `movie_files` table.
pub struct MovieFileRepo<'a> {
    pool: &'a Pool,
}

impl<'a> MovieFileRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a movie file and return the stored row.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] if `size_bytes` exceeds `i64::MAX` or a
    /// read-back row is inconsistent, or [`StorageError::Query`] on a query
    /// failure (a duplicate `path`, or an unknown `movie_id` violating the
    /// FK).
    pub async fn insert(&self, file: &NewMovieFile) -> Result<MovieFile, StorageError> {
        insert_with(self.pool.write(), file).await
    }

    /// Record a landed file, its history, events and monitoring in one
    /// transaction, deleting each replaced row while it still has the id, path
    /// and movie it was read with.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] when the replaced file at the landed
    /// file's own path is no longer recorded, else [`StorageError::Json`],
    /// [`StorageError::MalformedData`] or [`StorageError::Query`].
    pub async fn record_import(
        &self,
        import: NewMovieImport<'_>,
    ) -> Result<RecordedMovieImport, StorageError> {
        let movie_id = import.file.movie_id;
        let event = if import.is_upgrade {
            MovieHistoryKind::Upgraded
        } else {
            MovieHistoryKind::Imported
        };
        let mut tx = self.pool.begin_immediate().await?;
        let mut removed_replaced_ids = BTreeSet::new();
        for previous in import.replaced {
            if delete_replaced(&mut *tx, previous).await? {
                removed_replaced_ids.insert(previous.id);
            } else {
                refuse_unrecorded_name(&previous.path, &import.file.path)?;
            }
        }
        let file = insert_with(&mut *tx, &import.file).await?;
        let history = NewMovieHistory {
            movie_id,
            event,
            detail: import.detail,
            created_at: import.file.added_at,
        };
        movie_history::insert_with(&mut *tx, &history).await?;
        if import.monitors_movie {
            movie::set_monitored_with(&mut *tx, movie_id, true).await?;
        }
        if removed_replaced_ids.len() == import.replaced.len() {
            for settled in import.settled {
                activity_event::record_copy_settled(
                    &mut tx,
                    ActivitySubject::Movie(movie_id),
                    settled,
                    import.file.added_at,
                )
                .await?;
            }
        }
        tx.commit().await?;
        Ok(RecordedMovieImport {
            file,
            removed_replaced_ids,
        })
    }

    /// Record a settled copy and its `copy_settled` events in one transaction;
    /// `false`, writing nothing, when a replaced or relocated row no longer
    /// matches the row the caller read.
    ///
    /// # Errors
    /// [`StorageError`] when a write fails, `AlreadyExists` on a duplicate path.
    pub async fn record_settled(&self, unit: &SettledMovieCopy<'_>) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let (unchanged, landed) = match unit.change {
            MovieCopyChange::Relocated(relocations) => {
                let mut unchanged = true;
                for relocation in relocations {
                    unchanged &= relocate_with(
                        &mut *tx,
                        &relocation.file,
                        &relocation.path,
                        relocation.size_bytes,
                        relocation.quality,
                    )
                    .await?;
                }
                (unchanged, None)
            }
            MovieCopyChange::Replaced { landed, replaced } => (
                delete_settled(&mut *tx, replaced).await?,
                Some((landed, MovieHistoryKind::Upgraded)),
            ),
            MovieCopyChange::Kept(landed) => (true, Some((landed, MovieHistoryKind::Imported))),
        };
        if !unchanged {
            tx.rollback().await?;
            return Ok(false);
        }
        if let Some((landed, event)) = landed {
            insert_with(&mut *tx, landed).await?;
            let history = NewMovieHistory {
                movie_id: unit.movie_id,
                event,
                detail: Some(landed.path.clone()),
                created_at: landed.added_at,
            };
            movie_history::insert_with(&mut *tx, &history).await?;
            movie::set_monitored_with(&mut *tx, unit.movie_id, true).await?;
        }
        for settled in unit.settled {
            activity_event::record_copy_settled(
                &mut tx,
                ActivitySubject::Movie(unit.movie_id),
                settled,
                unit.at,
            )
            .await?;
        }
        tx.commit().await.map(|()| true).map_err(StorageError::from)
    }

    /// Fetch a movie file by id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<MovieFile>, StorageError> {
        let row = sqlx::query_as!(
            MovieFileRow,
            r#"SELECT
                   id AS "id!: i64",
                   movie_id AS "movie_id!: i64",
                   path,
                   size_bytes AS "size_bytes!: i64",
                   quality,
                   added_at AS "added_at!: i64",
                   grab_id AS "grab_id?: i64"
               FROM movie_files WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// Fetch a movie file by its on-disk path, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_path(&self, path: &str) -> Result<Option<MovieFile>, StorageError> {
        let row = sqlx::query_as!(
            MovieFileRow,
            r#"SELECT
                   id AS "id!: i64",
                   movie_id AS "movie_id!: i64",
                   path,
                   size_bytes AS "size_bytes!: i64",
                   quality,
                   added_at AS "added_at!: i64",
                   grab_id AS "grab_id?: i64"
               FROM movie_files WHERE path = ?1"#,
            path,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// List every file backing `movie_id`, oldest first then by id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_movie(&self, movie_id: i64) -> Result<Vec<MovieFile>, StorageError> {
        let rows = sqlx::query_as!(
            MovieFileRow,
            r#"SELECT
                   id AS "id!: i64",
                   movie_id AS "movie_id!: i64",
                   path,
                   size_bytes AS "size_bytes!: i64",
                   quality,
                   added_at AS "added_at!: i64",
                   grab_id AS "grab_id?: i64"
               FROM movie_files WHERE movie_id = ?1 ORDER BY added_at, id"#,
            movie_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// Delete the file `file_id` at `path` owned by `history.movie_id` and
    /// linked to `grab_id` (`None` for an unlinked row), record `history`,
    /// forget how the last search of a movie left without a file ended, and
    /// write what `asked` names, all of it or nothing.
    ///
    /// Returns `false`, having written nothing, when no row matches all four.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] if the history row reads back
    /// inconsistent.
    pub async fn delete_recorded(
        &self,
        file_id: i64,
        path: &str,
        grab_id: Option<i64>,
        history: &NewMovieHistory,
        asked: Option<OnDelete<'_>>,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let deleted = sqlx::query!(
            "DELETE FROM movie_files
             WHERE id = ?1 AND path = ?2 AND movie_id = ?3 AND grab_id IS ?4",
            file_id,
            path,
            history.movie_id,
            grab_id,
        )
        .execute(&mut *tx)
        .await?;
        let matched = deleted.rows_affected() != 0;
        if matched {
            movie_history::insert_with(&mut *tx, history).await?;
            activity_event::forget_search_while_held(&mut tx, LostFile::Movie(history.movie_id))
                .await?;
            if let Some(rejection) = asked.and_then(OnDelete::rejected) {
                rejection.write(&mut tx).await?;
            }
            if asked.is_some_and(OnDelete::monitors) {
                sqlx::query!(
                    "UPDATE movies SET monitored = 1 WHERE id = ?1 AND monitored = 0",
                    history.movie_id,
                )
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(matched)
    }

    /// Retire the file `file_id` at `path` owned by `movie_id`, whose file
    /// disappeared from disk outside cider, in one transaction: delete the row
    /// and, when that leaves the movie with no file, record a `deleted` history
    /// row and monitor the movie again if cider itself unmonitored it.
    ///
    /// Returns `false`, having written nothing, when no row matches all three.
    ///
    /// # Errors
    /// As [`Self::delete_recorded`]: nothing is written on an error.
    pub async fn delete_vanished(
        &self,
        file_id: i64,
        path: &str,
        movie_id: i64,
        deleted_at: Timestamp,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let left_without_file = sqlx::query_scalar!(
            r#"SELECT NOT EXISTS (
                   SELECT 1 FROM movie_files WHERE movie_id = ?1 AND id <> ?2
               ) AS "left_without_file!: bool""#,
            movie_id,
            file_id,
        )
        .fetch_one(&mut *tx)
        .await?;
        let deleted = sqlx::query!(
            "DELETE FROM movie_files WHERE id = ?1 AND path = ?2 AND movie_id = ?3",
            file_id,
            path,
            movie_id,
        )
        .execute(&mut *tx)
        .await?;
        let matched = deleted.rows_affected() != 0;
        if matched {
            if left_without_file {
                let history = NewMovieHistory {
                    movie_id,
                    event: MovieHistoryKind::Deleted,
                    detail: Some(super::vanished_note(path)),
                    created_at: deleted_at,
                };
                movie_history::insert_with(&mut *tx, &history).await?;
                activity_event::forget_search_while_held(&mut tx, LostFile::Movie(movie_id))
                    .await?;
                activity_event::remonitor_if_auto_unmonitored(
                    &mut tx,
                    ActivitySubject::Movie(movie_id),
                )
                .await?;
            }
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(matched)
    }

    /// Every movie_files row's id and on-disk path.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn all_paths(&self) -> Result<Vec<(i64, String)>, StorageError> {
        let rows = sqlx::query!(r#"SELECT id AS "id!: i64", path FROM movie_files ORDER BY id"#)
            .fetch_all(self.pool.read())
            .await?;
        Ok(rows.into_iter().map(|row| (row.id, row.path)).collect())
    }

    fn decode_row(row: MovieFileRow) -> Result<MovieFile, StorageError> {
        Ok(MovieFile {
            id: row.id,
            movie_id: row.movie_id,
            path: row.path,
            size_bytes: i64_to_u64(row.size_bytes)?,
            quality: str_to_quality(&row.quality, "movie_files")?,
            added_at: unix_to_datetime(row.added_at, "added_at")?,
            grab_id: row.grab_id,
        })
    }
}

async fn insert_with<'executor, E>(
    executor: E,
    file: &NewMovieFile,
) -> Result<MovieFile, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let size_bytes = u64_to_i64(file.size_bytes)?;
    let quality = file.quality.as_str();
    let added_at = datetime_to_unix(file.added_at);
    let row = sqlx::query_as!(
        MovieFileRow,
        r#"INSERT INTO movie_files (movie_id, path, size_bytes, quality, added_at, grab_id)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6)
           RETURNING
               id AS "id!: i64",
               movie_id AS "movie_id!: i64",
               path,
               size_bytes AS "size_bytes!: i64",
               quality,
               added_at AS "added_at!: i64",
               grab_id AS "grab_id?: i64""#,
        file.movie_id,
        file.path,
        size_bytes,
        quality,
        added_at,
        file.grab_id,
    )
    .fetch_one(executor)
    .await?;
    MovieFileRepo::decode_row(row)
}

async fn relocate_with<'executor, E>(
    executor: E,
    file: &MovieFile,
    path: &str,
    size_bytes: u64,
    quality: QualityTier,
) -> Result<bool, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let size_bytes = u64_to_i64(size_bytes)?;
    let quality = quality.as_str();
    sqlx::query!(
        "UPDATE movie_files SET path = ?1, size_bytes = ?2, quality = ?3
             WHERE id = ?4 AND path = ?5 AND movie_id = ?6 AND grab_id IS ?7",
        path,
        size_bytes,
        quality,
        file.id,
        file.path,
        file.movie_id,
        file.grab_id,
    )
    .execute(executor)
    .await
    .map(|moved| moved.rows_affected() != 0)
    .map_err(|err| write_error(err, &format!("movie file {path}")))
}

// The settle's replaced row also keeps the grab link it was read with.
async fn delete_settled<'executor, E>(
    executor: E,
    replaced: &MovieFile,
) -> Result<bool, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let deleted = sqlx::query!(
        "DELETE FROM movie_files
             WHERE id = ?1 AND path = ?2 AND movie_id = ?3 AND grab_id IS ?4",
        replaced.id,
        replaced.path,
        replaced.movie_id,
        replaced.grab_id,
    )
    .execute(executor)
    .await?;
    Ok(deleted.rows_affected() != 0)
}

// A file id is reused once freed, so the delete matches the id, path and movie
// the row was read with; a row that no longer matches was retired meanwhile.
async fn delete_replaced<'executor, E>(
    executor: E,
    previous: &MovieFile,
) -> Result<bool, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let deleted = sqlx::query!(
        "DELETE FROM movie_files WHERE id = ?1 AND path = ?2 AND movie_id = ?3",
        previous.id,
        previous.path,
        previous.movie_id,
    )
    .execute(executor)
    .await?;
    Ok(deleted.rows_affected() != 0)
}

#[cfg(test)]
mod test;
