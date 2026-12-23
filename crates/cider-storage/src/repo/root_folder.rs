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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::path::PathBuf;

    use std::collections::HashMap;

    use super::{NewRootFolder, RootFolderDeletion, RootFolderStats};
    use crate::error::StorageError;
    use crate::storage::Storage;
    use crate::test_util::{TestStorage, at, storage};
    use cider_core::MediaType;

    fn sample(path: &str) -> NewRootFolder {
        NewRootFolder {
            path: path.to_owned(),
            media_type: MediaType::Movies,
            created_at: at(100),
        }
    }

    #[tokio::test]
    async fn paths_for_lists_the_roots_of_one_media_type() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.root_folders();
        repo.create(&sample("/data/movies")).await.expect("movies");
        repo.create(&NewRootFolder {
            media_type: MediaType::Tv,
            ..sample("/data/tv")
        })
        .await
        .expect("tv");
        repo.create(&sample("/data/movies-2"))
            .await
            .expect("movies 2");

        assert_eq!(
            vec![
                PathBuf::from("/data/movies"),
                PathBuf::from("/data/movies-2"),
            ],
            repo.paths_for(MediaType::Movies).await.expect("paths"),
            "every movies root, none of the tv one",
        );
    }

    #[tokio::test]
    async fn default_for_is_the_oldest_root_of_the_media() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.root_folders();
        repo.create(&NewRootFolder {
            media_type: MediaType::Tv,
            ..sample("/data/tv")
        })
        .await
        .expect("a tv root folder inserts");
        let newer = repo
            .create(&NewRootFolder {
                created_at: at(200),
                ..sample("/data/movies-new")
            })
            .await
            .expect("the newer movies root folder inserts");
        let older = repo
            .create(&sample("/data/movies"))
            .await
            .expect("the older movies root folder inserts");

        assert_eq!(
            (Some(older.id), None),
            (
                repo.default_for(MediaType::Movies)
                    .await
                    .expect("the movies default lookup reads storage"),
                repo.default_for(MediaType::Music)
                    .await
                    .expect("the music default lookup reads storage"),
            ),
            "the movies root created first, not the one inserted first ({}); no music root",
            newer.id,
        );
    }

    #[tokio::test]
    async fn create_round_trips_by_id() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.root_folders();
        let created = repo.create(&sample("/data/movies")).await.expect("create");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(created, loaded);
        assert_eq!("/data/movies", loaded.path);
        assert_eq!(MediaType::Movies, loaded.media_type);
        assert_eq!(at(100), loaded.created_at);
    }

    #[tokio::test]
    async fn duplicate_path_is_rejected() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.root_folders();
        repo.create(&sample("/data/movies")).await.expect("first");
        let err = repo.create(&sample("/data/movies")).await;
        assert!(
            matches!(&err, Err(StorageError::AlreadyExists(what)) if what == "root folder /data/movies"),
            "a stored path is refused by name, got {err:?}",
        );
    }

    #[test]
    fn normalise_path_strips_trailing_separators() {
        assert_eq!("/music", super::normalise_path("/music/"));
        assert_eq!("/music", super::normalise_path("/music"));
        assert_eq!("/music", super::normalise_path("/music//"));
        assert_eq!("/music/_new", super::normalise_path("/music/_new/"));
    }

    #[test]
    fn normalise_path_preserves_a_bare_root() {
        assert_eq!("/", super::normalise_path("/"));
        assert_eq!("/", super::normalise_path("//"));
    }

    #[tokio::test]
    async fn create_stores_the_normalised_path() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.root_folders();
        let created = repo.create(&sample("/data/movies/")).await.expect("create");
        assert_eq!("/data/movies", created.path);
    }

    #[tokio::test]
    async fn a_trailing_slash_variant_collides_with_the_stored_path() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.root_folders();
        repo.create(&sample("/data/movies")).await.expect("first");
        let err = repo.create(&sample("/data/movies/")).await;
        assert!(
            err.is_err(),
            "a trailing-slash spelling names the same directory and must not store twice"
        );
    }

    #[tokio::test]
    async fn list_orders_oldest_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.root_folders();
        let mut newer = sample("/b");
        newer.created_at = at(200);
        let newer = repo.create(&newer).await.expect("newer");
        let mut older = sample("/a");
        older.created_at = at(50);
        let older = repo.create(&older).await.expect("older");
        let listed = repo.list().await.expect("list");
        assert_eq!(vec![older.id, newer.id], vec![listed[0].id, listed[1].id]);
    }

    #[tokio::test]
    async fn delete_unused_removes_a_root_no_title_uses() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.root_folders();
        let created = repo.create(&sample("/x")).await.expect("create");
        let outcome = repo.delete_unused(created.id).await.expect("delete");
        assert_eq!(
            (RootFolderDeletion::Deleted, None),
            (outcome, repo.by_id(created.id).await.expect("by_id")),
        );
    }

    async fn exec(storage: &Storage, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(storage.pool().write())
            .await
            .expect("the row is seeded")
    }

    fn held(titles: u64, file_bytes: u64) -> RootFolderStats {
        RootFolderStats { titles, file_bytes }
    }

    async fn seed_series(storage: &Storage) {
        exec(
            storage,
            "INSERT INTO series (tvdb_id, title, status, quality_profile_id, root_folder_id,
                                 added_at)
             VALUES (81189, 'Breaking Bad', 'ended', 1, 2, 1) RETURNING id",
        )
        .await;
        exec(
            storage,
            "INSERT INTO seasons (series_id, number, monitored) VALUES (1, 1, 1) RETURNING id",
        )
        .await;
        exec(
            storage,
            "INSERT INTO episodes (series_id, season_id, number, monitored)
             VALUES (1, 1, 1, 1), (1, 1, 2, 1) RETURNING id",
        )
        .await;
        exec(
            storage,
            "INSERT INTO episode_files (path, size_bytes, imported_at)
             VALUES ('/tv/s01e01-e02.mkv', 300, 1) RETURNING id",
        )
        .await;
        exec(
            storage,
            "INSERT INTO episode_file_episodes (episode_file_id, episode_id)
             VALUES (1, 1), (1, 2) RETURNING episode_file_id",
        )
        .await;
    }

    async fn seed_artist(storage: &Storage) {
        exec(
            storage,
            "INSERT INTO artists (name, sort_name, metadata_profile_id, quality_profile_id,
                                  root_folder_id, added_at)
             VALUES ('Radiohead', 'Radiohead', 1, 3, 3, 1) RETURNING id",
        )
        .await;
        exec(
            storage,
            "INSERT INTO albums (artist_id, title, release_type, monitored)
             VALUES (1, 'OK Computer', 'Album', 1) RETURNING id",
        )
        .await;
        exec(
            storage,
            "INSERT INTO tracks (album_id, disc_number, track_number, title)
             VALUES (1, 1, 1, 'Airbag'), (1, 1, 2, 'Paranoid Android') RETURNING id",
        )
        .await;
        exec(
            storage,
            "INSERT INTO track_files (track_id, path, size_bytes, quality, parsed, imported_at)
             VALUES (1, '/music/1.flac', 200, '\"Flac\"', '{}', 1),
                    (2, '/music/2.flac', 100, '\"Flac\"', '{}', 1) RETURNING id",
        )
        .await;
    }

    #[tokio::test]
    async fn stats_count_each_roots_titles_and_the_bytes_of_their_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.root_folders();
        let movies = repo.create(&sample("/movies")).await.expect("create").id;
        let tv = repo
            .create(&NewRootFolder {
                media_type: MediaType::Tv,
                ..sample("/tv")
            })
            .await
            .expect("create")
            .id;
        let music = repo
            .create(&NewRootFolder {
                media_type: MediaType::Music,
                ..sample("/music")
            })
            .await
            .expect("create")
            .id;
        let empty = repo.create(&sample("/empty")).await.expect("create").id;
        let movie = exec(
            &storage,
            "INSERT INTO movies (tmdb_id, title, genres, monitored, root_folder_id,
                                 quality_profile_id, added_at)
             VALUES (550, 'Fight Club', '[]', 1, 1, 1, 1) RETURNING id",
        )
        .await;
        exec(
            &storage,
            "INSERT INTO movies (tmdb_id, title, genres, monitored, root_folder_id,
                                 quality_profile_id, added_at)
             VALUES (551, 'Heat', '[]', 1, 1, 1, 1) RETURNING id",
        )
        .await;
        for size in [1_000, 500] {
            sqlx::query(
                "INSERT INTO movie_files (movie_id, path, size_bytes, quality, added_at)
                 VALUES (?1, ?2, ?3, 'WebDl1080p', 1)",
            )
            .bind(movie)
            .bind(format!("/movies/{size}.mkv"))
            .bind(size)
            .execute(storage.pool().write())
            .await
            .expect("movie file");
        }
        seed_series(&storage).await;
        seed_artist(&storage).await;

        assert_eq!(
            HashMap::from([
                (movies, held(2, 1_500)),
                (tv, held(1, 300)),
                (music, held(1, 300)),
                (empty, RootFolderStats::default()),
            ]),
            repo.stats().await.expect("stats"),
            "each root counts its movies, series and artists and the bytes of their files, \
             a file two episodes share once",
        );
    }

    #[tokio::test]
    async fn accepting_copies_keeps_the_first_acceptance() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.root_folders();
        let id = repo.create(&sample("/music")).await.expect("create").id;

        let first = repo.accept_copies(id, at(50)).await.expect("accept");
        let second = repo.accept_copies(id, at(90)).await.expect("accept again");
        let unknown = repo
            .accept_copies(id + 1, at(90))
            .await
            .expect("accept unknown");

        assert_eq!(
            (Some(Some(at(50))), Some(Some(at(50))), None, Some(at(50))),
            (
                first.map(|folder| folder.copies_accepted_at),
                second.map(|folder| folder.copies_accepted_at),
                unknown,
                repo.by_id(id)
                    .await
                    .expect("by id")
                    .and_then(|folder| folder.copies_accepted_at),
            ),
            "the first acceptance's time stays, and an unknown root folder is none",
        );
    }
}
