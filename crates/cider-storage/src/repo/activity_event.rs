//! What cider changed on its own, kept per subject.
//!
//! An `activity_event` row records one automatic decision about a movie,
//! episode, season or album. Two rules live in the schema rather than here, so
//! no write path can miss them: a `monitored` flip from off to on appends a
//! `remonitored` event whatever wrote it, and deleting a subject (directly or
//! through a series or artist cascade) deletes its events. The per-leaf
//! history tables stay the record of grabs, imports, upgrades, failures and
//! deletes.
//!
//! A `search_outcome` row records how the last search of a subject ended
//! ([`SearchEnd`]). A subject keeps at most one: a search that ends the way
//! the latest one did, with the same reason naming the same sources, writes
//! nothing, and one that ends another way replaces it.

use std::collections::HashMap;
use std::num::NonZeroUsize;

use jiff::Timestamp;
use serde::Deserialize;
use sqlx::{Executor, Sqlite, SqliteConnection};

use crate::error::StorageError;
use crate::pool::Pool;

use super::convert::{datetime_to_unix, unix_to_datetime};
use super::search_outcome::{SearchEnd, SourceNames, TargetSearchOutcome};

/// A movie, episode, season or album an activity event is about, by id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivitySubject {
    Movie(i64),
    Episode(i64),
    Season(i64),
    Album(i64),
}

impl ActivitySubject {
    /// The table the subject lives in.
    #[must_use]
    pub const fn kind(self) -> ActivitySubjectKind {
        match self {
            Self::Movie(_) => ActivitySubjectKind::Movie,
            Self::Episode(_) => ActivitySubjectKind::Episode,
            Self::Season(_) => ActivitySubjectKind::Season,
            Self::Album(_) => ActivitySubjectKind::Album,
        }
    }

    /// The subject's row id.
    #[must_use]
    pub const fn id(self) -> i64 {
        match self {
            Self::Movie(id) | Self::Episode(id) | Self::Season(id) | Self::Album(id) => id,
        }
    }
}

/// Which table an activity event's subject lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivitySubjectKind {
    /// `movies`.
    Movie,
    /// `episodes`.
    Episode,
    /// `seasons`.
    Season,
    /// `albums`.
    Album,
}

impl ActivitySubjectKind {
    /// The subject of this kind with row id `id`.
    #[must_use]
    pub const fn subject(self, id: i64) -> ActivitySubject {
        match self {
            Self::Movie => ActivitySubject::Movie(id),
            Self::Episode => ActivitySubject::Episode(id),
            Self::Season => ActivitySubject::Season(id),
            Self::Album => ActivitySubject::Album(id),
        }
    }

    /// The stored `subject_kind` code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Episode => "episode",
            Self::Season => "season",
            Self::Album => "album",
        }
    }
}

/// Why cider unmonitored a subject on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoUnmonitorReason {
    /// A grab's import brought the subject to its quality profile's cutoff.
    CutoffReached,
}

impl AutoUnmonitorReason {
    /// The stored `reason` code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CutoffReached => "cutoff_reached",
        }
    }
}

const CUTOFF_SWEEP: &str = "cutoff_sweep";

/// One application of the cutoff rule to the existing library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutoffSweep {
    /// The id each event of the sweep carries as `detail.sweep_id`: 16
    /// lowercase hex digits, new per sweep.
    pub sweep_id: String,
    /// What the sweep unmonitored, in the order it was asked.
    pub unmonitored: Vec<ActivitySubject>,
}

const COPY_SETTLED: &str = "copy_settled";
const SET_ASIDE: &str = "set_aside";

// The `detail` CHECK's bound on the stored JSON.
const DETAIL_MAX_BYTES: usize = 2048;

// Each try at fitting the detail halves the paths' tails.
const TAIL_SHRINK: NonZeroUsize = match NonZeroUsize::new(2) {
    Some(halves) => halves,
    None => unreachable!(),
};

const ELLIPSIS: char = '…';

