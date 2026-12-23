//! What the albums hold on disk: their counted tracks, their files, and which
//! albums lack a wanted track's file.

use std::collections::HashMap;

use cider_core::{QualityTier, ReleaseType};
use jiff::Timestamp;
use sqlx::{QueryBuilder, Sqlite};

use super::AlbumRepo;
use crate::error::StorageError;
use crate::repo::convert::{i64_to_u32, i64_to_u64, str_to_quality_opt, unix_to_datetime};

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

/// The imported files backing an album's tracks, summed up: the file count, the
/// total size, the most recent import time and the dominant quality tier.
///
/// `dominant_quality` is the classified tier carried by the most files; a file
/// whose `quality` column is NULL casts no vote. A frequency tie is broken
/// deterministically in favour of the higher-ranked [`QualityTier`] (its derived
/// `Ord`), so the result never depends on row order. An album whose files are
/// all unclassified (or that has no files) reports `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumFileAggregate {
    /// Total imported files across the album's tracks.
    pub track_file_count: u32,
    /// Summed size of those files, in bytes.
    pub total_size_bytes: u64,
    /// The most recent import time across those files, when any exist.
    pub latest_imported_at: Option<Timestamp>,
    /// The quality tier carried by the most files, when any file is classified.
    pub dominant_quality: Option<QualityTier>,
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

    /// Track-file aggregates for `album_ids`: the file count, summed size, most
    /// recent import time, and dominant quality tier over every file backing an
    /// album's tracks, keyed by `album_id`.
    ///
    /// The classified tier carried by the most files wins, a
    /// frequency tie going to the higher-ranked [`QualityTier`] (its derived
    /// `Ord`) so the result is order-independent. A file whose `quality` column is
    /// NULL still counts toward the file count / size / latest-import roll-up but
    /// casts no dominance vote; an album whose files are all unclassified reports
    /// `None`. An album with no files (or one not in the database) has no entry in
    /// the returned map; the caller defaults its aggregate. An empty `album_ids`
    /// slice returns an empty map without touching the database.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on an unrecognised stored quality tier or a
    /// count / size / timestamp that does not fit its domain type, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list_file_aggregates_for_albums(
        &self,
        album_ids: &[i64],
    ) -> Result<HashMap<i64, AlbumFileAggregate>, StorageError> {
        if album_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut builder = QueryBuilder::new(
            "SELECT t.album_id, tf.quality, COUNT(*) AS files, \
                 COALESCE(SUM(tf.size_bytes), 0) AS size, \
                 MAX(tf.imported_at) AS latest \
             FROM track_files tf \
             JOIN tracks t ON tf.track_id = t.id \
             WHERE t.album_id IN (",
        );
        let mut separated = builder.separated(", ");
        for id in album_ids {
            separated.push_bind(*id);
        }
        builder.push(") GROUP BY t.album_id, tf.quality");
        let rows = builder
            .build_query_as::<(i64, Option<String>, i64, i64, i64)>()
            .fetch_all(self.pool.read())
            .await?;

        let mut builders: HashMap<i64, AggregateBuilder> = HashMap::new();
        for (album_id, quality, files, size, latest) in rows {
            let files = i64_to_u32(files, "album file count")?;
            let size = i64_to_u64(size)?;
            let latest = unix_to_datetime(latest, "latest imported_at")?;
            let quality = str_to_quality_opt(quality, "track_files")?;
            let acc = builders.entry(album_id).or_default();
            acc.add(files, size, latest, quality);
        }
        Ok(builders
            .into_iter()
            .map(|(album_id, acc)| (album_id, acc.finish()))
            .collect())
    }

    /// The ids of the monitored albums missing a wanted track's file that hold
    /// a file or want that track alone, in id order.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn item_fill_candidates(&self) -> Result<Vec<i64>, StorageError> {
        sqlx::query_scalar(crate::repo::with_sql!(concat {
            "SELECT a.id FROM albums a
              WHERE a.monitored = 1
                AND EXISTS (SELECT 1 FROM tracks t
                             WHERE t.album_id = a.id
                               AND ", WANTED_TRACK, "
                               AND NOT EXISTS (SELECT 1 FROM track_files f
                                                WHERE f.track_id = t.id))
                AND (EXISTS (SELECT 1 FROM tracks t JOIN track_files f ON f.track_id = t.id
                              WHERE t.album_id = a.id)
                     OR (SELECT COUNT(*) FROM tracks t
                          WHERE t.album_id = a.id AND ", WANTED_TRACK, ") = 1)
              ORDER BY a.id"
        }))
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// The ids of the albums holding a file, on any track, while a track that
    /// makes its album wanted holds none, monitored or not, in id order.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn holding_files_missing_wanted(&self) -> Result<Vec<i64>, StorageError> {
        Ok(crate::repo::with_sql!(sqlx::query_scalar {
            r#"SELECT a.id AS "id!: i64" FROM albums a
               WHERE EXISTS (SELECT 1 FROM tracks t
                               JOIN track_files f ON f.track_id = t.id
                              WHERE t.album_id = a.id)
                 AND EXISTS (SELECT 1 FROM tracks t
                              WHERE t.album_id = a.id AND "# + WANTED_TRACK + r#"
                                AND NOT EXISTS (SELECT 1 FROM track_files f
                                                 WHERE f.track_id = t.id))
               ORDER BY a.id"#
        })
        .fetch_all(self.pool.read())
        .await?)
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

#[derive(Default)]
struct AggregateBuilder {
    track_file_count: u32,
    total_size_bytes: u64,
    latest_imported_at: Option<Timestamp>,
    dominant: Option<(QualityTier, u32)>,
}

impl AggregateBuilder {
    fn add(&mut self, files: u32, size: u64, latest: Timestamp, quality: Option<QualityTier>) {
        self.track_file_count = self.track_file_count.saturating_add(files);
        self.total_size_bytes = self.total_size_bytes.saturating_add(size);
        self.latest_imported_at = Some(
            self.latest_imported_at
                .map_or(latest, |current| current.max(latest)),
        );
        if let Some(tier) = quality {
            let wins = match self.dominant {
                Some((best_tier, best_files)) => (files, tier) > (best_files, best_tier),
                None => true,
            };
            if wins {
                self.dominant = Some((tier, files));
            }
        }
    }

    fn finish(self) -> AlbumFileAggregate {
        AlbumFileAggregate {
            track_file_count: self.track_file_count,
            total_size_bytes: self.total_size_bytes,
            latest_imported_at: self.latest_imported_at,
            dominant_quality: self.dominant.map(|(tier, _files)| tier),
        }
    }
}
