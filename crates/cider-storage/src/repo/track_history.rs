//! Track-history persistence — the per-track audit trail.
//!
//! A history row's `track_id` is `ON DELETE CASCADE`, so a track's trail is
//! removed with the track.

use std::collections::BTreeSet;

use cider_core::{TrackHistory, TrackHistoryKind};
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
    /// Every path a file landed at on one of those tracks, and the path each
    /// file deleted there had at that moment, where its delete recorded it.
    pub paths: BTreeSet<String>,
}

/// One History line: an album's rows of one kind, release or file note, on one
/// local day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryLine {
    pub album_id: i64,
    pub kind: TrackHistoryKind,
    /// The release its rows name; `None` when they name a file instead (an
    /// import, an upgrade, a delete, or a [`FileNote`]) or nothing.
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

    /// List `track_id`'s history, newest first then by id. A file the operator
    /// deleted reads without the path its row keeps.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_track(&self, track_id: i64) -> Result<Vec<TrackHistory>, StorageError> {
        let deleted = TrackHistoryKind::Deleted.as_str();
        let vanished = FileNote::Vanished.lead();
        let rows = sqlx::query_as!(
            TrackHistoryRow,
            r#"SELECT
                   id AS "id!: i64",
                   track_id AS "track_id!: i64",
                   kind,
                   CASE WHEN kind <> ?2 OR instr(release_title, ?3) = 1
                        THEN release_title END AS "release_title?: String",
                   created_at AS "created_at!: i64"
               FROM track_history
               WHERE track_id = ?1
               ORDER BY created_at DESC, id DESC"#,
            track_id,
            deleted,
            vanished,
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
        // An import, upgrade or delete row's release_title is its file's path and
        // a file note names one file, so neither keys a line: such a line groups
        // by album, kind, note and day.
        let mut builder = QueryBuilder::new(
            "SELECT album_id, kind, note, \
                    CASE WHEN kind IN (",
        );
        builder.push_bind(TrackHistoryKind::Imported.as_str());
        builder.push(", ");
        builder.push_bind(TrackHistoryKind::Upgraded.as_str());
        builder.push(", ");
        builder.push_bind(TrackHistoryKind::Deleted.as_str());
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
        let (grab_id, once_per_release) = match entry.grab {
            EntryGrab::Unlinked => (None, false),
            EntryGrab::Linked(id) => (Some(id), false),
            EntryGrab::LinkedOnce(id) => (Some(id), true),
        };
        let written = super::with_sql!(sqlx::query {
            r#"INSERT INTO track_history (track_id, kind, release_title, created_at)
                   SELECT t.id, ?2, ?3, ?4 FROM tracks t
                    WHERE t.album_id = ?1
                      AND (NOT ?5 OR ("# + WANTED_TRACK + r#"
                                      AND NOT EXISTS (SELECT 1 FROM track_files f
                                                       WHERE f.track_id = t.id)))
                      AND (?6 IS NULL OR EXISTS (SELECT 1 FROM grab_history g
                                                  WHERE g.id = ?6 AND g.album_id = ?1))
                      AND NOT EXISTS (SELECT 1 FROM grab_tracks c WHERE c.grab_id = ?6)
                      AND NOT (?7 AND COALESCE((SELECT h.kind = ?2 AND h.release_title IS ?3
                                                  FROM track_history h
                                                 WHERE h.track_id = t.id
                                                 ORDER BY h.created_at DESC, h.id DESC
                                                 LIMIT 1), 0))"#,
            album_id,
            failed,
            entry.release_title,
            created_at,
            without_file,
            grab_id,
            once_per_release,
        })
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
        // An operator's delete carries no note: its row names its file's bare
        // path, or nothing where an older cider wrote it.
        let rows = sqlx::query!(
            r#"SELECT DISTINCT d.track_id AS "track_id!: i64",
                      file.release_title AS "path?: String"
               FROM track_history d
               LEFT JOIN track_history file
                      ON file.track_id = d.track_id
                     AND (file.kind IN (?2, ?3) OR file.id = d.id)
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
mod test;
