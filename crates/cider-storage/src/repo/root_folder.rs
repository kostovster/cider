//! Root-folder persistence — the filesystem roots a library's media lands
//! under.

use jiff::Timestamp;
use std::collections::HashMap;
use std::path::PathBuf;

use cider_core::{MediaType, RootFolder};

use super::convert::{self, datetime_to_unix, unix_to_datetime, unix_to_datetime_opt};
use crate::error::StorageError;
use crate::pool::Pool;

/// Input to [`RootFolderRepo::create`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRootFolder {
    /// Absolute path of the root folder.
    pub path: String,
    /// Which library this root holds.
    pub media_type: MediaType,
    pub created_at: Timestamp,
}

/// `path` as a root folder stores it: without trailing slashes.
#[must_use]
pub fn normalise_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// How many titles of each library use a root folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootFolderUse {
    /// Movies stored under the root.
    pub movies: i64,
    /// Series stored under the root.
    pub series: i64,
    /// Artists stored under the root.
    pub artists: i64,
}

/// Outcome of [`RootFolderRepo::delete_unused`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootFolderDeletion {
    /// No title used the root folder, and it is gone.
    Deleted,
    /// Titles still use the root folder, which is kept.
    InUse(RootFolderUse),
}

/// What a root folder holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RootFolderStats {
    /// Movies, series and artists stored under the root.
    pub titles: u64,
    /// The bytes of the files recorded for those titles.
    pub file_bytes: u64,
}

#[derive(sqlx::FromRow)]
struct RootFolderRow {
    id: i64,
    path: String,
    media_type: String,
    created_at: i64,
    copies_accepted_at: Option<i64>,
}

/// Persistence for the `root_folders` table.
pub struct RootFolderRepo<'a> {
    pool: &'a Pool,
}

