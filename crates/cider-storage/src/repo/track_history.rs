//! Track-history persistence — the per-track audit trail.
//!
//! A history row's `track_id` is `ON DELETE CASCADE`, so a track's trail is
//! removed with the track.

use std::collections::BTreeSet;

use cider_core::{EditionExtra, TrackHistory, TrackHistoryKind};
use jiff::Timestamp;
use sqlx::sqlite::SqliteRow;
use sqlx::{Executor, QueryBuilder, Row as _, Sqlite};

use super::activity_days::{self, DayOffset};
use super::convert::{datetime_to_unix, unix_to_datetime};
use super::failure_backoff::{ConsecutiveFailures, StoredStreak, TRACK_STREAK_END};
use crate::error::StorageError;
use crate::pool::Pool;

// An album's distinct failure times since its last imported track. Binds: ?1
// the album, ?2 the failed kind, ?3 the imported kind. MATERIALIZED keeps
// SQLite from rerunning the last-import subquery once per failure row joined.
const ALBUM_FAILURES: &str = "WITH floor AS MATERIALIZED (
         SELECT MAX(th.created_at) AS at FROM track_history th
           JOIN tracks t ON t.id = th.track_id
          WHERE t.album_id = ?1 AND th.kind = ?3
     )
     SELECT COUNT(DISTINCT th.created_at) AS streak, MAX(th.created_at) AS streak_last
       FROM floor f
       JOIN tracks t ON t.album_id = ?1
       JOIN track_history th ON th.track_id = t.id AND th.kind = ?2
      WHERE f.at IS NULL OR f.at < th.created_at";

/// Input to [`TrackHistoryRepo::insert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTrackHistory {
    /// Owning track.
    pub track_id: i64,
    /// What happened.
    pub kind: TrackHistoryKind,
    /// The release title involved, when relevant.
    pub release_title: Option<String>,
    /// When the event occurred.
    pub created_at: Timestamp,
}

/// Which of an album's tracks an [`AlbumEntry`] is written on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlbumTracks {
    /// Every track of the album.
    All,
    /// The tracks the album wants (none off its standard edition) that hold no
    /// file.
    WantedWithoutFile,
}

/// The grab an [`AlbumEntry`] is for, which decides when it is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryGrab {
    /// No grab row decides: written on each track of the set.
    Unlinked,
    /// Written only while grab `id` still names the album and is no item grab.
    Linked(i64),
    /// As [`Self::Linked`], and a track whose newest row already is this
    /// release's failure gets no second one.
    LinkedOnce(i64),
}

/// A `Failed` history row written on a set of an album's tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlbumEntry<'release> {
    /// The release that failed.
    pub release_title: &'release str,
    /// The grab it is for.
    pub grab: EntryGrab,
    /// When it happened.
    pub created_at: Timestamp,
}

/// A `track_history` note that names one file in a row's `release_title`, where
/// other rows name a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileNote {
    /// An import found another file at the track's destination (a `Failed` row).
    ImportConflict,
    /// The track's file left the disk without cider removing it (a `Deleted` row).
    Vanished,
}

impl FileNote {
    const ALL: [Self; 2] = [Self::ImportConflict, Self::Vanished];

    /// The note this kind records for the file at `path`.
    #[must_use]
    pub fn text(self, path: &str) -> String {
        match self {
            Self::ImportConflict => super::import_conflict_note(path),
            Self::Vanished => super::vanished_note(path),
        }
    }

    const fn kind(self) -> TrackHistoryKind {
        match self {
            Self::ImportConflict => TrackHistoryKind::Failed,
            Self::Vanished => TrackHistoryKind::Deleted,
        }
    }

    const fn lead(self) -> &'static str {
        match self {
            Self::ImportConflict => super::IMPORT_CONFLICT_LEAD,
            Self::Vanished => super::VANISHED_LEAD,
        }
    }

    const fn code(self) -> &'static str {
        match self {
            Self::ImportConflict => "import_conflict",
            Self::Vanished => "vanished",
        }
    }

    fn from_code(code: &str) -> Result<Self, StorageError> {
        Self::ALL
            .into_iter()
            .find(|note| note.code() == code)
            .ok_or_else(|| StorageError::MalformedData(format!("unknown file note {code:?}")))
    }
}

