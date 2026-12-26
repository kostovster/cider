//! Track persistence — the tracks of an album cider tracks.
//!
//! A track is one position on its album's release: its identity is the
//! `(album_id, disc_number, track_number)` slot, which is UNIQUE, so a second
//! track at the same slot is rejected. The MusicBrainz recording id is a plain
//! attribute — albums that share a recording each hold their own track for it.
//! A `tracks` row's `album_id` is `ON DELETE CASCADE`, so an album's tracks are
//! removed with the album.

use std::collections::{HashMap, HashSet};

use cider_core::{AlbumEdition, EditionExtra, MbId, Track, VARIOUS_ARTISTS_MBID};
use jiff::Timestamp;
use sqlx::SqliteConnection;

use super::blocklist;
use super::convert::{
    datetime_to_unix, i64_to_u16, str_to_mb, str_to_mb_opt, u16_to_i64, unix_to_datetime,
    write_error,
};
use super::grab_track;
use super::track_file::{PathsUnder, TrackFileRepo};
use crate::error::StorageError;
use crate::pool::Pool;

/// Input to [`TrackRepo::create`]. Carries everything but the surrogate key,
/// which the database assigns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTrack {
    /// Owning album.
    pub album_id: i64,
    /// MusicBrainz recording identifier, when linked. Not unique: every album
    /// carrying a recording holds its own track for it, and one release can
    /// carry a recording twice.
    pub mb_id: Option<MbId>,
    /// Disc number within the album.
    pub disc_number: u16,
    /// Track number within its disc.
    pub track_number: u16,
    /// Track title.
    pub title: String,
    /// Track length in milliseconds, when known.
    pub duration_ms: Option<i64>,
}

/// Partial update for [`TrackRepo::update`] (PATCH semantics).
///
/// A `None` field leaves the column unchanged; a `Some` replaces it.
/// `duration_ms` is doubly optional: the outer `None` leaves the column
/// unchanged, `Some(None)` clears it to NULL, and `Some(Some(ms))` sets it.
/// Identity fields (`album_id`, `mb_id`, disc / track number) are not editable
/// here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackUpdate {
    /// New title, or `None` to leave unchanged.
    pub title: Option<String>,
    /// New duration: `None` leaves unchanged, `Some(None)` clears it,
    /// `Some(Some(ms))` sets it.
    // The nesting is load-bearing PATCH semantics — the outer Option
    // distinguishes "leave unchanged" from "set", the inner one distinguishes
    // "set to NULL" from "set to a value"; a flat Option cannot express
    // clearing a nullable column.
    // allow-reason: nested Option encodes leave/clear/set PATCH semantics (above).
    #[allow(clippy::option_option)]
    pub duration_ms: Option<Option<i64>>,
}

/// A track [`TrackRepo::fill_album`] adds at a free slot, optionally taking
/// over a file another track holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTrack {
    /// The track to insert; its `album_id` is the album being filled.
    pub track: NewTrack,
    /// The artists MusicBrainz credits it to, never empty, when known.
    pub artist_credit: Option<String>,
    /// The file to move onto the new track, when one belongs to it.
    pub adopt: Option<FileAdoption>,
}

/// A file [`TrackRepo::fill_album`] moves onto a track it inserts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAdoption {
    /// The `track_files` row to move.
    pub file_id: i64,
    /// The track the file is attached to when the fill is planned.
    pub from_track_id: i64,
    /// The directory (without a trailing `/`) the file must still sit under
    /// when it is moved.
    pub folder: String,
    /// Whether the move may leave `from_track_id` without any file.
    pub source: SourceTrack,
}

/// Whether a [`FileAdoption`] may leave its source track without any file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceTrack {
    /// The source track must keep at least one other file.
    KeepsAFile,
    /// The source track may be left without files: it belongs to another album,
    /// whose file this is not.
    MayEmpty,
}

/// What one [`TrackRepo::fill_album`] wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AlbumFill {
    /// Tracks inserted. A planned slot found taken is skipped, not counted.
    pub inserted: usize,
    /// Files moved onto an inserted track.
    pub relinked: usize,
}

