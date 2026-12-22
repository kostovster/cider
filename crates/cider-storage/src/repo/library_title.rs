//! The movies, series, artists and albums of the library read alike: by their
//! names, by their providers' ids, and by whether something of them is on disk.

use std::collections::{HashMap, HashSet};

use cider_core::{MbId, SearchName, TmdbId};
use jiff::Timestamp;

use super::album::{self, AlbumRepo};
use super::convert::{i64_to_tmdb, str_to_mb, unix_to_datetime_opt};
use super::episode::EpisodeRepo;
use crate::error::StorageError;
use crate::pool::Pool;

/// What a library title is, in the order a search lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LibraryTitleKind {
    Movie,
    Series,
    Artist,
    Album,
}

/// A library title and the names it is searched by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedTitle {
    pub id: i64,
    pub name: SearchName,
}

pub struct LibraryTitleRepo<'a> {
    pool: &'a Pool,
}

impl<'a> LibraryTitleRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Every title of `kind` with its names: a movie or series with its
    /// original title, an album with its artist.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn names(&self, kind: LibraryTitleKind) -> Result<Vec<NamedTitle>, StorageError> {
        match kind {
            LibraryTitleKind::Movie => {
                self.with_original("SELECT id, title, original_title FROM movies")
                    .await
            }
            LibraryTitleKind::Series => {
                self.with_original("SELECT id, title, original_title FROM series")
                    .await
            }
            LibraryTitleKind::Artist => {
                self.with_original("SELECT id, name, NULL FROM artists")
                    .await
            }
            LibraryTitleKind::Album => self.albums_with_artist().await,
        }
    }

    /// The titles of `kind` among `ids` with something on disk, as the
    /// library's lists count it: a movie's file, a regular episode's file, or a
    /// counted track's file.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a count that does not fit `u32`, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn held(
        &self,
        kind: LibraryTitleKind,
        ids: &[i64],
    ) -> Result<HashSet<i64>, StorageError> {
        match kind {
            LibraryTitleKind::Movie => self.movies_with_a_file(ids).await,
            LibraryTitleKind::Series => EpisodeRepo::new(self.pool)
                .counts_for_series(ids)
                .await
                .map(|counts| holding(counts, |count| count.downloaded)),
            LibraryTitleKind::Artist => AlbumRepo::new(self.pool)
                .list_counts_for_artists(ids)
                .await
                .map(|counts| holding(counts, |count| count.held)),
            LibraryTitleKind::Album => AlbumRepo::new(self.pool)
                .list_track_facets_for_albums(ids)
                .await
                .map(|facets| holding(facets, |facet| facet.have)),
        }
    }

    /// When the newest file of title `id` landed, a special's and an optional
    /// track's included; `None` while it has no file.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a time out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn newest_landing(
        &self,
        kind: LibraryTitleKind,
        id: i64,
    ) -> Result<Option<Timestamp>, StorageError> {
        let newest = match kind {
            LibraryTitleKind::Movie => "SELECT MAX(added_at) FROM movie_files WHERE movie_id = ?1",
            LibraryTitleKind::Series => {
                "SELECT MAX(f.imported_at) FROM episode_files f \
                   JOIN episode_file_episodes x ON x.episode_file_id = f.id \
                   JOIN episodes e ON e.id = x.episode_id \
                  WHERE e.series_id = ?1"
            }
            LibraryTitleKind::Artist => {
                "SELECT MAX(f.imported_at) FROM track_files f \
                   JOIN tracks t ON t.id = f.track_id \
                   JOIN albums a ON a.id = t.album_id \
                  WHERE a.artist_id = ?1"
            }
            LibraryTitleKind::Album => {
                "SELECT MAX(f.imported_at) FROM track_files f \
                   JOIN tracks t ON t.id = f.track_id \
                  WHERE t.album_id = ?1"
            }
        };
        let landed = sqlx::query_scalar::<_, Option<i64>>(newest)
            .bind(id)
            .fetch_one(self.pool.read())
            .await?;
        unix_to_datetime_opt(landed, "newest landing")
    }

    /// The library's movie of each TMDB id in `tmdb_ids`; an id it lacks has no
    /// entry.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn movies_of(
        &self,
        tmdb_ids: &[TmdbId],
    ) -> Result<HashMap<TmdbId, i64>, StorageError> {
        self.by_tmdb_id(
            "SELECT tmdb_id, id FROM movies \
              WHERE tmdb_id IN (SELECT value FROM json_each(?1))",
            tmdb_ids,
        )
        .await
    }

    /// The library's series of each TMDB id in `tmdb_ids`; an id it lacks has no
    /// entry.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn series_of(
        &self,
        tmdb_ids: &[TmdbId],
    ) -> Result<HashMap<TmdbId, i64>, StorageError> {
        self.by_tmdb_id(
            "SELECT tmdb_id, id FROM series \
              WHERE tmdb_id IN (SELECT value FROM json_each(?1))",
            tmdb_ids,
        )
        .await
    }

    /// The library's artist of each MusicBrainz id in `mb_ids`; an id it lacks
    /// has no entry.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn artists_of(&self, mb_ids: &[&MbId]) -> Result<HashMap<MbId, i64>, StorageError> {
        sqlx::query_as::<_, (String, i64)>(
            "SELECT mb_id, id FROM artists \
              WHERE mb_id IN (SELECT value FROM json_each(?1))",
        )
        .bind(album::mb_id_list(mb_ids)?)
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|(mb_id, id)| str_to_mb(mb_id).map(|mb_id| (mb_id, id)))
        .collect()
    }

    async fn with_original(&self, rows: &'static str) -> Result<Vec<NamedTitle>, StorageError> {
        let titles = sqlx::query_as::<_, (i64, String, Option<String>)>(rows)
            .fetch_all(self.pool.read())
            .await?;
        Ok(titles
            .into_iter()
            .map(|(id, title, original)| NamedTitle {
                id,
                name: SearchName::with_original(&title, original.as_deref()),
            })
            .collect())
    }

    async fn albums_with_artist(&self) -> Result<Vec<NamedTitle>, StorageError> {
        let albums = sqlx::query_as::<_, (i64, String, String)>(
            "SELECT albums.id, albums.title, artists.name
               FROM albums JOIN artists ON artists.id = albums.artist_id",
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(albums
            .into_iter()
            .map(|(id, title, artist)| NamedTitle {
                id,
                name: SearchName::with_credit(&title, &artist),
            })
            .collect())
    }

    async fn movies_with_a_file(&self, ids: &[i64]) -> Result<HashSet<i64>, StorageError> {
        sqlx::query_scalar::<_, i64>(
            "SELECT DISTINCT movie_id FROM movie_files \
              WHERE movie_id IN (SELECT value FROM json_each(?1))",
        )
        .bind(serde_json::to_string(ids)?)
        .fetch_all(self.pool.read())
        .await
        .map(|movies| movies.into_iter().collect())
        .map_err(StorageError::from)
    }

    async fn by_tmdb_id(
        &self,
        rows: &'static str,
        tmdb_ids: &[TmdbId],
    ) -> Result<HashMap<TmdbId, i64>, StorageError> {
        let asked: Vec<u32> = tmdb_ids.iter().copied().map(TmdbId::get).collect();
        sqlx::query_as::<_, (i64, i64)>(rows)
            .bind(serde_json::to_string(&asked)?)
            .fetch_all(self.pool.read())
            .await?
            .into_iter()
            .map(|(tmdb_id, id)| i64_to_tmdb(tmdb_id).map(|tmdb_id| (tmdb_id, id)))
            .collect()
    }
}

fn holding<T, F>(counts: HashMap<i64, T>, on_disk: F) -> HashSet<i64>
where
    F: Fn(&T) -> u32,
{
    counts
        .into_iter()
        .filter(|(_, count)| 0 < on_disk(count))
        .map(|(id, _)| id)
        .collect()
}