/// The tracks and files the operator's file deletes touched, whether a file
/// left the disk or stayed on it. A file that only vanished from the disk
/// counts in neither.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OperatorDeletes {
    /// The tracks the operator ever deleted a file of.
    pub tracks: BTreeSet<i64>,
    /// Every path a file was recorded under on one of those tracks when it landed.
    pub paths: BTreeSet<String>,
}

/// One History line: an album's rows of one kind, release or file note, on one
/// local day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryLine {
    pub album_id: i64,
    pub kind: TrackHistoryKind,
    /// The release its rows name; `None` when they name a file instead (an
    /// import, an upgrade, or a [`FileNote`]) or nothing.
    pub release_title: Option<String>,
    /// The file note its rows carry, when they carry one.
    pub note: Option<FileNote>,
    /// How many of the album's tracks it counts.
    pub track_count: u32,
    /// When its newest row was written.
    pub at: Timestamp,
}

#[derive(Debug, Clone, Copy)]
enum LineScope {
    Artist(i64),
    Album(i64),
}

struct TrackHistoryRow {
    id: i64,
    track_id: i64,
    kind: String,
    release_title: Option<String>,
    created_at: i64,
}

/// Persistence for the `track_history` table.
pub struct TrackHistoryRepo<'a> {
    pool: &'a Pool,
}

