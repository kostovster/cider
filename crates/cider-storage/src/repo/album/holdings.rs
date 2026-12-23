//! What the albums hold on disk: their counted tracks, their files, and which
//! albums lack a wanted track's file.

use std::collections::HashMap;

use cider_core::ReleaseType;
use sqlx::{QueryBuilder, Sqlite};

use super::AlbumRepo;
use crate::error::StorageError;
use crate::repo::convert::i64_to_u32;

/// Album counts for one artist.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AlbumCounts {
    /// Total albums for the artist.
    pub total: u32,
    /// Albums with the monitored flag set.
    pub monitored: u32,
    /// Albums with a counted track on disk.
    pub held: u32,
    /// Held albums with every counted track on disk.
    pub complete: u32,
}

/// How many artists and albums hold a counted track on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShelfTotals {
    pub artists: u64,
    pub albums: u64,
}

/// How monitoring an artist's missing studio albums ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudioMonitoring {
    /// As many albums as the caller named are now monitored.
    Monitored,
    /// The artist lacks another number of albums than the caller named, so
    /// nothing was written.
    CountChanged { lacking: u64 },
}

/// Per-album track facets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AlbumTrackFacets {
    /// The album's tracks: those not marked optional, or all of them when every
    /// one is.
    pub total: u32,
    /// Counted tracks with at least one imported file.
    pub have: u32,
    /// Tracks that make the album wanted and have no file.
    pub missing: u32,
}

impl AlbumRepo<'_> {
    /// How many artists and albums hold a counted track on disk.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn shelf_totals(&self) -> Result<ShelfTotals, StorageError> {
        let mut builder =
            QueryBuilder::new("SELECT COUNT(DISTINCT a.artist_id), COUNT(*) FROM albums a JOIN ");
        push_track_facets(&mut builder, &FacetScope::Library);
        builder.push(" facets ON facets.album_id = a.id WHERE 0 < facets.have");
        let (artists, albums) = builder
            .build_query_as::<(u32, u32)>()
            .fetch_one(self.pool.read())
            .await?;
        Ok(ShelfTotals {
            artists: artists.into(),
            albums: albums.into(),
        })
    }

    /// How many studio albums (type [`ReleaseType::Album`]) `artist_id`'s
    /// discography lists that are not monitored and lack a tracklist or the file
    /// of a track that makes its album wanted.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the id cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn studio_albums_lacking(&self, artist_id: i64) -> Result<u64, StorageError> {
        let mut builder = QueryBuilder::new("SELECT COUNT(*) FROM (");
        push_studio_albums_lacking(&mut builder, artist_id)?;
        builder.push(")");
        builder
            .build_query_scalar()
            .fetch_one(self.pool.read())
            .await
            .map_err(StorageError::from)
    }

    /// Monitor every studio album `artist_id` lacks, provided there are exactly
    /// `named` of them.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the id cannot be encoded, or
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn monitor_studio_albums(
        &self,
        artist_id: i64,
        named: u64,
    ) -> Result<StudioMonitoring, StorageError> {
        let mut builder = QueryBuilder::new("UPDATE albums SET monitored = 1 WHERE id IN (");
        push_studio_albums_lacking(&mut builder, artist_id)?;
        builder.push(")");
        let mut tx = self.pool.begin_immediate().await?;
        let lacking = builder.build().execute(&mut *tx).await?.rows_affected();
        if lacking == named {
            tx.commit().await?;
            Ok(StudioMonitoring::Monitored)
        } else {
            tx.rollback().await?;
            Ok(StudioMonitoring::CountChanged { lacking })
        }
    }

    /// Album counts for `artist_ids`, keyed by `artist_id`; an artist with no
    /// albums, or one not in the database, has no entry.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a count that does not fit `u32`, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list_counts_for_artists(
        &self,
        artist_ids: &[i64],
    ) -> Result<HashMap<i64, AlbumCounts>, StorageError> {
        if artist_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids = serde_json::to_string(artist_ids)?;
        let mut builder = QueryBuilder::new(
            "SELECT a.artist_id, COUNT(*), COALESCE(SUM(a.monitored), 0), \
                 COALESCE(SUM(0 < facets.have), 0), \
                 COALESCE(SUM(0 < facets.have AND facets.have = facets.total), 0) \
             FROM albums a LEFT JOIN ",
        );
        push_track_facets(&mut builder, &FacetScope::Artists(&ids));
        builder.push(
            " facets ON facets.album_id = a.id \
              WHERE a.artist_id IN (SELECT value FROM json_each(",
        );
        builder.push_bind(ids.as_str());
        builder.push(")) GROUP BY a.artist_id");
        let rows = builder
            .build_query_as::<(i64, i64, i64, i64, i64)>()
            .fetch_all(self.pool.read())
            .await?;
        rows.into_iter()
            .map(|(artist_id, total, monitored, held, complete)| {
                Ok((
                    artist_id,
                    AlbumCounts {
                        total: i64_to_u32(total, "album total")?,
                        monitored: i64_to_u32(monitored, "monitored albums")?,
                        held: i64_to_u32(held, "held albums")?,
                        complete: i64_to_u32(complete, "complete albums")?,
                    },
                ))
            })
            .collect()
    }

    /// Track facets for `album_ids`, keyed by `album_id`; an album with no
    /// tracks, or one not in the database, has no entry. A track backed by two
    /// files counts once in `have`, so `have <= total` always holds.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a count that does not fit `u32`, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list_track_facets_for_albums(
        &self,
        album_ids: &[i64],
    ) -> Result<HashMap<i64, AlbumTrackFacets>, StorageError> {
        if album_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids = serde_json::to_string(album_ids)?;
        let mut builder = QueryBuilder::new("SELECT album_id, total, have, missing FROM ");
        push_track_facets(&mut builder, &FacetScope::Albums(&ids));
        let rows = builder
            .build_query_as::<(i64, i64, i64, i64)>()
            .fetch_all(self.pool.read())
            .await?;
        rows.into_iter()
            .map(|(album_id, total, have, missing)| {
                Ok((
                    album_id,
                    AlbumTrackFacets {
                        total: i64_to_u32(total, "album track total")?,
                        have: i64_to_u32(have, "album tracks with files")?,
                        missing: i64_to_u32(missing, "album tracks missing")?,
                    },
                ))
            })
            .collect()
    }
}

