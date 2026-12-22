//! Artist persistence — the music library records cider tracks.
//!
//! The repo maps the domain [`Artist`] (validated [`cider_core::MbId`] newtype,
//! `Timestamp` timestamps) to/from SQLite-native scalar columns (`i64`
//! keys, `i64` Unix-second timestamps, `TEXT` mb_id). A row that cannot be
//! decoded back into its validated domain type yields
//! [`StorageError::MalformedData`].

use cider_core::{Artist, MbId};
use jiff::Timestamp;
use sqlx::SqliteConnection;

use super::convert::{
    datetime_to_unix, str_to_mb, str_to_mb_opt, unix_to_datetime, unix_to_datetime_opt, write_error,
};
use super::title_delete::{self, DeletedTitle, RetiredOpenGrabs};
use crate::error::StorageError;
use crate::pool::Pool;

/// Input to [`ArtistRepo::create`]. Carries everything but the surrogate key,
/// which the database assigns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewArtist {
    /// MusicBrainz identifier, when linked — unique across the library.
    pub mb_id: Option<MbId>,
    /// Display name.
    pub name: String,
    /// Name used for sorting.
    pub sort_name: String,
    /// ISO 3166-1 alpha-2 country code, when the metadata provider knows one.
    pub country: Option<String>,
    /// Genres the metadata provider tags the artist with, provider order.
    pub genres: Vec<String>,
    /// Metadata profile deciding which release types are tracked.
    pub metadata_profile_id: i64,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Root folder the artist's files live under.
    pub root_folder_id: i64,
    /// Absolute path of the artist's library folder, when laid down.
    pub path: Option<String>,
    /// When the artist was added to the library.
    pub added_at: Timestamp,
}

/// Partial update for [`ArtistRepo::update`] (PATCH semantics).
///
/// A `None` field leaves the artist unchanged; a `Some` replaces it. Identity
/// fields (`mb_id`, `added_at`) and the file-derived state are not editable
/// here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtistUpdate {
    /// Monitor the albums the artist's metadata profile allows and its
    /// discography lists (`true`) or unmonitor every album (`false`), or `None`
    /// to leave them.
    pub monitored: Option<bool>,
    /// New metadata profile, or `None` to leave unchanged.
    pub metadata_profile_id: Option<i64>,
    /// New quality profile, or `None` to leave unchanged.
    pub quality_profile_id: Option<i64>,
    /// New root folder, or `None` to leave unchanged.
    pub root_folder_id: Option<i64>,
    /// New library path, or `None` to leave unchanged.
    pub path: Option<String>,
}

/// The result of a keyless image/bio enrichment pass.
///
/// An all-`None` value is the
/// genuine ABSENCE outcome (the write still stamps `metadata_checked_at`, so the
/// artist is not retried forever); a `Some` field is a resolved datum.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtistEnrichment {
    /// A Wikimedia Commons image URL, when resolved.
    pub image_url: Option<String>,
    /// The artist's biography, when resolved.
    pub bio: Option<String>,
    /// The biography's attribution URL, when resolved.
    pub bio_source_url: Option<String>,
}

/// What [`ArtistRepo::update`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtistWrite {
    /// The update was written; the stored artist.
    Applied(Box<Artist>),
    /// Nothing was written: monitoring was asked for an artist holding albums
    /// none of which both its metadata profile, named here, allows and its
    /// discography lists.
    ProfileAllowsNone(String),
}

/// An artist whose discography re-check is due: what the re-check reads of
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueDiscography {
    pub id: i64,
    /// The artist's MusicBrainz id.
    pub mb_id: MbId,
    pub metadata_profile_id: i64,
    pub added_at: Timestamp,
}

struct ArtistRow {
    id: i64,
    mb_id: Option<String>,
    name: String,
    sort_name: String,
    country: Option<String>,
    genres: String,
    monitored: bool,
    metadata_profile_id: i64,
    quality_profile_id: i64,
    root_folder_id: i64,
    path: Option<String>,
    added_at: i64,
    last_search_at: Option<i64>,
    image_url: Option<String>,
    bio: Option<String>,
    bio_source_url: Option<String>,
}

// `ArtistRow`'s typed column list, spliced into its queries by `with_sql!`; it
// goes back onto the macro's input, so its monitored rule is spliced in turn.
macro_rules! artist_row {
    (@splice [$($callee:ident)::+] [$($done:tt)*] $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)*] r#"id AS "id!: i64",
                   mb_id AS "mb_id?: String",
                   name,
                   sort_name,
                   country AS "country?: String",
                   genres,
                   "# + ARTIST_MONITORED + r#" AS "monitored!: bool",
                   metadata_profile_id AS "metadata_profile_id!: i64",
                   quality_profile_id AS "quality_profile_id!: i64",
                   root_folder_id AS "root_folder_id!: i64",
                   path AS "path?: String",
                   added_at AS "added_at!: i64",
                   last_search_at AS "last_search_at?: i64",
                   image_url AS "image_url?: String",
                   bio AS "bio?: String",
                   bio_source_url AS "bio_source_url?: String""#
            $($rest)*)
    };
}

