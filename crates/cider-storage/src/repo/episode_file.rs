//! Episode-file persistence — the imported files backing episodes, and the
//! many-to-many link that lets one file back several episodes.

use jiff::Timestamp;
use std::collections::BTreeSet;

use cider_core::{EpisodeFile, EpisodeHistoryKind, QualityTier};
use sqlx::{Executor, Sqlite, SqliteConnection};

use super::activity_event::{self, ActivitySubject, CopySettled, LostFile};
use super::convert::{
    datetime_to_unix, i64_to_u64, refuse_unrecorded_name, str_to_quality_opt, u64_to_i64,
    unix_to_datetime, write_error,
};
use super::episode;
use super::episode_history::{self, NewEpisodeHistory};
use super::on_delete::OnDelete;
use crate::error::StorageError;
use crate::pool::Pool;

/// Input to [`EpisodeFileRepo::create`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEpisodeFile {
    /// Absolute path of the imported file.
    pub path: String,
    pub size_bytes: u64,
    /// The tier the import resolved, when classified.
    pub quality: Option<QualityTier>,
    /// Parsed-release metadata as a JSON document, when present.
    pub parsed: Option<String>,
    pub imported_at: Timestamp,
    /// The `grab_history` row whose download the file landed from, or `None`
    /// when no grab produced it (a library scan, an untargeted download).
    pub grab_id: Option<i64>,
}

/// A landed episode file, the episodes it backs, and what its landing changes
/// beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEpisodeImport<'import> {
    /// The landed file.
    pub file: NewEpisodeFile,
    /// Every episode the file backs.
    pub episode_ids: &'import [i64],
    /// The backed episodes whose history reads upgraded rather than imported.
    pub upgraded_episode_ids: &'import BTreeSet<i64>,
    /// The files the landing replaces, each backing only episodes of
    /// `episode_ids`, as the caller read them; their rows go.
    pub superseded: &'import [EpisodeFile],
    /// The files the landing replaces for some of their episodes alone; each
    /// file and its other links stay.
    pub unlinked: &'import [EpisodeUnlink],
    /// Whether the landing monitors each backed episode, its season, and that
    /// season's episodes airing after the file's import time.
    pub monitors_landed: bool,
    /// What the landing did beside the episodes' files, each kept as an event
    /// of every backed episode; written only while every superseded row still
    /// matched.
    pub settled: &'import [CopySettled],
}

/// A recorded file, as the caller read it, and the episodes it no longer backs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeUnlink {
    pub file: EpisodeFile,
    pub episodes: BTreeSet<i64>,
}

/// A recorded episode import: the stored file, and the superseded rows deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedEpisodeImport {
    /// The stored file.
    pub file: EpisodeFile,
    /// The superseded files whose rows still matched and were deleted.
    pub removed_superseded_ids: BTreeSet<i64>,
}

/// A recorded episode file moved to `path`, its row as the caller read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeRelocation {
    pub file: EpisodeFile,
    pub path: String,
    pub size_bytes: u64,
    pub quality: Option<QualityTier>,
}

/// A recorded episode file a grab landed that backs exactly one episode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrabbedEpisodeFile {
    pub file: EpisodeFile,
    /// The one episode the file backs.
    pub episode_id: i64,
    /// The title of the release the grab took.
    pub release_title: String,
    pub grabbed_at: Timestamp,
}

/// A recorded episode file moved from the one episode it backs to another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeRefile {
    /// The file as the caller read it.
    pub file: EpisodeFile,
    pub from_episode_id: i64,
    pub to_episode_id: i64,
    /// Where the file lies now.
    pub path: String,
    /// The title of the release the file's grab took, and when it was made.
    pub release_title: String,
    pub grabbed_at: Timestamp,
}

impl EpisodeRefile {
    fn stepped_aside(&self) -> EpisodeFile {
        EpisodeFile {
            path: format!("refiling episode file {}", self.file.id),
            ..self.file.clone()
        }
    }
}

