//! Track-file persistence — the imported files backing a track.
//!
//! A `track_files`
//! row's `track_id` is `ON DELETE CASCADE`, so deleting a track removes its
//! file rows.

use jiff::Timestamp;
use std::collections::{BTreeSet, HashSet};

use cider_core::{MbId, QualityTier, Track, TrackFile, TrackHistoryKind};
use sqlx::{Executor, Sqlite, SqliteConnection};

use super::activity_event::{self, ActivitySubject, CopySettled, LostFile};
use super::album;
use super::convert::{
    datetime_to_unix, i64_to_u32, i64_to_u64, str_to_mb_opt, str_to_quality_opt, u64_to_i64,
    unix_to_datetime, write_error,
};
use super::left_name::{self, LeftName};
use super::on_delete::OnDelete;
use super::track_history::{self, NewTrackHistory};
use crate::error::StorageError;
use crate::pool::Pool;

/// Input to [`TrackFileRepo::insert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTrackFile {
    /// Owning track.
    pub track_id: i64,
    /// Absolute path of the imported file.
    pub path: String,
    pub size_bytes: u64,
    /// Quality tier the import resolved to, when classified.
    pub quality: Option<QualityTier>,
    /// Parsed-release metadata as a JSON document, when present.
    pub parsed: Option<String>,
    pub imported_at: Timestamp,
    /// The `grab_history` row whose download the file landed from, or `None`
    /// when no grab produced it (a library scan, an album rescan, an untargeted
    /// download, a re-walk of a finished grab).
    pub grab_id: Option<i64>,
}

/// A file backing a track that carries a given recording — returned by
/// [`TrackFileRepo::files_for_recording`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingFile {
    /// The `track_files` row.
    pub file_id: i64,
    /// The track the file backs.
    pub track_id: i64,
    /// The album that track belongs to.
    pub album_id: i64,
    /// Absolute path of the file.
    pub path: String,
    /// How many files back that track, this one included.
    pub track_file_count: u32,
}

/// A better copy that replaces a track's recorded file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replacement {
    /// The recorded file it replaces, as the caller read its row.
    pub replaced: TrackFile,
    /// The row that records the better copy.
    pub by: NewTrackFile,
}

/// A recorded file moved to `path`, its row as the caller read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relocation {
    pub file: TrackFile,
    pub path: String,
    pub size_bytes: u64,
}

/// A recorded file that takes track `track_id` at `path`, with its track's
/// history, its row as the caller read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reassignment {
    pub file: TrackFile,
    pub track_id: i64,
    pub path: String,
    pub size_bytes: u64,
}

/// One unit of an album's settled files.
#[derive(Debug, Clone, Copy)]
pub struct SettledUnit<'unit> {
    pub album_id: i64,
    pub landed: &'unit [NewTrackFile],
    pub replacements: &'unit [Replacement],
    pub relocations: &'unit [Relocation],
    pub reassignments: &'unit [Reassignment],
    /// Recorded files whose rows go, each as the caller read it.
    pub removals: &'unit [TrackFile],
    /// What the settle did on disk, each kept as an event of the album.
    pub settled: &'unit [CopySettled],
    pub monitors_album: bool,
    /// When the settle happened.
    pub at: Timestamp,
}

/// A recorded file that takes track `track_id` at `path`, its row as the
/// caller read it; its track's history stays where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refile {
    pub file: TrackFile,
    pub track_id: i64,
    pub path: String,
    pub size_bytes: u64,
}

/// What the re-judge of recorded files changes in one set of albums.
#[derive(Debug, Clone, Copy)]
pub struct RejudgedSet<'set> {
    pub refiles: &'set [Refile],
    pub replacements: &'set [Replacement],
    /// Recorded files whose rows go, each as the caller read it.
    pub removals: &'set [TrackFile],
    /// Every track the set reads or writes, as the caller planned with it.
    pub tracks: &'set [Track],
    pub settled: &'set [AlbumEvent],
    pub at: Timestamp,
}