/// One position of an edition and whether it is optional.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditionTrack {
    /// MusicBrainz recording identifier, when listed.
    pub mb_id: Option<MbId>,
    pub disc_number: u16,
    pub track_number: u16,
    pub title: String,
    /// Length in milliseconds, when known.
    pub duration_ms: Option<i64>,
    /// The artists MusicBrainz credits it to, never empty, when known.
    pub artist_credit: Option<String>,
    /// Whether the track has no counterpart on the album's standard edition,
    /// so it is inserted [`EditionExtra::Optional`].
    pub optional: bool,
}

impl EditionTrack {
    async fn insert(&self, conn: &mut SqliteConnection, album_id: i64) -> Result<(), StorageError> {
        let mb_id = self.mb_id.as_ref().map(MbId::as_str);
        let disc_number = u16_to_i64(self.disc_number);
        let track_number = u16_to_i64(self.track_number);
        let edition_extra = self.optional.then_some(EditionExtra::Optional.as_str());
        sqlx::query!(
            "INSERT INTO tracks
                 (album_id, mb_id, disc_number, track_number, title, duration_ms, artist_credit,
                  edition_extra)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            album_id,
            mb_id,
            disc_number,
            track_number,
            self.title,
            self.duration_ms,
            self.artist_credit,
            edition_extra,
        )
        .execute(&mut *conn)
        .await?;
        Ok(())
    }
}

/// A stored track an edition rewrite keeps, at its place on the new edition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptTrack {
    pub id: i64,
    /// Its place, recording, title and credit on the new edition.
    pub to: EditionTrack,
}

impl KeptTrack {
    // A track the operator wanted keeps that mark while the edition leaves it
    // optional.
    async fn move_to_its_place(&self, conn: &mut SqliteConnection) -> Result<(), StorageError> {
        let mb_id = self.to.mb_id.as_ref().map(MbId::as_str);
        let disc_number = u16_to_i64(self.to.disc_number);
        let track_number = u16_to_i64(self.to.track_number);
        let optional = EditionExtra::Optional.as_str();
        let wanted = EditionExtra::Wanted.as_str();
        sqlx::query!(
            "UPDATE tracks
                SET mb_id = ?2, disc_number = ?3, track_number = ?4, title = ?5,
                    duration_ms = ?6, artist_credit = ?7,
                    edition_extra = CASE WHEN NOT ?8 THEN NULL
                                         WHEN edition_extra = ?9 THEN ?9
                                         ELSE ?10 END
              WHERE id = ?1",
            self.id,
            mb_id,
            disc_number,
            track_number,
            self.to.title,
            self.to.duration_ms,
            self.to.artist_credit,
            self.to.optional,
            wanted,
            optional,
        )
        .execute(&mut *conn)
        .await?;
        Ok(())
    }
}

/// An album's stored tracks rewritten to another edition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditionRewrite {
    /// The edition the album takes.
    pub edition: AlbumEdition,
    /// The stored tracks that stay, each at its place on the edition.
    pub kept: Vec<KeptTrack>,
    /// The stored tracks that go.
    pub dropped: Vec<i64>,
    /// The edition's tracks no stored track stays as.
    pub added: Vec<EditionTrack>,
}

impl EditionRewrite {
    // Whether album `album_id` still holds exactly the kept and dropped tracks
    // and no dropped one holds a file.
    async fn still_applies(
        &self,
        conn: &mut SqliteConnection,
        album_id: i64,
    ) -> Result<bool, StorageError> {
        let stored = sqlx::query!(
            r#"SELECT id AS "id!: i64",
                      EXISTS (SELECT 1 FROM track_files f WHERE f.track_id = tracks.id)
                          AS "filed!: bool"
                 FROM tracks
                WHERE album_id = ?1
                ORDER BY id"#,
            album_id,
        )
        .fetch_all(&mut *conn)
        .await?;
        let mut planned: Vec<i64> = self
            .kept
            .iter()
            .map(|kept| kept.id)
            .chain(self.dropped.iter().copied())
            .collect();
        planned.sort_unstable();
        Ok(stored.iter().map(|track| track.id).eq(planned)
            && !stored
                .iter()
                .any(|track| track.filed && self.dropped.contains(&track.id)))
    }

