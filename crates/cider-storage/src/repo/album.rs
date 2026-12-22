//! Album persistence — the releases of an artist cider tracks.
//!
//! An `albums` row's `artist_id` is `ON DELETE CASCADE`, so an artist's albums are
//! removed with the artist.

use std::collections::HashMap;

use cider_core::{
    Album, AlbumEdition, EditionExtra, GrabTargetKind, MbId, QualityTier, ReleaseType,
};
use jiff::Timestamp;
use sqlx::{Executor, FromRow, QueryBuilder, Sqlite, SqliteConnection};

use super::convert::{
    datetime_to_unix, i64_to_u32, i64_to_u64, str_to_mb, str_to_mb_opt, str_to_quality_opt,
    unix_to_datetime, unix_to_datetime_opt, write_error,
};
use super::grab_history::GrabTarget;
use super::search_outcome::{self, CycleItems, SearchCycle};
use super::title_delete::{self, DeletedTitle, RetiredOpenGrabs};
use crate::error::StorageError;
use crate::pool::Pool;

const ALBUM_WITH_ARTIST: &str = "SELECT a.id, a.artist_id, a.mb_id, a.title, a.release_type, \
         a.released_at, a.monitored, a.cover_art_url, a.last_search_at, \
         ar.name AS artist_name \
     FROM albums a \
     JOIN artists ar ON a.artist_id = ar.id";

/// Two albums of one artist that are one work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OneWorkPair {
    pub lower: i64,
    pub higher: i64,
}

/// A merge of two albums of one artist: `removed` goes, `kept` stays in its
/// place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlbumMerge {
    pub kept: i64,
    pub removed: i64,
}

/// Input to [`AlbumRepo::create`]. Carries everything but the surrogate key,
/// which the database assigns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAlbum {
    /// Owning artist.
    pub artist_id: i64,
    /// MusicBrainz release-group identifier, when linked — unique across the
    /// library.
    pub mb_id: Option<MbId>,
    /// Display title.
    pub title: String,
    /// What kind of release this is.
    pub release_type: ReleaseType,
    /// Release date, when known.
    pub released_at: Option<Timestamp>,
    /// Whether the search loop includes this album.
    pub monitored: bool,
}

/// Partial update for [`AlbumRepo::update`] (PATCH semantics).
///
/// A `None` field leaves the column unchanged; a `Some` replaces it. Identity
/// fields (`artist_id`, `mb_id`) are not editable here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumUpdate {
    /// New title, or `None` to leave unchanged.
    pub title: Option<String>,
    /// New release type, or `None` to leave unchanged.
    pub release_type: Option<ReleaseType>,
    /// New monitored flag, or `None` to leave unchanged.
    pub monitored: Option<bool>,
}

/// An album's title and its artist's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumTitle {
    pub title: String,
    pub artist: String,
}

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

/// What [`AlbumRepo::monitor_studio_albums`] did.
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

/// An album with its owning artist's display name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumWithArtist {
    /// The album.
    pub album: Album,
    /// The owning artist's display name.
    pub artist_name: String,
    /// When the automatic search last searched the album, if it ever did.
    pub last_search_at: Option<Timestamp>,
}

/// The album holding a MusicBrainz release group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldingAlbum {
    pub id: i64,
    pub artist_id: i64,
    pub monitored: bool,
}

/// An album released inside a window, with its artist's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumRelease {
    pub album: Album,
    pub released_at: Timestamp,
    pub artist_name: String,
}

#[derive(FromRow)]
struct AlbumRow {
    id: i64,
    artist_id: i64,
    mb_id: Option<String>,
    title: String,
    release_type: String,
    released_at: Option<i64>,
    monitored: bool,
    cover_art_url: Option<String>,
}

#[derive(FromRow)]
struct AlbumWithArtistRow {
    #[sqlx(flatten)]
    album: AlbumRow,
    artist_name: String,
    last_search_at: Option<i64>,
}

#[derive(FromRow)]
struct AlbumReleaseRow {
    #[sqlx(flatten)]
    album: AlbumRow,
    released_at: i64,
    artist_name: String,
}

/// Persistence for the `albums` table.
pub struct AlbumRepo<'a> {
    pool: &'a Pool,
}