impl<'a> TrackHistoryRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a history row and return the stored record.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure (an unknown `track_id`
    /// violates the FK).
    pub async fn insert(&self, history: &NewTrackHistory) -> Result<TrackHistory, StorageError> {
        insert_with(self.pool.write(), history).await
    }

    /// List `track_id`'s history, newest first then by id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_track(&self, track_id: i64) -> Result<Vec<TrackHistory>, StorageError> {
        let rows = sqlx::query_as!(
            TrackHistoryRow,
            r#"SELECT
                   id AS "id!: i64",
                   track_id AS "track_id!: i64",
                   kind,
                   release_title AS "release_title?: String",
                   created_at AS "created_at!: i64"
               FROM track_history
               WHERE track_id = ?1
               ORDER BY created_at DESC, id DESC"#,
            track_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The `limit` newest [`HistoryLine`]s across `artist_id`'s albums, newest
    /// first, their days cut at `offset`.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn lines_by_artist(
        &self,
        artist_id: i64,
        limit: u32,
        offset: DayOffset,
    ) -> Result<Vec<HistoryLine>, StorageError> {
        self.lines(LineScope::Artist(artist_id), limit, offset)
            .await
    }

    /// The `limit` newest [`HistoryLine`]s of `album_id`, newest first, their
    /// days cut at `offset`.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn lines_by_album(
        &self,
        album_id: i64,
        limit: u32,
        offset: DayOffset,
    ) -> Result<Vec<HistoryLine>, StorageError> {
        self.lines(LineScope::Album(album_id), limit, offset).await
    }

    async fn lines(
        &self,
        scope: LineScope,
        limit: u32,
        offset: DayOffset,
    ) -> Result<Vec<HistoryLine>, StorageError> {
        // An import or upgrade row's release_title is the landed file's path and
        // a file note names one file, so neither keys a line: such a line groups
        // by album, kind, note and day.
        let mut builder = QueryBuilder::new(
            "SELECT album_id, kind, note, \
                    CASE WHEN kind IN (",
        );
        builder.push_bind(TrackHistoryKind::Imported.as_str());
        builder.push(", ");
        builder.push_bind(TrackHistoryKind::Upgraded.as_str());
        builder.push(") OR note IS NOT NULL THEN NULL ELSE release_title END AS release_name, ");
        activity_days::push_day_of(&mut builder, "created_at", offset);
        builder.push(
            " AS day, \
                    COUNT(DISTINCT track_id) AS track_count, \
                    MAX(created_at) AS at, MAX(id) AS newest \
             FROM (SELECT th.id, th.track_id, th.kind, th.release_title, th.created_at, \
                          t.album_id, CASE",
        );
        for note in FileNote::ALL {
            builder.push(" WHEN th.kind = ");
            builder.push_bind(note.kind().as_str());
            builder.push(" AND instr(th.release_title, ");
            builder.push_bind(note.lead());
            builder.push(") = 1 THEN ");
            builder.push_bind(note.code());
        }
        builder.push(
            " END AS note \
                   FROM track_history th \
                   JOIN tracks t ON t.id = th.track_id ",
        );
        match scope {
            LineScope::Artist(artist_id) => {
                builder.push("JOIN albums a ON a.id = t.album_id WHERE a.artist_id = ");
                builder.push_bind(artist_id);
            }
            LineScope::Album(album_id) => {
                builder.push("WHERE t.album_id = ");
                builder.push_bind(album_id);
            }
        }
        builder.push(
            ") GROUP BY album_id, kind, note, release_name, day \
             ORDER BY at DESC, newest DESC LIMIT ",
        );
        builder.push_bind(i64::from(limit));
        let rows = builder.build().fetch_all(self.pool.read()).await?;
        rows.iter().map(decode_line).collect()
    }

    /// Album `album_id`'s consecutive failures since its last imported track.
    /// An album the table does not hold reads as no failure.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a timestamp decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn album_failures(&self, album_id: i64) -> Result<ConsecutiveFailures, StorageError> {
        let streak = sqlx::query_as::<_, StoredStreak>(ALBUM_FAILURES)
            .bind(album_id)
            .bind(TrackHistoryKind::Failed.as_str())
            .bind(TRACK_STREAK_END.as_str())
            .fetch_one(self.pool.read())
            .await?;
        ConsecutiveFailures::from_stored(streak.count, streak.last_failed_at)
    }

    /// Record `entry` as a `Failed` row on each of `album_id`'s `tracks`, in one
    /// statement, and answer how many rows it wrote.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn record_album(
        &self,
        album_id: i64,
        tracks: AlbumTracks,
        entry: &AlbumEntry<'_>,
    ) -> Result<u64, StorageError> {
        let failed = TrackHistoryKind::Failed.as_str();
        let created_at = datetime_to_unix(entry.created_at);
        let without_file = matches!(tracks, AlbumTracks::WantedWithoutFile);
        let optional = EditionExtra::Optional.as_str();
        let (grab_id, once_per_release) = match entry.grab {
            EntryGrab::Unlinked => (None, false),
            EntryGrab::Linked(id) => (Some(id), false),
            EntryGrab::LinkedOnce(id) => (Some(id), true),
        };
        let written = sqlx::query!(
            r#"INSERT INTO track_history (track_id, kind, release_title, created_at)
                   SELECT t.id, ?2, ?3, ?4 FROM tracks t
                    WHERE t.album_id = ?1
                      AND (NOT ?5 OR (t.edition_extra IS NOT ?6
                                      AND NOT EXISTS (SELECT 1 FROM track_files f
                                                       WHERE f.track_id = t.id)))
                      AND (?7 IS NULL OR EXISTS (SELECT 1 FROM grab_history g
                                                  WHERE g.id = ?7 AND g.album_id = ?1))
                      AND NOT EXISTS (SELECT 1 FROM grab_tracks c WHERE c.grab_id = ?7)
                      AND NOT (?8 AND COALESCE((SELECT h.kind = ?2 AND h.release_title IS ?3
                                                  FROM track_history h
                                                 WHERE h.track_id = t.id
                                                 ORDER BY h.created_at DESC, h.id DESC
                                                 LIMIT 1), 0))"#,
            album_id,
            failed,
            entry.release_title,
            created_at,
            without_file,
            optional,
            grab_id,
            once_per_release,
        )
        .execute(self.pool.write())
        .await?;
        Ok(written.rows_affected())
    }

    /// Record an import conflict at `destination` as a `Failed` row on
    /// `track_id` unless the track's newest row already is that conflict; true
    /// when a row was written.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn record_conflict_once(
        &self,
        track_id: i64,
        destination: &str,
        created_at: Timestamp,
    ) -> Result<bool, StorageError> {
        let failed = TrackHistoryKind::Failed.as_str();
        let note = FileNote::ImportConflict.text(destination);
        let created_at = datetime_to_unix(created_at);
        let written = sqlx::query!(
            r#"INSERT INTO track_history (track_id, kind, release_title, created_at)
                   SELECT ?1, ?2, ?3, ?4
                    WHERE NOT COALESCE((SELECT h.kind = ?2 AND h.release_title IS ?3
                                          FROM track_history h
                                         WHERE h.track_id = ?1
                                         ORDER BY h.created_at DESC, h.id DESC
                                         LIMIT 1), 0)"#,
            track_id,
            failed,
            note,
            created_at,
        )
        .execute(self.pool.write())
        .await?;
        Ok(written.rows_affected() != 0)
    }

    /// What the operator's file deletes left in the history, across the library.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn operator_deletes(&self) -> Result<OperatorDeletes, StorageError> {
        let deleted = TrackHistoryKind::Deleted.as_str();
        let imported = TrackHistoryKind::Imported.as_str();
        let upgraded = TrackHistoryKind::Upgraded.as_str();
        let vanished = FileNote::Vanished.lead();
        // An operator's delete notes no file, so a row without the vanished note is one.
        let rows = sqlx::query!(
            r#"SELECT DISTINCT d.track_id AS "track_id!: i64",
                      landed.release_title AS "path?: String"
               FROM track_history d
               LEFT JOIN track_history landed
                      ON landed.track_id = d.track_id AND landed.kind IN (?2, ?3)
               WHERE d.kind = ?1 AND COALESCE(instr(d.release_title, ?4), 0) <> 1"#,
            deleted,
            imported,
            upgraded,
            vanished,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows
            .into_iter()
            .fold(OperatorDeletes::default(), |mut deletes, row| {
                deletes.tracks.insert(row.track_id);
                deletes.paths.extend(row.path);
                deletes
            }))
    }

    fn decode_row(row: TrackHistoryRow) -> Result<TrackHistory, StorageError> {
        Ok(TrackHistory {
            id: row.id,
            track_id: row.track_id,
            kind: parse_kind(&row.kind)?,
            release_title: row.release_title,
            created_at: unix_to_datetime(row.created_at, "created_at")?,
        })
    }
}