/// A recorded episode file and every episode it backs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldEpisodeFile {
    pub file: EpisodeFile,
    pub episodes: BTreeSet<i64>,
}

impl HeldEpisodeFile {
    /// Whether the file backs `episodes` and no other episode.
    #[must_use]
    pub fn backs_exactly(&self, episodes: &BTreeSet<i64>) -> bool {
        self.episodes == *episodes
    }

    /// Whether every episode the file backs is in `episodes`.
    #[must_use]
    pub fn backs_only(&self, episodes: &BTreeSet<i64>) -> bool {
        self.episodes.is_subset(episodes)
    }
}

/// One settled copy of an episode set's file.
#[derive(Debug, Clone, Copy)]
pub struct SettledEpisodeCopy<'unit> {
    pub change: EpisodeCopyChange<'unit>,
    /// The episodes each event is kept on.
    pub episode_ids: &'unit [i64],
    /// What the settle did on disk, each kept as an event of each episode.
    pub settled: &'unit [CopySettled],
    /// When the settle happened.
    pub at: Timestamp,
}

/// The rows a settled episode copy changes; a landed file's `superseded` and
/// `unlinked` are not read.
#[derive(Debug, Clone, Copy)]
pub enum EpisodeCopyChange<'unit> {
    /// Recorded files moved, as the caller read them; no file lands.
    Relocated(&'unit [EpisodeRelocation]),
    /// `landed` replaces the recorded file `replaced`, as the caller read it.
    Replaced {
        landed: &'unit NewEpisodeImport<'unit>,
        replaced: &'unit EpisodeFile,
    },
    /// `landed` is recorded beside the episodes' files.
    Kept(&'unit NewEpisodeImport<'unit>),
}

struct EpisodeFileRow {
    id: i64,
    path: String,
    size_bytes: i64,
    quality: Option<String>,
    parsed: Option<String>,
    imported_at: i64,
    grab_id: Option<i64>,
}

/// Persistence for the `episode_files` table and its `episode_file_episodes`
/// join.
pub struct EpisodeFileRepo<'a> {
    pool: &'a Pool,
}