impl<'a> AlbumRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert an album and return the stored row.
    ///
    /// The Cover Art Archive `cover_art_url` is derived here from the album's
    /// `mb_id` (a pure, network-free derivation) rather than supplied by the
    /// caller, so no create path can forget it; it is `NULL` when `mb_id` is
    /// absent.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] if the `mb_id` is already tracked (the
    /// UNIQUE constraint), [`StorageError::MalformedData`] if a read-back row is
    /// inconsistent, or [`StorageError::Query`] on any other query failure (an
    /// unknown `artist_id` violates the FK).
    pub async fn create(&self, album: &NewAlbum) -> Result<Album, StorageError> {
        self.insert(album, false).await
    }

    /// Insert an album the artist's discography leaves out, or is not known to
    /// list, and return the stored row.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] if the `mb_id` is already tracked,
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on any other query failure.
    pub async fn create_left_out(&self, album: &NewAlbum) -> Result<Album, StorageError> {
        self.insert(album, true).await
    }

    async fn insert(
        &self,
        album: &NewAlbum,
        left_out_of_discography: bool,
    ) -> Result<Album, StorageError> {
        let mb_id = album.mb_id.as_ref().map(|id| id.as_str().to_owned());
        let release_type = album.release_type.as_str();
        let released_at = album.released_at.map(datetime_to_unix);
        let cover_art_url = album
            .mb_id
            .as_ref()
            .map(cider_core::release_group_cover_art_url);
        let row = sqlx::query_as!(
            AlbumRow,
            r#"INSERT INTO albums
                   (artist_id, mb_id, title, release_type, released_at, monitored, cover_art_url,
                    left_out_of_discography)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
               RETURNING
                   id AS "id!: i64",
                   artist_id AS "artist_id!: i64",
                   mb_id AS "mb_id?: String",
                   title,
                   release_type,
                   released_at AS "released_at?: i64",
                   monitored AS "monitored!: bool",
                   cover_art_url AS "cover_art_url?: String""#,
            album.artist_id,
            mb_id,
            album.title,
            release_type,
            released_at,
            album.monitored,
            cover_art_url,
            left_out_of_discography,
        )
        .fetch_one(self.pool.write())
        .await
        .map_err(|err| write_error(err, &format!("album {}", album.title)))?;
        Self::decode_row(row)
    }

    /// Fetch an album by surrogate id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<Album>, StorageError> {
        let row = sqlx::query_as!(
            AlbumRow,
            r#"SELECT
                   id AS "id!: i64",
                   artist_id AS "artist_id!: i64",
                   mb_id AS "mb_id?: String",
                   title,
                   release_type,
                   released_at AS "released_at?: i64",
                   monitored AS "monitored!: bool",
                   cover_art_url AS "cover_art_url?: String"
               FROM albums WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// Fetch an album by its MusicBrainz id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_mb_id(&self, mb_id: &MbId) -> Result<Option<Album>, StorageError> {
        let mb = mb_id.as_str();
        let row = sqlx::query_as!(
            AlbumRow,
            r#"SELECT
                   id AS "id!: i64",
                   artist_id AS "artist_id!: i64",
                   mb_id AS "mb_id?: String",
                   title,
                   release_type,
                   released_at AS "released_at?: i64",
                   monitored AS "monitored!: bool",
                   cover_art_url AS "cover_art_url?: String"
               FROM albums WHERE mb_id = ?1"#,
            mb,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// List every album of `artist_id`, title then id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_artist(&self, artist_id: i64) -> Result<Vec<Album>, StorageError> {
        let rows = sqlx::query_as!(
            AlbumRow,
            r#"SELECT
                   id AS "id!: i64",
                   artist_id AS "artist_id!: i64",
                   mb_id AS "mb_id?: String",
                   title,
                   release_type,
                   released_at AS "released_at?: i64",
                   monitored AS "monitored!: bool",
                   cover_art_url AS "cover_art_url?: String"
               FROM albums WHERE artist_id = ?1 ORDER BY title, id"#,
            artist_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The albums of `artist_id` the track refresh still has to (re)fill, title
    /// then id, each with a release-group `mb_id`: the monitored or track-holding
    /// ones without a `tracks_refreshed_at` stamp, and the monitored track-less
    /// ones whose artist's discography was checked after their stamp.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn track_refresh_candidates(
        &self,
        artist_id: i64,
    ) -> Result<Vec<Album>, StorageError> {
        let rows = sqlx::query_as!(
            AlbumRow,
            r#"SELECT
                   a.id AS "id!: i64",
                   a.artist_id AS "artist_id!: i64",
                   a.mb_id AS "mb_id?: String",
                   a.title,
                   a.release_type,
                   a.released_at AS "released_at?: i64",
                   a.monitored AS "monitored!: bool",
                   a.cover_art_url AS "cover_art_url?: String"
               FROM albums a
               JOIN artists ar ON ar.id = a.artist_id
               WHERE a.artist_id = ?1
                 AND a.mb_id IS NOT NULL
                 AND ((a.tracks_refreshed_at IS NULL
                       AND (a.monitored = 1
                            OR EXISTS (SELECT 1 FROM tracks t WHERE t.album_id = a.id)))
                      OR (a.tracks_refreshed_at < ar.discography_checked_at
                          AND a.monitored = 1
                          AND NOT EXISTS (SELECT 1 FROM tracks t WHERE t.album_id = a.id)))
               ORDER BY a.title, a.id"#,
            artist_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The monitored albums of `artist_id` the track refresh still has to
    /// compare with their standard edition, title then id: those with a
    /// release-group `mb_id`, a `tracks_refreshed_at` stamp, at least one track
    /// and no `edition_judged_at` stamp. An album without a
    /// `tracks_refreshed_at` stamp is left to
    /// [`Self::track_refresh_candidates`], whose refresh compares it too.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn edition_judge_candidates(
        &self,
        artist_id: i64,
    ) -> Result<Vec<Album>, StorageError> {
        let rows = sqlx::query_as!(
            AlbumRow,
            r#"SELECT
                   a.id AS "id!: i64",
                   a.artist_id AS "artist_id!: i64",
                   a.mb_id AS "mb_id?: String",
                   a.title,
                   a.release_type,
                   a.released_at AS "released_at?: i64",
                   a.monitored AS "monitored!: bool",
                   a.cover_art_url AS "cover_art_url?: String"
               FROM albums a
               WHERE a.artist_id = ?1
                 AND a.monitored = 1
                 AND a.mb_id IS NOT NULL
                 AND a.tracks_refreshed_at IS NOT NULL
                 AND a.edition_judged_at IS NULL
                 AND EXISTS (SELECT 1 FROM tracks t WHERE t.album_id = a.id)
               ORDER BY a.title, a.id"#,
            artist_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// Which release album `id`'s tracklist came from; `None` when no album
    /// has `id`.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored release id that is no
    /// MusicBrainz id, or [`StorageError::Query`] on a query failure.
    pub async fn edition(&self, id: i64) -> Result<Option<AlbumEdition>, StorageError> {
        let row = sqlx::query_scalar!(
            r#"SELECT release_mb_id AS "release_mb_id?: String" FROM albums WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(|release| {
            str_to_mb_opt(release)
                .map(|release| release.map_or(AlbumEdition::Standard, AlbumEdition::Release))
        })
        .transpose()
    }

    /// Stamp album `id`'s `tracks_refreshed_at` with `refreshed_at`, taking it
    /// out of [`Self::track_refresh_candidates`], a track-less one until its
    /// artist's next discography check. A missing album is a no-op.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn mark_tracks_refreshed(
        &self,
        id: i64,
        refreshed_at: Timestamp,
    ) -> Result<(), StorageError> {
        let stamp = datetime_to_unix(refreshed_at);
        sqlx::query!(
            "UPDATE albums SET tracks_refreshed_at = ?2 WHERE id = ?1",
            id,
            stamp,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Every album across the library joined with its owning artist's display
    /// name, title then id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list_all_with_artist(&self) -> Result<Vec<AlbumWithArtist>, StorageError> {
        self.with_artist(QueryBuilder::new(ALBUM_WITH_ARTIST)).await
    }

    /// The albums among `ids` joined with their owning artist's display name,
    /// title then id; an absent id is left out.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list_with_artist(
        &self,
        ids: &[i64],
    ) -> Result<Vec<AlbumWithArtist>, StorageError> {
        let mut builder = QueryBuilder::new(ALBUM_WITH_ARTIST);
        builder
            .push(" WHERE a.id IN (SELECT value FROM json_each(")
            .push_bind(serde_json::to_string(ids)?)
            .push("))");
        self.with_artist(builder).await
    }

    async fn with_artist(
        &self,
        mut builder: QueryBuilder<Sqlite>,
    ) -> Result<Vec<AlbumWithArtist>, StorageError> {
        builder.push(" ORDER BY a.title, a.id");
        let rows = builder
            .build_query_as::<AlbumWithArtistRow>()
            .fetch_all(self.pool.read())
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok(AlbumWithArtist {
                    album: Self::decode_row(row.album)?,
                    artist_name: row.artist_name,
                    last_search_at: unix_to_datetime_opt(
                        row.last_search_at,
                        "albums.last_search_at",
                    )?,
                })
            })
            .collect()
    }

    /// Albums released in `[start, end)`, oldest release first, each with its
    /// artist's name.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn releases_between(
        &self,
        start: Timestamp,
        end: Timestamp,
    ) -> Result<Vec<AlbumRelease>, StorageError> {
        let mut builder = QueryBuilder::new(
            "SELECT a.id, a.artist_id, a.mb_id, a.title, a.release_type, \
                 a.released_at, a.monitored, a.cover_art_url, ar.name AS artist_name \
             FROM albums a \
             JOIN artists ar ON a.artist_id = ar.id \
             WHERE a.released_at >= ",
        );
        builder.push_bind(datetime_to_unix(start));
        builder.push(" AND a.released_at < ");
        builder.push_bind(datetime_to_unix(end));
        builder.push(" ORDER BY a.released_at, a.id");
        let rows = builder
            .build_query_as::<AlbumReleaseRow>()
            .fetch_all(self.pool.read())
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok(AlbumRelease {
                    album: Self::decode_row(row.album)?,
                    released_at: unix_to_datetime(row.released_at, "released_at")?,
                    artist_name: row.artist_name,
                })
            })
            .collect()
    }

    /// The monitored albums, title then id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn monitored(&self) -> Result<Vec<Album>, StorageError> {
        let rows = sqlx::query_as!(
            AlbumRow,
            r#"SELECT
                   id AS "id!: i64",
                   artist_id AS "artist_id!: i64",
                   mb_id AS "mb_id?: String",
                   title,
                   release_type,
                   released_at AS "released_at?: i64",
                   monitored AS "monitored!: bool",
                   cover_art_url AS "cover_art_url?: String"
               FROM albums WHERE monitored = 1 ORDER BY title, id"#,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The monitored albums of `artist_ids`, title then id.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn monitored_of(&self, artist_ids: &[i64]) -> Result<Vec<Album>, StorageError> {
        let artist_ids = serde_json::to_string(artist_ids)?;
        let rows = sqlx::query_as!(
            AlbumRow,
            r#"SELECT
                   id AS "id!: i64",
                   artist_id AS "artist_id!: i64",
                   mb_id AS "mb_id?: String",
                   title,
                   release_type,
                   released_at AS "released_at?: i64",
                   monitored AS "monitored!: bool",
                   cover_art_url AS "cover_art_url?: String"
               FROM albums
              WHERE monitored = 1
                AND artist_id IN (SELECT value FROM json_each(?1))
              ORDER BY title, id"#,
            artist_ids,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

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
        Ok(builder
            .build_query_scalar()
            .fetch_one(self.pool.read())
            .await?)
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

    /// Album counts for `artist_ids`, keyed by `artist_id`.
    ///
    /// An artist with no albums
    /// (or one not in the database) has no entry in the returned map; the caller
    /// defaults its counts to zero. An empty `artist_ids` slice returns an empty
    /// map without touching the database.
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

    /// A representative album cover per artist — the newest album (by
    /// `released_at`, nulls last) that carries a Cover Art Archive URL — for
    /// artists whose Wikidata portrait enrichment resolved nothing. Only artists
    /// with at least one covered album appear in the map. An empty slice returns
    /// an empty map without touching the database.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn cover_fallbacks_for_artists(
        &self,
        artist_ids: &[i64],
    ) -> Result<HashMap<i64, String>, StorageError> {
        if artist_ids.is_empty() {
            return Ok(HashMap::new());
        }
        // One row per artist: the newest covered album wins. `released_at DESC`
        // with a NULL-guard first sort keeps dated albums ahead of undated ones.
        let mut builder = QueryBuilder::new(
            "SELECT artist_id, cover_art_url FROM (\
                 SELECT artist_id, cover_art_url, \
                     ROW_NUMBER() OVER (\
                         PARTITION BY artist_id \
                         ORDER BY released_at IS NULL, released_at DESC, id DESC\
                     ) AS rn \
                 FROM albums \
                 WHERE cover_art_url IS NOT NULL AND artist_id IN (",
        );
        let mut separated = builder.separated(", ");
        for id in artist_ids {
            separated.push_bind(*id);
        }
        builder.push(")) WHERE rn = 1");
        let rows = builder
            .build_query_as::<(i64, String)>()
            .fetch_all(self.pool.read())
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// The owning `artist_id` of each album in `album_ids`, keyed by album id.
    /// An album
    /// id with no row (a grab whose album was deleted mid-download) has no entry;
    /// the caller leaves that item's `artist_id` `None`. An empty slice returns
    /// an empty map without touching the database.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn artists_for(&self, album_ids: &[i64]) -> Result<HashMap<i64, i64>, StorageError> {
        if album_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut builder = QueryBuilder::new("SELECT id, artist_id FROM albums WHERE id IN (");
        let mut separated = builder.separated(", ");
        for id in album_ids {
            separated.push_bind(*id);
        }
        builder.push(")");
        let rows = builder
            .build_query_as::<(i64, i64)>()
            .fetch_all(self.pool.read())
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// When the track refresh compared each of `album_ids` with its standard
    /// edition (`edition_judged_at`), keyed by album id. An album not compared
    /// yet, or no album at all, has no entry; an empty `album_ids` reads
    /// nothing.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a stored time out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn edition_judged_at(
        &self,
        album_ids: &[i64],
    ) -> Result<HashMap<i64, Timestamp>, StorageError> {
        if album_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids = serde_json::to_string(album_ids)?;
        sqlx::query!(
            r#"SELECT id AS "id!: i64", edition_judged_at AS "edition_judged_at!: i64"
               FROM albums
               WHERE edition_judged_at IS NOT NULL
                 AND id IN (SELECT value FROM json_each(?1))"#,
            ids,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| {
            unix_to_datetime(row.edition_judged_at, "albums.edition_judged_at")
                .map(|judged_at| (row.id, judged_at))
        })
        .collect()
    }

    /// Track facets for `album_ids`, keyed by `album_id`.
    ///
    /// `have` counts *tracks* that have a file, not files: a track backed by two
    /// files still counts once, so `have <= total` always holds. An album with no tracks (or one not in the
    /// database) has no entry in the returned map; the caller defaults its facets to zero.
    /// An empty `album_ids` slice returns an empty map without touching the
    /// database.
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

    /// Apply a partial update, writing only the fields it names, and return the
    /// stored row, or `None` if no row has `id`.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn update(
        &self,
        id: i64,
        update: &AlbumUpdate,
    ) -> Result<Option<Album>, StorageError> {
        let release_type = update.release_type.map(ReleaseType::as_str);
        let row = sqlx::query_as!(
            AlbumRow,
            r#"UPDATE albums
                   SET title = COALESCE(?2, title),
                       release_type = COALESCE(?3, release_type),
                       monitored = COALESCE(?4, monitored)
                 WHERE id = ?1
               RETURNING
                   id AS "id!: i64",
                   artist_id AS "artist_id!: i64",
                   mb_id AS "mb_id?: String",
                   title,
                   release_type,
                   released_at AS "released_at?: i64",
                   monitored AS "monitored!: bool",
                   cover_art_url AS "cover_art_url?: String""#,
            id,
            update.title,
            release_type,
            update.monitored,
        )
        .fetch_optional(self.pool.write())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// Set album `id`'s `monitored` flag, leaving every other column as stored,
    /// so a concurrent title or release-type write is never written over.
    /// Returns whether the flag changed: `false` when no row has `id` or the
    /// row already held `monitored`.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn set_monitored(&self, id: i64, monitored: bool) -> Result<bool, StorageError> {
        set_monitored_with(self.pool.write(), id, monitored).await
    }

    /// When the automatic search last searched each album of artist
    /// `artist_id`, keyed by album id; an album never searched has no entry.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn last_searched(
        &self,
        artist_id: i64,
    ) -> Result<HashMap<i64, Timestamp>, StorageError> {
        sqlx::query!(
            r#"SELECT id AS "id!: i64", last_search_at AS "last_search_at!: i64"
               FROM albums
               WHERE artist_id = ?1 AND last_search_at IS NOT NULL"#,
            artist_id,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| {
            unix_to_datetime(row.last_search_at, "albums.last_search_at")
                .map(|searched_at| (row.id, searched_at))
        })
        .collect()
    }

    /// The ids of the monitored albums missing a wanted track's file that hold
    /// a file or want that track alone, in id order.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn item_fill_candidates(&self) -> Result<Vec<i64>, StorageError> {
        sqlx::query_scalar(
            "SELECT a.id FROM albums a
              WHERE a.monitored = 1
                AND EXISTS (SELECT 1 FROM tracks t
                             WHERE t.album_id = a.id
                               AND t.edition_extra IS NOT ?1
                               AND NOT EXISTS (SELECT 1 FROM track_files f
                                                WHERE f.track_id = t.id))
                AND (EXISTS (SELECT 1 FROM tracks t JOIN track_files f ON f.track_id = t.id
                              WHERE t.album_id = a.id)
                     OR (SELECT COUNT(*) FROM tracks t
                          WHERE t.album_id = a.id AND t.edition_extra IS NOT ?1) = 1)
              ORDER BY a.id",
        )
        .bind(EditionExtra::Optional.as_str())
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
        let optional = EditionExtra::Optional.as_str();
        Ok(sqlx::query_scalar!(
            r#"SELECT a.id AS "id!: i64" FROM albums a
               WHERE EXISTS (SELECT 1 FROM tracks t
                               JOIN track_files f ON f.track_id = t.id
                              WHERE t.album_id = a.id)
                 AND EXISTS (SELECT 1 FROM tracks t
                              WHERE t.album_id = a.id AND t.edition_extra IS NOT ?1
                                AND NOT EXISTS (SELECT 1 FROM track_files f
                                                 WHERE f.track_id = t.id))
               ORDER BY a.id"#,
            optional,
        )
        .fetch_all(self.pool.read())
        .await?)
    }

    /// When the automatic search last searched album `id`; `None` when it
    /// never did or no album has `id`.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn last_search_at(&self, id: i64) -> Result<Option<Timestamp>, StorageError> {
        let searched_at = sqlx::query_scalar!(
            r#"SELECT last_search_at AS "last_search_at?: i64" FROM albums WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?
        .flatten();
        unix_to_datetime_opt(searched_at, "albums.last_search_at")
    }

    /// Stamp album `id`'s `last_search_at` at `searched_at`.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn mark_searched(&self, id: i64, searched_at: Timestamp) -> Result<(), StorageError> {
        let at = datetime_to_unix(searched_at);
        sqlx::query!(
            "UPDATE albums SET last_search_at = ?2 WHERE id = ?1",
            id,
            at,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// How many of album `id`'s own searches found nothing since an album grab
    /// last gave one of its tracks a file; `None` when no album has `id`.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored count out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn empty_search_cycles(&self, id: i64) -> Result<Option<u32>, StorageError> {
        sqlx::query_scalar!(
            r#"SELECT empty_search_cycles AS "cycles!: i64" FROM albums WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?
        .map(|cycles| i64_to_u32(cycles, "albums.empty_search_cycles"))
        .transpose()
    }

    /// Weigh one more loop search of album `id` on its empty-search count, as
    /// `cycle` says.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn note_search_cycle(&self, id: i64, cycle: SearchCycle) -> Result<(), StorageError> {
        search_outcome::note_search_cycle(self.pool, CycleItems::Albums, &[id], cycle).await
    }

    pub async fn count_empty_search_cycle(&self, id: i64) -> Result<(), StorageError> {
        sqlx::query!(
            "UPDATE albums SET empty_search_cycles = empty_search_cycles + 1 WHERE id = ?1",
            id,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    pub async fn reset_empty_search_cycles(&self, id: i64) -> Result<(), StorageError> {
        sqlx::query!(
            "UPDATE albums SET empty_search_cycles = 0
              WHERE id = ?1 AND empty_search_cycles <> 0",
            id,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Delete album `id` with its tracks, files and history, in one transaction
    /// that retires its open grabs as failed and clears the album from every
    /// grab, blocklist and refusal row naming it.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn delete(&self, id: i64) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let retired = remove_with(&mut tx, id).await?;
        tx.commit().await?;
        retired.log_left_on_client();
        Ok(())
    }

    /// Delete album `id` as the operator does: everything an album delete
    /// removes goes, and its release group, with every group merged into it, is
    /// recorded as removed by the operator, in one transaction.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn delete_by_operator(&self, id: i64) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        sqlx::query(
            "INSERT INTO deleted_release_groups (artist_id, mb_id, by_operator)
             SELECT artist_id, mb_id, 1 FROM albums WHERE id = ?1 AND mb_id IS NOT NULL
             ON CONFLICT (artist_id, mb_id) DO UPDATE SET by_operator = 1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE deleted_release_groups SET by_operator = 1 WHERE merged_into = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let retired = remove_with(&mut tx, id).await?;
        tx.commit().await?;
        retired.log_left_on_client();
        Ok(())
    }

    /// The release groups of `artist_id`'s deleted albums.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn deleted_release_groups(&self, artist_id: i64) -> Result<Vec<MbId>, StorageError> {
        sqlx::query_scalar!(
            "SELECT mb_id FROM deleted_release_groups WHERE artist_id = ?1 ORDER BY mb_id",
            artist_id,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(str_to_mb)
        .collect()
    }

    /// Mark each album of `artist_id` with a release group as left out of the
    /// artist's discography when `listed` lacks its group, and as listed
    /// otherwise; returns how many albums changed.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the groups cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn note_discography(
        &self,
        artist_id: i64,
        listed: &[MbId],
    ) -> Result<u64, StorageError> {
        let listed = serde_json::to_string(&listed.iter().map(MbId::as_str).collect::<Vec<_>>())?;
        let noted = sqlx::query!(
            "UPDATE albums
                SET left_out_of_discography = (mb_id NOT IN (SELECT value FROM json_each(?2)))
              WHERE artist_id = ?1
                AND mb_id IS NOT NULL
                AND left_out_of_discography
                    <> (mb_id NOT IN (SELECT value FROM json_each(?2)))",
            artist_id,
            listed,
        )
        .execute(self.pool.write())
        .await?;
        Ok(noted.rows_affected())
    }

    /// Whether the album of release group `release_group` under artist `artist`
    /// was removed from the library by the operator and is not stored again:
    /// the artist deleted, or the release group's album deleted under any artist.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn is_removed(
        &self,
        artist: &MbId,
        release_group: &MbId,
    ) -> Result<bool, StorageError> {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (
                        SELECT 1 FROM deleted_artists
                         WHERE mb_id = ?1
                           AND NOT EXISTS (SELECT 1 FROM artists WHERE mb_id = ?1))
                 OR EXISTS (
                        SELECT 1 FROM deleted_release_groups AS deleted
                         WHERE deleted.mb_id = ?2
                           AND deleted.by_operator = 1 AND deleted.merged_into IS NULL
                           AND NOT EXISTS (SELECT 1 FROM albums WHERE mb_id = ?2))",
        )
        .bind(artist.as_str())
        .bind(release_group.as_str())
        .fetch_one(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// The album holding release group `mb_id`: the one stored under it, else
    /// the album a merge kept in place of the album that held it.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the id cannot be encoded,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn holding(&self, mb_id: &MbId) -> Result<Option<Album>, StorageError> {
        match self.holding_each(&[mb_id]).await?.remove(mb_id) {
            Some(holding) => self.by_id(holding.id).await,
            None => Ok(None),
        }
    }

    /// The album holding each release group in `mb_ids`: the one stored under
    /// it, else the album a merge kept in place of the album that held it. A
    /// release group the library lacks has no entry.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn holding_each(
        &self,
        mb_ids: &[&MbId],
    ) -> Result<HashMap<MbId, HoldingAlbum>, StorageError> {
        sqlx::query_as::<_, (String, i64, i64, bool)>(
            "SELECT asked.value, albums.id, albums.artist_id, albums.monitored
               FROM json_each(?1) AS asked
               JOIN albums ON albums.id = COALESCE(
                    (SELECT id FROM albums WHERE mb_id = asked.value),
                    (SELECT merged_into FROM deleted_release_groups
                      WHERE mb_id = asked.value AND merged_into IS NOT NULL
                      ORDER BY artist_id LIMIT 1))",
        )
        .bind(mb_id_list(mb_ids)?)
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|(mb_id, id, artist_id, monitored)| {
            let holding = HoldingAlbum {
                id,
                artist_id,
                monitored,
            };
            str_to_mb(mb_id).map(|mb_id| (mb_id, holding))
        })
        .collect()
    }

    /// The pairs of `artist_id`'s albums that are one work: each lists at least
    /// one track, every track carries a recording, and the two carry the same
    /// recordings one to one; in id order.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn one_work_pairs(&self, artist_id: i64) -> Result<Vec<OneWorkPair>, StorageError> {
        let pairs = sqlx::query!(
            r#"WITH works AS (
                   SELECT t.album_id AS album_id,
                          group_concat(t.mb_id, ' ' ORDER BY t.mb_id) AS recordings
                     FROM tracks t JOIN albums a ON a.id = t.album_id
                    WHERE a.artist_id = ?1
                    GROUP BY t.album_id
                   HAVING count(t.mb_id) = count(*)
               )
               SELECT one.album_id AS "lower!: i64", other.album_id AS "higher!: i64"
                 FROM works one
                 JOIN works other
                   ON other.recordings = one.recordings AND one.album_id < other.album_id
                ORDER BY one.album_id, other.album_id"#,
            artist_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(pairs
            .into_iter()
            .map(|pair| OneWorkPair {
                lower: pair.lower,
                higher: pair.higher,
            })
            .collect())
    }

    /// Carry out `merge` in one transaction: retire the removed album's open
    /// grabs, record its release group as merged into the album kept, monitor
    /// the album kept when the removed one was, delete the removed one. `false`,
    /// writing nothing, while the removed album holds a file or when the two are
    /// not albums of one artist.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn merge_into(&self, merge: AlbumMerge) -> Result<bool, StorageError> {
        debug_assert_ne!(
            merge.removed, merge.kept,
            "precondition: an album is never merged into itself"
        );
        let mut tx = self.pool.begin_immediate().await?;
        let state = sqlx::query!(
            r#"SELECT removed.monitored AS "monitored!: bool",
                      EXISTS (SELECT 1 FROM track_files f JOIN tracks t ON t.id = f.track_id
                               WHERE t.album_id = removed.id) AS "holds_files!: bool"
                 FROM albums removed
                 JOIN albums kept
                   ON kept.id = ?2 AND kept.artist_id = removed.artist_id
                WHERE removed.id = ?1"#,
            merge.removed,
            merge.kept,
        )
        .fetch_optional(&mut *tx)
        .await?;
        let retired = match state.filter(|state| !state.holds_files) {
            Some(state) => {
                if state.monitored {
                    set_monitored_with(&mut *tx, merge.kept, true).await?;
                }
                sqlx::query!(
                    "INSERT INTO deleted_release_groups (artist_id, mb_id, merged_into) \
                     SELECT artist_id, mb_id, ?2 FROM albums WHERE id = ?1 AND mb_id IS NOT NULL \
                     ON CONFLICT (artist_id, mb_id) \
                     DO UPDATE SET merged_into = excluded.merged_into",
                    merge.removed,
                    merge.kept,
                )
                .execute(&mut *tx)
                .await?;
                Some(remove_with(&mut tx, merge.removed).await?)
            }
            None => None,
        };
        tx.commit().await?;
        let merged = retired.is_some();
        if let Some(retired) = retired {
            retired.log_left_on_client();
        }
        Ok(merged)
    }

    /// The title and artist name of the albums among `ids`, by id; an absent id
    /// is left out.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn titles_for(&self, ids: &[i64]) -> Result<HashMap<i64, AlbumTitle>, StorageError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut builder = QueryBuilder::new(
            "SELECT al.id, al.title, ar.name FROM albums al \
             JOIN artists ar ON ar.id = al.artist_id WHERE al.id IN (",
        );
        let mut separated = builder.separated(", ");
        for id in ids {
            separated.push_bind(*id);
        }
        builder.push(")");
        let rows = builder
            .build_query_as::<(i64, String, String)>()
            .fetch_all(self.pool.read())
            .await?;
        Ok(rows
            .into_iter()
            .map(|(id, title, artist)| (id, AlbumTitle { title, artist }))
            .collect())
    }

    /// The Cover Art Archive URLs for `ids`, keyed by album id, skipping albums
    /// with no derived cover. An empty `ids` slice returns an empty map
    /// without touching the database.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn covers_for(&self, ids: &[i64]) -> Result<HashMap<i64, String>, StorageError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut builder = QueryBuilder::new(
            "SELECT id, cover_art_url FROM albums WHERE cover_art_url IS NOT NULL AND id IN (",
        );
        let mut separated = builder.separated(", ");
        for id in ids {
            separated.push_bind(*id);
        }
        builder.push(")");
        let rows = builder
            .build_query_as::<(i64, String)>()
            .fetch_all(self.pool.read())
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// Set (or clear) an album's derived Cover Art Archive URL.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn set_cover_art_url(&self, id: i64, url: Option<&str>) -> Result<(), StorageError> {
        sqlx::query!(
            "UPDATE albums SET cover_art_url = ?2 WHERE id = ?1",
            id,
            url
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    fn decode_row(row: AlbumRow) -> Result<Album, StorageError> {
        let release_type = ReleaseType::parse(&row.release_type).ok_or_else(|| {
            StorageError::MalformedData(format!(
                "unknown album release_type {:?}",
                row.release_type
            ))
        })?;
        Ok(Album {
            id: row.id,
            artist_id: row.artist_id,
            mb_id: str_to_mb_opt(row.mb_id)?,
            title: row.title,
            release_type,
            released_at: unix_to_datetime_opt(row.released_at, "released_at")?,
            monitored: row.monitored,
            cover_art_url: row.cover_art_url,
        })
    }
}

