//! An album's genres: what MusicBrainz's listeners voted for, and the pick made
//! from every source.

use std::collections::BTreeMap;

use cider_core::{AlbumGenres, Genre, GenreSource, MbId, VARIOUS_ARTISTS_MBID, VotedGenre};

use super::AlbumRepo;
use crate::error::StorageError;

/// An album holding files whose genres are to be picked, with what the library
/// stores to pick them from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueGenres {
    pub album_id: i64,
    pub artist_id: i64,
    /// The genres MusicBrainz votes for; empty when it is not known to list any.
    pub musicbrainz: Vec<VotedGenre>,
    /// The artist's genres in the order stored; none for Various Artists.
    pub artist: Vec<Genre>,
    /// The pick stored so far.
    pub picked: Option<AlbumGenres>,
    picked_over: String,
}

impl AlbumRepo<'_> {
    /// Store the votes `genres` has for each album of `artist_id` whose release
    /// group it names; returns how many albums changed. A group named with no
    /// genre keeps the votes it has.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the votes cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn note_genre_votes(
        &self,
        artist_id: i64,
        genres: &BTreeMap<MbId, Vec<VotedGenre>>,
    ) -> Result<u64, StorageError> {
        let votes: BTreeMap<&str, Vec<(&str, u32)>> = genres
            .iter()
            .filter(|(_mb_id, voted)| !voted.is_empty())
            .map(|(mb_id, voted)| {
                let voted = voted
                    .iter()
                    .map(|voted| (voted.genre.name(), voted.votes))
                    .collect();
                (mb_id.as_str(), voted)
            })
            .collect();
        let votes = serde_json::to_string(&votes)?;
        let noted = sqlx::query!(
            "UPDATE albums
                SET genre_votes = voted.value
               FROM json_each(?2) AS voted
              WHERE albums.artist_id = ?1
                AND albums.mb_id = voted.key
                AND albums.genre_votes IS NOT voted.value",
            artist_id,
            votes,
        )
        .execute(self.pool.write())
        .await?;
        Ok(noted.rows_affected())
    }

    /// The albums holding files whose genres were never picked, or were picked
    /// over other files or other votes than they have now: at most `limit`, by
    /// id, those after `after` alone.
    ///
    /// # Errors
    /// [`StorageError::Json`] or [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn genres_due(&self, after: i64, limit: u32) -> Result<Vec<DueGenres>, StorageError> {
        // A new or replaced file is a row of its own, imported when it came, so
        // the rows' number, ids and newest import tell one set of files from
        // another; a file that only moved keeps its row.
        sqlx::query!(
            r#"WITH held AS (
                   SELECT t.album_id AS album_id,
                          count(*) || ':' || sum(f.id) || ':' || max(f.imported_at) AS files
                     FROM track_files f JOIN tracks t ON t.id = f.track_id
                    WHERE t.album_id > ?1
                    GROUP BY t.album_id
               )
               SELECT a.id AS "album_id!: i64", a.artist_id AS "artist_id!: i64",
                      a.genre_votes, a.genres, a.genres_source,
                      r.mb_id AS artist_mb_id, r.genres AS "artist_genres!: String",
                      held.files || ' ' || COALESCE(a.genre_votes, '') AS "picked_over!: String"
                 FROM held
                 JOIN albums a ON a.id = held.album_id
                 JOIN artists r ON r.id = a.artist_id
                WHERE a.genres_picked_over IS NOT held.files || ' ' || COALESCE(a.genre_votes, '')
                ORDER BY a.id
                LIMIT ?2"#,
            after,
            limit,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| {
            Ok(DueGenres {
                album_id: row.album_id,
                artist_id: row.artist_id,
                musicbrainz: row
                    .genre_votes
                    .as_deref()
                    .map_or_else(|| Ok(Vec::new()), votes)?,
                artist: if row.artist_mb_id.as_deref() == Some(VARIOUS_ARTISTS_MBID) {
                    Vec::new()
                } else {
                    names(&row.artist_genres)?
                },
                picked: picked(row.genres.as_deref(), row.genres_source.as_deref())?,
                picked_over: row.picked_over,
            })
        })
        .collect()
    }

    /// Store `genres` as the genres picked for `album`, none included, over the
    /// files and votes it was read with.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the names cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn record_genres(
        &self,
        album: &DueGenres,
        genres: Option<&AlbumGenres>,
    ) -> Result<(), StorageError> {
        let names: Vec<&str> = genres
            .iter()
            .flat_map(|picked| &picked.genres)
            .map(Genre::name)
            .collect();
        let names = serde_json::to_string(&names)?;
        let source = genres.map(|picked| picked.source.as_str());
        sqlx::query!(
            "UPDATE albums SET genres = ?2, genres_source = ?3, genres_picked_over = ?4
              WHERE id = ?1",
            album.album_id,
            names,
            source,
            album.picked_over,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// The genres picked for album `id`; `None` when none are.
    ///
    /// # Errors
    /// [`StorageError::Json`] or [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn genres(&self, id: i64) -> Result<Option<AlbumGenres>, StorageError> {
        match sqlx::query!("SELECT genres, genres_source FROM albums WHERE id = ?1", id)
            .fetch_optional(self.pool.read())
            .await?
        {
            Some(row) => picked(row.genres.as_deref(), row.genres_source.as_deref()),
            None => Ok(None),
        }
    }
}

fn picked(genres: Option<&str>, source: Option<&str>) -> Result<Option<AlbumGenres>, StorageError> {
    genres
        .zip(source)
        .map(|(genres, source)| {
            let source = GenreSource::parse(source).ok_or_else(|| {
                StorageError::MalformedData(format!("unknown genre source {source:?}"))
            })?;
            names(genres).map(|genres| AlbumGenres { genres, source })
        })
        .transpose()
}

fn names(stored: &str) -> Result<Vec<Genre>, StorageError> {
    let names: Vec<String> = serde_json::from_str(stored)?;
    names.iter().map(|name| genre(name)).collect()
}

fn votes(stored: &str) -> Result<Vec<VotedGenre>, StorageError> {
    let votes: Vec<(String, u32)> = serde_json::from_str(stored)?;
    votes
        .iter()
        .map(|(name, votes)| {
            genre(name).map(|genre| VotedGenre {
                genre,
                votes: *votes,
            })
        })
        .collect()
}

fn genre(stored: &str) -> Result<Genre, StorageError> {
    Genre::named_by_musicbrainz(stored)
        .ok_or_else(|| StorageError::MalformedData(format!("a genre without a name: {stored:?}")))
}