/// What the settle of a title's duplicate copies did with one file on disk, as
/// its `copy_settled` event records it. A path too long for the event's
/// bounded detail keeps its end, which names the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopySettled {
    /// A copy at `copy` was deleted; the file at `kept` holds its content.
    RemovedCopy { copy: String, kept: String },
    /// The recorded file at `replaced` was deleted; the copy at `kept` took its
    /// place, a better one or one the operator picked.
    Replaced { replaced: String, kept: String },
    /// A file moved from `from` into its title's folder at `to`.
    Moved { from: String, to: String },
    /// A file landed at `landed` beside the recorded file at `beside`, and
    /// both were kept.
    KeptBeside { landed: String, beside: String },
    /// The recorded file at `image`, an image of several tracks, lost its
    /// record and stays on disk; the file at `by` took its track.
    Unrecorded { image: String, by: String },
    /// An unreadable partial download at `partial` was deleted; its readable
    /// twin at `twin` took its track.
    RemovedPartial { partial: String, twin: String },
    /// The recorded file at `from`, not its track's recording, lost its record
    /// and stays on disk under the name `to`.
    SetAside { from: String, to: String },
}

impl CopySettled {
    const fn reason(&self) -> &'static str {
        match self {
            Self::RemovedCopy { .. } => "removed_copy",
            Self::Replaced { .. } => "replaced",
            Self::Moved { .. } => "moved",
            Self::KeptBeside { .. } => "kept_beside",
            Self::Unrecorded { .. } => "unrecorded",
            Self::RemovedPartial { .. } => "removed_partial",
            Self::SetAside { .. } => SET_ASIDE,
        }
    }

    fn detail(&self) -> Result<String, StorageError> {
        let (from, (key, other)) = match self {
            Self::RemovedCopy { copy, kept } => (copy, ("kept", kept)),
            Self::Replaced { replaced, kept } => (replaced, ("kept", kept)),
            Self::Moved { from, to } | Self::SetAside { from, to } => (from, ("to", to)),
            Self::KeptBeside { landed, beside } => (landed, ("beside", beside)),
            Self::Unrecorded { image, by } => (image, ("by", by)),
            Self::RemovedPartial { partial, twin } => (partial, ("twin", twin)),
        };
        let mut chars = DETAIL_MAX_BYTES;
        loop {
            let detail = serde_json::to_string(&serde_json::json!({
                "from": path_tail(from, chars),
                key: path_tail(other, chars),
            }))?;
            if detail.len() <= DETAIL_MAX_BYTES {
                return Ok(detail);
            }
            chars /= TAIL_SHRINK;
        }
    }
}

/// A recorded file cider set aside: the album whose track it left, the name it
/// was recorded under and the name it stays under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetAsideFile {
    pub album_id: i64,
    pub from: String,
    pub to: String,
}

/// How a file left the name a `copy_settled` event names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftBy {
    /// It moved to the name that stands.
    Move,
    /// It was a copy of the file at the name that stands.
    Copy,
}

/// A name cider took off the disk, and the name its content stands under, as
/// one event of an album recorded them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftName {
    pub name: String,
    pub stands: String,
    pub by: LeftBy,
}

#[derive(Deserialize)]
struct SetAsideNames {
    from: String,
    to: String,
}

fn path_tail(path: &str, chars: usize) -> String {
    let count = path.chars().count();
    if count <= chars {
        path.to_owned()
    } else {
        std::iter::once(ELLIPSIS)
            .chain(path.chars().skip(count.strict_sub(chars)))
            .collect()
    }
}

/// How the last search of a subject ended, and since when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSearchOutcome {
    /// The subject the outcome is recorded on.
    pub subject: ActivitySubject,
    /// When a search of the subject first ended this way: later searches that
    /// ended the same way wrote nothing.
    pub at: Timestamp,
    /// How the search ended, with the bounded detail kept for it.
    pub outcome: TargetSearchOutcome,
    /// The sources a search that found nothing missed; empty for any other.
    pub missed: SourceNames,
}

struct OutcomeRow {
    id: i64,
    outcome: StoredSearchOutcome,
}