impl<'a> RootFolderRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a root folder and return the stored row.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] if a root folder has that path,
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn create(&self, folder: &NewRootFolder) -> Result<RootFolder, StorageError> {
        let media_type = folder.media_type.as_str();
        let created_at = datetime_to_unix(folder.created_at);
        let path = normalise_path(&folder.path);
        let row = sqlx::query_as::<_, RootFolderRow>(
            "INSERT INTO root_folders (path, media_type, created_at)
             VALUES (?1, ?2, ?3)
             RETURNING id, path, media_type, created_at, copies_accepted_at",
        )
        // UNIQUE compares bytes, so only a normalised path keeps `/music/` and `/music` one row.
        .bind(&path)
        .bind(media_type)
        .bind(created_at)
        .fetch_one(self.pool.write())
        .await
        .map_err(|err| convert::write_error(err, &format!("root folder {path}")))?;
        Self::decode_row(row)
    }

    /// Fetch a root folder by id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<RootFolder>, StorageError> {
        let row = sqlx::query_as::<_, RootFolderRow>(
            "SELECT id, path, media_type, created_at, copies_accepted_at
               FROM root_folders WHERE id = ?1",
        )
        .bind(id)
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// List every root folder, oldest first then by id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list(&self) -> Result<Vec<RootFolder>, StorageError> {
        let rows = sqlx::query_as::<_, RootFolderRow>(
            "SELECT id, path, media_type, created_at, copies_accepted_at
               FROM root_folders ORDER BY created_at, id",
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The paths of every root folder holding `media_type`.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn paths_for(&self, media_type: MediaType) -> Result<Vec<PathBuf>, StorageError> {
        self.list().await.map(|folders| {
            folders
                .into_iter()
                .filter(|folder| folder.media_type == media_type)
                .map(|folder| PathBuf::from(folder.path))
                .collect()
        })
    }

    /// The id of the oldest root folder holding `media_type`, or `None` when
    /// it has none.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn default_for(&self, media_type: MediaType) -> Result<Option<i64>, StorageError> {
        self.list().await.map(|folders| {
            folders
                .into_iter()
                .find(|folder| folder.media_type == media_type)
                .map(|folder| folder.id)
        })
    }

    /// Record that imports into the root folder `id` copy by the operator's
    /// choice, at `at`, keeping an earlier acceptance; `None` when no such root
    /// folder exists.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn accept_copies(
        &self,
        id: i64,
        at: Timestamp,
    ) -> Result<Option<RootFolder>, StorageError> {
        let row = sqlx::query_as::<_, RootFolderRow>(
            "UPDATE root_folders SET copies_accepted_at = COALESCE(copies_accepted_at, ?2)
              WHERE id = ?1
              RETURNING id, path, media_type, created_at, copies_accepted_at",
        )
        .bind(id)
        .bind(datetime_to_unix(at))
        .fetch_optional(self.pool.write())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// What each root folder holds, by root folder id. A file shared by two
    /// episodes counts once.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a negative count.
    pub async fn stats(&self) -> Result<HashMap<i64, RootFolderStats>, StorageError> {
        let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
            "SELECT r.id,
                    (SELECT COUNT(*) FROM movies WHERE root_folder_id = r.id)
                  + (SELECT COUNT(*) FROM series WHERE root_folder_id = r.id)
                  + (SELECT COUNT(*) FROM artists WHERE root_folder_id = r.id),
                    COALESCE((SELECT SUM(mf.size_bytes) FROM movie_files mf
                                JOIN movies m ON m.id = mf.movie_id
                               WHERE m.root_folder_id = r.id), 0)
                  + COALESCE((SELECT SUM(ef.size_bytes) FROM episode_files ef
                               WHERE ef.id IN (SELECT efe.episode_file_id
                                                 FROM episode_file_episodes efe
                                                 JOIN episodes e ON e.id = efe.episode_id
                                                 JOIN series s ON s.id = e.series_id
                                                WHERE s.root_folder_id = r.id)), 0)
                  + COALESCE((SELECT SUM(tf.size_bytes) FROM track_files tf
                                JOIN tracks t ON t.id = tf.track_id
                                JOIN albums a ON a.id = t.album_id
                                JOIN artists ar ON ar.id = a.artist_id
                               WHERE ar.root_folder_id = r.id), 0)
               FROM root_folders r",
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|(id, titles, file_bytes)| {
                Ok((
                    id,
                    RootFolderStats {
                        titles: u64::try_from(titles).map_err(StorageError::decode)?,
                        file_bytes: u64::try_from(file_bytes).map_err(StorageError::decode)?,
                    },
                ))
            })
            .collect()
    }

    /// Delete a root folder no title uses, counting its titles and deleting
    /// in one write transaction. An unknown id reports
    /// [`RootFolderDeletion::Deleted`].
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn delete_unused(&self, id: i64) -> Result<RootFolderDeletion, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let usage = sqlx::query_as!(
            RootFolderUse,
            r#"SELECT
                   (SELECT COUNT(*) FROM movies WHERE root_folder_id = ?1) AS "movies!: i64",
                   (SELECT COUNT(*) FROM series WHERE root_folder_id = ?1) AS "series!: i64",
                   (SELECT COUNT(*) FROM artists WHERE root_folder_id = ?1) AS "artists!: i64""#,
            id,
        )
        .fetch_one(&mut *tx)
        .await?;
        if usage.movies + usage.series + usage.artists > 0 {
            return Ok(RootFolderDeletion::InUse(usage));
        }
        sqlx::query!("DELETE FROM root_folders WHERE id = ?1", id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(RootFolderDeletion::Deleted)
    }

    fn decode_row(row: RootFolderRow) -> Result<RootFolder, StorageError> {
        let media_type = MediaType::parse(&row.media_type).ok_or_else(|| {
            StorageError::MalformedData(format!("unknown media_type {:?}", row.media_type))
        })?;
        Ok(RootFolder {
            id: row.id,
            path: row.path,
            media_type,
            created_at: unix_to_datetime(row.created_at, "created_at")?,
            copies_accepted_at: unix_to_datetime_opt(row.copies_accepted_at, "copies_accepted_at")?,
        })
    }
}

#[cfg(test)]
mod test;