/// Persistence for the `artists` table.
pub struct ArtistRepo<'a> {
    pool: &'a Pool,
}

impl<'a> ArtistRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert an artist and return the stored row.
    ///
    /// # Errors
    /// [`StorageError::Json`] if `genres` cannot be serialised,
    /// [`StorageError::AlreadyExists`] if the `mb_id` is already tracked (the
    /// UNIQUE constraint), [`StorageError::MalformedData`] if a read-back row is
    /// inconsistent, or [`StorageError::Query`] on any other query failure (an
    /// unknown `metadata_profile_id` / `quality_profile_id` / `root_folder_id`
    /// violates the FK).
    pub async fn create(&self, artist: &NewArtist) -> Result<Artist, StorageError> {
        let mb_id = artist.mb_id.as_ref().map(|id| id.as_str().to_owned());
        let genres = serde_json::to_string(&artist.genres)?;
        let added_at = datetime_to_unix(artist.added_at);
        let row = super::with_sql!(sqlx::query_as {
            ArtistRow,
            r#"INSERT INTO artists
                   (mb_id, name, sort_name, metadata_profile_id,
                    quality_profile_id, root_folder_id, path, added_at, country,
                    genres)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
               RETURNING
                   "# + artist_row!(),
            mb_id,
            artist.name,
            artist.sort_name,
            artist.metadata_profile_id,
            artist.quality_profile_id,
            artist.root_folder_id,
            artist.path,
            added_at,
            artist.country,
            genres,
        })
        .fetch_one(self.pool.write())
        .await
        .map_err(|err| write_error(err, &format!("artist {}", artist.name)))?;
        Self::decode_row(row)
    }

    /// Fetch an artist by surrogate id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<Artist>, StorageError> {
        let row = super::with_sql!(sqlx::query_as {
            ArtistRow,
            r#"SELECT
                   "# + artist_row!() + r#"
               FROM artists WHERE id = ?1"#,
            id,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// Fetch an artist by its MusicBrainz id, or `None` if absent. Backs the
    /// add-by-mbid dedupe and the import pipeline's id-first match.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_mb_id(&self, mb_id: &MbId) -> Result<Option<Artist>, StorageError> {
        let mb = mb_id.as_str();
        let row = super::with_sql!(sqlx::query_as {
            ArtistRow,
            r#"SELECT
                   "# + artist_row!() + r#"
               FROM artists WHERE mb_id = ?1"#,
            mb,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// The artists among `ids`, name then id; an absent id is left out.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_ids(&self, ids: &[i64]) -> Result<Vec<Artist>, StorageError> {
        let ids = serde_json::to_string(ids)?;
        let rows = super::with_sql!(sqlx::query_as {
            ArtistRow,
            r#"SELECT
                   "# + artist_row!() + r#"
               FROM artists
               WHERE id IN (SELECT value FROM json_each(?1))
               ORDER BY sort_name, id"#,
            ids,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The number of artists in the library.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn count(&self) -> Result<u64, StorageError> {
        sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!: u32" FROM artists"#)
            .fetch_one(self.pool.read())
            .await
            .map(u64::from)
            .map_err(StorageError::from)
    }

    /// List every artist, name then id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list(&self) -> Result<Vec<Artist>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            ArtistRow,
            r#"SELECT
                   "# + artist_row!() + r#"
               FROM artists ORDER BY sort_name, id"#,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// List every monitored artist (one with at least one monitored album),
    /// least-recently-searched first (NULL `last_search_at` — never searched —
    /// sorts first; `id` breaks ties).
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list_monitored(&self) -> Result<Vec<Artist>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            ArtistRow,
            r#"SELECT
                   "# + artist_row!() + r#"
               FROM artists
               WHERE "# + ARTIST_MONITORED + r#"
               ORDER BY last_search_at IS NOT NULL, last_search_at, id"#,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// Apply a partial update in one transaction, the profile before the
    /// albums' monitoring, which reads it. `None` if no row has `id`.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure (an unknown profile / root
    /// folder violates the FK).
    pub async fn update(
        &self,
        id: i64,
        update: &ArtistUpdate,
    ) -> Result<Option<ArtistWrite>, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let found = sqlx::query_scalar!(
            r#"UPDATE artists
                   SET metadata_profile_id = COALESCE(?2, metadata_profile_id),
                       quality_profile_id = COALESCE(?3, quality_profile_id),
                       root_folder_id = COALESCE(?4, root_folder_id),
                       path = COALESCE(?5, path)
                 WHERE id = ?1
               RETURNING id AS "id!: i64""#,
            id,
            update.metadata_profile_id,
            update.quality_profile_id,
            update.root_folder_id,
            update.path,
        )
        .fetch_optional(&mut *tx)
        .await?;
        if found.is_none() {
            return Ok(None);
        }
        if let Some(monitored) = update.monitored
            && let Some(profile) = monitor_albums(&mut tx, id, monitored).await?
        {
            return Ok(Some(ArtistWrite::ProfileAllowsNone(profile)));
        }
        tx.commit().await?;
        Ok(self
            .by_id(id)
            .await?
            .map(|artist| ArtistWrite::Applied(Box::new(artist))))
    }

    /// Stamp an artist's `last_search_at` with `searched_at`. A no-op when no
    /// row has `id`.
    /// The stamp is the music search loop's per-artist re-search floor, so only
    /// a search writes it — a stamp from any other walk would push the artist's
    /// next search back.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn mark_searched(&self, id: i64, searched_at: Timestamp) -> Result<(), StorageError> {
        let at = datetime_to_unix(searched_at);
        sqlx::query!(
            "UPDATE artists SET last_search_at = ?2 WHERE id = ?1",
            id,
            at
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Up to `limit` artists with a MusicBrainz id whose discography was last
    /// checked before `checked_before`, or never, the longest unchecked first.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn discography_due(
        &self,
        checked_before: Timestamp,
        limit: u32,
    ) -> Result<Vec<DueDiscography>, StorageError> {
        let before = datetime_to_unix(checked_before);
        let rows = sqlx::query!(
            r#"SELECT
                   id AS "id!: i64",
                   mb_id AS "mb_id!: String",
                   metadata_profile_id AS "metadata_profile_id!: i64",
                   added_at AS "added_at!: i64"
               FROM artists
               WHERE mb_id IS NOT NULL
                 AND (discography_checked_at IS NULL OR discography_checked_at < ?1)
               ORDER BY discography_checked_at IS NOT NULL, discography_checked_at, id
               LIMIT ?2"#,
            before,
            limit,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(DueDiscography {
                    id: row.id,
                    mb_id: str_to_mb(row.mb_id)?,
                    metadata_profile_id: row.metadata_profile_id,
                    added_at: unix_to_datetime(row.added_at, "added_at")?,
                })
            })
            .collect()
    }

    /// Record that artist `id`'s discography was checked at `checked_at`. A
    /// no-op when no row has `id`.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn mark_discography_checked(
        &self,
        id: i64,
        checked_at: Timestamp,
    ) -> Result<(), StorageError> {
        let at = datetime_to_unix(checked_at);
        sqlx::query!(
            "UPDATE artists SET discography_checked_at = ?2 WHERE id = ?1",
            id,
            at
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Persist a keyless image/bio enrichment result and stamp
    /// `metadata_checked_at` with `checked_at`. Writing the stamp — even for an
    /// all-`None` [`ArtistEnrichment`] (the ABSENCE outcome) — clears the artist
    /// from [`Self::list_needing_enrichment`], so a genuine absence is not
    /// retried forever. A transport error, by contrast, is never persisted: the
    /// caller leaves the artist unstamped so a later cycle retries it.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn record_enrichment(
        &self,
        id: i64,
        enrichment: &ArtistEnrichment,
        checked_at: Timestamp,
    ) -> Result<(), StorageError> {
        let at = datetime_to_unix(checked_at);
        sqlx::query!(
            r#"UPDATE artists
                   SET image_url = ?2, bio = ?3, bio_source_url = ?4,
                       metadata_checked_at = ?5
                 WHERE id = ?1"#,
            id,
            enrichment.image_url,
            enrichment.bio,
            enrichment.bio_source_url,
            at,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// List the artists still needing an enrichment check — those whose
    /// `metadata_checked_at` is NULL (never checked). Backs the refresh loop's
    /// fill-if-null enrichment pass; a stamped artist (success or absence) never
    /// reappears.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list_needing_enrichment(&self) -> Result<Vec<Artist>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            ArtistRow,
            r#"SELECT
                   "# + artist_row!() + r#"
               FROM artists
               WHERE metadata_checked_at IS NULL
               ORDER BY sort_name, id"#,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// Delete an artist by id. Its albums / tracks / files / history cascade
    /// away (their FKs are `ON DELETE CASCADE`). In the same transaction, and
    /// before the albums go, each open grab of any of its albums is retired as
    /// failed with the reason "its library title was deleted", and the delete
    /// clears those albums from every grab, blocklist and refusal row naming
    /// one. A retired grab's download stays on its client and is logged at WARN
    /// once the delete commits.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn delete(&self, id: i64) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let retired = delete_with(&mut tx, id).await?;
        tx.commit().await?;
        retired.log_left_on_client();
        Ok(())
    }

    /// Delete artist `id` as the operator does: everything an artist delete
    /// removes goes, and the artist's MusicBrainz id is recorded as removed
    /// from the library, in one transaction.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn delete_by_operator(&self, id: i64) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        sqlx::query(
            "INSERT INTO deleted_artists (mb_id)
             SELECT mb_id FROM artists WHERE id = ?1 AND mb_id IS NOT NULL
             ON CONFLICT (mb_id) DO NOTHING",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        let retired = delete_with(&mut tx, id).await?;
        tx.commit().await?;
        retired.log_left_on_client();
        Ok(())
    }

    fn decode_row(row: ArtistRow) -> Result<Artist, StorageError> {
        Ok(Artist {
            id: row.id,
            mb_id: str_to_mb_opt(row.mb_id)?,
            name: row.name,
            sort_name: row.sort_name,
            country: row.country,
            genres: serde_json::from_str(&row.genres)?,
            monitored: row.monitored,
            metadata_profile_id: row.metadata_profile_id,
            quality_profile_id: row.quality_profile_id,
            root_folder_id: row.root_folder_id,
            path: row.path,
            added_at: unix_to_datetime(row.added_at, "added_at")?,
            last_search_at: unix_to_datetime_opt(row.last_search_at, "last_search_at")?,
            image_url: row.image_url,
            bio: row.bio,
            bio_source_url: row.bio_source_url,
        })
    }
}

async fn monitor_albums(
    conn: &mut SqliteConnection,
    id: i64,
    monitored: bool,
) -> Result<Option<String>, StorageError> {
    if !monitored {
        sqlx::query!("UPDATE albums SET monitored = 0 WHERE artist_id = ?1", id)
            .execute(&mut *conn)
            .await?;
        return Ok(None);
    }
    let monitoring = sqlx::query!(
        r#"UPDATE albums SET monitored = 1
            WHERE artist_id = ?1
              AND left_out_of_discography = 0
              AND release_type IN (
                  SELECT allowed.value
                    FROM artists
                    JOIN metadata_profiles AS profile ON profile.id = artists.metadata_profile_id,
                         json_each(profile.allowed_release_types) AS allowed
                   WHERE artists.id = ?1
              )"#,
        id,
    )
    .execute(&mut *conn)
    .await?;
    if 0 < monitoring.rows_affected() {
        return Ok(None);
    }
    let refusal = sqlx::query_scalar!(
        r#"SELECT profile.name AS "name!: String"
             FROM artists
             JOIN metadata_profiles AS profile ON profile.id = artists.metadata_profile_id
            WHERE artists.id = ?1
              AND EXISTS(SELECT 1 FROM albums WHERE albums.artist_id = artists.id)"#,
        id,
    )
    .fetch_optional(&mut *conn)
    .await?;
    Ok(refusal)
}

async fn delete_with(
    conn: &mut SqliteConnection,
    id: i64,
) -> Result<RetiredOpenGrabs, StorageError> {
    let retired = title_delete::retire_open(&mut *conn, DeletedTitle::ArtistAlbums(id)).await?;
    sqlx::query!("DELETE FROM artists WHERE id = ?1", id)
        .execute(&mut *conn)
        .await?;
    Ok(retired)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;

    use cider_core::{
        Artist, MbId, MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseType,
    };

    use crate::pool::contention::run_against_a_held_write_lock;
    use crate::repo::album::NewAlbum;
    use crate::repo::quality_profile::NewQualityProfile;
    use crate::repo::root_folder::NewRootFolder;
    use crate::storage::Storage;
    use crate::test_util::{TestStorage, at, storage};

    use super::{ArtistUpdate, ArtistWrite, NewArtist};

    async fn seed_artist_with_an_unmonitored_album(storage: &Storage) -> i64 {
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/music".to_owned(),
                media_type: MediaType::Music,
                created_at: at(1),
            })
            .await
            .expect("root folder");
        let quality = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: "Lossless".to_owned(),
                    media_type: MediaType::Music,
                    allowed: BTreeSet::from([QualityTier::Flac]),
                    preferred_order: vec![QualityTier::Flac],
                    upgrade_allowed: true,
                    cutoff: QualityTier::Flac,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("quality profile");
        let metadata = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")
            .first()
            .expect("a seeded metadata profile")
            .id;
        let artist = storage
            .artists()
            .create(&NewArtist {
                mb_id: None,
                name: "Radiohead".to_owned(),
                sort_name: "Radiohead".to_owned(),
                country: None,
                genres: Vec::new(),
                metadata_profile_id: metadata,
                quality_profile_id: quality.id,
                root_folder_id: root.id,
                path: None,
                added_at: at(2),
            })
            .await
            .expect("artist");
        storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: None,
                title: "OK Computer".to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: false,
            })
            .await
            .expect("album");
        artist.id
    }

    #[tokio::test]
    async fn monitoring_an_artist_waits_out_a_concurrent_writer() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let artist_id = seed_artist_with_an_unmonitored_album(&storage).await;
        let monitoring = ArtistUpdate {
            monitored: Some(true),
            ..ArtistUpdate::default()
        };

        let on = run_against_a_held_write_lock(
            storage.pool(),
            storage.artists().update(artist_id, &monitoring),
        )
        .await
        .expect("some");
        assert!(
            matches!(on, ArtistWrite::Applied(artist) if artist.monitored),
            "the artist is monitored once the other writer commits"
        );
        let albums = storage.albums().by_artist(artist_id).await.expect("albums");
        assert!(
            !albums.is_empty() && albums.iter().all(|a| a.monitored),
            "the album fan-out lands once the other writer commits"
        );
    }

    fn monitored_flags(artists: Vec<Artist>) -> Vec<(i64, bool)> {
        artists
            .into_iter()
            .map(|artist| (artist.id, artist.monitored))
            .collect()
    }

    async fn artist_with_one_album(
        storage: &Storage,
        like: &Artist,
        mb: &str,
        name: &str,
        monitored: bool,
    ) -> Artist {
        let artist = storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(MbId::try_from(mb).expect("valid mbid")),
                name: name.to_owned(),
                sort_name: name.to_owned(),
                country: None,
                genres: Vec::new(),
                metadata_profile_id: like.metadata_profile_id,
                quality_profile_id: like.quality_profile_id,
                root_folder_id: like.root_folder_id,
                path: None,
                added_at: at(3),
            })
            .await
            .expect("artist");
        storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: None,
                title: format!("{name} LP"),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored,
            })
            .await
            .expect("album");
        artist
    }

    #[tokio::test]
    async fn every_artist_read_derives_monitored_from_its_albums() {
        const PORTISHEAD: &str = "8f6bd1e4-fbe1-4f50-aa9b-94c450ec0f11";
        const MASSIVE_ATTACK: &str = "10adbe5e-a2c0-4bf3-8249-2b4cbf6e6ca8";
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.artists();
        let radiohead = seed_artist_with_an_unmonitored_album(&storage).await;
        let like = repo.by_id(radiohead).await.expect("by_id").expect("some");
        let portishead =
            artist_with_one_album(&storage, &like, PORTISHEAD, "Portishead", true).await;
        let massive =
            artist_with_one_album(&storage, &like, MASSIVE_ATTACK, "Massive Attack", false).await;
        let one = |artist: Option<Artist>| artist.map(|artist| artist.monitored);
        let mb = |raw: &str| MbId::try_from(raw).expect("valid mbid");

        let reads = (
            (portishead.monitored, massive.monitored),
            (
                one(repo.by_id(radiohead).await.expect("by_id")),
                one(repo.by_id(portishead.id).await.expect("by_id")),
            ),
            (
                one(repo.by_mb_id(&mb(PORTISHEAD)).await.expect("by_mb_id")),
                one(repo.by_mb_id(&mb(MASSIVE_ATTACK)).await.expect("by_mb_id")),
            ),
            monitored_flags(repo.list().await.expect("list")),
            monitored_flags(repo.list_monitored().await.expect("list_monitored")),
            monitored_flags(
                repo.list_needing_enrichment()
                    .await
                    .expect("list_needing_enrichment"),
            ),
        );

        let by_sort_name = vec![
            (massive.id, false),
            (portishead.id, true),
            (radiohead, false),
        ];
        assert_eq!(
            (
                (false, false),
                (Some(false), Some(true)),
                (Some(true), Some(false)),
                by_sort_name.clone(),
                vec![(portishead.id, true)],
                by_sort_name,
            ),
            reads,
            "an artist with a monitored album reads monitored, and one without reads \
             unmonitored, through every artist read; an artist added before its albums \
             reads unmonitored",
        );
    }
}
