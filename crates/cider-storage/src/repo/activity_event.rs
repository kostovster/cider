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
//! nothing, and one that ends another way replaces it. The delete of a file
//! forgets the outcome of what it leaves without one.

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
pub(crate) async fn record_copy_settled(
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
pub(crate) enum LostFile {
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
pub(crate) async fn forget_search_while_held(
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
pub(crate) async fn remonitor_if_auto_unmonitored(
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::collections::HashMap;

    use cider_core::{MediaType, ReleaseType, SeriesStatus};

    use super::{
        ActivitySubject, ActivitySubjectKind, AutoUnmonitorReason, CopySettled, CutoffSweep,
        SearchEnd, SourceNames, StoredSearchOutcome, TargetSearchOutcome, record_copy_settled,
    };
    use crate::repo::{ArtistUpdate, NewAlbum, NewEpisode, NewMovie, NewSeason, NewSeries};
    use crate::storage::Storage;
    use crate::test_util::{self, Placement, TestStorage, at, storage};

    // The metadata profile migration 0001 seeds for music.
    const SEEDED_METADATA_PROFILE: i64 = 1;

    // Read back raw: the writer and the triggers are the code under test.
    #[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
    struct StoredEvent {
        at: i64,
        kind: String,
        reason: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
    struct SweptEvent {
        at: i64,
        kind: String,
        reason: String,
        sweep_id: Option<String>,
    }

    struct Library {
        movie: i64,
        series: i64,
        season: i64,
        episode: i64,
        artist: i64,
        album: i64,
    }

    impl Library {
        const fn subjects(&self) -> [ActivitySubject; 4] {
            [
                ActivitySubject::Movie(self.movie),
                ActivitySubject::Episode(self.episode),
                ActivitySubject::Season(self.season),
                ActivitySubject::Album(self.album),
            ]
        }
    }

    #[tokio::test]
    async fn an_auto_unmonitor_flips_each_kind_of_subject_and_records_one_event() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;

        let mut outcomes = Vec::new();
        for subject in library.subjects() {
            outcomes.push(auto_unmonitor(&storage, subject, 500).await);
        }

        assert_eq!(
            (
                vec![true; 4],
                vec![vec![auto_unmonitored(500)]; 4],
                [false; 4],
            ),
            (
                outcomes,
                events_of(&storage, &library).await,
                monitored(&storage, &library).await,
            ),
            "each flip writes the flag off and exactly one auto_unmonitored event",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_auto_unmonitor_of_an_unmonitored_or_absent_subject_records_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        storage
            .movies()
            .set_monitored(library.movie, false)
            .await
            .expect("unmonitor by hand");

        let outcomes = (
            auto_unmonitor(&storage, ActivitySubject::Movie(library.movie), 500).await,
            auto_unmonitor(&storage, ActivitySubject::Album(9_999), 500).await,
        );

        assert_eq!(
            (
                (false, false),
                Vec::<StoredEvent>::new(),
                Vec::<StoredEvent>::new()
            ),
            (
                outcomes,
                for_subject(&storage, ActivitySubject::Movie(library.movie)).await,
                for_subject(&storage, ActivitySubject::Album(9_999)).await,
            ),
            "only a flip the call made is recorded",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn monitoring_again_through_any_path_records_a_remonitor() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        for subject in library.subjects() {
            auto_unmonitor(&storage, subject, 500).await;
        }

        storage
            .movies()
            .set_monitored(library.movie, true)
            .await
            .expect("monitor the movie");
        storage
            .series()
            .set_series_monitored(library.series, true)
            .await
            .expect("monitor the series, which fans out to its season and episode");
        storage
            .artists()
            .update(
                library.artist,
                &ArtistUpdate {
                    monitored: Some(true),
                    ..ArtistUpdate::default()
                },
            )
            .await
            .expect("monitor the artist, which fans out to its album");

        let remonitored = events_of(&storage, &library)
            .await
            .into_iter()
            .map(|events| {
                events
                    .into_iter()
                    .map(|event| (event.kind, event.reason))
                    .collect()
            })
            .collect::<Vec<Vec<(String, String)>>>();
        assert_eq!(
            vec![
                vec![
                    ("auto_unmonitored".to_owned(), "cutoff_reached".to_owned()),
                    ("remonitored".to_owned(), "flag_set".to_owned()),
                ];
                4
            ],
            remonitored,
            "a single PATCH and both fan-outs each append one remonitored event",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_write_that_does_not_switch_monitoring_on_records_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;

        storage
            .movies()
            .set_monitored(library.movie, true)
            .await
            .expect("monitored stays on");
        storage
            .episodes()
            .set_monitored(library.episode, true)
            .await
            .expect("monitored stays on");
        set_season_flag(&storage, library.season, false).await;
        storage
            .albums()
            .set_monitored(library.album, false)
            .await
            .expect("monitored goes off");

        assert_eq!(
            vec![Vec::<StoredEvent>::new(); 4],
            events_of(&storage, &library).await,
            "on to on and on to off append no event",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_is_unmonitored_by_cider_only_while_that_is_its_newest_monitor_event() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        let movie = ActivitySubject::Movie(library.movie);
        let mut stopped = Vec::new();

        auto_unmonitor(&storage, movie, 500).await;
        stopped.push(stopped_by_cider(&storage, library.movie).await);
        storage
            .movies()
            .set_monitored(library.movie, true)
            .await
            .expect("monitor again");
        stopped.push(stopped_by_cider(&storage, library.movie).await);
        storage
            .movies()
            .set_monitored(library.movie, false)
            .await
            .expect("unmonitor by hand");
        stopped.push(stopped_by_cider(&storage, library.movie).await);
        storage
            .movies()
            .set_monitored(library.movie, true)
            .await
            .expect("monitor again");
        auto_unmonitor(&storage, movie, 900).await;
        stopped.push(stopped_by_cider(&storage, library.movie).await);

        assert_eq!(
            vec![true, false, false, true],
            stopped,
            "a remonitor ends it, a later unmonitor by hand does not bring it back, and a \
             new auto-unmonitor does",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_auto_unmonitored_read_answers_only_for_the_ids_asked_about() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        auto_unmonitor(&storage, ActivitySubject::Episode(library.episode), 500).await;
        set_season_flag(&storage, library.season, false).await;

        let stopped = (
            storage
                .activity_events()
                .auto_unmonitored(ActivitySubjectKind::Episode, &[library.episode, 9_999])
                .await
                .expect("episodes"),
            storage
                .activity_events()
                .auto_unmonitored(ActivitySubjectKind::Season, &[])
                .await
                .expect("no ids"),
            storage
                .activity_events()
                .auto_unmonitored(
                    ActivitySubjectKind::Season,
                    &[library.season, library.episode],
                )
                .await
                .expect("seasons"),
        );

        assert_eq!(
            (vec![library.episode], Vec::new(), Vec::new()),
            stopped,
            "the read answers for the asked ids of the asked kind only: an episode's event \
             never answers for a season, whatever its id",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn deleting_a_title_deletes_its_subjects_events_through_the_cascade() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        for subject in library.subjects() {
            auto_unmonitor(&storage, subject, 500).await;
        }

        storage
            .movies()
            .delete(library.movie)
            .await
            .expect("delete the movie");
        storage
            .series()
            .delete(library.series)
            .await
            .expect("delete the series, cascading to its season and episode");
        storage
            .artists()
            .delete(library.artist)
            .await
            .expect("delete the artist, cascading to its album");

        assert_eq!(
            vec![Vec::<StoredEvent>::new(); 4],
            events_of(&storage, &library).await,
            "no event outlives its subject, so a later row taking the id inherits none",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn deleting_one_album_leaves_its_siblings_events() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        let sibling = album(&storage, library.artist, "Meddle").await;
        auto_unmonitor(&storage, ActivitySubject::Album(library.album), 500).await;
        auto_unmonitor(&storage, ActivitySubject::Album(sibling), 600).await;

        storage
            .albums()
            .delete(library.album)
            .await
            .expect("delete one album");

        assert_eq!(
            (Vec::<StoredEvent>::new(), vec![auto_unmonitored(600)]),
            (
                for_subject(&storage, ActivitySubject::Album(library.album)).await,
                for_subject(&storage, ActivitySubject::Album(sibling)).await,
            ),
            "a delete removes only the deleted subject's events",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_cutoff_sweep_flips_what_is_monitored_and_records_its_id_on_each_flip() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        storage
            .albums()
            .set_monitored(library.album, false)
            .await
            .expect("unmonitor the album by hand");

        let sweep = cutoff_sweep(&storage, &library.subjects(), 500).await;

        let mut events = Vec::new();
        for subject in library.subjects() {
            events.push(swept_events(&storage, subject).await);
        }
        assert_eq!(
            (
                library.subjects()[..3].to_vec(),
                [false; 4],
                vec![
                    vec![swept(500, &sweep.sweep_id)],
                    vec![swept(500, &sweep.sweep_id)],
                    vec![swept(500, &sweep.sweep_id)],
                    Vec::new(),
                ],
            ),
            (
                sweep.unmonitored.clone(),
                monitored(&storage, &library).await,
                events,
            ),
            "the movie, episode and season flip with one cutoff_sweep event carrying the \
             sweep id; the album unmonitored by hand records nothing",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn each_cutoff_sweep_records_a_new_id() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;

        let first = cutoff_sweep(&storage, &[ActivitySubject::Movie(library.movie)], 500).await;
        let second = cutoff_sweep(&storage, &[ActivitySubject::Album(library.album)], 600).await;
        let empty = cutoff_sweep(&storage, &[ActivitySubject::Movie(library.movie)], 700).await;

        let is_hex_id = |id: &str| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit());
        assert_eq!(
            (
                true,
                vec![swept(600, &second.sweep_id)],
                Vec::<ActivitySubject>::new(),
            ),
            (
                is_hex_id(&first.sweep_id)
                    && is_hex_id(&second.sweep_id)
                    && first.sweep_id != second.sweep_id,
                swept_events(&storage, ActivitySubject::Album(library.album)).await,
                empty.unmonitored,
            ),
            "each sweep has its own 16-hex-digit id, and a sweep finding nothing \
             monitored flips nothing",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_undo_recipe_monitors_again_only_what_the_sweep_still_holds() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        let undone = cutoff_sweep(&storage, &library.subjects()[..3], 500).await;
        cutoff_sweep(&storage, &[ActivitySubject::Album(library.album)], 600).await;
        storage
            .movies()
            .set_monitored(library.movie, true)
            .await
            .expect("monitor the movie again");
        storage
            .movies()
            .set_monitored(library.movie, false)
            .await
            .expect("unmonitor the movie by hand");

        let mut tx = storage
            .pool()
            .write()
            .begin()
            .await
            .expect("begin the undo");
        for step in undo_recipe(&undone.sweep_id) {
            sqlx::query(sqlx::AssertSqlSafe(step))
                .execute(&mut *tx)
                .await
                .expect("undo step");
        }
        tx.commit().await.expect("commit the undo");

        assert_eq!(
            [false, true, true, false],
            monitored(&storage, &library).await,
            "the undo monitors the sweep's episode and season again; the movie the \
             operator changed since and the other sweep's album stay unmonitored",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_search_outcome_is_recorded_for_each_kind_of_subject_and_read_back() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        let outcome = TargetSearchOutcome::AllIdentityRejected {
            candidates: 4,
            sample_titles: vec!["Animals Live 1977".to_owned()],
        };

        let mut written = Vec::new();
        let mut read_back = Vec::new();
        for subject in library.subjects() {
            written.push(record_outcome(&storage, subject, &outcome, 700).await);
            read_back.push(latest_outcome(&storage, &[subject]).await);
        }

        assert_eq!(
            (
                vec![true; 4],
                library
                    .subjects()
                    .map(|subject| Some(stored(subject, 700, outcome.clone())))
                    .to_vec(),
            ),
            (written, read_back),
            "each subject keeps the outcome recorded for it",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn every_outcome_of_a_kind_reads_back_by_id_and_no_other_subjects() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        let outcome = TargetSearchOutcome::AllBlocklisted { candidates: 2 };
        for subject in library.subjects() {
            record_outcome(&storage, subject, &outcome, 700).await;
        }
        let events = storage.activity_events();

        let albums = events
            .search_outcomes(ActivitySubjectKind::Album, &[library.album, 9_999])
            .await
            .expect("the album outcomes read back");
        let movies = events
            .search_outcomes(ActivitySubjectKind::Movie, &[library.movie])
            .await
            .expect("the movie outcomes read back");
        let others = events
            .search_outcomes(ActivitySubjectKind::Album, &[9_999])
            .await
            .expect("no outcome reads back");

        assert!(others.is_empty(), "only the asked ids are answered for");
        assert_eq!(
            (
                HashMap::from([(
                    library.album,
                    stored(ActivitySubject::Album(library.album), 700, outcome.clone()),
                )]),
                HashMap::from([(
                    library.movie,
                    stored(ActivitySubject::Movie(library.movie), 700, outcome),
                )]),
            ),
            (albums, movies),
            "each kind reads only its own subjects' outcomes, keyed by their ids",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_same_reason_again_writes_nothing_and_keeps_when_it_began() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        let movie = ActivitySubject::Movie(library.movie);
        record_outcome(
            &storage,
            movie,
            &TargetSearchOutcome::AllBlocklisted { candidates: 2 },
            700,
        )
        .await;

        let written = record_outcome(
            &storage,
            movie,
            &TargetSearchOutcome::AllBlocklisted { candidates: 3 },
            900,
        )
        .await;

        assert_eq!(
            (
                false,
                vec![search_outcome(700, "all_blocklisted")],
                Some(stored(
                    movie,
                    700,
                    TargetSearchOutcome::AllBlocklisted { candidates: 2 }
                )),
            ),
            (
                written,
                for_subject(&storage, movie).await,
                latest_outcome(&storage, &[movie]).await,
            ),
            "a search ending the same way leaves the first row of that outcome alone",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_search_that_missed_other_sources_ends_another_way_and_reads_them_back() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        let album = ActivitySubject::Album(library.album);
        let missed = SourceNames::new(["The Pirate Bay"]);
        let unavailable = TargetSearchOutcome::SourcesUnavailable {
            sources: SourceNames::new(["The Pirate Bay", "slskd"]),
        };

        let written = vec![
            record_outcome(&storage, album, &TargetSearchOutcome::NoResults, 700).await,
            record_end(
                &storage,
                album,
                &SearchEnd::new(TargetSearchOutcome::NoResults, missed.clone()),
                800,
            )
            .await,
            record_end(
                &storage,
                album,
                &SearchEnd::new(TargetSearchOutcome::NoResults, missed.clone()),
                900,
            )
            .await,
        ];
        let missing = latest_outcome(&storage, &[album]).await;
        record_outcome(&storage, album, &unavailable, 1000).await;

        assert_eq!(
            (
                vec![true, true, false],
                Some(StoredSearchOutcome {
                    subject: album,
                    at: at(800),
                    outcome: TargetSearchOutcome::NoResults,
                    missed,
                }),
                Some(stored(album, 1000, unavailable)),
            ),
            (written, missing, latest_outcome(&storage, &[album]).await),
            "a found-nothing search that missed other sources is written, its sources read back, \
             one missing the same ones is not, and one no source could answer reads back the \
             sources it names",
        );
        storage.close().await;
    }

    // Another writer holds the write lock while the searches end, so each
    // passes the read-pool check before any of them writes: the check inside
    // the transaction is what keeps every search after the first from writing.
    #[tokio::test]
    async fn searches_ending_the_same_way_together_write_one_outcome() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        let movie = ActivitySubject::Movie(library.movie);
        let outcome = TargetSearchOutcome::NoResults;
        let writer = storage
            .pool()
            .begin_immediate()
            .await
            .expect("another writer takes the write lock");
        let other_writer_finishes = async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            writer.commit().await.expect("the other writer commits");
        };

        let (written, ()) = tokio::join!(
            async {
                tokio::join!(
                    record_outcome(&storage, movie, &outcome, 700),
                    record_outcome(&storage, movie, &outcome, 701),
                    record_outcome(&storage, movie, &outcome, 702),
                    record_outcome(&storage, movie, &outcome, 703),
                )
            },
            other_writer_finishes,
        );

        let rows = for_subject(&storage, movie).await;
        assert_eq!(
            (1, 1),
            (
                [written.0, written.1, written.2, written.3]
                    .into_iter()
                    .filter(|&wrote| wrote)
                    .count(),
                rows.len(),
            ),
            "only the first of the searches writes, and the subject keeps one row: {rows:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_new_reason_replaces_the_subjects_outcome() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        let album = ActivitySubject::Album(library.album);
        auto_unmonitor(&storage, album, 600).await;
        record_outcome(&storage, album, &TargetSearchOutcome::NoResults, 700).await;
        let grabbed = TargetSearchOutcome::Grabbed {
            candidates: 1,
            release_title: "Pink Floyd - Animals (1977) [FLAC]".to_owned(),
        };

        let written = record_outcome(&storage, album, &grabbed, 900).await;

        assert_eq!(
            (
                true,
                vec![auto_unmonitored(600), search_outcome(900, "grabbed")],
                Some(stored(album, 900, grabbed)),
            ),
            (
                written,
                for_subject(&storage, album).await,
                latest_outcome(&storage, &[album]).await,
            ),
            "the older outcome goes; the subject's other events stay",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_no_capable_client_outcome_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        let movie = ActivitySubject::Movie(library.movie);
        let outcome = TargetSearchOutcome::NoCapableClient { candidates: 3 };

        let written = record_outcome(&storage, movie, &outcome, 700).await;

        assert_eq!(
            (
                true,
                vec![search_outcome(700, "no_capable_client")],
                Some(stored(movie, 700, outcome)),
            ),
            (
                written,
                for_subject(&storage, movie).await,
                latest_outcome(&storage, &[movie]).await,
            ),
            "the outcome is stored under its own reason and reads back with its count",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_outcome_for_an_absent_subject_writes_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let absent = ActivitySubject::Season(9_999);

        let written =
            record_outcome(&storage, absent, &TargetSearchOutcome::SearchError, 700).await;

        assert_eq!(
            (false, Vec::<StoredEvent>::new(), None),
            (
                written,
                for_subject(&storage, absent).await,
                latest_outcome(&storage, &[absent]).await,
            ),
            "no row is left for a later subject that takes the id",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_newer_of_an_episodes_and_its_seasons_outcomes_is_read() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        let episode = ActivitySubject::Episode(library.episode);
        let season = ActivitySubject::Season(library.season);
        record_outcome(&storage, episode, &TargetSearchOutcome::NoResults, 700).await;
        record_outcome(
            &storage,
            season,
            &TargetSearchOutcome::AllJudged { candidates: 2 },
            700,
        )
        .await;
        let season_newer = latest_outcome(&storage, &[episode, season]).await;
        record_outcome(&storage, episode, &TargetSearchOutcome::Unreached, 800).await;

        assert_eq!(
            (
                Some(stored(
                    season,
                    700,
                    TargetSearchOutcome::AllJudged { candidates: 2 }
                )),
                Some(stored(episode, 800, TargetSearchOutcome::Unreached)),
            ),
            (
                season_newer,
                latest_outcome(&storage, &[episode, season]).await,
            ),
            "the outcome written last wins, whichever subject it is on",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_search_outcome_leaves_a_movie_unmonitored_by_cider() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        let movie = ActivitySubject::Movie(library.movie);
        auto_unmonitor(&storage, movie, 600).await;

        record_outcome(&storage, movie, &TargetSearchOutcome::NoResults, 700).await;

        assert!(
            stopped_by_cider(&storage, library.movie).await,
            "only auto_unmonitored and remonitored events count",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_albums_last_moved_in_the_window_are_read_by_their_newest_move() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = library(&storage).await;
        let moved_in_the_window = library.album;
        let moved_at_its_oldest_end = album(&storage, library.artist, "Meddle").await;
        let moved_before_it = album(&storage, library.artist, "Obscured by Clouds").await;
        let moved_again_after_it = album(&storage, library.artist, "Wish You Were Here").await;
        let replaced_in_it = album(&storage, library.artist, "The Wall").await;
        settle(&storage, moved_in_the_window, &moved(), 300).await;
        settle(&storage, moved_in_the_window, &moved(), 500).await;
        settle(&storage, moved_at_its_oldest_end, &moved(), 200).await;
        settle(&storage, moved_before_it, &moved(), 150).await;
        settle(&storage, moved_again_after_it, &moved(), 400).await;
        settle(&storage, moved_again_after_it, &moved(), 700).await;
        let replaced = CopySettled::Replaced {
            replaced: "/music/a.flac".to_owned(),
            kept: "/music/b.flac".to_owned(),
        };
        settle(&storage, replaced_in_it, &replaced, 400).await;

        let read = storage
            .activity_events()
            .albums_last_moved_between(at(200), at(600))
            .await
            .expect("the moved albums read");

        let mut expected = vec![moved_in_the_window, moved_at_its_oldest_end];
        expected.sort_unstable();
        assert_eq!(
            expected, read,
            "only the albums whose newest move falls in the window, both ends included, \
             and no album that was only replaced in it",
        );
        storage.close().await;
    }

    fn moved() -> CopySettled {
        CopySettled::Moved {
            from: "/music/Animals (1)/01.flac".to_owned(),
            to: "/music/Animals/01.flac".to_owned(),
        }
    }

    async fn settle(storage: &Storage, album: i64, settled: &CopySettled, secs: i64) {
        let mut tx = storage
            .pool()
            .begin_immediate()
            .await
            .expect("a write transaction");
        record_copy_settled(&mut tx, ActivitySubject::Album(album), settled, at(secs))
            .await
            .expect("the event is recorded");
        tx.commit().await.expect("the event commits");
    }

    mod lost_file {
        use cider_core::{
            EpisodeFile, MovieFile, MovieHistoryKind, QualityTier, TrackFile, TrackHistoryKind,
        };

        use crate::error::StorageError;
        use crate::repo::{
            NewEpisodeFile, NewMovieFile, NewMovieHistory, NewTrack, NewTrackFile, NewTrackHistory,
            OnDelete,
        };
        use crate::test_util::{TestStorage, at, storage};

        use super::{
            ActivitySubject, Library, Storage, TargetSearchOutcome, auto_unmonitor, cutoff_sweep,
            latest_outcome, library, monitored, record_outcome, stored,
        };

        #[tokio::test]
        async fn a_lost_file_brings_back_each_kind_of_subject_cider_unmonitored_at_its_cutoff() {
            let TestStorage { storage, dir: _dir } = storage().await;
            let library = library(&storage).await;
            for subject in library.subjects() {
                auto_unmonitor(&storage, subject, 500).await;
            }

            lose_every_file(&storage, &library).await;

            assert_eq!(
                [true; 4],
                monitored(&storage, &library).await,
                "the movie, the episode, its season and the album are wanted again"
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn a_lost_file_brings_back_what_a_cutoff_sweep_unmonitored() {
            let TestStorage { storage, dir: _dir } = storage().await;
            let library = library(&storage).await;
            cutoff_sweep(&storage, &library.subjects(), 500).await;

            lose_every_file(&storage, &library).await;

            assert_eq!(
                [true; 4],
                monitored(&storage, &library).await,
                "what the sweep unmonitored is wanted again once its file is lost"
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn a_lost_file_leaves_an_album_its_discography_leaves_out_unmonitored() {
            let TestStorage { storage, dir: _dir } = storage().await;
            let library = library(&storage).await;
            for subject in library.subjects() {
                auto_unmonitor(&storage, subject, 500).await;
            }
            sqlx::query("UPDATE albums SET left_out_of_discography = 1 WHERE id = ?1")
                .bind(library.album)
                .execute(storage.pool().write())
                .await
                .expect("the re-check marks the album left out");

            lose_every_file(&storage, &library).await;

            assert_eq!(
                [true, true, true, false],
                monitored(&storage, &library).await,
                "the movie, the episode and its season are wanted again; the album the \
                 artist's discography leaves out is not"
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn a_lost_file_leaves_what_the_operator_unmonitored() {
            let TestStorage { storage, dir: _dir } = storage().await;
            let library = library(&storage).await;
            set_monitored_by_hand(&storage, &library, false).await;

            lose_every_file(&storage, &library).await;

            assert_eq!(
                [false; 4],
                monitored(&storage, &library).await,
                "what the operator unmonitored stays unmonitored after its file is lost"
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn a_lost_file_leaves_what_the_operator_unmonitored_after_cider_did() {
            let TestStorage { storage, dir: _dir } = storage().await;
            let library = library(&storage).await;
            for subject in library.subjects() {
                auto_unmonitor(&storage, subject, 500).await;
            }
            set_monitored_by_hand(&storage, &library, true).await;
            set_monitored_by_hand(&storage, &library, false).await;

            lose_every_file(&storage, &library).await;

            assert_eq!(
                [false; 4],
                monitored(&storage, &library).await,
                "the operator's monitoring since is newer than cider's unmonitor"
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn a_file_lost_beside_another_keeps_its_movie_unmonitored() {
            let TestStorage { storage, dir: _dir } = storage().await;
            let library = library(&storage).await;
            auto_unmonitor(&storage, ActivitySubject::Movie(library.movie), 500).await;
            let files = storage.movie_files();
            files
                .insert(&movie_file(library.movie, "/library/movies/kept.mkv"))
                .await
                .expect("the kept file");
            let lost = files
                .insert(&movie_file(library.movie, "/library/movies/lost.mkv"))
                .await
                .expect("the lost file");

            files
                .delete_vanished(lost.id, &lost.path, library.movie, at(600))
                .await
                .expect("retire the lost file");

            assert!(
                !monitored(&storage, &library).await[0],
                "the movie still has a file, so nothing is lost"
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn a_lost_file_forgets_the_search_made_while_it_was_held() {
            for loss in [
                Loss::Vanished,
                Loss::Deleted(None),
                Loss::Deleted(Some(OnDelete::GetAnother(None))),
            ] {
                let TestStorage { storage, dir: _dir } = storage().await;
                let library = library(&storage).await;
                let nothing = TargetSearchOutcome::NoResults;
                for subject in library.subjects() {
                    record_outcome(&storage, subject, &nothing, 500).await;
                }

                lose_every_file_by(&storage, &library, loss).await;

                let mut forgotten = Vec::new();
                let mut since = Vec::new();
                for subject in library.subjects() {
                    forgotten.push(latest_outcome(&storage, &[subject]).await);
                    record_outcome(&storage, subject, &nothing, 900).await;
                    since.push(latest_outcome(&storage, &[subject]).await);
                }
                assert_eq!(
                    (
                        vec![None; 4],
                        library
                            .subjects()
                            .map(|subject| Some(stored(subject, 900, nothing.clone())))
                            .to_vec(),
                    ),
                    (forgotten, since),
                    "{loss:?}: how a search ended while the file was held says nothing of the \
                     file that is missing now, and the next search is kept though it ends the \
                     same way",
                );
                storage.close().await;
            }
        }

        #[tokio::test]
        async fn a_file_lost_beside_another_keeps_how_its_movie_was_searched() {
            for loss in [
                Loss::Vanished,
                Loss::Deleted(Some(OnDelete::GetAnother(None))),
            ] {
                let TestStorage { storage, dir: _dir } = storage().await;
                let library = library(&storage).await;
                let movie = ActivitySubject::Movie(library.movie);
                record_outcome(&storage, movie, &TargetSearchOutcome::NoResults, 500).await;
                storage
                    .movie_files()
                    .insert(&movie_file(library.movie, "/library/movies/kept.mkv"))
                    .await
                    .expect("the kept file");

                lose_every_file_by(&storage, &library, loss).await;

                assert_eq!(
                    Some(stored(movie, 500, TargetSearchOutcome::NoResults)),
                    latest_outcome(&storage, &[movie]).await,
                    "{loss:?}: the movie still holds a file, so its last search still speaks of it"
                );
                storage.close().await;
            }
        }

        #[derive(Debug, Clone, Copy)]
        enum Loss {
            Vanished,
            Deleted(Option<OnDelete<'static>>),
        }

        async fn lose_every_file(storage: &Storage, library: &Library) {
            lose_every_file_by(storage, library, Loss::Vanished).await;
        }

        async fn lose_every_file_by(storage: &Storage, library: &Library, loss: Loss) {
            let movie_file = storage
                .movie_files()
                .insert(&movie_file(library.movie, "/library/movies/movie.mkv"))
                .await
                .expect("movie file");
            let episode_file = storage
                .episode_files()
                .create(&NewEpisodeFile {
                    path: "/library/tv/episode.mkv".to_owned(),
                    size_bytes: 1,
                    quality: None,
                    parsed: None,
                    imported_at: at(400),
                    grab_id: None,
                })
                .await
                .expect("episode file");
            storage
                .episode_files()
                .attach(episode_file.id, &[library.episode])
                .await
                .expect("attach the episode");
            let track = storage
                .tracks()
                .create(&NewTrack {
                    album_id: library.album,
                    mb_id: None,
                    disc_number: 1,
                    track_number: 1,
                    title: "Pigs on the Wing".to_owned(),
                    duration_ms: None,
                })
                .await
                .expect("track");
            let track_file = storage
                .track_files()
                .insert(&NewTrackFile {
                    track_id: track.id,
                    path: "/library/music/track.flac".to_owned(),
                    size_bytes: 1,
                    quality: None,
                    parsed: None,
                    imported_at: at(400),
                    grab_id: None,
                })
                .await
                .expect("track file");

            let retired = match loss {
                Loss::Vanished => [
                    storage
                        .movie_files()
                        .delete_vanished(movie_file.id, &movie_file.path, library.movie, at(600))
                        .await,
                    storage
                        .episode_files()
                        .delete_vanished(episode_file.id, &episode_file.path, at(600))
                        .await,
                    storage
                        .track_files()
                        .delete_vanished(track_file.id, &track_file.path, track.id, at(600))
                        .await,
                ],
                Loss::Deleted(asked) => {
                    delete_each(storage, (&movie_file, &episode_file, &track_file), asked).await
                }
            }
            .map(|matched| matched.expect("the file's row goes"));
            assert_eq!([true; 3], retired, "each file row is retired");
        }

        async fn delete_each(
            storage: &Storage,
            (movie, episode, track): (&MovieFile, &EpisodeFile, &TrackFile),
            asked: Option<OnDelete<'_>>,
        ) -> [Result<bool, StorageError>; 3] {
            let movie_row = NewMovieHistory {
                movie_id: movie.movie_id,
                event: MovieHistoryKind::Deleted,
                detail: None,
                created_at: at(600),
            };
            let track_row = NewTrackHistory {
                track_id: track.track_id,
                kind: TrackHistoryKind::Deleted,
                release_title: None,
                created_at: at(600),
            };
            [
                storage
                    .movie_files()
                    .delete_recorded(movie.id, &movie.path, None, &movie_row, asked)
                    .await,
                storage
                    .episode_files()
                    .delete_recorded(episode.id, &episode.path, None, &[], asked)
                    .await,
                storage
                    .track_files()
                    .delete_recorded(track.id, &track.path, None, &track_row, asked)
                    .await,
            ]
        }

        fn movie_file(movie_id: i64, path: &str) -> NewMovieFile {
            NewMovieFile {
                movie_id,
                path: path.to_owned(),
                size_bytes: 1,
                quality: QualityTier::WebDl1080p,
                added_at: at(400),
                grab_id: None,
            }
        }

        // Write every subject's flag the way an operator's edit does: no
        // `auto_unmonitored` event, and the trigger's `remonitored` when on.
        async fn set_monitored_by_hand(storage: &Storage, library: &Library, on: bool) {
            for subject in library.subjects() {
                let sql = match subject {
                    ActivitySubject::Movie(_) => "UPDATE movies SET monitored = ?1 WHERE id = ?2",
                    ActivitySubject::Episode(_) => {
                        "UPDATE episodes SET monitored = ?1 WHERE id = ?2"
                    }
                    ActivitySubject::Season(_) => "UPDATE seasons SET monitored = ?1 WHERE id = ?2",
                    ActivitySubject::Album(_) => "UPDATE albums SET monitored = ?1 WHERE id = ?2",
                };
                sqlx::query(sql)
                    .bind(on)
                    .bind(subject.id())
                    .execute(storage.pool().write())
                    .await
                    .expect("set monitored by hand");
            }
        }
    }

    fn auto_unmonitored(secs: i64) -> StoredEvent {
        StoredEvent {
            at: secs,
            kind: "auto_unmonitored".to_owned(),
            reason: "cutoff_reached".to_owned(),
        }
    }

    fn search_outcome(secs: i64, reason: &str) -> StoredEvent {
        StoredEvent {
            at: secs,
            kind: "search_outcome".to_owned(),
            reason: reason.to_owned(),
        }
    }

    fn stored(
        subject: ActivitySubject,
        secs: i64,
        outcome: TargetSearchOutcome,
    ) -> StoredSearchOutcome {
        StoredSearchOutcome {
            subject,
            at: at(secs),
            outcome,
            missed: SourceNames::default(),
        }
    }

    async fn record_outcome(
        storage: &Storage,
        subject: ActivitySubject,
        outcome: &TargetSearchOutcome,
        secs: i64,
    ) -> bool {
        record_end(
            storage,
            subject,
            &SearchEnd::new(outcome.clone(), SourceNames::default()),
            secs,
        )
        .await
    }

    async fn record_end(
        storage: &Storage,
        subject: ActivitySubject,
        end: &SearchEnd,
        secs: i64,
    ) -> bool {
        storage
            .activity_events()
            .record_search_outcome(subject, end, at(secs))
            .await
            .expect("record a search outcome")
    }

    async fn latest_outcome(
        storage: &Storage,
        subjects: &[ActivitySubject],
    ) -> Option<StoredSearchOutcome> {
        storage
            .activity_events()
            .latest_search_outcome(subjects)
            .await
            .expect("read the latest search outcome")
    }

    async fn auto_unmonitor(storage: &Storage, subject: ActivitySubject, secs: i64) -> bool {
        storage
            .activity_events()
            .auto_unmonitor(subject, AutoUnmonitorReason::CutoffReached, at(secs))
            .await
            .expect("auto-unmonitor")
    }

    fn swept(secs: i64, sweep_id: &str) -> SweptEvent {
        SweptEvent {
            at: secs,
            kind: "auto_unmonitored".to_owned(),
            reason: "cutoff_sweep".to_owned(),
            sweep_id: Some(sweep_id.to_owned()),
        }
    }

    async fn cutoff_sweep(
        storage: &Storage,
        subjects: &[ActivitySubject],
        secs: i64,
    ) -> CutoffSweep {
        storage
            .activity_events()
            .cutoff_sweep(subjects, at(secs))
            .await
            .expect("cutoff sweep")
    }

    async fn swept_events(storage: &Storage, subject: ActivitySubject) -> Vec<SweptEvent> {
        sqlx::query_as(
            "SELECT at, kind, reason, json_extract(detail, '$.sweep_id') AS sweep_id
             FROM activity_event
             WHERE subject_kind = ?1 AND subject_id = ?2
             ORDER BY id",
        )
        .bind(subject.kind().as_str())
        .bind(subject.id())
        .fetch_all(storage.pool().read())
        .await
        .expect("events of a subject with their sweep id")
    }

    // An operator runs this file through `sqlite3 -bail` to undo one cutoff sweep: the statements between its `BEGIN;` and `COMMIT;`, one per line, with the sweep id filled in.
    fn undo_recipe(sweep_id: &str) -> Vec<String> {
        const RECIPE: &str = include_str!("../../../../examples/sql/undo-cutoff-sweep.sql");
        const PLACEHOLDER: &str = "<sweep-id>";
        RECIPE
            .lines()
            .skip_while(|line| *line != "BEGIN;")
            .skip(1)
            .take_while(|line| *line != "COMMIT;")
            .map(|line| line.replace(PLACEHOLDER, sweep_id))
            .collect()
    }

    async fn for_subject(storage: &Storage, subject: ActivitySubject) -> Vec<StoredEvent> {
        sqlx::query_as(
            "SELECT at, kind, reason FROM activity_event
             WHERE subject_kind = ?1 AND subject_id = ?2
             ORDER BY id",
        )
        .bind(subject.kind().as_str())
        .bind(subject.id())
        .fetch_all(storage.pool().read())
        .await
        .expect("events of a subject")
    }

    // A season flipped alone, its episodes left as they are.
    async fn set_season_flag(storage: &Storage, season: i64, monitored: bool) {
        sqlx::query("UPDATE seasons SET monitored = ?2 WHERE id = ?1")
            .bind(season)
            .bind(monitored)
            .execute(storage.pool().write())
            .await
            .expect("season flag");
    }

    async fn events_of(storage: &Storage, library: &Library) -> Vec<Vec<StoredEvent>> {
        let mut events = Vec::new();
        for subject in library.subjects() {
            events.push(for_subject(storage, subject).await);
        }
        events
    }

    async fn stopped_by_cider(storage: &Storage, movie_id: i64) -> bool {
        storage
            .activity_events()
            .auto_unmonitored(ActivitySubjectKind::Movie, &[movie_id])
            .await
            .expect("auto-unmonitored read")
            == [movie_id]
    }

    async fn monitored(storage: &Storage, library: &Library) -> [bool; 4] {
        [
            storage
                .movies()
                .by_id(library.movie)
                .await
                .expect("read movie")
                .expect("movie row")
                .movie
                .monitored,
            storage
                .episodes()
                .by_id(library.episode)
                .await
                .expect("read episode")
                .expect("episode row")
                .monitored,
            storage
                .seasons()
                .by_id(library.season)
                .await
                .expect("read season")
                .expect("season row")
                .monitored,
            storage
                .albums()
                .by_id(library.album)
                .await
                .expect("read album")
                .expect("album row")
                .monitored,
        ]
    }

    async fn library(storage: &Storage) -> Library {
        let movie = movie(storage).await;
        let (series, season, episode) = series(storage).await;
        let placement =
            Placement::on_seeded_profile(storage, MediaType::Music, "/library/music").await;
        let artist = storage
            .artists()
            .create(&test_util::new_artist(
                "Pink Floyd",
                placement,
                SEEDED_METADATA_PROFILE,
            ))
            .await
            .expect("artist")
            .id;
        let album = album(storage, artist, "Animals").await;
        Library {
            movie,
            series,
            season,
            episode,
            artist,
            album,
        }
    }

    async fn movie(storage: &Storage) -> i64 {
        let placement =
            Placement::on_seeded_profile(storage, MediaType::Movies, "/library/movies").await;
        storage
            .movies()
            .create(&NewMovie {
                year: Some(1999),
                ..test_util::new_movie(550, "Fight Club", placement)
            })
            .await
            .expect("movie")
            .id
    }

    async fn series(storage: &Storage) -> (i64, i64, i64) {
        let placement = Placement::on_seeded_profile(storage, MediaType::Tv, "/library/tv").await;
        let series = storage
            .series()
            .create(&NewSeries {
                year: Some(2008),
                status: SeriesStatus::Ended,
                ..test_util::new_series(81_189, "Breaking Bad", placement)
            })
            .await
            .expect("series")
            .id;
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: series,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season")
            .id;
        let episode = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series,
                season_id: season,
                number: 1,
                absolute_number: Some(1),
                title: None,
                aired_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("episode")
            .id;
        (series, season, episode)
    }

    async fn album(storage: &Storage, artist_id: i64, title: &str) -> i64 {
        storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("album")
            .id
    }
}