/// Persistence for the `activity_event` table. Holds no secret.
pub struct ActivityEventRepo<'pool> {
    pool: &'pool Pool,
}

impl<'pool> ActivityEventRepo<'pool> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'pool Pool) -> Self {
        Self { pool }
    }

    /// Unmonitor `subject` when it is monitored, and record one
    /// `auto_unmonitored` event for `reason` at `at` in the same transaction.
    /// Returns whether the flag changed: `false`, and no event, when no row has
    /// the subject's id or it is already unmonitored.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn auto_unmonitor(
        &self,
        subject: ActivitySubject,
        reason: AutoUnmonitorReason,
        at: Timestamp,
    ) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let flipped = unmonitor(&mut tx, subject).await?;
        if flipped {
            record_auto_unmonitor(&mut tx, subject, reason.as_str(), None, at).await?;
        }
        tx.commit().await?;
        Ok(flipped)
    }

    /// Apply the cutoff rule to the existing library: unmonitor
    /// each of `subjects` that is monitored, recording one `auto_unmonitored`
    /// event at `at` per flip, with reason `cutoff_sweep` and the sweep's new
    /// id in `detail` (`{"sweep_id": …}`), all in one transaction. A subject
    /// already unmonitored, or of no row, is skipped and records nothing.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn cutoff_sweep(
        &self,
        subjects: &[ActivitySubject],
        at: Timestamp,
    ) -> Result<CutoffSweep, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let sweep_id =
            sqlx::query_scalar!(r#"SELECT lower(hex(randomblob(8))) AS "sweep_id!: String""#)
                .fetch_one(&mut *tx)
                .await?;
        let detail = serde_json::json!({ "sweep_id": sweep_id }).to_string();
        let mut unmonitored = Vec::new();
        for subject in subjects {
            if unmonitor(&mut tx, *subject).await? {
                record_auto_unmonitor(&mut tx, *subject, CUTOFF_SWEEP, Some(&detail), at).await?;
                unmonitored.push(*subject);
            }
        }
        tx.commit().await?;
        Ok(CutoffSweep {
            sweep_id,
            unmonitored,
        })
    }

    /// Those of `ids`, subjects of `kind`, cider unmonitored on its own: the
    /// ones whose newest `auto_unmonitored` or `remonitored` event is the
    /// `auto_unmonitored` one, so a subject monitored again since is left out,
    /// also when it was unmonitored by hand after that.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn auto_unmonitored(
        &self,
        kind: ActivitySubjectKind,
        ids: &[i64],
    ) -> Result<Vec<i64>, StorageError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let subject_kind = kind.as_str();
        let ids = serde_json::to_string(ids)?;
        sqlx::query_scalar!(
            r#"SELECT event.subject_id AS "subject_id!: i64"
               FROM activity_event event
               WHERE event.subject_kind = ?1
                 AND event.subject_id IN (SELECT value FROM json_each(?2))
                 AND event.kind = 'auto_unmonitored'
                 AND event.id = (
                     SELECT max(newest.id) FROM activity_event newest
                     WHERE newest.subject_kind = event.subject_kind
                       AND newest.subject_id = event.subject_id
                       AND newest.kind IN ('auto_unmonitored', 'remonitored')
                 )"#,
            subject_kind,
            ids,
        )
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// The albums whose newest `moved` copy-settled event falls between
    /// `oldest` and `newest`, both included, by id in ascending order.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn albums_last_moved_between(
        &self,
        oldest: Timestamp,
        newest: Timestamp,
    ) -> Result<Vec<i64>, StorageError> {
        let oldest = datetime_to_unix(oldest);
        let newest = datetime_to_unix(newest);
        sqlx::query_scalar!(
            r#"SELECT subject_id AS "subject_id!: i64"
               FROM activity_event
               WHERE subject_kind = 'album' AND kind = 'copy_settled' AND reason = 'moved'
               GROUP BY subject_id
               HAVING max(at) BETWEEN ?1 AND ?2
               ORDER BY subject_id"#,
            oldest,
            newest,
        )
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// Every file a `set_aside` event names, oldest first; a name the event
    /// cut to its end is left out.
    ///
    /// # Errors
    /// [`StorageError::Json`] when an event's detail does not read, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn set_aside_files(&self) -> Result<Vec<SetAsideFile>, StorageError> {
        let rows = sqlx::query!(
            r#"SELECT subject_id AS "subject_id!: i64", detail AS "detail?: String"
               FROM activity_event
               WHERE subject_kind = 'album' AND kind = 'copy_settled' AND reason = 'set_aside'
               ORDER BY id"#,
        )
        .fetch_all(self.pool.read())
        .await?;
        let mut files = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(detail) = row.detail else { continue };
            let names: SetAsideNames = serde_json::from_str(&detail)?;
            if !names.from.starts_with(ELLIPSIS) && !names.to.starts_with(ELLIPSIS) {
                files.push(SetAsideFile {
                    album_id: row.subject_id,
                    from: names.from,
                    to: names.to,
                });
            }
        }
        Ok(files)
    }

    /// Every name the `moved` and `removed_copy` events of album `album_id` left,
    /// oldest first; a name the event cut to its end is left out.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn left_names(&self, album_id: i64) -> Result<Vec<LeftName>, StorageError> {
        let rows = sqlx::query!(
            r#"SELECT detail ->> '$.from' AS "name!: String",
                      coalesce(detail ->> '$.to', detail ->> '$.kept') AS "stands!: String",
                      reason = 'moved' AS "moved!: bool"
               FROM activity_event
               WHERE subject_kind = 'album' AND subject_id = ?1 AND kind = 'copy_settled'
                 AND reason IN ('moved', 'removed_copy')
               ORDER BY id"#,
            album_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows
            .into_iter()
            .filter(|row| !row.name.starts_with(ELLIPSIS) && !row.stands.starts_with(ELLIPSIS))
            .map(|row| LeftName {
                name: row.name,
                stands: row.stands,
                by: if row.moved {
                    LeftBy::Move
                } else {
                    LeftBy::Copy
                },
            })
            .collect())
    }

    /// Record that a search of `subject` at `at` ended as `end` says, when the
    /// subject's latest recorded outcome ended another way (or there is none):
    /// the older outcome is deleted in the same transaction, so a subject keeps
    /// at most one. Returns whether a row was written: `false` when the latest
    /// outcome has the same reason and names the same sources (that row and its
    /// `at` stay as they are), or when no row has the subject's id, so a later
    /// row that takes the id inherits nothing. The stored detail is bounded
    /// ([`TargetSearchOutcome`]).
    ///
    /// # Errors
    /// [`StorageError::Json`] if the detail cannot be encoded, or
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn record_search_outcome(
        &self,
        subject: ActivitySubject,
        end: &SearchEnd,
        at: Timestamp,
    ) -> Result<bool, StorageError> {
        let reason = end.outcome().reason().as_str();
        let subject_kind = subject.kind().as_str();
        let subject_id = subject.id();
        let ended_alike = |latest: Option<LatestEnd>| {
            latest.is_some_and(|latest| end.ends_like(&latest.reason, latest.detail.as_deref()))
        };
        // The read-pool check spares the write lock when nothing changed (most
        // searches). It can be stale: a search that reads the reason a
        // concurrent search is replacing writes nothing, so of searches of one
        // subject ending together the one recorded is not always the last to
        // finish. The check inside the transaction keeps the subject at one row.
        if ended_alike(latest_search_end(self.pool.read(), subject_kind, subject_id).await?) {
            return Ok(false);
        }
        let detail = end.encode_detail()?;
        let at = datetime_to_unix(at);
        let mut tx = self.pool.begin_immediate().await?;
        if ended_alike(latest_search_end(&mut *tx, subject_kind, subject_id).await?) {
            return Ok(false);
        }
        sqlx::query!(
            "DELETE FROM activity_event
             WHERE subject_kind = ?1 AND subject_id = ?2 AND kind = 'search_outcome'",
            subject_kind,
            subject_id,
        )
        .execute(&mut *tx)
        .await?;
        let written =
            insert_search_outcome(&mut tx, subject, at, reason, detail.as_deref()).await?;
        tx.commit().await?;
        Ok(written)
    }

    /// The stored search outcome of each subject of `kind` among `ids` that has
    /// one, by its row id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range, an unknown
    /// reason or a detail missing a field its reason needs,
    /// [`StorageError::Json`] on a detail that does not parse, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn search_outcomes(
        &self,
        kind: ActivitySubjectKind,
        ids: &[i64],
    ) -> Result<HashMap<i64, StoredSearchOutcome>, StorageError> {
        let rows: Vec<(i64, i64, String, Option<String>)> = sqlx::query_as(
            "SELECT subject_id, at, reason, detail FROM activity_event
              WHERE kind = 'search_outcome' AND subject_kind = ?1
                AND subject_id IN (SELECT value FROM json_each(?2))",
        )
        .bind(kind.as_str())
        .bind(serde_json::to_string(ids)?)
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|(id, at, reason, detail)| {
                Ok((
                    id,
                    SearchEnd::decode(&reason, detail.as_deref())?
                        .into_stored(kind.subject(id), unix_to_datetime(at, "activity_event.at")?),
                ))
            })
            .collect()
    }

    /// The most recently recorded search outcome among `subjects` (an episode
    /// and its season, say), or `None` when none of them has one.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range, an unknown
    /// reason or a detail missing a field its reason needs,
    /// [`StorageError::Json`] on a detail that does not parse, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn latest_search_outcome(
        &self,
        subjects: &[ActivitySubject],
    ) -> Result<Option<StoredSearchOutcome>, StorageError> {
        let mut newest: Option<OutcomeRow> = None;
        for &subject in subjects {
            if let Some(row) = self.search_outcome_of(subject).await?
                && newest.as_ref().is_none_or(|kept| kept.id < row.id)
            {
                newest = Some(row);
            }
        }
        Ok(newest.map(|row| row.outcome))
    }

    async fn search_outcome_of(
        &self,
        subject: ActivitySubject,
    ) -> Result<Option<OutcomeRow>, StorageError> {
        let subject_kind = subject.kind().as_str();
        let subject_id = subject.id();
        sqlx::query!(
            r#"SELECT id AS "id!: i64", at AS "at!: i64", reason, detail
               FROM activity_event
               WHERE subject_kind = ?1 AND subject_id = ?2 AND kind = 'search_outcome'
               ORDER BY id DESC LIMIT 1"#,
            subject_kind,
            subject_id,
        )
        .fetch_optional(self.pool.read())
        .await?
        .map(|row| {
            let at = unix_to_datetime(row.at, "activity_event.at")?;
            let end = SearchEnd::decode(&row.reason, row.detail.as_deref())?;
            Ok(OutcomeRow {
                id: row.id,
                outcome: end.into_stored(subject, at),
            })
        })
        .transpose()
    }
}