    async fn apply(&self, conn: &mut SqliteConnection, album_id: i64) -> Result<(), StorageError> {
        for track_id in &self.dropped {
            sqlx::query!("DELETE FROM tracks WHERE id = ?1", track_id)
                .execute(&mut *conn)
                .await?;
        }
        // Every kept track leaves its slot first, onto a disc of its own, so no
        // two share a slot while they move.
        sqlx::query!(
            "UPDATE tracks SET disc_number = -id WHERE album_id = ?1",
            album_id,
        )
        .execute(&mut *conn)
        .await?;
        for kept in &self.kept {
            kept.move_to_its_place(conn).await?;
        }
        for entry in &self.added {
            entry.insert(conn, album_id).await?;
        }
        Ok(())
    }
}

/// An album's tracks counted by whether they are wanted and hold a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlbumFileCounts {
    /// Every track of the album.
    pub total: usize,
    wanted: usize,
    wanted_missing: usize,
    /// The optional tracks, off the standard edition, holding no file.
    pub optional_missing: u32,
}

impl AlbumFileCounts {
    /// Whether any track counts toward the album being wanted.
    #[must_use]
    pub const fn has_wanted_tracks(&self) -> bool {
        0 < self.wanted
    }

    /// Whether every wanted track holds a file; true for an album with none.
    #[must_use]
    pub const fn all_wanted_filed(&self) -> bool {
        self.wanted_missing == 0
    }
}

struct TrackRow {
    id: i64,
    album_id: i64,
    mb_id: Option<String>,
    disc_number: i64,
    track_number: i64,
    title: String,
    duration_ms: Option<i64>,
}

// `TrackRow`'s typed column list, spliced into its queries by `with_sql!`.
macro_rules! track_row {
    (@splice [$($callee:ident)::+] [$($done:tt)*] $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)* r#"id AS "id!: i64",
                   album_id AS "album_id!: i64",
                   mb_id AS "mb_id?: String",
                   disc_number AS "disc_number!: i64",
                   track_number AS "track_number!: i64",
                   title,
                   duration_ms AS "duration_ms?: i64""#
        ] $($rest)*)
    };
}

/// Persistence for the `tracks` table.
pub struct TrackRepo<'a> {
    pool: &'a Pool,
}