fn parse_kind(kind: &str) -> Result<TrackHistoryKind, StorageError> {
    TrackHistoryKind::parse(kind)
        .ok_or_else(|| StorageError::MalformedData(format!("unknown track_history kind {kind:?}")))
}

fn decode_line(row: &SqliteRow) -> Result<HistoryLine, StorageError> {
    Ok(HistoryLine {
        album_id: row.try_get("album_id")?,
        kind: parse_kind(&row.try_get::<String, _>("kind")?)?,
        release_title: row.try_get("release_name")?,
        note: row
            .try_get::<Option<String>, _>("note")?
            .as_deref()
            .map(FileNote::from_code)
            .transpose()?,
        track_count: row.try_get("track_count")?,
        at: unix_to_datetime(row.try_get("at")?, "created_at")?,
    })
}

/// [`TrackHistoryRepo::insert`] on a caller-supplied executor — the same stored
/// row — so a unit of work in a sibling repo can record history inside its own
/// transaction.
///
/// # Errors
/// As [`TrackHistoryRepo::insert`].
pub(super) async fn insert_with<'executor, E>(
    executor: E,
    history: &NewTrackHistory,
) -> Result<TrackHistory, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let kind = history.kind.as_str();
    let created_at = datetime_to_unix(history.created_at);
    let row = sqlx::query_as!(
        TrackHistoryRow,
        r#"INSERT INTO track_history (track_id, kind, release_title, created_at)
               VALUES (?1, ?2, ?3, ?4)
               RETURNING
                   id AS "id!: i64",
                   track_id AS "track_id!: i64",
                   kind,
                   release_title AS "release_title?: String",
                   created_at AS "created_at!: i64""#,
        history.track_id,
        kind,
        history.release_title,
        created_at,
    )
    .fetch_one(executor)
    .await?;
    TrackHistoryRepo::decode_row(row)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_core::TrackHistoryKind;
    use sqlx::Row as _;
    use tempfile::TempDir;

    use crate::error::StorageError;
    use crate::repo::failure_backoff::{ConsecutiveFailures, StoredStreak};
    use crate::storage::Storage;
    use crate::test_util::{TestStorage, at, storage};

    use super::{ALBUM_FAILURES, AlbumEntry, AlbumTracks, EntryGrab, NewTrackHistory};

    const RELEASE: &str = "Pink Floyd - Animals";

    // One monitored album with one file-less track: (storage, album id, track id).
    async fn album() -> (Storage, TempDir, i64, i64) {
        let TestStorage { storage, dir } = storage().await;
        let pool = storage.pool();
        sqlx::query(
            "INSERT INTO root_folders (path, media_type, created_at) VALUES ('/music', 'music', 1);
             INSERT INTO artists (name, sort_name, metadata_profile_id, quality_profile_id,
                                  root_folder_id, added_at)
                  SELECT 'Pink Floyd', 'Pink Floyd',
                         (SELECT id FROM metadata_profiles WHERE name = 'Standard'),
                         (SELECT id FROM quality_profiles WHERE media_type = 'music'),
                         (SELECT id FROM root_folders), 1;
             INSERT INTO albums (id, artist_id, title, release_type, released_at, monitored)
                  VALUES (7, (SELECT id FROM artists), 'Animals', 'Album', 1, 1);
             INSERT INTO tracks (id, album_id, disc_number, track_number, title)
                  VALUES (70, 7, 1, 1, 'Dogs')",
        )
        .execute(pool.write())
        .await
        .expect("the album is seeded");
        (storage, dir, 7, 70)
    }

    async fn failed(storage: &Storage, track_id: i64, created_at: i64) {
        storage
            .track_history()
            .insert(&NewTrackHistory {
                track_id,
                kind: TrackHistoryKind::Failed,
                release_title: Some("Pink Floyd - Animals".to_owned()),
                created_at: at(created_at),
            })
            .await
            .expect("the failure is recorded");
    }

    // The album seeded by `album()` plus a track holding a file (71) and an
    // optional one (72), and an album grab (id 1) of `RELEASE`.
    async fn album_with_a_filed_and_an_optional_track() -> (Storage, TempDir) {
        let (storage, dir, _album, _track) = album().await;
        sqlx::query(
            "INSERT INTO tracks (id, album_id, disc_number, track_number, title, edition_extra)
                  VALUES (71, 7, 1, 2, 'Pigs', NULL), (72, 7, 1, 3, 'Sheep', 'optional');
             INSERT INTO track_files (track_id, path, size_bytes, imported_at)
                  VALUES (71, '/music/Pink Floyd/Animals/02 Pigs.flac', 1, 1);
             INSERT INTO grab_history (id, release_id, title, download_client, album_id, status,
                                       grabbed_at)
                  VALUES (1, 'rid-animals', 'Pink Floyd - Animals', 1, 7, 'failed', 1)",
        )
        .execute(storage.pool().write())
        .await
        .expect("the tracks, the file and the grab are seeded");
        (storage, dir)
    }

    fn entry(grab: EntryGrab) -> AlbumEntry<'static> {
        AlbumEntry {
            release_title: RELEASE,
            grab,
            created_at: at(500),
        }
    }

    // Each track's Failed rows as (track, at).
    async fn failed_rows(storage: &Storage) -> Vec<(i64, i64)> {
        sqlx::query_as(
            "SELECT track_id, created_at FROM track_history
              WHERE kind = 'failed' ORDER BY track_id, created_at",
        )
        .fetch_all(storage.pool().read())
        .await
        .expect("the failed rows read")
    }

    #[tokio::test]
    async fn an_entry_on_every_track_lands_on_each_track_whatever_it_holds() {
        let (storage, _dir) = album_with_a_filed_and_an_optional_track().await;

        let written = storage
            .track_history()
            .record_album(7, AlbumTracks::All, &entry(EntryGrab::Unlinked))
            .await
            .expect("the entry is recorded");

        assert_eq!(
            (3, vec![(70, 500), (71, 500), (72, 500)]),
            (written, failed_rows(&storage).await),
            "every track of the album, filed or optional, gets the failure",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_entry_on_the_wanted_tracks_without_a_file_skips_filed_and_optional_tracks() {
        let (storage, _dir) = album_with_a_filed_and_an_optional_track().await;

        let written = storage
            .track_history()
            .record_album(
                7,
                AlbumTracks::WantedWithoutFile,
                &entry(EntryGrab::Unlinked),
            )
            .await
            .expect("the entry is recorded");

        assert_eq!(
            (1, vec![(70, 500)]),
            (written, failed_rows(&storage).await),
            "only the wanted track without a file gets the failure",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_entry_for_a_grab_that_no_longer_names_the_album_writes_nothing() {
        let (storage, _dir) = album_with_a_filed_and_an_optional_track().await;
        sqlx::query("UPDATE grab_history SET album_id = NULL WHERE id = 1")
            .execute(storage.pool().write())
            .await
            .expect("the grab is detached");
        let repo = storage.track_history();

        let written = [
            repo.record_album(7, AlbumTracks::All, &entry(EntryGrab::Linked(1)))
                .await
                .expect("the linked entry is judged"),
            repo.record_album(7, AlbumTracks::All, &entry(EntryGrab::LinkedOnce(1)))
                .await
                .expect("the once-per-release entry is judged"),
        ];

        assert_eq!(
            ([0, 0], Vec::new()),
            (written, failed_rows(&storage).await),
            "a grab a delete detached since it was read writes no row on the album now",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_linked_entry_lands_again_while_a_once_per_release_entry_does_not() {
        let (storage, _dir) = album_with_a_filed_and_an_optional_track().await;
        let repo = storage.track_history();
        let record = |grab| {
            let repo = &repo;
            async move {
                repo.record_album(7, AlbumTracks::WantedWithoutFile, &entry(grab))
                    .await
                    .expect("the entry is recorded")
            }
        };

        let written = [
            record(EntryGrab::LinkedOnce(1)).await,
            record(EntryGrab::LinkedOnce(1)).await,
            record(EntryGrab::Linked(1)).await,
        ];

        assert_eq!(
            ([1, 0, 1], vec![(70, 500), (70, 500)]),
            (written, failed_rows(&storage).await),
            "a once-per-release entry skips a track whose newest row is that failure; a \
             linked entry writes it again",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_once_per_release_entry_lands_after_a_newer_row_of_another_release() {
        let (storage, _dir) = album_with_a_filed_and_an_optional_track().await;
        let repo = storage.track_history();
        repo.record_album(
            7,
            AlbumTracks::WantedWithoutFile,
            &entry(EntryGrab::LinkedOnce(1)),
        )
        .await
        .expect("the first failure is recorded");
        failed(&storage, 70, 600).await;
        sqlx::query(
            "UPDATE track_history SET release_title = 'Pink Floyd - Meddle' WHERE created_at = 600",
        )
        .execute(storage.pool().write())
        .await
        .expect("the newer failure names another release");

        let written = repo
            .record_album(
                7,
                AlbumTracks::WantedWithoutFile,
                &AlbumEntry {
                    created_at: at(700),
                    ..entry(EntryGrab::LinkedOnce(1))
                },
            )
            .await
            .expect("the entry is recorded");

        assert_eq!(
            (1, vec![(70, 500), (70, 600), (70, 700)]),
            (written, failed_rows(&storage).await),
            "only the newest row decides, so a failure of this release after another \
             release's lands",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_conflict_lands_once_until_a_newer_row_of_another_note_or_release() {
        let (storage, _dir, _album, track) = album().await;
        let repo = storage.track_history();
        let mut written = Vec::new();
        for (destination, secs) in [
            ("/music/Pink Floyd/Animals/01 Dogs.flac", 100),
            ("/music/Pink Floyd/Animals/01 Dogs.flac", 200),
            ("/music/Pink Floyd/Animals/01 Dogs (1).flac", 300),
            ("/music/Pink Floyd/Animals/01 Dogs.flac", 400),
        ] {
            written.push(
                repo.record_conflict_once(track, destination, at(secs))
                    .await
                    .expect("the conflict is judged"),
            );
        }
        failed(&storage, track, 500).await;
        written.push(
            repo.record_conflict_once(track, "/music/Pink Floyd/Animals/01 Dogs.flac", at(600))
                .await
                .expect("the conflict is judged"),
        );

        assert_eq!(
            (
                vec![true, false, true, true, true],
                vec![(70, 100), (70, 300), (70, 400), (70, 500), (70, 600)],
            ),
            (written, failed_rows(&storage).await),
            "a conflict the newest row already is writes nothing; another file's conflict or a \
             release's failure in between lets it land again",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_failure_count_past_u32_is_a_decode_error() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let decoded =
            sqlx::query_as::<_, StoredStreak>("SELECT 4294967296 AS streak, 100 AS streak_last")
                .fetch_one(storage.pool().read())
                .await
                .map_err(StorageError::from);

        assert!(
            matches!(
                decoded,
                Err(StorageError::Query {
                    source: sqlx::Error::ColumnDecode { .. }
                })
            ),
            "the count past u32 decoded as {decoded:?}",
        );
    }

    #[tokio::test]
    async fn an_albums_failures_count_each_failure_time_once() {
        let (storage, _dir, album, track) = album().await;
        for batch in 1..=5 {
            failed(&storage, track, batch * 100).await;
        }
        storage
            .track_history()
            .record_album(
                album,
                AlbumTracks::All,
                &AlbumEntry {
                    created_at: at(600),
                    ..entry(EntryGrab::Unlinked)
                },
            )
            .await
            .expect("the album's failure is recorded");
        assert_eq!(
            ConsecutiveFailures::since(6, at(600)),
            storage
                .track_history()
                .album_failures(album)
                .await
                .expect("read"),
            "five track failures and one album entry back the album off by six",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn only_the_failures_after_the_albums_last_import_count() {
        let (storage, _dir, album, track) = album().await;
        for batch in 1..=6 {
            failed(&storage, track, batch * 100).await;
        }
        storage
            .track_history()
            .insert(&NewTrackHistory {
                track_id: track,
                kind: TrackHistoryKind::Imported,
                release_title: None,
                created_at: at(650),
            })
            .await
            .expect("the import is recorded");
        failed(&storage, track, 700).await;

        assert_eq!(
            [
                ConsecutiveFailures::since(1, at(700)),
                ConsecutiveFailures::none()
            ],
            [
                storage
                    .track_history()
                    .album_failures(album)
                    .await
                    .expect("read"),
                storage
                    .track_history()
                    .album_failures(album + 1)
                    .await
                    .expect("read an unknown album"),
            ],
            "the failure after the import counts, the six before it do not, and an unknown \
             album reads as no failure",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_tracks_upgrade_leaves_the_albums_failure_streak_running() {
        let (storage, _dir, album, track) = album().await;
        let record = |kind, created_at| {
            let storage = &storage;
            async move {
                storage
                    .track_history()
                    .insert(&NewTrackHistory {
                        track_id: track,
                        kind,
                        release_title: None,
                        created_at: at(created_at),
                    })
                    .await
                    .expect("the row is recorded");
            }
        };
        failed(&storage, track, 100).await;
        record(TrackHistoryKind::Imported, 200).await;
        failed(&storage, track, 300).await;
        record(TrackHistoryKind::Upgraded, 400).await;
        failed(&storage, track, 500).await;

        assert_eq!(
            ConsecutiveFailures::since(2, at(500)),
            storage
                .track_history()
                .album_failures(album)
                .await
                .expect("read"),
            "an upgrade after the last import ends no streak: both failures since the import count",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_album_failure_reads_search_track_history_once_for_the_floor_and_once_for_failures()
    {
        let (storage, _dir, album, _track) = album().await;

        let explain: &'static str =
            Box::leak(format!("EXPLAIN QUERY PLAN {ALBUM_FAILURES}").into_boxed_str());
        let plan = sqlx::query(explain)
            .bind(album)
            .bind(TrackHistoryKind::Failed.as_str())
            .bind(TrackHistoryKind::Imported.as_str())
            .fetch_all(storage.pool().read())
            .await
            .expect("the plan is read");

        assert_eq!(
            2,
            plan.iter()
                .filter(|step| step.get::<String, _>("detail").starts_with("SEARCH th "))
                .count(),
            "the read searches track_history once for the album's last import and once for \
             its failures, never again for every failure row",
        );
        storage.close().await;
    }
}