/// What a set did with one file on disk, kept as an event of album `album_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumEvent {
    pub album_id: i64,
    pub settled: CopySettled,
}

/// A track's own (lowest-id) file found under a folder — returned by
/// [`TrackFileRepo::own_files_under`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderOwnFile {
    /// The album the file's track belongs to.
    pub album_id: i64,
    /// The recording the file's track carries, when linked.
    pub recording: Option<MbId>,
}

/// A recorded file found under a folder, and the album its track belongs to,
/// returned by [`TrackFileRepo::recorded_under`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedUnder {
    pub album_id: i64,
    pub path: String,
}

/// The half-open range `[lower, upper)` every path under a directory falls in:
/// a path under `folder/` sorts from `folder/` up to, not including, `folder0`
/// ('0' is the byte after '/', and SQLite compares TEXT bytewise under the
/// BINARY collation). A range keeps the `path` UNIQUE index usable where a
/// `LIKE` could not, and a folder name may carry `%` or `_`. The range is
/// textual: it relies on stored paths being normalised absolute paths (no `.`
/// or `..` segments, no doubled `/`), so a path spelled otherwise can fall
/// outside it.
pub(super) struct PathsUnder {
    pub lower: String,
    pub upper: String,
}

impl PathsUnder {
    /// The range of paths under `folder`, given without a trailing `/`.
    pub(super) fn new(folder: &str) -> Self {
        Self {
            lower: format!("{folder}/"),
            upper: format!("{folder}0"),
        }
    }
}

struct TrackFileRow {
    id: i64,
    track_id: i64,
    path: String,
    size_bytes: i64,
    quality: Option<String>,
    parsed: Option<String>,
    imported_at: i64,
    grab_id: Option<i64>,
}

// `TrackFileRow`'s typed column list, spliced into its queries by `with_sql!`;
// it names its table, since a query that joins others reads it too.
macro_rules! track_file_row {
    (@splice [$($callee:ident)::+] [$($done:tt)*] $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)* r#"track_files.id AS "id!: i64",
                   track_files.track_id AS "track_id!: i64",
                   track_files.path,
                   track_files.size_bytes AS "size_bytes!: i64",
                   track_files.quality AS "quality?: String",
                   track_files.parsed AS "parsed?: String",
                   track_files.imported_at AS "imported_at!: i64",
                   track_files.grab_id AS "grab_id?: i64""#
        ] $($rest)*)
    };
}

/// Persistence for the `track_files` table.
pub struct TrackFileRepo<'a> {
    pool: &'a Pool,
}