// Whose tracks are counted, by a JSON list of ids. Narrowing the tracks before
// they are grouped keeps a few albums' facets from costing the whole library's.
enum FacetScope<'ids> {
    Library,
    Albums(&'ids str),
    Artists(&'ids str),
}

// The ids of the artist's studio albums to get. Which tracks an album wants stays the facets' rule.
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
    let optional = EditionExtra::Optional.as_str();
    // `COUNT(DISTINCT …)` over both legs: a plain `COUNT` would count a track once per file.
    builder.push(
        "(SELECT album_id, \
              CASE WHEN standard = 0 THEN every ELSE standard END AS total, \
              CASE WHEN standard = 0 THEN every_held ELSE standard_held END AS have, \
              standard - standard_held AS missing \
          FROM (SELECT t.album_id AS album_id, \
                    COUNT(DISTINCT t.id) AS every, \
                    COUNT(DISTINCT tf.track_id) AS every_held, \
                    COUNT(DISTINCT CASE WHEN t.edition_extra IS NOT ",
    );
    builder.push_bind(optional);
    builder.push(
        " THEN t.id END) AS standard, \
                    COUNT(DISTINCT CASE WHEN t.edition_extra IS NOT ",
    );
    builder.push_bind(optional);
    builder.push(
        " THEN tf.track_id END) AS standard_held \
                FROM tracks t LEFT JOIN track_files tf ON tf.track_id = t.id",
    );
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

/// `mb_ids` as the JSON list a query's `json_each` reads.
///
/// # Errors
/// [`StorageError::Json`] if the ids cannot be encoded.
pub(super) fn mb_id_list(mb_ids: &[&MbId]) -> Result<String, StorageError> {
    let ids: Vec<&str> = mb_ids.iter().map(|mb_id| mb_id.as_str()).collect();
    serde_json::to_string(&ids).map_err(StorageError::from)
}

/// Set album `id`'s monitored flag through `executor`; returns whether it
/// changed.
///
/// # Errors
/// [`StorageError::Query`] on a query failure.
pub(super) async fn set_monitored_with<'executor, E>(
    executor: E,
    id: i64,
    monitored: bool,
) -> Result<bool, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let result = sqlx::query!(
        "UPDATE albums SET monitored = ?2 WHERE id = ?1 AND monitored <> ?2",
        id,
        monitored,
    )
    .execute(executor)
    .await?;
    Ok(result.rows_affected() == 1)
}

async fn remove_with(
    conn: &mut SqliteConnection,
    id: i64,
) -> Result<RetiredOpenGrabs, StorageError> {
    let deleted = DeletedTitle::One(GrabTarget {
        kind: GrabTargetKind::Album,
        id,
    });
    let retired = title_delete::retire_open(&mut *conn, deleted).await?;
    sqlx::query!("DELETE FROM albums WHERE id = ?1", id)
        .execute(&mut *conn)
        .await?;
    Ok(retired)
}