impl<'a> TrackRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a track and return the stored row.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] if the
    /// `(album_id, disc_number, track_number)` slot is already taken (the UNIQUE
    /// constraint), [`StorageError::MalformedData`] if a read-back row is
    /// inconsistent, or [`StorageError::Query`] on any other query failure (an
    /// unknown `album_id` violates the FK).
    pub async fn create(&self, track: &NewTrack) -> Result<Track, StorageError> {
        let mb_id = track.mb_id.as_ref().map(|id| id.as_str().to_owned());
        let disc_number = u16_to_i64(track.disc_number);
        let track_number = u16_to_i64(track.track_number);
        let row = super::with_sql!(sqlx::query_as {
            TrackRow,
            r#"INSERT INTO tracks
                   (album_id, mb_id, disc_number, track_number, title, duration_ms)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6)
               RETURNING
                   "# + track_row!(),
            track.album_id,
            mb_id,
            disc_number,
            track_number,
            track.title,
            track.duration_ms,
        })
        .fetch_one(self.pool.write())
        .await
        .map_err(|err| write_error(err, &format!("track {}", track.title)))?;
        Self::decode_row(row)
    }

    /// Fetch a track by surrogate id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<Track>, StorageError> {
        let row = super::with_sql!(sqlx::query_as {
            TrackRow,
            r#"SELECT
                   "# + track_row!() + r#"
               FROM tracks WHERE id = ?1"#,
            id,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// List every track of `album_id`, by disc then track number then id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_album(&self, album_id: i64) -> Result<Vec<Track>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            TrackRow,
            r#"SELECT
                   "# + track_row!() + r#"
               FROM tracks WHERE album_id = ?1
               ORDER BY disc_number, track_number, id"#,
            album_id,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// List every track, of any album, whose recording is `recording`, by id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_recording(&self, recording: &MbId) -> Result<Vec<Track>, StorageError> {
        let recording = recording.as_str();
        let rows = super::with_sql!(sqlx::query_as {
            TrackRow,
            r#"SELECT
                   "# + track_row!() + r#"
               FROM tracks WHERE mb_id = ?1
               ORDER BY id"#,
            recording,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// List the tracks of `album_id` that count toward the album being wanted,
    /// by disc then track number then id: every track but the ones marked
    /// [`EditionExtra::Optional`], with or without a file.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn wanted_by_album(&self, album_id: i64) -> Result<Vec<Track>, StorageError> {
        self.wanted(album_id, false).await
    }

    /// The tracks of `album_id` that count toward the album being wanted and
    /// hold no file, by disc then track number then id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn wanted_without_file(&self, album_id: i64) -> Result<Vec<Track>, StorageError> {
        self.wanted(album_id, true).await
    }

    /// Count the tracks of `album_id`: all of them, the wanted ones, and the
    /// wanted and the optional ones holding no file.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn album_file_counts(&self, album_id: i64) -> Result<AlbumFileCounts, StorageError> {
        let wanted: HashSet<i64> = self
            .wanted_by_album(album_id)
            .await?
            .into_iter()
            .map(|track| track.id)
            .collect();
        let tracks = self.by_album(album_id).await?;
        let with_files = TrackFileRepo::new(self.pool)
            .album_track_ids_with_files(album_id)
            .await?;
        let mut counts = AlbumFileCounts {
            total: tracks.len(),
            wanted: wanted.len(),
            wanted_missing: 0,
            optional_missing: 0,
        };
        for track in tracks {
            if with_files.contains(&track.id) {
                continue;
            }
            if wanted.contains(&track.id) {
                counts.wanted_missing += 1;
            } else {
                counts.optional_missing = counts.optional_missing.saturating_add(1);
            }
        }
        Ok(counts)
    }

    // One statement for both reads, so they share the wanted predicate.
    async fn wanted(&self, album_id: i64, without_file: bool) -> Result<Vec<Track>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            TrackRow,
            r#"SELECT
                   "# + track_row!() + r#"
               FROM tracks t
               WHERE t.album_id = ?1 AND "# + WANTED_TRACK + r#"
                 AND (NOT ?2 OR NOT EXISTS (SELECT 1 FROM track_files f WHERE f.track_id = t.id))
               ORDER BY t.disc_number, t.track_number, t.id"#,
            album_id,
            without_file,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The edition mark of every marked track of `album_id`, keyed by track id.
    /// A track on the album's standard edition carries no mark and has no
    /// entry.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on an unrecognised stored mark, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn edition_extras(
        &self,
        album_id: i64,
    ) -> Result<HashMap<i64, EditionExtra>, StorageError> {
        let rows = sqlx::query!(
            r#"SELECT id AS "id!: i64", edition_extra AS "edition_extra!: String"
               FROM tracks WHERE album_id = ?1 AND edition_extra IS NOT NULL"#,
            album_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| {
                EditionExtra::parse(&row.edition_extra)
                    .map(|extra| (row.id, extra))
                    .ok_or_else(|| {
                        StorageError::MalformedData(format!(
                            "track {} has an unknown edition mark {:?}",
                            row.id, row.edition_extra
                        ))
                    })
            })
            .collect()
    }

    /// Mark `extras` — tracks of `album_id` that are not on the album's
    /// standard edition — [`EditionExtra::Optional`], and stamp the album's
    /// `edition_judged_at` with `judged_at`, in one transaction. Returns the ids
    /// of the tracks it marked.
    ///
    /// A track is marked only while it belongs to `album_id`, carries no mark
    /// yet — so a track the operator wanted again is never marked again — and
    /// has no file, all read inside the transaction; any other listed track is
    /// left as it is. An empty `extras` only stamps the album.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure. The transaction rolls back,
    /// so nothing is marked and the album stays unjudged.
    pub async fn mark_edition_extras(
        &self,
        album_id: i64,
        extras: &[i64],
        judged_at: Timestamp,
    ) -> Result<Vec<i64>, StorageError> {
        let optional = EditionExtra::Optional.as_str();
        let mut tx = self.pool.begin_immediate().await?;
        let mut marked = Vec::new();
        for track_id in extras {
            let updated = sqlx::query_scalar!(
                r#"UPDATE tracks SET edition_extra = ?3
                    WHERE id = ?1 AND album_id = ?2 AND edition_extra IS NULL
                      AND NOT EXISTS (SELECT 1 FROM track_files f WHERE f.track_id = tracks.id)
                   RETURNING id AS "id!: i64""#,
                track_id,
                album_id,
                optional,
            )
            .fetch_optional(&mut *tx)
            .await?;
            marked.extend(updated);
        }
        let stamp = datetime_to_unix(judged_at);
        sqlx::query!(
            "UPDATE albums SET edition_judged_at = ?2 WHERE id = ?1",
            album_id,
            stamp,
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(marked)
    }

    /// Set the edition mark of track `track_id` on album `album_id` to `extra`,
    /// the operator's choice between wanting a track that is not on the
    /// standard edition and leaving it optional. Returns whether a track was
    /// updated: `false` when the album holds no such track, or the track is on
    /// the standard edition (carries no mark), which this never marks.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn set_edition_extra(
        &self,
        album_id: i64,
        track_id: i64,
        extra: EditionExtra,
    ) -> Result<bool, StorageError> {
        let value = extra.as_str();
        let updated = sqlx::query!(
            "UPDATE tracks SET edition_extra = ?3
              WHERE id = ?1 AND album_id = ?2 AND edition_extra IS NOT NULL",
            track_id,
            album_id,
            value,
        )
        .execute(self.pool.write())
        .await?;
        Ok(updated.rows_affected() != 0)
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
        update: &TrackUpdate,
    ) -> Result<Option<Track>, StorageError> {
        let sets_duration = update.duration_ms.is_some();
        let duration_ms = update.duration_ms.flatten();
        let row = super::with_sql!(sqlx::query_as {
            TrackRow,
            r#"UPDATE tracks
                   SET title = COALESCE(?2, title),
                       duration_ms = CASE WHEN ?3 THEN ?4 ELSE duration_ms END
                 WHERE id = ?1
               RETURNING
                   "# + track_row!(),
            id,
            update.title,
            sets_duration,
            duration_ms,
        })
        .fetch_optional(self.pool.write())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// When the automatic search last searched each track of album `album_id`
    /// on its own, keyed by track id; a track never searched has no entry.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn last_searched(
        &self,
        album_id: i64,
    ) -> Result<HashMap<i64, Timestamp>, StorageError> {
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT id, last_search_at FROM tracks
              WHERE album_id = ?1 AND last_search_at IS NOT NULL",
        )
        .bind(album_id)
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|(id, at)| {
                unix_to_datetime(at, "tracks.last_search_at").map(|searched_at| (id, searched_at))
            })
            .collect()
    }

    /// Stamp track `id`'s `last_search_at` at `searched_at`.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn mark_searched(&self, id: i64, searched_at: Timestamp) -> Result<(), StorageError> {
        sqlx::query("UPDATE tracks SET last_search_at = ?2 WHERE id = ?1")
            .bind(id)
            .bind(datetime_to_unix(searched_at))
            .execute(self.pool.write())
            .await?;
        Ok(())
    }

    /// The recordings of the tracks of monitored albums that store no length,
    /// each once, the recording of the newest such track first.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored recording id that is not an
    /// MBID, or [`StorageError::Query`] on a query failure.
    pub async fn recordings_without_length(&self) -> Result<Vec<MbId>, StorageError> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT t.mb_id FROM tracks t JOIN albums a ON a.id = t.album_id
              WHERE a.monitored = 1 AND t.duration_ms IS NULL AND t.mb_id IS NOT NULL
              GROUP BY t.mb_id
              ORDER BY MAX(t.id) DESC",
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(str_to_mb).collect()
    }

    /// Give every track of recording `recording` that stores no length the
    /// length `length_ms`, answering how many it gave one; a stored length is
    /// never changed.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn fill_recording_length(
        &self,
        recording: &MbId,
        length_ms: i64,
    ) -> Result<u64, StorageError> {
        sqlx::query("UPDATE tracks SET duration_ms = ?2 WHERE mb_id = ?1 AND duration_ms IS NULL")
            .bind(recording.as_str())
            .bind(length_ms)
            .execute(self.pool.write())
            .await
            .map(|done| done.rows_affected())
            .map_err(StorageError::from)
    }

    /// The artists MusicBrainz credits each track of `album_id` to, keyed by
    /// track id; a track whose credit is not known has no entry.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn artist_credits(
        &self,
        album_id: i64,
    ) -> Result<HashMap<i64, String>, StorageError> {
        let rows = sqlx::query!(
            r#"SELECT id AS "id!: i64", artist_credit AS "artist_credit!: String"
               FROM tracks WHERE album_id = ?1 AND artist_credit IS NOT NULL"#,
            album_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.id, row.artist_credit))
            .collect())
    }

    /// The tracks of albums of Various Artists that hold a file and whose credit
    /// is not known, by album then id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn uncredited_compilation_tracks(&self) -> Result<Vec<Track>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            TrackRow,
            r#"SELECT
                   "# + track_row!() + r#"
               FROM tracks
               WHERE artist_credit IS NULL
                 AND album_id IN (SELECT a.id FROM albums a JOIN artists r ON r.id = a.artist_id
                                   WHERE r.mb_id = ?1)
                 AND EXISTS (SELECT 1 FROM track_files f WHERE f.track_id = tracks.id)
               ORDER BY album_id, id"#,
            VARIOUS_ARTISTS_MBID,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// Give each track of `album_id` that `credits` names by its id and that
    /// stores no credit the credit named, in one transaction, answering how many
    /// it gave one; a stored credit is never changed.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, an empty credit included;
    /// nothing is written then.
    pub async fn fill_artist_credits(
        &self,
        album_id: i64,
        credits: &HashMap<i64, String>,
    ) -> Result<u64, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let mut filled = 0;
        for (track_id, credit) in credits {
            filled += sqlx::query!(
                "UPDATE tracks SET artist_credit = ?3
                  WHERE id = ?1 AND album_id = ?2 AND artist_credit IS NULL",
                track_id,
                album_id,
                credit,
            )
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        tx.commit().await?;
        Ok(filled)
    }

    /// Give every track of recording `recording` that stores no credit the
    /// credit `credit`, answering how many it gave one; a stored credit is never
    /// changed.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, an empty `credit` included.
    pub async fn fill_recording_credit(
        &self,
        recording: &MbId,
        credit: &str,
    ) -> Result<u64, StorageError> {
        let recording = recording.as_str();
        sqlx::query!(
            "UPDATE tracks SET artist_credit = ?2 WHERE mb_id = ?1 AND artist_credit IS NULL",
            recording,
            credit,
        )
        .execute(self.pool.write())
        .await
        .map(|done| done.rows_affected())
        .map_err(StorageError::from)
    }

    /// Delete a track by id with its files and history, in one transaction that
    /// retires, as failed at `deleted_at`, each open item grab it leaves
    /// covering no track.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn delete(&self, id: i64, deleted_at: Timestamp) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        sqlx::query!("DELETE FROM tracks WHERE id = ?1", id)
            .execute(&mut *tx)
            .await?;
        let retired = grab_track::retire_uncovered(&mut tx, deleted_at).await?;
        tx.commit().await?;
        retired.log_left_on_client();
        Ok(())
    }

    /// Fill `album_id`'s free slots with `planned` (a taken slot is skipped with
    /// its adoption), move each adoption's file while it still backs its source
    /// track under its folder and, unless [`SourceTrack::MayEmpty`], that track
    /// keeps another file, stamp `tracks_refreshed_at`, and when a track went in
    /// withdraw the music matcher's verdicts on the album's refused copies.
    ///
    /// # Errors
    /// [`StorageError::Query`]; the one transaction rolls back, writing nothing.
    pub async fn fill_album(
        &self,
        album_id: i64,
        planned: &[PlannedTrack],
        refreshed_at: Timestamp,
    ) -> Result<AlbumFill, StorageError> {
        debug_assert!(
            planned.iter().all(|plan| plan.track.album_id == album_id),
            "precondition: every planned track belongs to the album being filled",
        );
        let mut tx = self.pool.begin_immediate().await?;
        let mut fill = AlbumFill::default();
        for plan in planned {
            let mb_id = plan.track.mb_id.as_ref().map(MbId::as_str);
            let disc_number = u16_to_i64(plan.track.disc_number);
            let track_number = u16_to_i64(plan.track.track_number);
            let inserted = sqlx::query_scalar!(
                r#"INSERT INTO tracks
                       (album_id, mb_id, disc_number, track_number, title, duration_ms, artist_credit)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                   ON CONFLICT (album_id, disc_number, track_number) DO NOTHING
                   RETURNING id AS "id!: i64""#,
                album_id,
                mb_id,
                disc_number,
                track_number,
                plan.track.title,
                plan.track.duration_ms,
                plan.artist_credit,
            )
            .fetch_optional(&mut *tx)
            .await?;
            let Some(track_id) = inserted else {
                continue;
            };
            fill.inserted += 1;
            if let Some(adoption) = &plan.adopt {
                let paths = PathsUnder::new(&adoption.folder);
                let may_empty = matches!(adoption.source, SourceTrack::MayEmpty);
                let moved = sqlx::query!(
                    "UPDATE track_files SET track_id = ?1
                      WHERE id = ?2 AND track_id = ?3
                        AND path >= ?4 AND path < ?5
                        AND (?6 OR EXISTS (SELECT 1 FROM track_files kept
                                            WHERE kept.track_id = ?3 AND kept.id <> ?2))",
                    track_id,
                    adoption.file_id,
                    adoption.from_track_id,
                    paths.lower,
                    paths.upper,
                    may_empty,
                )
                .execute(&mut *tx)
                .await?;
                fill.relinked += usize::from(moved.rows_affected() != 0);
            }
        }
        let stamp = datetime_to_unix(refreshed_at);
        sqlx::query!(
            "UPDATE albums SET tracks_refreshed_at = ?2 WHERE id = ?1",
            album_id,
            stamp,
        )
        .execute(&mut *tx)
        .await?;
        if 0 < fill.inserted {
            blocklist::forget_refused_copies(&mut tx, album_id).await?;
        }
        tx.commit().await?;
        Ok(fill)
    }

    /// Give the track-less album `album_id` the `tracks` of `edition`, record the
    /// edition on the album, stamp its `tracks_refreshed_at` and
    /// `edition_judged_at` with `populated_at` and withdraw the music matcher's
    /// verdicts on the copies refused for it, in one transaction. Returns whether
    /// it did: `false`, writing nothing, when the album already holds a track.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written.
    pub async fn populate_edition(
        &self,
        album_id: i64,
        edition: &AlbumEdition,
        tracks: &[EditionTrack],
        populated_at: Timestamp,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let held = sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM tracks WHERE album_id = ?1) AS "held!: bool""#,
            album_id,
        )
        .fetch_one(&mut *tx)
        .await?;
        if !held {
            for entry in tracks {
                entry.insert(&mut tx, album_id).await?;
            }
            take_edition(&mut tx, album_id, edition, populated_at).await?;
            tx.commit().await?;
        }
        Ok(!held)
    }

    /// Give album `album_id` the tracks of `rewrite.edition`, record it and stamp
    /// the album refreshed and judged; a kept track keeps its row, files and
    /// history, and an open item grab left covering no track retires. `false`,
    /// writing nothing, unless the album's tracks are the kept and dropped ones
    /// and no dropped track holds a file.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written.
    pub async fn rewrite_edition(
        &self,
        album_id: i64,
        rewrite: &EditionRewrite,
        rewritten_at: Timestamp,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let applies = rewrite.still_applies(&mut tx, album_id).await?;
        if applies {
            rewrite.apply(&mut tx, album_id).await?;
            let retired = grab_track::retire_uncovered(&mut tx, rewritten_at).await?;
            take_edition(&mut tx, album_id, &rewrite.edition, rewritten_at).await?;
            tx.commit().await?;
            retired.log_left_on_client();
        }
        Ok(applies)
    }

    fn decode_row(row: TrackRow) -> Result<Track, StorageError> {
        Ok(Track {
            id: row.id,
            album_id: row.album_id,
            mb_id: str_to_mb_opt(row.mb_id)?,
            disc_number: i64_to_u16(row.disc_number, "disc_number")?,
            track_number: i64_to_u16(row.track_number, "track_number")?,
            title: row.title,
            duration_ms: row.duration_ms,
        })
    }
}

// Records `edition` as the album's, stamps it refreshed and judged, and
// withdraws the matcher's verdicts its old tracklist rested on.
async fn take_edition(
    conn: &mut SqliteConnection,
    album_id: i64,
    edition: &AlbumEdition,
    at: Timestamp,
) -> Result<(), StorageError> {
    let release = match edition {
        AlbumEdition::Standard => None,
        AlbumEdition::Release(release) => Some(release.as_str()),
    };
    let stamp = datetime_to_unix(at);
    sqlx::query!(
        "UPDATE albums
            SET release_mb_id = ?2, tracks_refreshed_at = ?3, edition_judged_at = ?3
          WHERE id = ?1",
        album_id,
        release,
        stamp,
    )
    .execute(&mut *conn)
    .await?;
    blocklist::forget_refused_copies(conn, album_id).await
}