impl<'a> TrackFileRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a track file and return the stored row.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] if `size_bytes` exceeds `i64::MAX` or a
    /// read-back row is inconsistent, [`StorageError::AlreadyExists`] on a
    /// duplicate `path`, or [`StorageError::Query`] on a query failure (an
    /// unknown `track_id` violates the FK).
    pub async fn insert(&self, file: &NewTrackFile) -> Result<TrackFile, StorageError> {
        insert_with(self.pool.write(), file).await
    }

    /// Record landed `files` in one transaction: insert each file and its
    /// track's `Imported` history row, and monitor `monitors_album` when given.
    /// A failed write records nothing.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] on a duplicate path,
    /// [`StorageError::MalformedData`] on an inconsistent read-back, or
    /// [`StorageError::Query`] on any other query failure.
    pub async fn record_landed(
        &self,
        files: &[NewTrackFile],
        monitors_album: Option<i64>,
    ) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        for file in files {
            insert_with_history(&mut tx, file, TrackHistoryKind::Imported).await?;
        }
        if let Some(album_id) = monitors_album {
            album::set_monitored_with(&mut *tx, album_id, true).await?;
        }
        tx.commit().await.map_err(StorageError::from)
    }

    /// Record a settled unit in one transaction; `false`, writing nothing, when
    /// a row it replaces, relocates, reassigns or removes changed since read.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] on a duplicate path,
    /// [`StorageError::Json`] when an event's detail cannot be encoded,
    /// [`StorageError::MalformedData`] or [`StorageError::Query`] when a write
    /// fails.
    pub async fn record_settled(&self, unit: &SettledUnit<'_>) -> Result<bool, StorageError> {
        self.record_relocated(unit, &[]).await
    }

    /// Record a settled unit whose files left the names `left`, each still to go
    /// from the disk, in one transaction; `false`, writing nothing, when a row it
    /// replaces, relocates, reassigns or removes changed since read.
    ///
    /// A name that stands now is to go no longer, whichever album left it.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] on a duplicate path,
    /// [`StorageError::Json`] when an event's detail cannot be encoded,
    /// [`StorageError::MalformedData`] or [`StorageError::Query`] when a write
    /// fails.
    pub async fn record_relocated(
        &self,
        unit: &SettledUnit<'_>,
        left: &[LeftName],
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let recorded = settled_with(&mut tx, unit).await?;
        if recorded {
            left_name::record_with(&mut tx, unit.album_id, left).await?;
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(recorded)
    }

    /// Record a re-judged set in one transaction, monitoring again an album cider
    /// unmonitored whose track it empties; `false`, writing nothing, when a track
    /// or row changed since the plan or a taken track holds a file it keeps.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] on a path any row holds, one the set takes
    /// away included; [`StorageError::Json`] when an event's detail cannot be
    /// encoded, another [`StorageError`] when a write fails.
    pub async fn record_rejudged(&self, set: &RejudgedSet<'_>) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let recorded = rejudged_with(&mut tx, set).await?;
        if recorded {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(recorded)
    }

    /// Every file a grab of its own album landed before migration
    /// `migration` was applied to this database, on a track of known length;
    /// never an item grab's, by album then id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn landed_by_album_grabs_before(
        &self,
        migration: i64,
    ) -> Result<Vec<TrackFile>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            TrackFileRow,
            r#"SELECT
                   "# + track_file_row!() + r#"
               FROM track_files
               JOIN tracks t ON t.id = track_files.track_id
               JOIN grab_history g ON g.id = track_files.grab_id
               JOIN _sqlx_migrations m ON m.version = ?1
               WHERE g.album_id = t.album_id
                 AND track_files.imported_at < unixepoch(m.installed_on)
                 AND t.duration_ms IS NOT NULL
                 AND NOT EXISTS (SELECT 1 FROM grab_tracks c WHERE c.grab_id = g.id)
               ORDER BY t.album_id, track_files.id"#,
            migration,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// Record that `file`, as the caller read it, now lies at `path` with
    /// `size_bytes` and `quality`; `false`, writing nothing, when no row still
    /// has its id, path, track and grab link.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] when another row records `path`,
    /// [`StorageError::MalformedData`] or [`StorageError::Query`] when the
    /// write fails.
    pub async fn relocate(
        &self,
        file: &TrackFile,
        path: &str,
        size_bytes: u64,
        quality: Option<QualityTier>,
    ) -> Result<bool, StorageError> {
        relocate_with(self.pool.write(), file, path, size_bytes, quality).await
    }

    /// Fetch a track file by id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure (including an
    /// unrecognised stored quality tier), or [`StorageError::Query`] on a query
    /// failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<TrackFile>, StorageError> {
        let row = super::with_sql!(sqlx::query_as {
            TrackFileRow,
            r#"SELECT
                   "# + track_file_row!() + r#"
               FROM track_files WHERE id = ?1"#,
            id,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// Fetch a track file by its on-disk path, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure (including an
    /// unrecognised stored quality tier), or [`StorageError::Query`] on a query
    /// failure.
    pub async fn by_path(&self, path: &str) -> Result<Option<TrackFile>, StorageError> {
        let row = super::with_sql!(sqlx::query_as {
            TrackFileRow,
            r#"SELECT
                   "# + track_file_row!() + r#"
               FROM track_files WHERE path = ?1"#,
            path,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// List every file backing `track_id`, oldest first then by id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure (including an
    /// unrecognised stored quality tier), or [`StorageError::Query`] on a query
    /// failure.
    pub async fn by_track(&self, track_id: i64) -> Result<Vec<TrackFile>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            TrackFileRow,
            r#"SELECT
                   "# + track_file_row!() + r#"
               FROM track_files WHERE track_id = ?1 ORDER BY imported_at, id"#,
            track_id,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// List every file backing a track of `album_id`, in the tracks' slot
    /// order, a track's own files oldest first then by id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure (including an
    /// unrecognised stored quality tier), or [`StorageError::Query`] on a query
    /// failure.
    pub async fn by_album(&self, album_id: i64) -> Result<Vec<TrackFile>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            TrackFileRow,
            r#"SELECT
                   "# + track_file_row!() + r#"
               FROM track_files
               JOIN tracks t ON t.id = track_files.track_id
               WHERE t.album_id = ?1
               ORDER BY t.disc_number, t.track_number, t.id, track_files.imported_at, track_files.id"#,
            album_id,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The subset of `track_ids` that have at least one imported file.
    ///
    /// A track absent from the result has no file. An empty `track_ids` slice returns
    /// an empty set without touching the database.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn track_ids_with_files(
        &self,
        track_ids: &[i64],
    ) -> Result<HashSet<i64>, StorageError> {
        if track_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let ids = serde_json::to_string(track_ids)?;
        let held = sqlx::query_scalar!(
            r#"SELECT DISTINCT track_id AS "track_id!: i64"
               FROM track_files
               WHERE track_id IN (SELECT value FROM json_each(?1))"#,
            ids,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(held.into_iter().collect())
    }

    /// The tracks of `album_id` that have at least one imported file.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn album_track_ids_with_files(
        &self,
        album_id: i64,
    ) -> Result<HashSet<i64>, StorageError> {
        let ids = sqlx::query_scalar!(
            r#"SELECT DISTINCT f.track_id AS "track_id!: i64"
               FROM track_files f
               JOIN tracks t ON t.id = f.track_id
               WHERE t.album_id = ?1"#,
            album_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(ids.into_iter().collect())
    }

    /// Every file backing a track that carries `recording`, by file id, with
    /// the number of files backing its track.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a count that does not fit `u32`, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn files_for_recording(
        &self,
        recording: &MbId,
    ) -> Result<Vec<RecordingFile>, StorageError> {
        let mb = recording.as_str();
        sqlx::query!(
            r#"SELECT
                   f.id AS "file_id!: i64",
                   f.track_id AS "track_id!: i64",
                   t.album_id AS "album_id!: i64",
                   f.path AS "path!: String",
                   (SELECT count(*) FROM track_files o WHERE o.track_id = f.track_id)
                       AS "track_file_count!: i64"
               FROM track_files f
               JOIN tracks t ON t.id = f.track_id
               WHERE t.mb_id = ?1
               ORDER BY f.id"#,
            mb,
        )
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
        .and_then(|rows| {
            rows.into_iter()
                .map(|row| {
                    i64_to_u32(row.track_file_count, "track file count").map(|track_file_count| {
                        RecordingFile {
                            file_id: row.file_id,
                            track_id: row.track_id,
                            album_id: row.album_id,
                            path: row.path,
                            track_file_count,
                        }
                    })
                })
                .collect()
        })
    }

    /// The path of each `album_id` track's own (lowest-id) file, in slot order.
    /// A track without a file contributes nothing.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn own_file_paths(&self, album_id: i64) -> Result<Vec<String>, StorageError> {
        sqlx::query_scalar!(
            r#"SELECT f.path AS "path!: String"
               FROM track_files f
               JOIN tracks t ON t.id = f.track_id
               WHERE t.album_id = ?1
                 AND f.id = (SELECT min(o.id) FROM track_files o WHERE o.track_id = f.track_id)
               ORDER BY t.disc_number, t.track_number"#,
            album_id,
        )
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// Every track's own (lowest-id) file anywhere under the directory
    /// `folder` (given without a trailing `/`), by file id: the album its track
    /// belongs to and the recording that track carries.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] if a stored recording id is not a
    /// canonical MBID, or [`StorageError::Query`] on a query failure.
    pub async fn own_files_under(&self, folder: &str) -> Result<Vec<FolderOwnFile>, StorageError> {
        let paths = PathsUnder::new(folder);
        sqlx::query!(
            r#"SELECT t.album_id AS "album_id!: i64", t.mb_id AS "mb_id?: String"
               FROM track_files f
               JOIN tracks t ON t.id = f.track_id
               WHERE f.path >= ?1 AND f.path < ?2
                 AND f.id = (SELECT min(o.id) FROM track_files o WHERE o.track_id = f.track_id)
               ORDER BY f.id"#,
            paths.lower,
            paths.upper,
        )
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
        .and_then(|rows| {
            rows.into_iter()
                .map(|row| {
                    str_to_mb_opt(row.mb_id).map(|recording| FolderOwnFile {
                        album_id: row.album_id,
                        recording,
                    })
                })
                .collect()
        })
    }

    /// Every recorded file anywhere under the directory `folder` (given without
    /// a trailing `/`), by path.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn recorded_under(&self, folder: &str) -> Result<Vec<RecordedUnder>, StorageError> {
        let paths = PathsUnder::new(folder);
        sqlx::query_as!(
            RecordedUnder,
            r#"SELECT t.album_id AS "album_id!: i64", f.path AS "path!: String"
               FROM track_files f
               JOIN tracks t ON t.id = f.track_id
               WHERE f.path >= ?1 AND f.path < ?2
               ORDER BY f.path"#,
            paths.lower,
            paths.upper,
        )
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// Delete the file `file_id` at `path` owned by `track_id` and linked to
    /// `grab_id` (`None` for an unlinked row), record a `deleted` history row
    /// that keeps `path`, forget how the last search of the album of a track
    /// left without a file ended, and write what `asked` names, all of it or
    /// nothing. Another copy monitors the track's album.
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
        track_id: i64,
        grab_id: Option<i64>,
        deleted_at: Timestamp,
        asked: Option<OnDelete<'_>>,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let deleted = sqlx::query!(
            "DELETE FROM track_files
             WHERE id = ?1 AND path = ?2 AND track_id = ?3 AND grab_id IS ?4",
            file_id,
            path,
            track_id,
            grab_id,
        )
        .execute(&mut *tx)
        .await?;
        let matched = deleted.rows_affected() != 0;
        if matched {
            let history = NewTrackHistory {
                track_id,
                kind: TrackHistoryKind::Deleted,
                release_title: Some(path.to_owned()),
                created_at: deleted_at,
            };
            track_history::insert_with(&mut *tx, &history).await?;
            activity_event::forget_search_while_held(&mut tx, LostFile::Track(track_id)).await?;
            if let Some(rejection) = asked.and_then(OnDelete::rejected) {
                rejection.write(&mut tx).await?;
            }
            if asked.is_some_and(OnDelete::monitors) {
                sqlx::query!(
                    "UPDATE albums SET monitored = 1
                     WHERE monitored = 0
                       AND id = (SELECT album_id FROM tracks WHERE id = ?1)",
                    track_id,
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

    /// Retire the file `file_id` at `path` owned by `track_id`, whose file
    /// disappeared from disk outside cider, in one transaction: delete the row
    /// and, when that leaves the track with no file, record a `deleted` history
    /// row and monitor its album again if cider itself unmonitored it.
    ///
    /// Returns `false`, having written nothing, when no row matches all three.
    ///
    /// # Errors
    /// As [`Self::delete_recorded`]: nothing is written on an error.
    pub async fn delete_vanished(
        &self,
        file_id: i64,
        path: &str,
        track_id: i64,
        deleted_at: Timestamp,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let left_without_file = sqlx::query_scalar!(
            r#"SELECT NOT EXISTS (
                   SELECT 1 FROM track_files WHERE track_id = ?1 AND id <> ?2
               ) AS "left_without_file!: bool""#,
            track_id,
            file_id,
        )
        .fetch_one(&mut *tx)
        .await?;
        let deleted = sqlx::query!(
            "DELETE FROM track_files WHERE id = ?1 AND path = ?2 AND track_id = ?3",
            file_id,
            path,
            track_id,
        )
        .execute(&mut *tx)
        .await?;
        let matched = deleted.rows_affected() != 0;
        if matched {
            if left_without_file {
                let history = NewTrackHistory {
                    track_id,
                    kind: TrackHistoryKind::Deleted,
                    release_title: Some(track_history::FileNote::Vanished.text(path)),
                    created_at: deleted_at,
                };
                track_history::insert_with(&mut *tx, &history).await?;
                activity_event::forget_search_while_held(&mut tx, LostFile::Track(track_id))
                    .await?;
                let album_id =
                    sqlx::query_scalar!("SELECT album_id FROM tracks WHERE id = ?1", track_id)
                        .fetch_one(&mut *tx)
                        .await?;
                activity_event::remonitor_if_auto_unmonitored(
                    &mut tx,
                    ActivitySubject::Album(album_id),
                )
                .await?;
            }
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(matched)
    }

    /// Every track_files row's id and on-disk path.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn all_paths(&self) -> Result<Vec<(i64, String)>, StorageError> {
        let rows = sqlx::query!(r#"SELECT id AS "id!: i64", path FROM track_files ORDER BY id"#)
            .fetch_all(self.pool.read())
            .await?;
        Ok(rows.into_iter().map(|row| (row.id, row.path)).collect())
    }

    fn decode_row(row: TrackFileRow) -> Result<TrackFile, StorageError> {
        Ok(TrackFile {
            id: row.id,
            track_id: row.track_id,
            path: row.path,
            size_bytes: i64_to_u64(row.size_bytes)?,
            quality: str_to_quality_opt(row.quality, "track_files")?,
            parsed: row.parsed,
            imported_at: unix_to_datetime(row.imported_at, "imported_at")?,
            grab_id: row.grab_id,
        })
    }
}

async fn settled_with(
    conn: &mut SqliteConnection,
    unit: &SettledUnit<'_>,
) -> Result<bool, StorageError> {
    let mut unchanged = true;
    for replacement in unit.replacements {
        unchanged &= delete_row_with(&mut *conn, &replacement.replaced).await?;
    }
    for relocation in unit.relocations {
        unchanged &= relocate_with(
            &mut *conn,
            &relocation.file,
            &relocation.path,
            relocation.size_bytes,
            relocation.file.quality,
        )
        .await?;
    }
    for reassignment in unit.reassignments {
        unchanged &= reassign_with(&mut *conn, reassignment).await?;
    }
    for removed in unit.removals {
        unchanged &= delete_row_with(&mut *conn, removed).await?;
    }
    if !unchanged {
        return Ok(false);
    }
    for replacement in unit.replacements {
        insert_with_history(&mut *conn, &replacement.by, TrackHistoryKind::Upgraded).await?;
    }
    for file in unit.landed {
        insert_with_history(&mut *conn, file, TrackHistoryKind::Imported).await?;
    }
    for settled in unit.settled {
        activity_event::record_copy_settled(
            &mut *conn,
            ActivitySubject::Album(unit.album_id),
            settled,
            unit.at,
        )
        .await?;
    }
    if unit.monitors_album {
        album::set_monitored_with(&mut *conn, unit.album_id, true).await?;
    }
    Ok(true)
}

async fn insert_with_history(
    conn: &mut SqliteConnection,
    file: &NewTrackFile,
    kind: TrackHistoryKind,
) -> Result<(), StorageError> {
    insert_with(&mut *conn, file).await?;
    let history = NewTrackHistory {
        track_id: file.track_id,
        kind,
        release_title: Some(file.path.clone()),
        created_at: file.imported_at,
    };
    track_history::insert_with(&mut *conn, &history)
        .await
        .map(|_row| ())
}

async fn relocate_with<'executor, E>(
    executor: E,
    file: &TrackFile,
    path: &str,
    size_bytes: u64,
    quality: Option<QualityTier>,
) -> Result<bool, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let size_bytes = u64_to_i64(size_bytes)?;
    let quality = quality.map(|tier| tier.as_str().to_owned());
    sqlx::query!(
        "UPDATE track_files SET path = ?1, size_bytes = ?2, quality = ?3
             WHERE id = ?4 AND path = ?5 AND track_id = ?6 AND grab_id IS ?7",
        path,
        size_bytes,
        quality,
        file.id,
        file.path,
        file.track_id,
        file.grab_id,
    )
    .execute(executor)
    .await
    .map(|moved| moved.rows_affected() != 0)
    .map_err(|err| write_error(err, &format!("track file {path}")))
}

// File ids are reused once freed, so the row goes only while it is still the one read.
async fn delete_row_with(
    conn: &mut SqliteConnection,
    row: &TrackFile,
) -> Result<bool, StorageError> {
    sqlx::query!(
        "DELETE FROM track_files
             WHERE id = ?1 AND path = ?2 AND track_id = ?3 AND grab_id IS ?4",
        row.id,
        row.path,
        row.track_id,
        row.grab_id,
    )
    .execute(&mut *conn)
    .await
    .map(|deleted| deleted.rows_affected() != 0)
    .map_err(StorageError::from)
}

async fn rejudged_with(
    conn: &mut SqliteConnection,
    set: &RejudgedSet<'_>,
) -> Result<bool, StorageError> {
    let leaving: BTreeSet<i64> = set
        .removals
        .iter()
        .chain(
            set.replacements
                .iter()
                .map(|replacement| &replacement.replaced),
        )
        .chain(set.refiles.iter().map(|refile| &refile.file))
        .map(|row| row.id)
        .collect();
    let taken: BTreeSet<i64> = set
        .refiles
        .iter()
        .map(|refile| refile.track_id)
        .chain(
            set.replacements
                .iter()
                .map(|replacement| replacement.by.track_id),
        )
        .collect();
    if !tracks_as_planned(conn, set.tracks).await? || !tracks_free(conn, &taken, &leaving).await? {
        return Ok(false);
    }
    for refile in set.refiles {
        if !refile_with(conn, refile, set.at).await? {
            return Ok(false);
        }
    }
    for replacement in set.replacements {
        insert_with_history(conn, &replacement.by, TrackHistoryKind::Upgraded).await?;
    }
    // Last, so the UNIQUE path refuses a file written onto a name another file
    // of the set still holds.
    for row in set.removals.iter().chain(
        set.replacements
            .iter()
            .map(|replacement| &replacement.replaced),
    ) {
        if !delete_row_with(conn, row).await? {
            return Ok(false);
        }
    }
    for event in set.settled {
        activity_event::record_copy_settled(
            conn,
            ActivitySubject::Album(event.album_id),
            &event.settled,
            set.at,
        )
        .await?;
    }
    let left: BTreeSet<i64> = set
        .removals
        .iter()
        .chain(set.refiles.iter().map(|refile| &refile.file))
        .map(|row| row.track_id)
        .collect();
    for track_id in left {
        remonitor_if_left_without_file(conn, track_id).await?;
    }
    Ok(true)
}

async fn tracks_as_planned(
    conn: &mut SqliteConnection,
    tracks: &[Track],
) -> Result<bool, StorageError> {
    for track in tracks {
        let mb_id = track.mb_id.as_ref().map(MbId::as_str);
        let disc_number = i64::from(track.disc_number);
        let track_number = i64::from(track.track_number);
        let same = sqlx::query_scalar!(
            r#"SELECT EXISTS (
                   SELECT 1 FROM tracks
                   WHERE id = ?1 AND album_id = ?2 AND mb_id IS ?3 AND disc_number = ?4
                     AND track_number = ?5 AND title = ?6 AND duration_ms IS ?7
               ) AS "same!: bool""#,
            track.id,
            track.album_id,
            mb_id,
            disc_number,
            track_number,
            track.title,
            track.duration_ms,
        )
        .fetch_one(&mut *conn)
        .await?;
        if !same {
            return Ok(false);
        }
    }
    Ok(true)
}

// Each track a file takes holds no file but one the set takes away.
async fn tracks_free(
    conn: &mut SqliteConnection,
    taken: &BTreeSet<i64>,
    leaving: &BTreeSet<i64>,
) -> Result<bool, StorageError> {
    for track_id in taken {
        let held = sqlx::query_scalar!(
            r#"SELECT id AS "id!: i64" FROM track_files WHERE track_id = ?1"#,
            track_id,
        )
        .fetch_all(&mut *conn)
        .await?;
        if !held.iter().all(|id| leaving.contains(id)) {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn refile_with(
    conn: &mut SqliteConnection,
    refile: &Refile,
    at: Timestamp,
) -> Result<bool, StorageError> {
    let moved = take_track_with(
        conn,
        &refile.file,
        refile.track_id,
        &refile.path,
        refile.size_bytes,
    )
    .await?;
    if moved {
        let history = NewTrackHistory {
            track_id: refile.track_id,
            kind: TrackHistoryKind::Imported,
            release_title: Some(refile.path.clone()),
            created_at: at,
        };
        track_history::insert_with(&mut *conn, &history).await?;
    }
    Ok(moved)
}

async fn remonitor_if_left_without_file(
    conn: &mut SqliteConnection,
    track_id: i64,
) -> Result<(), StorageError> {
    let album_id = sqlx::query_scalar!(
        r#"SELECT album_id AS "album_id!: i64" FROM tracks
           WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM track_files WHERE track_id = ?1)"#,
        track_id,
    )
    .fetch_optional(&mut *conn)
    .await?;
    match album_id {
        Some(album_id) => {
            activity_event::remonitor_if_auto_unmonitored(conn, ActivitySubject::Album(album_id))
                .await
        }
        None => Ok(()),
    }
}

async fn reassign_with(
    conn: &mut SqliteConnection,
    reassignment: &Reassignment,
) -> Result<bool, StorageError> {
    let file = &reassignment.file;
    let moved = take_track_with(
        conn,
        file,
        reassignment.track_id,
        &reassignment.path,
        reassignment.size_bytes,
    )
    .await?;
    // The file's track goes with its album, so its history follows the file.
    if moved {
        sqlx::query!(
            "UPDATE track_history SET track_id = ?1 WHERE track_id = ?2",
            reassignment.track_id,
            file.track_id,
        )
        .execute(&mut *conn)
        .await?;
    }
    Ok(moved)
}

async fn take_track_with(
    conn: &mut SqliteConnection,
    file: &TrackFile,
    track_id: i64,
    path: &str,
    size_bytes: u64,
) -> Result<bool, StorageError> {
    let size_bytes = u64_to_i64(size_bytes)?;
    sqlx::query!(
        "UPDATE track_files SET track_id = ?1, path = ?2, size_bytes = ?3
             WHERE id = ?4 AND path = ?5 AND track_id = ?6 AND grab_id IS ?7",
        track_id,
        path,
        size_bytes,
        file.id,
        file.path,
        file.track_id,
        file.grab_id,
    )
    .execute(&mut *conn)
    .await
    .map(|moved| moved.rows_affected() != 0)
    .map_err(|err| write_error(err, &format!("track file {path}")))
}

async fn insert_with<'executor, E>(
    executor: E,
    file: &NewTrackFile,
) -> Result<TrackFile, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let size_bytes = u64_to_i64(file.size_bytes)?;
    let quality = file.quality.map(|tier| tier.as_str().to_owned());
    let imported_at = datetime_to_unix(file.imported_at);
    let row = super::with_sql!(sqlx::query_as {
        TrackFileRow,
        r#"INSERT INTO track_files
                   (track_id, path, size_bytes, quality, parsed, imported_at, grab_id)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
               RETURNING
                   "# + track_file_row!(),
        file.track_id,
        file.path,
        size_bytes,
        quality,
        file.parsed,
        imported_at,
        file.grab_id,
    })
    .fetch_one(executor)
    .await
    .map_err(|err| write_error(err, &format!("track file {}", file.path)))?;
    TrackFileRepo::decode_row(row)
}