impl<'a> EpisodeFileRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert an episode file (with no episode links yet) and return the stored
    /// row. Link it to episodes with [`Self::attach`].
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] if `size_bytes` exceeds `i64::MAX` or a
    /// read-back row is inconsistent, [`StorageError::AlreadyExists`] on a
    /// duplicate `path`, or [`StorageError::Query`] on a query failure.
    pub async fn create(&self, file: &NewEpisodeFile) -> Result<EpisodeFile, StorageError> {
        create_with(self.pool.write(), file).await
    }

    /// Record a landed file, its history, events and monitoring in one
    /// transaction, deleting each superseded row and each unlinked file's links
    /// while the file still has the id and path it was read with.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] on a duplicate path or link, or when the
    /// superseded file at the landed file's own path is no longer recorded, else
    /// [`StorageError::Json`], [`StorageError::MalformedData`] or [`StorageError::Query`].
    pub async fn record_import(
        &self,
        import: &NewEpisodeImport<'_>,
    ) -> Result<RecordedEpisodeImport, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let mut removed_superseded_ids = BTreeSet::new();
        for previous in import.superseded {
            if delete_superseded(&mut *tx, previous).await? {
                removed_superseded_ids.insert(previous.id);
            } else {
                refuse_unrecorded_name(&previous.path, &import.file.path)?;
            }
        }
        let mut unlinked_every_file = true;
        for unlink in import.unlinked {
            unlinked_every_file &= unlink_with(&mut *tx, unlink).await?;
        }
        let file = create_with(&mut *tx, &import.file).await?;
        attach_with(&mut tx, file.id, import.episode_ids).await?;
        for &episode_id in import.episode_ids {
            episode_history::record_with(&mut *tx, &import.history(episode_id)).await?;
        }
        if import.monitors_landed {
            let now = datetime_to_unix(import.file.imported_at);
            for &episode_id in import.episode_ids {
                episode::monitor_landed(&mut tx, episode_id, now).await?;
            }
        }
        if unlinked_every_file && removed_superseded_ids.len() == import.superseded.len() {
            for settled in import.settled {
                for &episode_id in import.episode_ids {
                    activity_event::record_copy_settled(
                        &mut tx,
                        ActivitySubject::Episode(episode_id),
                        settled,
                        import.file.imported_at,
                    )
                    .await?;
                }
            }
        }
        tx.commit().await?;
        Ok(RecordedEpisodeImport {
            file,
            removed_superseded_ids,
        })
    }

    /// Record a settled copy and its `copy_settled` events in one transaction;
    /// `false`, writing nothing, when a replaced or relocated row no longer
    /// matches the row the caller read.
    ///
    /// # Errors
    /// [`StorageError`] when a write fails, `AlreadyExists` on a duplicate path.
    pub async fn record_settled(
        &self,
        unit: &SettledEpisodeCopy<'_>,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let (unchanged, landed) = match unit.change {
            EpisodeCopyChange::Relocated(relocations) => {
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
            EpisodeCopyChange::Replaced { landed, replaced } => {
                (delete_settled(&mut *tx, replaced).await?, Some(landed))
            }
            EpisodeCopyChange::Kept(landed) => (true, Some(landed)),
        };
        if !unchanged {
            tx.rollback().await?;
            return Ok(false);
        }
        if let Some(landed) = landed {
            let file = create_with(&mut *tx, &landed.file).await?;
            attach_with(&mut tx, file.id, landed.episode_ids).await?;
            for &episode_id in landed.episode_ids {
                episode_history::record_with(&mut *tx, &landed.history(episode_id)).await?;
            }
            if landed.monitors_landed {
                let now = datetime_to_unix(landed.file.imported_at);
                for &episode_id in landed.episode_ids {
                    episode::monitor_landed(&mut tx, episode_id, now).await?;
                }
            }
        }
        for settled in unit.settled {
            for &episode_id in unit.episode_ids {
                activity_event::record_copy_settled(
                    &mut tx,
                    ActivitySubject::Episode(episode_id),
                    settled,
                    unit.at,
                )
                .await?;
            }
        }
        tx.commit().await.map(|()| true).map_err(StorageError::from)
    }

    /// Record every move of `refiles` in one transaction, each row matched by
    /// the id, path and grab link it was read with, its new episode given the
    /// grab's history and a `copy_settled` event at `at`; `false`, writing
    /// nothing, when a row no longer matches.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] when another row records a new path,
    /// else [`StorageError::MalformedData`] or [`StorageError::Query`].
    pub async fn refile(
        &self,
        refiles: &[EpisodeRefile],
        at: Timestamp,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        // Each row steps aside first, so a cycle of moves never meets the
        // UNIQUE path of a row that has not moved yet.
        for refile in refiles {
            if !relocate_with(
                &mut *tx,
                &refile.file,
                &refile.stepped_aside().path,
                refile.file.size_bytes,
                refile.file.quality,
            )
            .await?
            {
                tx.rollback().await?;
                return Ok(false);
            }
        }
        for refile in refiles {
            if !relocate_with(
                &mut *tx,
                &refile.stepped_aside(),
                &refile.path,
                refile.file.size_bytes,
                refile.file.quality,
            )
            .await?
            {
                tx.rollback().await?;
                return Ok(false);
            }
            let relinked = sqlx::query!(
                "UPDATE episode_file_episodes SET episode_id = ?1
                 WHERE episode_file_id = ?2 AND episode_id = ?3",
                refile.to_episode_id,
                refile.file.id,
                refile.from_episode_id,
            )
            .execute(&mut *tx)
            .await?;
            if relinked.rows_affected() == 0 {
                tx.rollback().await?;
                return Ok(false);
            }
            // As the grab and the import of the file onto this episode would
            // have written them, so a watch of an earlier file does not count.
            let grabbed = NewEpisodeHistory {
                episode_id: refile.to_episode_id,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: Some(refile.release_title.clone()),
                quality: refile.file.quality,
                error: None,
                grab_id: refile.file.grab_id,
                created_at: refile.grabbed_at,
            };
            let imported = NewEpisodeHistory {
                kind: EpisodeHistoryKind::Imported,
                release_title: Some(refile.path.clone()),
                grab_id: None,
                created_at: at,
                ..grabbed.clone()
            };
            for row in [&grabbed, &imported] {
                episode_history::record_with(&mut *tx, row).await?;
            }
            activity_event::record_copy_settled(
                &mut tx,
                ActivitySubject::Episode(refile.to_episode_id),
                &CopySettled::Moved {
                    from: refile.file.path.clone(),
                    to: refile.path.clone(),
                },
                at,
            )
            .await?;
        }
        for refile in refiles {
            let still_filed = sqlx::query_scalar!(
                r#"SELECT EXISTS (
                     SELECT 1 FROM episode_file_episodes WHERE episode_id = ?1
                   ) AS "filed!: bool""#,
                refile.from_episode_id,
            )
            .fetch_one(&mut *tx)
            .await?;
            if !still_filed {
                remonitor_with_season(&mut tx, refile.from_episode_id).await?;
            }
        }
        tx.commit().await.map(|()| true).map_err(StorageError::from)
    }

    /// Every file of the series `series_id` a grab landed that backs exactly
    /// one episode, by id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn grabbed_single_episode_files(
        &self,
        series_id: i64,
    ) -> Result<Vec<GrabbedEpisodeFile>, StorageError> {
        let rows = sqlx::query!(
            r#"SELECT
                   file.id AS "id!: i64",
                   file.path,
                   file.size_bytes AS "size_bytes!: i64",
                   file.quality AS "quality?: String",
                   file.parsed AS "parsed?: String",
                   file.imported_at AS "imported_at!: i64",
                   file.grab_id AS "grab_id?: i64",
                   link.episode_id AS "episode_id!: i64",
                   grab.title AS "release_title!: String",
                   grab.grabbed_at AS "grabbed_at!: i64"
               FROM episode_files AS file
               JOIN episode_file_episodes AS link ON link.episode_file_id = file.id
               JOIN episodes AS episode ON episode.id = link.episode_id
               JOIN grab_history AS grab ON grab.id = file.grab_id
               WHERE episode.series_id = ?1
                 AND NOT EXISTS (
                   SELECT 1 FROM episode_file_episodes AS other
                   WHERE other.episode_file_id = file.id
                     AND other.episode_id <> link.episode_id
                 )
               ORDER BY file.id"#,
            series_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(GrabbedEpisodeFile {
                    file: Self::decode_row(EpisodeFileRow {
                        id: row.id,
                        path: row.path,
                        size_bytes: row.size_bytes,
                        quality: row.quality,
                        parsed: row.parsed,
                        imported_at: row.imported_at,
                        grab_id: row.grab_id,
                    })?,
                    episode_id: row.episode_id,
                    release_title: row.release_title,
                    grabbed_at: unix_to_datetime(row.grabbed_at, "grabbed_at")?,
                })
            })
            .collect()
    }

    /// Fetch an episode file by id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<EpisodeFile>, StorageError> {
        let row = sqlx::query_as!(
            EpisodeFileRow,
            r#"SELECT
                   id AS "id!: i64",
                   path,
                   size_bytes AS "size_bytes!: i64",
                   quality AS "quality?: String",
                   parsed AS "parsed?: String",
                   imported_at AS "imported_at!: i64",
                   grab_id AS "grab_id?: i64"
               FROM episode_files WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// Fetch an episode file by its on-disk path, or `None` if absent. Backs
    /// the import pipeline's destination-exists conflict check.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_path(&self, path: &str) -> Result<Option<EpisodeFile>, StorageError> {
        let row = sqlx::query_as!(
            EpisodeFileRow,
            r#"SELECT
                   id AS "id!: i64",
                   path,
                   size_bytes AS "size_bytes!: i64",
                   quality AS "quality?: String",
                   parsed AS "parsed?: String",
                   imported_at AS "imported_at!: i64",
                   grab_id AS "grab_id?: i64"
               FROM episode_files WHERE path = ?1"#,
            path,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// Every file backing `episode_id`, joined through `episode_file_episodes`,
    /// newest import first then by id. A multi-episode file is returned for each
    /// episode it backs.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn for_episode(&self, episode_id: i64) -> Result<Vec<EpisodeFile>, StorageError> {
        let rows = sqlx::query_as!(
            EpisodeFileRow,
            r#"SELECT
                   episode_files.id AS "id!: i64",
                   episode_files.path,
                   episode_files.size_bytes AS "size_bytes!: i64",
                   episode_files.quality AS "quality?: String",
                   episode_files.parsed AS "parsed?: String",
                   episode_files.imported_at AS "imported_at!: i64",
                   episode_files.grab_id AS "grab_id?: i64"
               FROM episode_files
               JOIN episode_file_episodes
                 ON episode_file_episodes.episode_file_id = episode_files.id
               WHERE episode_file_episodes.episode_id = ?1
               ORDER BY episode_files.imported_at DESC, episode_files.id DESC"#,
            episode_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// Every file backing any of `episode_ids`, once each with every episode it
    /// backs, newest import first then by id; empty for no ids.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn held_by_episodes(
        &self,
        episode_ids: &[i64],
    ) -> Result<Vec<HeldEpisodeFile>, StorageError> {
        if episode_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids = serde_json::to_string(episode_ids)?;
        let rows = sqlx::query!(
            r#"SELECT
                   episode_files.id AS "id!: i64",
                   episode_files.path,
                   episode_files.size_bytes AS "size_bytes!: i64",
                   episode_files.quality AS "quality?: String",
                   episode_files.parsed AS "parsed?: String",
                   episode_files.imported_at AS "imported_at!: i64",
                   episode_files.grab_id AS "grab_id?: i64",
                   episode_file_episodes.episode_id AS "episode_id!: i64"
               FROM episode_files
               JOIN episode_file_episodes
                 ON episode_file_episodes.episode_file_id = episode_files.id
               WHERE episode_files.id IN (
                   SELECT episode_file_id FROM episode_file_episodes
                   WHERE episode_id IN (SELECT value FROM json_each(?1)))
               ORDER BY episode_files.imported_at DESC, episode_files.id DESC,
                        episode_file_episodes.episode_id"#,
            ids,
        )
        .fetch_all(self.pool.read())
        .await?;
        let mut held: Vec<HeldEpisodeFile> = Vec::new();
        for row in rows {
            match held.last_mut() {
                Some(last) if last.file.id == row.id => {
                    last.episodes.insert(row.episode_id);
                }
                _ => held.push(HeldEpisodeFile {
                    file: Self::decode_row(EpisodeFileRow {
                        id: row.id,
                        path: row.path,
                        size_bytes: row.size_bytes,
                        quality: row.quality,
                        parsed: row.parsed,
                        imported_at: row.imported_at,
                        grab_id: row.grab_id,
                    })?,
                    episodes: BTreeSet::from([row.episode_id]),
                }),
            }
        }
        Ok(held)
    }

    /// Every episode id `file_id` is attached to, through
    /// `episode_file_episodes`, in ascending order. Empty when the file backs no
    /// episode (an orphan row).
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn episode_ids(&self, file_id: i64) -> Result<Vec<i64>, StorageError> {
        let rows = sqlx::query!(
            r#"SELECT episode_id AS "episode_id!: i64"
               FROM episode_file_episodes
               WHERE episode_file_id = ?1
               ORDER BY episode_id"#,
            file_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows.into_iter().map(|row| row.episode_id).collect())
    }

    /// Link `file_id` to every episode in `episode_ids`, atomically in one
    /// transaction. Either all links land or none do.
    ///
    /// An empty `episode_ids` is a no-op (no transaction is opened). A link
    /// that already exists, or an unknown `file_id` / `episode_id`, fails the
    /// whole batch — the transaction rolls back, so no partial set is left.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] if a `(file, episode)` pair already
    /// exists (the join's composite PK), or [`StorageError::Query`] on any
    /// other failure (an unknown `file_id` / `episode_id` violates the FK).
    pub async fn attach(&self, file_id: i64, episode_ids: &[i64]) -> Result<(), StorageError> {
        if episode_ids.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin_immediate().await?;
        attach_with(&mut tx, file_id, episode_ids).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Delete the file `file_id` at `path`, linked to `grab_id` (`None` for an
    /// unlinked row), with its episode links, record every row of `history`,
    /// forget how the last search of each episode left without a file, and of
    /// its season, ended, and write what `asked` names, all of it or nothing.
    ///
    /// Returns `false`, having written nothing, when no row matches all three.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, an unknown episode in
    /// `history` included, or [`StorageError::MalformedData`] if a history row
    /// reads back inconsistent.
    pub async fn delete_recorded(
        &self,
        file_id: i64,
        path: &str,
        grab_id: Option<i64>,
        history: &[NewEpisodeHistory],
        asked: Option<OnDelete<'_>>,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        // Read before the delete, which takes the file's links with its row.
        let backed = sqlx::query_scalar!(
            "SELECT episode_id FROM episode_file_episodes WHERE episode_file_id = ?1",
            file_id,
        )
        .fetch_all(&mut *tx)
        .await?;
        let deleted = sqlx::query!(
            "DELETE FROM episode_files WHERE id = ?1 AND path = ?2 AND grab_id IS ?3",
            file_id,
            path,
            grab_id,
        )
        .execute(&mut *tx)
        .await?;
        let matched = deleted.rows_affected() != 0;
        if matched {
            for row in history {
                episode_history::record_with(&mut *tx, row).await?;
            }
            for episode_id in backed {
                activity_event::forget_search_while_held(&mut tx, LostFile::Episode(episode_id))
                    .await?;
                if asked.is_some_and(OnDelete::monitors) {
                    sqlx::query!(
                        "UPDATE episodes SET monitored = 1 WHERE id = ?1 AND monitored = 0",
                        episode_id,
                    )
                    .execute(&mut *tx)
                    .await?;
                }
            }
            if let Some(rejection) = asked.and_then(OnDelete::rejected) {
                rejection.write(&mut tx).await?;
            }
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(matched)
    }

    /// Retire the file `file_id` at `path`, whose file disappeared from disk
    /// outside cider, in one transaction: delete the row and, for every episode
    /// it backed that the delete leaves with no file, record a `deleted` history
    /// row and monitor the episode, and its season, again where cider itself
    /// unmonitored them.
    ///
    /// Returns `false`, having written nothing, when no row matches both
    /// `file_id` and `path` — the row was removed since the caller read it, or
    /// its id now names a different file (ids are reused once freed).
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] if the row's stored quality names no
    /// tier or a history row reads back inconsistent. Either way the
    /// transaction rolls back, so nothing is written.
    pub async fn delete_vanished(
        &self,
        file_id: i64,
        path: &str,
        deleted_at: Timestamp,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let quality = sqlx::query_scalar!(
            r#"SELECT quality AS "quality?: String"
               FROM episode_files WHERE id = ?1 AND path = ?2"#,
            file_id,
            path,
        )
        .fetch_optional(&mut *tx)
        .await?;
        let matched = quality.is_some();
        if let Some(quality) = quality {
            let quality = str_to_quality_opt(quality, "episode_files")?;
            let left_without_file = sqlx::query_scalar!(
                r#"SELECT link.episode_id AS "episode_id!: i64"
                   FROM episode_file_episodes AS link
                   WHERE link.episode_file_id = ?1
                     AND NOT EXISTS (
                       SELECT 1 FROM episode_file_episodes AS other
                       WHERE other.episode_id = link.episode_id
                         AND other.episode_file_id <> ?1
                     )
                   ORDER BY link.episode_id"#,
                file_id,
            )
            .fetch_all(&mut *tx)
            .await?;
            sqlx::query!(
                "DELETE FROM episode_files WHERE id = ?1 AND path = ?2",
                file_id,
                path,
            )
            .execute(&mut *tx)
            .await?;
            let note = super::vanished_note(path);
            for episode_id in left_without_file {
                let row = NewEpisodeHistory {
                    episode_id,
                    kind: EpisodeHistoryKind::Deleted,
                    release_title: Some(note.clone()),
                    quality,
                    error: None,
                    grab_id: None,
                    created_at: deleted_at,
                };
                episode_history::record_with(&mut *tx, &row).await?;
                activity_event::forget_search_while_held(&mut tx, LostFile::Episode(episode_id))
                    .await?;
                remonitor_with_season(&mut tx, episode_id).await?;
            }
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(matched)
    }

    /// Every episode_files row's id and on-disk path.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn all_paths(&self) -> Result<Vec<(i64, String)>, StorageError> {
        let rows = sqlx::query!(r#"SELECT id AS "id!: i64", path FROM episode_files ORDER BY id"#)
            .fetch_all(self.pool.read())
            .await?;
        Ok(rows.into_iter().map(|row| (row.id, row.path)).collect())
    }

    fn decode_row(row: EpisodeFileRow) -> Result<EpisodeFile, StorageError> {
        Ok(EpisodeFile {
            id: row.id,
            path: row.path,
            size_bytes: i64_to_u64(row.size_bytes)?,
            quality: str_to_quality_opt(row.quality, "episode_files")?,
            parsed: row.parsed,
            imported_at: unix_to_datetime(row.imported_at, "imported_at")?,
            grab_id: row.grab_id,
        })
    }
}

impl NewEpisodeImport<'_> {
    fn history(&self, episode_id: i64) -> NewEpisodeHistory {
        // Per episode, not per file: a multi-episode file can replace one
        // episode's file while giving its sibling the only file it holds.
        let kind = if self.upgraded_episode_ids.contains(&episode_id) {
            EpisodeHistoryKind::Upgraded
        } else {
            EpisodeHistoryKind::Imported
        };
        NewEpisodeHistory {
            episode_id,
            kind,
            release_title: Some(self.file.path.clone()),
            quality: self.file.quality,
            error: None,
            grab_id: None,
            created_at: self.file.imported_at,
        }
    }
}

async fn create_with<'executor, E>(
    executor: E,
    file: &NewEpisodeFile,
) -> Result<EpisodeFile, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let size_bytes = u64_to_i64(file.size_bytes)?;
    let imported_at = datetime_to_unix(file.imported_at);
    let row = sqlx::query_as!(
        EpisodeFileRow,
        r#"INSERT INTO episode_files (path, size_bytes, quality, parsed, imported_at, grab_id)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6)
           RETURNING
               id AS "id!: i64",
               path,
               size_bytes AS "size_bytes!: i64",
               quality AS "quality?: String",
               parsed AS "parsed?: String",
               imported_at AS "imported_at!: i64",
               grab_id AS "grab_id?: i64""#,
        file.path,
        size_bytes,
        file.quality.map(QualityTier::as_str),
        file.parsed,
        imported_at,
        file.grab_id,
    )
    .fetch_one(executor)
    .await
    .map_err(|err| write_error(err, &format!("episode file {}", file.path)))?;
    EpisodeFileRepo::decode_row(row)
}

async fn attach_with(
    conn: &mut SqliteConnection,
    file_id: i64,
    episode_ids: &[i64],
) -> Result<(), StorageError> {
    for &episode_id in episode_ids {
        sqlx::query!(
            "INSERT INTO episode_file_episodes (episode_file_id, episode_id)
             VALUES (?1, ?2)",
            file_id,
            episode_id,
        )
        .execute(&mut *conn)
        .await
        .map_err(|err| {
            write_error(
                err,
                &format!("episode file {file_id} ↔ episode {episode_id}"),
            )
        })?;
    }
    Ok(())
}

async fn relocate_with<'executor, E>(
    executor: E,
    file: &EpisodeFile,
    path: &str,
    size_bytes: u64,
    quality: Option<QualityTier>,
) -> Result<bool, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let size_bytes = u64_to_i64(size_bytes)?;
    let quality = quality.map(QualityTier::as_str);
    sqlx::query!(
        "UPDATE episode_files SET path = ?1, size_bytes = ?2, quality = ?3
             WHERE id = ?4 AND path = ?5 AND grab_id IS ?6",
        path,
        size_bytes,
        quality,
        file.id,
        file.path,
        file.grab_id,
    )
    .execute(executor)
    .await
    .map(|moved| moved.rows_affected() != 0)
    .map_err(|err| write_error(err, &format!("episode file {path}")))
}