// Whose tracks are counted, by a JSON list of ids. Narrowing the tracks before
// they are grouped keeps a few albums' facets from costing the whole library's.
enum FacetScope<'ids> {
    Library,
    Albums(&'ids str),
    Artists(&'ids str),
}

fn push_studio_albums_lacking(
    builder: &mut QueryBuilder<Sqlite>,
    artist_id: i64,
) -> Result<(), StorageError> {
    let artist = serde_json::to_string(&[artist_id])?;
    builder.push("SELECT a.id FROM albums a LEFT JOIN ");
    push_track_facets(builder, &FacetScope::Artists(&artist));
    builder
        .push(" facets ON facets.album_id = a.id WHERE a.artist_id = ")
        .push_bind(artist_id)
        .push(" AND a.release_type = ")
        .push_bind(ReleaseType::Album.as_str())
        .push(
            " AND a.monitored = 0 AND a.left_out_of_discography = 0 \
              AND (facets.album_id IS NULL OR 0 < facets.missing)",
        );
    Ok(())
}

fn push_track_facets(builder: &mut QueryBuilder<Sqlite>, scope: &FacetScope<'_>) {
    // `COUNT(DISTINCT …)` over both legs: a plain `COUNT` would count a track once per file.
    builder.push(crate::repo::with_sql!(concat {
        "(SELECT album_id, \
              CASE WHEN standard = 0 THEN every ELSE standard END AS total, \
              CASE WHEN standard = 0 THEN every_held ELSE standard_held END AS have, \
              standard - standard_held AS missing \
          FROM (SELECT t.album_id AS album_id, \
                    COUNT(DISTINCT t.id) AS every, \
                    COUNT(DISTINCT tf.track_id) AS every_held, \
                    COUNT(DISTINCT CASE WHEN ", WANTED_TRACK, " THEN t.id END) AS standard, \
                    COUNT(DISTINCT CASE WHEN ", WANTED_TRACK, " THEN tf.track_id END) \
                        AS standard_held \
                FROM tracks t LEFT JOIN track_files tf ON tf.track_id = t.id"
    }));
    match *scope {
        FacetScope::Library => {}
        FacetScope::Albums(ids) => {
            builder
                .push(" WHERE t.album_id IN (SELECT value FROM json_each(")
                .push_bind(ids.to_owned())
                .push("))");
        }
        FacetScope::Artists(ids) => {
            builder
                .push(
                    " WHERE t.album_id IN (SELECT id FROM albums \
                       WHERE artist_id IN (SELECT value FROM json_each(",
                )
                .push_bind(ids.to_owned())
                .push(")))");
        }
    }
    builder.push(" GROUP BY t.album_id))");
}
