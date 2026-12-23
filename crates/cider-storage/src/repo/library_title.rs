//! The movies, series, artists and albums of the library read alike: by their
//! names, by their providers' ids, and by whether something of them is on disk.

use std::collections::{HashMap, HashSet};

use cider_core::{MbId, SearchName, TmdbId};
use jiff::Timestamp;

use super::album::{self, AlbumRepo};
use super::convert;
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
        let titles = match kind {
            LibraryTitleKind::Movie => {
                sqlx::query!(r#"SELECT id AS "id!: i64", title, original_title FROM movies"#)
                    .fetch_all(self.pool.read())
                    .await?
                    .into_iter()
                    .map(|row| NamedTitle {
                        id: row.id,
                        name: SearchName::with_original(&row.title, row.original_title.as_deref()),
                    })
                    .collect()
            }
            LibraryTitleKind::Series => {
                sqlx::query!(r#"SELECT id AS "id!: i64", title, original_title FROM series"#)
                    .fetch_all(self.pool.read())
                    .await?
                    .into_iter()
                    .map(|row| NamedTitle {
                        id: row.id,
                        name: SearchName::with_original(&row.title, row.original_title.as_deref()),
                    })
                    .collect()
            }
            LibraryTitleKind::Artist => {
                sqlx::query!(r#"SELECT id AS "id!: i64", name FROM artists"#)
                    .fetch_all(self.pool.read())
                    .await?
                    .into_iter()
                    .map(|row| NamedTitle {
                        id: row.id,
                        name: SearchName::with_original(&row.name, None),
                    })
                    .collect()
            }
            LibraryTitleKind::Album => sqlx::query!(
                r#"SELECT albums.id AS "id!: i64", albums.title, artists.name AS artist
                     FROM albums JOIN artists ON artists.id = albums.artist_id"#
            )
            .fetch_all(self.pool.read())
            .await?
            .into_iter()
            .map(|row| NamedTitle {
                id: row.id,
                name: SearchName::with_credit(&row.title, &row.artist),
            })
            .collect(),
        };
        Ok(titles)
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
        let landed =
            match kind {
                LibraryTitleKind::Movie => sqlx::query_scalar!(
                    r#"SELECT MAX(added_at) AS "at?: i64" FROM movie_files WHERE movie_id = ?1"#,
                    id,
                )
                .fetch_one(self.pool.read())
                .await,
                LibraryTitleKind::Series => {
                    sqlx::query_scalar!(
                        r#"SELECT MAX(f.imported_at) AS "at?: i64" FROM episode_files f
                         JOIN episode_file_episodes x ON x.episode_file_id = f.id
                         JOIN episodes e ON e.id = x.episode_id
                        WHERE e.series_id = ?1"#,
                        id,
                    )
                    .fetch_one(self.pool.read())
                    .await
                }
                LibraryTitleKind::Artist => {
                    sqlx::query_scalar!(
                        r#"SELECT MAX(f.imported_at) AS "at?: i64" FROM track_files f
                         JOIN tracks t ON t.id = f.track_id
                         JOIN albums a ON a.id = t.album_id
                        WHERE a.artist_id = ?1"#,
                        id,
                    )
                    .fetch_one(self.pool.read())
                    .await
                }
                LibraryTitleKind::Album => {
                    sqlx::query_scalar!(
                        r#"SELECT MAX(f.imported_at) AS "at?: i64" FROM track_files f
                         JOIN tracks t ON t.id = f.track_id
                        WHERE t.album_id = ?1"#,
                        id,
                    )
                    .fetch_one(self.pool.read())
                    .await
                }
            }?;
        convert::unix_to_datetime_opt(landed, "newest landing")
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
        let asked = tmdb_id_list(tmdb_ids)?;
        sqlx::query!(
            r#"SELECT tmdb_id AS "tmdb_id!: i64", id AS "id!: i64" FROM movies
                WHERE tmdb_id IN (SELECT value FROM json_each(?1))"#,
            asked,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| convert::i64_to_tmdb(row.tmdb_id).map(|tmdb_id| (tmdb_id, row.id)))
        .collect()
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
        let asked = tmdb_id_list(tmdb_ids)?;
        sqlx::query!(
            r#"SELECT tmdb_id AS "tmdb_id!: i64", id AS "id!: i64" FROM series
                WHERE tmdb_id IN (SELECT value FROM json_each(?1))"#,
            asked,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| convert::i64_to_tmdb(row.tmdb_id).map(|tmdb_id| (tmdb_id, row.id)))
        .collect()
    }

    /// The library's artist of each MusicBrainz id in `mb_ids`; an id it lacks
    /// has no entry.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn artists_of(&self, mb_ids: &[&MbId]) -> Result<HashMap<MbId, i64>, StorageError> {
        let asked = album::mb_id_list(mb_ids)?;
        sqlx::query!(
            r#"SELECT mb_id AS "mb_id!: String", id AS "id!: i64" FROM artists
                WHERE mb_id IN (SELECT value FROM json_each(?1))"#,
            asked,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| convert::str_to_mb(row.mb_id).map(|mb_id| (mb_id, row.id)))
        .collect()
    }

    async fn movies_with_a_file(&self, ids: &[i64]) -> Result<HashSet<i64>, StorageError> {
        let asked = serde_json::to_string(ids)?;
        sqlx::query_scalar!(
            r#"SELECT DISTINCT movie_id AS "movie_id!: i64" FROM movie_files
                WHERE movie_id IN (SELECT value FROM json_each(?1))"#,
            asked,
        )
        .fetch_all(self.pool.read())
        .await
        .map(|movies| movies.into_iter().collect())
        .map_err(StorageError::from)
    }
}

fn tmdb_id_list(tmdb_ids: &[TmdbId]) -> Result<String, StorageError> {
    let ids: Vec<u32> = tmdb_ids.iter().copied().map(TmdbId::get).collect();
    serde_json::to_string(&ids).map_err(StorageError::from)
}

fn holding<T, F>(counts: HashMap<i64, T>, on_disk: F) -> HashSet<i64>
where
    F: Fn(&T) -> u32,
{
    counts
        .into_iter()
        .filter(|(_id, count)| 0 < on_disk(count))
        .map(|(id, _count)| id)
        .collect()
}