// An episode left with no file and its season, each judged alone.
async fn remonitor_with_season(
    conn: &mut SqliteConnection,
    episode_id: i64,
) -> Result<(), StorageError> {
    let season_id = sqlx::query_scalar!("SELECT season_id FROM episodes WHERE id = ?1", episode_id)
        .fetch_one(&mut *conn)
        .await?;
    for subject in [
        ActivitySubject::Episode(episode_id),
        ActivitySubject::Season(season_id),
    ] {
        activity_event::remonitor_if_auto_unmonitored(conn, subject).await?;
    }
    Ok(())
}

// The settle's replaced row also keeps the grab link it was read with.
async fn delete_settled<'executor, E>(
    executor: E,
    replaced: &EpisodeFile,
) -> Result<bool, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let deleted = sqlx::query!(
        "DELETE FROM episode_files WHERE id = ?1 AND path = ?2 AND grab_id IS ?3",
        replaced.id,
        replaced.path,
        replaced.grab_id,
    )
    .execute(executor)
    .await?;
    Ok(deleted.rows_affected() != 0)
}

// A file id is reused once freed, so the delete matches the id and path the
// row was read with; a row that no longer matches was retired meanwhile.
async fn delete_superseded<'executor, E>(
    executor: E,
    previous: &EpisodeFile,
) -> Result<bool, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let deleted = sqlx::query!(
        "DELETE FROM episode_files WHERE id = ?1 AND path = ?2",
        previous.id,
        previous.path,
    )
    .execute(executor)
    .await?;
    Ok(deleted.rows_affected() != 0)
}

// Only while the file still holds the id and path it was read with.
async fn unlink_with<'executor, E>(
    executor: E,
    unlink: &EpisodeUnlink,
) -> Result<bool, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let episode_ids_json = serde_json::to_string(&unlink.episodes)?;
    let unlinked = sqlx::query!(
        "DELETE FROM episode_file_episodes
          WHERE episode_file_id = ?1
            AND episode_id IN (SELECT value FROM json_each(?3))
            AND EXISTS (SELECT 1 FROM episode_files WHERE id = ?1 AND path = ?2)",
        unlink.file.id,
        unlink.file.path,
        episode_ids_json,
    )
    .execute(executor)
    .await?;
    Ok(unlinked.rows_affected() != 0)
}

#[cfg(test)]
mod test;