async fn latest_search_end<'executor, E>(
    executor: E,
    subject_kind: &str,
    subject_id: i64,
) -> Result<Option<LatestEnd>, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    sqlx::query_as!(
        LatestEnd,
        "SELECT reason, detail FROM activity_event
             WHERE subject_kind = ?1 AND subject_id = ?2 AND kind = 'search_outcome'
             ORDER BY id DESC LIMIT 1",
        subject_kind,
        subject_id,
    )
    .fetch_optional(executor)
    .await
    .map_err(StorageError::from)
}

struct LatestEnd {
    reason: String,
    detail: Option<String>,
}

async fn insert_search_outcome(
    conn: &mut SqliteConnection,
    subject: ActivitySubject,
    at: i64,
    reason: &str,
    detail: Option<&str>,
) -> Result<bool, StorageError> {
    let done = match subject {
        ActivitySubject::Movie(id) => {
            sqlx::query!(
                "INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason, detail)
                 SELECT ?1, 'movie', id, 'search_outcome', ?2, ?3 FROM movies WHERE id = ?4",
                at,
                reason,
                detail,
                id,
            )
            .execute(&mut *conn)
            .await?
        }
        ActivitySubject::Episode(id) => {
            sqlx::query!(
                "INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason, detail)
                 SELECT ?1, 'episode', id, 'search_outcome', ?2, ?3 FROM episodes WHERE id = ?4",
                at,
                reason,
                detail,
                id,
            )
            .execute(&mut *conn)
            .await?
        }
        ActivitySubject::Season(id) => {
            sqlx::query!(
                "INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason, detail)
                 SELECT ?1, 'season', id, 'search_outcome', ?2, ?3 FROM seasons WHERE id = ?4",
                at,
                reason,
                detail,
                id,
            )
            .execute(&mut *conn)
            .await?
        }
        ActivitySubject::Album(id) => {
            sqlx::query!(
                "INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason, detail)
                 SELECT ?1, 'album', id, 'search_outcome', ?2, ?3 FROM albums WHERE id = ?4",
                at,
                reason,
                detail,
                id,
            )
            .execute(&mut *conn)
            .await?
        }
    };
    Ok(done.rows_affected() == 1)
}

