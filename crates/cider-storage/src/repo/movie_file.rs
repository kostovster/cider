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
use super::blocklist::{self, BlocklistKind};
use super::convert::{
    datetime_to_unix, i64_to_u64, str_to_quality, u64_to_i64, unix_to_datetime, write_error,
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
            } else if previous.path == import.file.path {
                // Its row went meanwhile, so the file at that name is not the
                // movie's to replace.
                return Err(StorageError::AlreadyExists(format!(
                    "an unrecorded file at {}",
                    previous.path
                )));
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
            if let Some(entry) = asked.and_then(OnDelete::blocklisted) {
                blocklist::insert_with(&mut *tx, entry, BlocklistKind::Permanent).await?;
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;

    use super::{
        MovieCopyChange, MovieRelocation, NewMovieFile, NewMovieImport, OnDelete, SettledMovieCopy,
    };
    use crate::error::StorageError;
    use crate::redact;
    use crate::repo::activity_event::CopySettled;
    use crate::repo::blocklist::NewBlocklistEntry;
    use crate::repo::grab_history::{GrabTarget, NewGrab};
    use crate::repo::movie::NewMovie;
    use crate::repo::movie_history::NewMovieHistory;
    use crate::storage::Storage;
    use crate::test_util::{self, Placement, TestStorage, at, seed_title, storage};
    use cider_core::{
        GrabStatus, GrabTargetKind, MediaType, MovieFile, MovieHistoryKind, QualityTier,
    };

    #[tokio::test]
    async fn insert_round_trips_by_id() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        let created = repo
            .insert(&sample(movie_id, "/data/movies/Fight Club.mkv"))
            .await
            .expect("insert");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(created, loaded);
        assert_eq!(8_000_000_000, loaded.size_bytes);
        assert_eq!(QualityTier::WebDl1080p, loaded.quality);
    }

    #[tokio::test]
    async fn the_insert_and_a_settled_move_store_the_bare_quality_word() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        let kept = repo
            .insert(&sample(movie_id, "/data/movies/kept.mkv"))
            .await
            .expect("insert");
        let moved = repo
            .insert(&sample(movie_id, "/data/movies/moved.mkv"))
            .await
            .expect("insert");
        let recorded = record_move(
            &storage,
            MovieRelocation {
                file: moved.clone(),
                path: "/data/movies/there.mkv".to_owned(),
                size_bytes: 1,
                quality: QualityTier::Unknown,
            },
        )
        .await;
        assert!(recorded, "the row still is the one the settle read");

        let stored: Vec<(i64, String)> =
            sqlx::query_as("SELECT id, quality FROM movie_files ORDER BY id")
                .fetch_all(storage.pool().read())
                .await
                .expect("raw read");

        assert_eq!(
            vec![
                (kept.id, "WebDl1080p".to_owned()),
                (moved.id, "Unknown".to_owned())
            ],
            stored,
            "a movie file stores its tier as the word every other file table stores",
        );
    }

    #[tokio::test]
    async fn a_stored_word_reads_back_as_its_tier_and_one_naming_no_tier_fails_the_read() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        let bare = repo
            .insert(&sample(movie_id, "/data/movies/bare.mkv"))
            .await
            .expect("insert");
        let unknown = repo
            .insert(&sample(movie_id, "/data/movies/unknown.mkv"))
            .await
            .expect("insert");
        for (id, word) in [(bare.id, "BluRay1080p"), (unknown.id, "Bluray-1080p")] {
            sqlx::query("UPDATE movie_files SET quality = ?1 WHERE id = ?2")
                .bind(word)
                .bind(id)
                .execute(storage.pool().write())
                .await
                .expect("raw write");
        }

        let read_bare = repo.by_id(bare.id).await.expect("bare read");
        let read_unknown = repo.by_id(unknown.id).await;

        assert_eq!(
            Some(MovieFile {
                quality: QualityTier::BluRay1080p,
                ..bare
            }),
            read_bare,
            "a stored bare word reads back as its tier",
        );
        assert!(
            matches!(
                &read_unknown,
                Err(StorageError::MalformedData(message))
                    if message == r#"unknown movie_files quality "Bluray-1080p""#
            ),
            "a stored word naming no tier is a decode error naming the table and word, \
             got {read_unknown:?}",
        );
    }

    #[tokio::test]
    async fn a_stored_grab_link_reads_back_through_every_read() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let grab_id = landed_grab(&storage).await;
        let repo = storage.movie_files();
        let created = repo
            .insert(&NewMovieFile {
                grab_id: Some(grab_id),
                ..sample(movie_id, "/data/movies/linked.mkv")
            })
            .await
            .expect("insert");
        let stored: (Option<i64>, i64) =
            sqlx::query_as("SELECT grab_id, added_at FROM movie_files WHERE id = ?1")
                .bind(created.id)
                .fetch_one(storage.pool().read())
                .await
                .expect("raw read");

        let reads = vec![
            repo.by_id(created.id).await.expect("by_id"),
            repo.by_path(&created.path).await.expect("by_path"),
            repo.by_movie(movie_id).await.expect("by_movie").pop(),
        ];
        assert_eq!(
            (
                (Some(grab_id), 100),
                Some(grab_id),
                vec![Some(created.clone()); 3]
            ),
            (stored, created.grab_id, reads),
            "the insert stores the grab link beside its landing time, returns it, and \
             every read decodes it",
        );
    }

    #[tokio::test]
    async fn a_settled_move_changes_the_row_it_was_read_as() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let grab_id = landed_grab(&storage).await;
        let repo = storage.movie_files();
        let file = repo
            .insert(&NewMovieFile {
                grab_id: Some(grab_id),
                ..sample(movie_id, "/data/movies/copy/Fight Club.mkv")
            })
            .await
            .expect("insert");
        let to = "/data/movies/Fight Club (1999)/Fight Club (1999) Bluray-1080p.mkv";

        let moved = record_move(
            &storage,
            MovieRelocation {
                file: file.clone(),
                path: to.to_owned(),
                size_bytes: 9_000_000_000,
                quality: QualityTier::BluRay1080p,
            },
        )
        .await;

        assert_eq!(
            (
                true,
                Some(MovieFile {
                    path: to.to_owned(),
                    size_bytes: 9_000_000_000,
                    quality: QualityTier::BluRay1080p,
                    ..file.clone()
                })
            ),
            (moved, repo.by_id(file.id).await.expect("by_id")),
            "the row keeps its id, movie, landing time and grab link at its new path",
        );
    }

    #[tokio::test]
    async fn a_settled_move_changes_nothing_when_the_id_was_reused_or_relinked() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let grab_id = landed_grab(&storage).await;
        let repo = storage.movie_files();
        let read = repo
            .insert(&sample(movie_id, "/data/movies/a.mkv"))
            .await
            .expect("insert");
        sqlx::query("DELETE FROM movie_files WHERE id = ?1")
            .bind(read.id)
            .execute(storage.pool().write())
            .await
            .expect("the read row goes");
        let reused = repo
            .insert(&sample(movie_id, "/data/movies/b.mkv"))
            .await
            .expect("insert");
        let relinked = MovieFile {
            grab_id: Some(grab_id),
            ..reused.clone()
        };

        let mut moved = Vec::new();
        for stale in [&read, &relinked] {
            let relocation = MovieRelocation {
                file: stale.clone(),
                path: "/data/movies/c.mkv".to_owned(),
                size_bytes: 1,
                quality: QualityTier::WebDl1080p,
            };
            moved.push(record_move(&storage, relocation).await);
        }

        assert_eq!(
            (read.id, vec![false, false], Some(reused.clone())),
            (
                reused.id,
                moved,
                repo.by_id(reused.id).await.expect("by_id")
            ),
            "a row whose id now names another file, or whose grab link changed, stays",
        );
    }

    #[tokio::test]
    async fn a_settled_copy_replaces_a_file_and_records_what_it_did_on_disk() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        let replaced = repo
            .insert(&sample(movie_id, "/data/movies/Heat (1995)/Heat.mkv"))
            .await
            .expect("insert");
        let landed = NewMovieFile {
            quality: QualityTier::BluRay1080p,
            ..sample(
                movie_id,
                "/data/movies/Heat (1995)/Heat (1995) Bluray-1080p.mkv",
            )
        };
        let settled = [
            CopySettled::Replaced {
                replaced: replaced.path.clone(),
                kept: landed.path.clone(),
            },
            CopySettled::Moved {
                from: "/data/movies/copy/Heat.mkv".to_owned(),
                to: landed.path.clone(),
            },
        ];

        let recorded = repo
            .record_settled(&SettledMovieCopy {
                movie_id,
                change: MovieCopyChange::Replaced {
                    landed: &landed,
                    replaced: &replaced,
                },
                settled: &settled,
                at: at(200),
            })
            .await
            .expect("record");

        assert_eq!(
            (
                true,
                vec![landed.path.clone()],
                vec![MovieHistoryKind::Upgraded],
                vec!["replaced".to_owned(), "moved".to_owned()],
            ),
            (
                recorded,
                repo.by_movie(movie_id)
                    .await
                    .expect("files")
                    .into_iter()
                    .map(|file| file.path)
                    .collect::<Vec<_>>(),
                recorded_history(&storage, movie_id)
                    .await
                    .into_iter()
                    .map(|row| row.event)
                    .collect::<Vec<_>>(),
                copy_settled_reasons(&storage, "movie", movie_id).await,
            ),
            "the better copy takes the movie with an upgrade, and the replace and the move \
             are each kept as an event of the movie",
        );
    }

    #[tokio::test]
    async fn a_settled_copy_whose_replaced_or_relocated_row_changed_writes_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let grab_id = landed_grab(&storage).await;
        let repo = storage.movie_files();
        let held = repo
            .insert(&sample(movie_id, "/data/movies/Heat (1995)/Heat.mkv"))
            .await
            .expect("insert");
        let relinked = MovieFile {
            grab_id: Some(grab_id),
            ..held.clone()
        };
        let landed = sample(movie_id, "/data/movies/Heat (1995)/Heat (1995).mkv");
        let settled = [CopySettled::RemovedCopy {
            copy: "/data/movies/copy/Heat.mkv".to_owned(),
            kept: held.path.clone(),
        }];
        let relocation = [MovieRelocation {
            file: relinked.clone(),
            path: "/data/movies/Heat (1995)/Heat (1995) WEBDL-1080p.mkv".to_owned(),
            size_bytes: 1,
            quality: QualityTier::WebDl1080p,
        }];

        let mut recorded = Vec::new();
        for change in [
            MovieCopyChange::Replaced {
                landed: &landed,
                replaced: &relinked,
            },
            MovieCopyChange::Relocated(&relocation),
        ] {
            recorded.push(
                repo.record_settled(&SettledMovieCopy {
                    movie_id,
                    change,
                    settled: &settled,
                    at: at(200),
                })
                .await
                .expect("record"),
            );
        }

        assert_eq!(
            (vec![false, false], vec![held], Vec::<String>::new()),
            (
                recorded,
                repo.by_movie(movie_id).await.expect("files"),
                copy_settled_reasons(&storage, "movie", movie_id).await,
            ),
            "a row whose grab link changed since it was read refuses the whole copy",
        );
    }

    #[tokio::test]
    async fn by_path_finds_the_file() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        let created = repo
            .insert(&sample(movie_id, "/data/movies/x.mkv"))
            .await
            .expect("insert");
        let loaded = repo
            .by_path("/data/movies/x.mkv")
            .await
            .expect("by_path")
            .expect("some");
        assert_eq!(created.id, loaded.id);
        assert_eq!(None, repo.by_path("/nope.mkv").await.expect("absent"));
    }

    #[tokio::test]
    async fn duplicate_path_is_rejected() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        repo.insert(&sample(movie_id, "/dup.mkv"))
            .await
            .expect("first");
        let err = repo.insert(&sample(movie_id, "/dup.mkv")).await;
        assert!(err.is_err(), "UNIQUE path must reject a duplicate");
    }

    #[tokio::test]
    async fn insert_with_unknown_movie_violates_fk() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let err = storage
            .movie_files()
            .insert(&sample(9_999, "/orphan.mkv"))
            .await;
        assert!(err.is_err(), "unknown movie_id must violate the FK");
    }

    #[tokio::test]
    async fn by_movie_lists_oldest_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        let mut newer = sample(movie_id, "/b.mkv");
        newer.added_at = at(200);
        let newer = repo.insert(&newer).await.expect("newer");
        let mut older = sample(movie_id, "/a.mkv");
        older.added_at = at(50);
        let older = repo.insert(&older).await.expect("older");
        let listed = repo.by_movie(movie_id).await.expect("by_movie");
        assert_eq!(vec![older.id, newer.id], vec![listed[0].id, listed[1].id]);
    }

    #[tokio::test]
    async fn delete_vanished_removes_the_row_and_records_the_disappearance() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        let file = repo
            .insert(&sample(movie_id, "/x.mkv"))
            .await
            .expect("insert");

        let matched = repo
            .delete_vanished(file.id, &file.path, movie_id, at(500))
            .await
            .expect("delete_vanished");

        assert!(matched, "the row the caller read matches");
        assert_eq!(
            None,
            repo.by_id(file.id).await.expect("by_id"),
            "the row is gone"
        );
        assert_eq!(
            vec![NewMovieHistory {
                movie_id,
                event: MovieHistoryKind::Deleted,
                detail: Some("file disappeared outside cider: /x.mkv".to_owned()),
                created_at: at(500),
            }],
            recorded_history(&storage, movie_id).await,
            "the disappearance is recorded",
        );
        assert!(
            recorded_blocklist(&storage).await.is_empty(),
            "a disappearance blocklists nothing",
        );
    }

    #[tokio::test]
    async fn delete_vanished_records_nothing_on_a_movie_another_file_still_backs() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        let gone = repo
            .insert(&sample(movie_id, "/x.mkv"))
            .await
            .expect("insert");
        let kept = repo
            .insert(&sample(movie_id, "/y.mkv"))
            .await
            .expect("a second file backs the movie");

        let matched = repo
            .delete_vanished(gone.id, &gone.path, movie_id, at(500))
            .await
            .expect("delete_vanished");

        assert!(matched, "the row the caller read matches");
        assert_eq!(
            vec![kept.clone()],
            repo.by_movie(movie_id).await.expect("by_movie"),
            "only the vanished row is gone",
        );
        assert!(
            recorded_history(&storage, movie_id).await.is_empty(),
            "a movie another file still backs records no disappearance",
        );

        let matched = repo
            .delete_vanished(kept.id, &kept.path, movie_id, at(600))
            .await
            .expect("delete_vanished");

        assert!(matched, "the last row matches");
        assert_eq!(
            vec![NewMovieHistory {
                movie_id,
                event: MovieHistoryKind::Deleted,
                detail: Some("file disappeared outside cider: /y.mkv".to_owned()),
                created_at: at(600),
            }],
            recorded_history(&storage, movie_id).await,
            "the movie's last file vanishing is recorded",
        );
    }

    #[tokio::test]
    async fn delete_vanished_writes_nothing_when_the_read_row_is_stale() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        let file = repo
            .insert(&sample(movie_id, "/x.mkv"))
            .await
            .expect("insert");

        // Since it was read, the id came to name another file, or another
        // movie's file.
        for (path, owner) in [("/replaced.mkv", movie_id), ("/x.mkv", movie_id + 1)] {
            let matched = repo
                .delete_vanished(file.id, path, owner, at(500))
                .await
                .expect("delete_vanished");
            assert!(!matched, "{path} owned by movie {owner} matches nothing");
        }

        assert_eq!(
            Some(file.clone()),
            repo.by_id(file.id).await.expect("by_id"),
            "the row stays",
        );
        assert!(
            recorded_history(&storage, movie_id).await.is_empty(),
            "no stale disappearance is recorded",
        );
    }

    #[tokio::test]
    async fn delete_recorded_removes_the_row_and_records_history_and_blocklist() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        let file = repo
            .insert(&sample(movie_id, "/x.mkv"))
            .await
            .expect("insert");

        let matched = repo
            .delete_recorded(
                file.id,
                &file.path,
                file.grab_id,
                &deleted(movie_id),
                Some(OnDelete::Blocklist(&blocklisted("rid-x"))),
            )
            .await
            .expect("delete_recorded");

        assert!(matched, "the row the caller resolved matches");
        assert_eq!(
            None,
            repo.by_id(file.id).await.expect("by_id"),
            "the row is gone"
        );
        assert_eq!(
            vec![deleted(movie_id)],
            recorded_history(&storage, movie_id).await,
            "the delete is recorded",
        );
        assert_eq!(
            vec![blocklisted("rid-x")],
            recorded_blocklist(&storage).await,
            "the release is blocklisted",
        );
    }

    #[tokio::test]
    async fn delete_recorded_writes_nothing_when_the_rows_grab_link_changed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let (resolved, relinked) = (landed_grab(&storage).await, landed_grab(&storage).await);
        let repo = storage.movie_files();
        let file = repo
            .insert(&NewMovieFile {
                grab_id: Some(resolved),
                ..sample(movie_id, "/x.mkv")
            })
            .await
            .expect("insert");
        // Since the caller resolved the release from it, the row came to name
        // another grab.
        sqlx::query("UPDATE movie_files SET grab_id = ?1 WHERE id = ?2")
            .bind(relinked)
            .bind(file.id)
            .execute(storage.pool().write())
            .await
            .expect("re-link");

        let matched = repo
            .delete_recorded(
                file.id,
                &file.path,
                Some(resolved),
                &deleted(movie_id),
                Some(OnDelete::Blocklist(&blocklisted("rid-x"))),
            )
            .await
            .expect("delete_recorded");

        assert_eq!(
            (
                false,
                Some(Some(relinked)),
                Vec::<NewMovieHistory>::new(),
                Vec::<NewBlocklistEntry>::new(),
            ),
            (
                matched,
                repo.by_id(file.id)
                    .await
                    .expect("by_id")
                    .map(|row| row.grab_id),
                recorded_history(&storage, movie_id).await,
                recorded_blocklist(&storage).await,
            ),
            "a row whose grab link changed matches nothing: it stays, and no history \
             or blocklist row is written",
        );
    }

    #[tokio::test]
    async fn delete_recorded_writes_nothing_when_the_resolved_row_is_stale() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        let file = repo
            .insert(&sample(movie_id, "/x.mkv"))
            .await
            .expect("insert");

        // Since it was read, the id came to name another file, or another
        // movie's file.
        for (path, owner) in [("/replaced.mkv", movie_id), ("/x.mkv", movie_id + 1)] {
            let matched = repo
                .delete_recorded(
                    file.id,
                    path,
                    file.grab_id,
                    &deleted(owner),
                    Some(OnDelete::Blocklist(&blocklisted("rid-x"))),
                )
                .await
                .expect("delete_recorded");
            assert!(!matched, "{path} owned by movie {owner} matches nothing");
        }
        assert_eq!(
            Some(file.clone()),
            repo.by_id(file.id).await.expect("by_id"),
            "the row stays",
        );
        // Since it was read, the row was removed.
        repo.delete_recorded(file.id, &file.path, file.grab_id, &deleted(movie_id), None)
            .await
            .expect("the row is removed");
        let matched = repo
            .delete_recorded(
                file.id,
                &file.path,
                file.grab_id,
                &deleted(movie_id),
                Some(OnDelete::Blocklist(&blocklisted("rid-x"))),
            )
            .await
            .expect("delete_recorded");
        assert!(!matched, "a removed row matches nothing");

        assert_eq!(
            vec![deleted(movie_id)],
            recorded_history(&storage, movie_id).await,
            "only the removal is recorded, never the stale delete",
        );
        assert_eq!(
            Vec::<NewBlocklistEntry>::new(),
            recorded_blocklist(&storage).await,
            "no stale delete blocklists",
        );
    }

    #[tokio::test]
    async fn delete_recorded_blocklists_exactly_as_the_blocklist_repo_does() {
        // A reconciler row the operator's entry lands on, and an entry carrying
        // none of the attribution and a reason that needs sanitising: the
        // upsert must keep the attribution and refresh reason and time.
        let reconciler_row = NewBlocklistEntry {
            release_id: "rid-x".to_owned(),
            title: Some("Fight.Club.1999.1080p.WEB-DL".to_owned()),
            target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 1,
            }),
            reason: "stalled past the TTL".to_owned(),
            indexer: Some("rutracker".to_owned()),
            blocklisted_at: 100,
        };
        let entry = NewBlocklistEntry {
            release_id: "rid-x".to_owned(),
            title: None,
            target: None,
            reason: "refused by https://tracker.example/announce/passkey123?uk=secret".to_owned(),
            indexer: None,
            blocklisted_at: 900,
        };
        let merged = NewBlocklistEntry {
            reason: redact::sanitize_failure_reason(&entry.reason),
            blocklisted_at: 900,
            ..reconciler_row.clone()
        };
        let TestStorage {
            storage: via_repo,
            dir: _repo_dir,
        } = storage().await;
        let reconciler_target = reconciler_row
            .target
            .expect("the reconciler row names a movie");
        seed_title(&via_repo, reconciler_target).await;
        via_repo
            .blocklist()
            .insert(&reconciler_row)
            .await
            .expect("reconciler row");
        via_repo
            .blocklist()
            .insert(&entry)
            .await
            .expect("repo insert");
        let TestStorage {
            storage: via_delete,
            dir: _delete_dir,
        } = storage().await;
        seed_title(&via_delete, reconciler_target).await;
        via_delete
            .blocklist()
            .insert(&reconciler_row)
            .await
            .expect("reconciler row");
        let movie_id = movie(&via_delete).await;
        let file = via_delete
            .movie_files()
            .insert(&sample(movie_id, "/x.mkv"))
            .await
            .expect("insert");

        via_delete
            .movie_files()
            .delete_recorded(
                file.id,
                &file.path,
                file.grab_id,
                &deleted(movie_id),
                Some(OnDelete::Blocklist(&entry)),
            )
            .await
            .expect("delete_recorded");

        assert_eq!(
            vec![merged.clone()],
            recorded_blocklist(&via_repo).await,
            "the repo insert upserts",
        );
        assert_eq!(
            vec![merged],
            recorded_blocklist(&via_delete).await,
            "the unit of work stores what the repo insert stores",
        );
    }

    #[tokio::test]
    async fn only_a_delete_asking_for_another_copy_monitors_its_movie() {
        let entry = blocklisted("rid-x");
        for (asked, monitored, releases) in [
            (None, false, vec![]),
            (Some(OnDelete::Blocklist(&entry)), false, vec!["rid-x"]),
            (
                Some(OnDelete::GetAnother(Some(&entry))),
                true,
                vec!["rid-x"],
            ),
            (Some(OnDelete::GetAnother(None)), true, vec![]),
        ] {
            let TestStorage { storage, dir: _dir } = storage().await;
            let movie_id = unmonitored_movie(&storage).await;
            let file = storage
                .movie_files()
                .insert(&sample(movie_id, "/x.mkv"))
                .await
                .expect("insert");

            let matched = storage
                .movie_files()
                .delete_recorded(file.id, &file.path, file.grab_id, &deleted(movie_id), asked)
                .await
                .expect("delete_recorded");

            assert_eq!(
                (true, monitored, releases),
                (
                    matched,
                    is_monitored(&storage, movie_id).await,
                    recorded_blocklist(&storage)
                        .await
                        .iter()
                        .map(|entry| entry.release_id.as_str())
                        .collect(),
                ),
                "{asked:?}",
            );
        }
    }

    #[tokio::test]
    async fn asking_for_another_copy_writes_nothing_when_the_row_changed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = unmonitored_movie(&storage).await;
        let repo = storage.movie_files();
        let file = repo
            .insert(&sample(movie_id, "/x.mkv"))
            .await
            .expect("insert");
        let entry = blocklisted("rid-x");

        let mut matched = Vec::new();
        for (path, grab_id) in [("/before.mkv", None), ("/x.mkv", Some(77))] {
            matched.push(
                repo.delete_recorded(
                    file.id,
                    path,
                    grab_id,
                    &deleted(movie_id),
                    Some(OnDelete::GetAnother(Some(&entry))),
                )
                .await
                .expect("delete_recorded"),
            );
        }

        assert_eq!(
            (
                vec![false, false],
                Some(file.clone()),
                false,
                Vec::<NewMovieHistory>::new(),
                Vec::<NewBlocklistEntry>::new(),
            ),
            (
                matched,
                repo.by_id(file.id).await.expect("by_id"),
                is_monitored(&storage, movie_id).await,
                recorded_history(&storage, movie_id).await,
                recorded_blocklist(&storage).await,
            ),
            "a replaced or re-linked row stays, and nothing is recorded or monitored",
        );
    }

    #[tokio::test]
    async fn asking_for_another_copy_deletes_nothing_when_the_movie_cannot_be_monitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = unmonitored_movie(&storage).await;
        let repo = storage.movie_files();
        let file = repo
            .insert(&sample(movie_id, "/x.mkv"))
            .await
            .expect("insert");
        sqlx::query(
            "CREATE TRIGGER refuse_monitor BEFORE UPDATE OF monitored ON movies
             BEGIN SELECT RAISE(ABORT, 'monitor refused'); END",
        )
        .execute(storage.pool().write())
        .await
        .expect("fail the delete's last write");
        let entry = blocklisted("rid-x");

        let deletion = repo
            .delete_recorded(
                file.id,
                &file.path,
                file.grab_id,
                &deleted(movie_id),
                Some(OnDelete::GetAnother(Some(&entry))),
            )
            .await;

        assert!(deletion.is_err(), "the refused monitor fails the delete");
        assert_eq!(
            (
                Some(file.clone()),
                Vec::<NewMovieHistory>::new(),
                Vec::<NewBlocklistEntry>::new(),
            ),
            (
                repo.by_id(file.id).await.expect("by_id"),
                recorded_history(&storage, movie_id).await,
                recorded_blocklist(&storage).await,
            ),
            "the row, the history and the blocklist are as before the delete",
        );
    }

    async fn unmonitored_movie(storage: &Storage) -> i64 {
        let movie_id = movie(storage).await;
        storage
            .movies()
            .set_monitored(movie_id, false)
            .await
            .expect("unmonitor");
        movie_id
    }

    async fn is_monitored(storage: &Storage, movie_id: i64) -> bool {
        storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("by_id")
            .expect("the movie")
            .movie
            .monitored
    }

    async fn movie(storage: &Storage) -> i64 {
        let placement = Placement::seed(
            storage,
            "/data/movies",
            test_util::quality_profile(
                "Test",
                MediaType::Movies,
                &[QualityTier::WebDl1080p],
                QualityTier::WebDl1080p,
            ),
        )
        .await;
        let created = storage
            .movies()
            .create(&NewMovie {
                year: Some(1999),
                ..test_util::new_movie(550, "Fight Club", placement)
            })
            .await
            .expect("movie");
        created.id
    }

    #[tokio::test]
    async fn record_import_rolls_back_every_write_when_one_fails() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let replaced = storage
            .movie_files()
            .insert(&sample(movie_id, "/data/movies/Fight Club 720p.mkv"))
            .await
            .expect("the file the import replaces");
        storage
            .movies()
            .set_monitored(movie_id, false)
            .await
            .expect("unmonitor");
        sqlx::query(
            "CREATE TRIGGER refuse_monitor BEFORE UPDATE OF monitored ON movies
             BEGIN SELECT RAISE(ABORT, 'monitor refused'); END",
        )
        .execute(storage.pool().write())
        .await
        .expect("fail the import's last write");

        let recorded = storage
            .movie_files()
            .record_import(NewMovieImport {
                file: sample(movie_id, "/data/movies/Fight Club.mkv"),
                replaced: std::slice::from_ref(&replaced),
                is_upgrade: true,
                detail: Some("/data/movies/Fight Club.mkv".to_owned()),
                monitors_movie: true,
                settled: &[],
            })
            .await;
        let files = storage
            .movie_files()
            .by_movie(movie_id)
            .await
            .expect("files");
        let history = storage
            .movie_history()
            .by_movie(movie_id)
            .await
            .expect("history");
        let monitored = storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("by_id")
            .expect("the movie")
            .movie
            .monitored;

        assert!(recorded.is_err(), "the refused monitor fails the import");
        assert_eq!(
            (vec![replaced], Vec::new(), false),
            (files, history, monitored),
            "the replaced row, the history and the flag are as before the import",
        );
    }

    #[tokio::test]
    async fn record_import_refuses_the_name_of_a_replaced_file_the_movie_no_longer_records() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        let name = "/data/movies/Fight Club (1999) WEBDL-1080p.mkv";
        let other = repo
            .insert(&sample(movie_id, "/data/movies/Fight Club 720p.mkv"))
            .await
            .expect("the other held file");
        let held = repo.insert(&sample(movie_id, name)).await.expect("held");
        sqlx::query("DELETE FROM movie_files WHERE id = ?1")
            .bind(held.id)
            .execute(storage.pool().write())
            .await
            .expect("the operator keeps the file and deletes its row meanwhile");

        let refused = repo
            .record_import(NewMovieImport {
                file: sample(movie_id, name),
                replaced: &[other.clone(), held],
                is_upgrade: false,
                detail: None,
                monitors_movie: false,
                settled: &[],
            })
            .await;

        assert!(
            matches!(refused, Err(StorageError::AlreadyExists(_))),
            "the name now holds a file that is not the movie's: {refused:?}",
        );
        assert_eq!(
            (vec![other], Vec::new()),
            (
                repo.by_movie(movie_id).await.expect("files"),
                recorded_history(&storage, movie_id).await
            ),
            "nothing is recorded and the other held file keeps its row",
        );
    }

    #[tokio::test]
    async fn record_import_deletes_every_replaced_row_still_matching_its_id_path_and_movie() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage).await;
        let repo = storage.movie_files();
        let mut held = Vec::new();
        for path in [
            "/data/movies/Fight Club 720p.mkv",
            "/data/movies/Fight Club Extended 720p.mkv",
            "/data/movies/Fight Club Theatrical 720p.mkv",
        ] {
            held.push(repo.insert(&sample(movie_id, path)).await.expect("held"));
        }
        sqlx::query("UPDATE movie_files SET path = ?1 WHERE id = ?2")
            .bind("/data/movies/Fight Club Theatrical 720p moved.mkv")
            .bind(held[2].id)
            .execute(storage.pool().write())
            .await
            .expect("move the third row after it was read");
        let landed = sample(movie_id, "/data/movies/Fight Club (1999) WEBDL-1080p.mkv");
        let settled: Vec<CopySettled> = held
            .iter()
            .map(|replaced| CopySettled::Replaced {
                replaced: replaced.path.clone(),
                kept: landed.path.clone(),
            })
            .collect();

        let recorded = repo
            .record_import(NewMovieImport {
                file: landed.clone(),
                replaced: &held,
                is_upgrade: true,
                detail: Some(landed.path.clone()),
                monitors_movie: false,
                settled: &settled,
            })
            .await
            .expect("record");

        assert_eq!(
            (
                BTreeSet::from([held[0].id, held[1].id]),
                vec![
                    "/data/movies/Fight Club Theatrical 720p moved.mkv".to_owned(),
                    landed.path.clone(),
                ],
                vec![MovieHistoryKind::Upgraded],
                Vec::<String>::new(),
            ),
            (
                recorded.removed_replaced_ids,
                repo.by_movie(movie_id)
                    .await
                    .expect("files")
                    .into_iter()
                    .map(|file| file.path)
                    .collect::<Vec<_>>(),
                recorded_history(&storage, movie_id)
                    .await
                    .into_iter()
                    .map(|row| row.event)
                    .collect::<Vec<_>>(),
                copy_settled_reasons(&storage, "movie", movie_id).await,
            ),
            "each replaced row still holding its id, path and movie goes, a moved one stays, \
             and no copy_settled event is written while one row did not match",
        );
    }

    async fn landed_grab(storage: &Storage) -> i64 {
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-landed".to_owned()),
                status: GrabStatus::Imported,
                ..test_util::new_grab("rid-landed", "Fight.Club.1999.1080p.WEB-DL", 50)
            })
            .await
            .expect("grab")
            .id
    }

    fn sample(movie_id: i64, path: &str) -> NewMovieFile {
        test_util::movie_file(
            movie_id,
            path.to_owned(),
            8_000_000_000,
            QualityTier::WebDl1080p,
            at(100),
        )
    }

    fn deleted(movie_id: i64) -> NewMovieHistory {
        NewMovieHistory {
            movie_id,
            event: MovieHistoryKind::Deleted,
            detail: Some("operator deleted /x.mkv (row removed, file left on disk)".to_owned()),
            created_at: at(500),
        }
    }

    fn blocklisted(release_id: &str) -> NewBlocklistEntry {
        NewBlocklistEntry {
            release_id: release_id.to_owned(),
            title: Some("Fight.Club.1999.1080p.WEB-DL".to_owned()),
            target: None,
            reason: "deleted by operator".to_owned(),
            indexer: None,
            blocklisted_at: 500,
        }
    }

    async fn record_move(storage: &Storage, relocation: MovieRelocation) -> bool {
        storage
            .movie_files()
            .record_settled(&SettledMovieCopy {
                movie_id: relocation.file.movie_id,
                change: MovieCopyChange::Relocated(&[relocation]),
                settled: &[],
                at: at(200),
            })
            .await
            .expect("record")
    }

    async fn copy_settled_reasons(storage: &Storage, kind: &str, id: i64) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT reason FROM activity_event
              WHERE kind = 'copy_settled' AND subject_kind = ?1 AND subject_id = ?2 ORDER BY id",
        )
        .bind(kind)
        .bind(id)
        .fetch_all(storage.pool().read())
        .await
        .expect("the events read")
    }

    async fn recorded_history(storage: &Storage, movie_id: i64) -> Vec<NewMovieHistory> {
        storage
            .movie_history()
            .by_movie(movie_id)
            .await
            .expect("history reads back")
            .into_iter()
            .map(|row| NewMovieHistory {
                movie_id: row.movie_id,
                event: row.event,
                detail: row.detail,
                created_at: row.created_at,
            })
            .collect()
    }

    async fn recorded_blocklist(storage: &Storage) -> Vec<NewBlocklistEntry> {
        storage
            .blocklist()
            .list()
            .await
            .expect("blocklist reads back")
            .into_iter()
            .map(|entry| NewBlocklistEntry {
                release_id: entry.release_id,
                title: entry.title,
                target: entry.target,
                reason: entry.reason,
                indexer: entry.indexer,
                blocklisted_at: entry.blocklisted_at,
            })
            .collect()
    }
}