async fn record_auto_unmonitor(
    conn: &mut SqliteConnection,
    subject: ActivitySubject,
    reason: &str,
    detail: Option<&str>,
    at: Timestamp,
) -> Result<(), StorageError> {
    insert_event(conn, subject, "auto_unmonitored", reason, detail, at).await
}

/// Record on `conn` one `copy_settled` event of `subject` at `at`.
///
/// # Errors
/// [`StorageError::Json`] if the detail cannot be encoded, or
/// [`StorageError::Query`] on a query failure.
pub async fn record_copy_settled(
    conn: &mut SqliteConnection,
    subject: ActivitySubject,
    settled: &CopySettled,
    at: Timestamp,
) -> Result<(), StorageError> {
    let detail = settled.detail()?;
    insert_event(
        conn,
        subject,
        COPY_SETTLED,
        settled.reason(),
        Some(&detail),
        at,
    )
    .await
}

async fn insert_event(
    conn: &mut SqliteConnection,
    subject: ActivitySubject,
    kind: &str,
    reason: &str,
    detail: Option<&str>,
    at: Timestamp,
) -> Result<(), StorageError> {
    let at = datetime_to_unix(at);
    let subject_kind = subject.kind().as_str();
    let subject_id = subject.id();
    sqlx::query!(
        "INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason, detail)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        at,
        subject_kind,
        subject_id,
        kind,
        reason,
        detail,
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn unmonitor(
    conn: &mut SqliteConnection,
    subject: ActivitySubject,
) -> Result<bool, StorageError> {
    let done = match subject {
        ActivitySubject::Movie(id) => {
            sqlx::query!(
                "UPDATE movies SET monitored = 0 WHERE id = ?1 AND monitored = 1",
                id
            )
            .execute(&mut *conn)
            .await?
        }
        ActivitySubject::Episode(id) => {
            sqlx::query!(
                "UPDATE episodes SET monitored = 0 WHERE id = ?1 AND monitored = 1",
                id
            )
            .execute(&mut *conn)
            .await?
        }
        ActivitySubject::Season(id) => {
            sqlx::query!(
                "UPDATE seasons SET monitored = 0 WHERE id = ?1 AND monitored = 1",
                id
            )
            .execute(&mut *conn)
            .await?
        }
        ActivitySubject::Album(id) => {
            sqlx::query!(
                "UPDATE albums SET monitored = 0 WHERE id = ?1 AND monitored = 1",
                id
            )
            .execute(&mut *conn)
            .await?
        }
    };
    Ok(done.rows_affected() == 1)
}

/// What a deleted file backed, by id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LostFile {
    Movie(i64),
    Episode(i64),
    Track(i64),
}

/// Forget on `conn` how the last search ended of what a file just deleted
/// there was held for: the movie, the episode and its season, or the track's
/// album. One another file still backs keeps it.
///
/// # Errors
/// [`StorageError::Query`] on a query failure.
pub async fn forget_search_while_held(
    conn: &mut SqliteConnection,
    lost: LostFile,
) -> Result<(), StorageError> {
    match lost {
        LostFile::Movie(id) => sqlx::query!(
            "DELETE FROM activity_event
             WHERE kind = 'search_outcome' AND subject_kind = 'movie' AND subject_id = ?1
               AND NOT EXISTS (SELECT 1 FROM movie_files WHERE movie_id = ?1)",
            id,
        ),
        // The season's outcome is a pack search's, which left the held episode out.
        LostFile::Episode(id) => sqlx::query!(
            "DELETE FROM activity_event
             WHERE kind = 'search_outcome'
               AND ((subject_kind = 'episode' AND subject_id = ?1)
                 OR (subject_kind = 'season'
                     AND subject_id = (SELECT season_id FROM episodes WHERE id = ?1)))
               AND NOT EXISTS (SELECT 1 FROM episode_file_episodes WHERE episode_id = ?1)",
            id,
        ),
        LostFile::Track(id) => sqlx::query!(
            "DELETE FROM activity_event
             WHERE kind = 'search_outcome' AND subject_kind = 'album'
               AND subject_id = (SELECT album_id FROM tracks WHERE id = ?1)
               AND NOT EXISTS (SELECT 1 FROM track_files WHERE track_id = ?1)",
            id,
        ),
    }
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Monitor `subject` again on `conn` when cider itself unmonitored it: it is
/// unmonitored and its newest `auto_unmonitored` or `remonitored` event is the
/// `auto_unmonitored` one, of either reason. An album its artist's discography
/// leaves out stays unmonitored.
pub async fn remonitor_if_auto_unmonitored(
    conn: &mut SqliteConnection,
    subject: ActivitySubject,
) -> Result<(), StorageError> {
    match subject {
        ActivitySubject::Movie(id) => {
            sqlx::query!(
                "UPDATE movies SET monitored = 1
                 WHERE id = ?1 AND monitored = 0
                   AND (SELECT kind FROM activity_event
                        WHERE subject_kind = 'movie' AND subject_id = ?1
                          AND kind IN ('auto_unmonitored', 'remonitored')
                        ORDER BY id DESC LIMIT 1) = 'auto_unmonitored'",
                id
            )
            .execute(&mut *conn)
            .await?;
        }
        ActivitySubject::Episode(id) => {
            sqlx::query!(
                "UPDATE episodes SET monitored = 1
                 WHERE id = ?1 AND monitored = 0
                   AND (SELECT kind FROM activity_event
                        WHERE subject_kind = 'episode' AND subject_id = ?1
                          AND kind IN ('auto_unmonitored', 'remonitored')
                        ORDER BY id DESC LIMIT 1) = 'auto_unmonitored'",
                id
            )
            .execute(&mut *conn)
            .await?;
        }
        ActivitySubject::Season(id) => {
            sqlx::query!(
                "UPDATE seasons SET monitored = 1
                 WHERE id = ?1 AND monitored = 0
                   AND (SELECT kind FROM activity_event
                        WHERE subject_kind = 'season' AND subject_id = ?1
                          AND kind IN ('auto_unmonitored', 'remonitored')
                        ORDER BY id DESC LIMIT 1) = 'auto_unmonitored'",
                id
            )
            .execute(&mut *conn)
            .await?;
        }
        ActivitySubject::Album(id) => {
            sqlx::query!(
                "UPDATE albums SET monitored = 1
                 WHERE id = ?1 AND monitored = 0 AND left_out_of_discography = 0
                   AND (SELECT kind FROM activity_event
                        WHERE subject_kind = 'album' AND subject_id = ?1
                          AND kind IN ('auto_unmonitored', 'remonitored')
                        ORDER BY id DESC LIMIT 1) = 'auto_unmonitored'",
                id
            )
            .execute(&mut *conn)
            .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod test;
