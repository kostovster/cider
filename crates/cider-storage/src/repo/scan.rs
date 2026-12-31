//! First-run library-scan job state + review queue.
//!
//! [`ScanRunRepo`] backs the singleton `scan_run` row — the persisted job
//! status the engine drives and the `/api/library/scan` surface reads. The
//! singleton *is* the single-flight guard ([`ScanRunRepo::try_start`] wins only
//! when no scan is already `running`, via the rows-affected check) and its
//! `cursor` is the durable resume stamp.
//!
//! [`ScanReviewItemRepo`] backs `scan_review_item` — one row per unmatched
//! *match unit* (movie file / series directory / album directory),
//! keyed on the unit `path`. The `UNIQUE(path)` constraint makes a re-scan
//! idempotent and doubles as the per-unit resume record. A `no-match` unit is a
//! row with an empty `candidates` list.
//!
//! A row's `parsed_guess` is a [`ParsedGuess`] stored as JSON; `cursor` and
//! `candidates` are opaque JSON TEXT whose shape the API and the scan own. All
//! timestamps are i64 Unix seconds supplied by the caller.

use cider_core::MediaType;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

/// A scan run's lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanPhase {
    /// No scan has run yet.
    Idle,
    /// A scan is in flight (the single-flight guard's held state).
    Running,
    /// The scan finished walking every unit.
    Completed,
    /// A stored run that was stopped before it finished; no run ends this way.
    Cancelled,
    /// The scan hit a terminal error.
    Failed,
}

impl ScanPhase {
    /// The stored `scan_run.state` string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    fn parse(stored: &str) -> Result<Self, StorageError> {
        [
            Self::Idle,
            Self::Running,
            Self::Completed,
            Self::Cancelled,
            Self::Failed,
        ]
        .into_iter()
        .find(|state| state.as_str() == stored)
        .ok_or_else(|| StorageError::MalformedData(format!("unknown scan_run state {stored:?}")))
    }
}

/// How a scan run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanEnd {
    /// The scan finished walking every unit.
    Completed,
    /// The scan hit a terminal error.
    Failed,
}

impl From<ScanEnd> for ScanPhase {
    fn from(end: ScanEnd) -> Self {
        match end {
            ScanEnd::Completed => Self::Completed,
            ScanEnd::Failed => Self::Failed,
        }
    }
}

/// The persisted scan-job status — the singleton `scan_run` row.
///
/// Pure DTO: public fields per the DTO exception to *Encapsulate struct data*.
/// `cursor` is the opaque JSON resume stamp the API owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanRun {
    pub state: ScanPhase,
    /// When the current/last run started, Unix seconds, or `None`.
    pub started_at: Option<i64>,
    /// When the current/last run finished, Unix seconds, or `None`.
    pub finished_at: Option<i64>,
    /// Opaque JSON resume stamp (`{root_folder_id, after, pending}`), or `None`.
    pub cursor: Option<String>,
    /// Match units enumerated so far this run.
    pub total_seen: i64,
    /// Units auto-adopted this run.
    pub confident: i64,
    /// Units this run could not match confidently (`NeedsReview` verdicts);
    /// no-match units are counted in `no_match`.
    pub needs_review: i64,
    /// Units that matched nothing this run.
    pub no_match: i64,
    /// Albums whose songs this run brought into their folder and under their
    /// names.
    pub tidied_albums: i64,
    /// Songs this run wrote cider's own names into.
    pub named_songs: i64,
    /// A terminal error message when `state = 'failed'`, else `None`.
    pub error: Option<String>,
    /// Last write time, Unix seconds, or `None`.
    pub updated_at: Option<i64>,
}

/// The per-run counter deltas [`ScanRunRepo::add_progress`] folds into the row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanProgress {
    /// Match units enumerated this tick.
    pub total_seen: i64,
    /// Units auto-adopted this tick.
    pub confident: i64,
    /// Units this tick could not match confidently (`NeedsReview` verdicts);
    /// no-match units are counted in `no_match`.
    pub needs_review: i64,
    /// Units that matched nothing this tick.
    pub no_match: i64,
}

/// One review row — the record of one unmatched unit. A `pending` row is on the
/// review queue.
///
/// Pure DTO. `candidates` is an opaque JSON blob the API (de)serialises;
/// `candidates = "[]"` marks a no-match unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanReviewItem {
    /// Surrogate primary key.
    pub id: i64,
    /// The library the unit belongs to.
    pub media_type: ReviewMedia,
    /// The match-unit key: movie file / series directory / album directory.
    pub path: String,
    /// The name the scan parsed from the unit, or `None`.
    pub parsed_guess: Option<ParsedGuess>,
    /// Opaque JSON of the ranked `NeedsReview` candidates; `"[]"` for a
    /// no-match unit.
    pub candidates: String,
    pub state: ReviewStatus,
    /// When the row was enqueued, Unix seconds.
    pub created_at: i64,
    /// When the row was last resolved, Unix seconds, or `None` when it never
    /// was; a pending row holds one once its adoption is undone.
    pub resolved_at: Option<i64>,
    /// The last refused Apply of the row, or `None` when none was refused.
    pub last_refusal: Option<ReviewRefusal>,
}

impl ScanReviewItem {
    /// Whether the unit was adopted and the library then lost every file of it:
    /// such a row is pending for the operator alone to decide.
    #[must_use]
    pub const fn is_adoption_undone(&self) -> bool {
        matches!(self.state, ReviewStatus::Pending) && self.resolved_at.is_some()
    }
}

/// A refused Apply of a review row.
///
/// Pure DTO.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRefusal {
    /// The refusal's operator sentence.
    pub message: String,
    /// When the Apply was refused, Unix seconds.
    pub refused_at: i64,
    /// The candidate id the refused Apply named.
    pub candidate_id: String,
    /// Opaque JSON of the files the Apply left out, each with its cause; `"[]"`
    /// when the refusal names no file.
    pub files: String,
    /// Whether a retry can clear the refusal: true for one that answered a `5xx`.
    pub retryable: bool,
}

/// Input to [`ScanReviewItemRepo::upsert`] — a newly-discovered unmatched unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewScanReviewItem {
    /// The library the unit belongs to.
    pub media_type: ReviewMedia,
    /// The match-unit key.
    pub path: String,
    /// The name the scan parsed from the unit, or `None`.
    pub parsed_guess: Option<ParsedGuess>,
    /// Opaque JSON of the ranked candidates; `"[]"` for a no-match unit.
    pub candidates: String,
    /// Enqueue time, Unix seconds.
    pub created_at: i64,
}

/// Where a review row stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewStatus {
    /// Awaiting a decision; the row is on the review queue.
    Pending,
    /// A candidate was adopted for the unit.
    Adopted,
    /// The unit was dismissed.
    Skipped,
}

impl ReviewStatus {
    /// The stored `scan_review_item.state` string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Adopted => "adopted",
            Self::Skipped => "skipped",
        }
    }

    fn parse(stored: &str) -> Result<Self, StorageError> {
        [Self::Pending, Self::Adopted, Self::Skipped]
            .into_iter()
            .find(|state| state.as_str() == stored)
            .ok_or_else(|| {
                StorageError::MalformedData(format!("unknown scan_review_item state {stored:?}"))
            })
    }
}

/// The library a review row's unit belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewMedia {
    /// A movie file.
    Movie,
    /// A series directory.
    Series,
    /// An artist and album directory.
    Music,
}

impl ReviewMedia {
    /// The stored `scan_review_item.media_type` string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Series => "series",
            Self::Music => "music",
        }
    }

    fn parse(stored: &str) -> Result<Self, StorageError> {
        [Self::Movie, Self::Series, Self::Music]
            .into_iter()
            .find(|media| media.as_str() == stored)
            .ok_or_else(|| {
                StorageError::MalformedData(format!(
                    "unknown scan_review_item media_type {stored:?}"
                ))
            })
    }
}

impl From<MediaType> for ReviewMedia {
    fn from(media: MediaType) -> Self {
        match media {
            MediaType::Movies => Self::Movie,
            MediaType::Tv => Self::Series,
            MediaType::Music => Self::Music,
        }
    }
}

impl From<ReviewMedia> for MediaType {
    fn from(media: ReviewMedia) -> Self {
        match media {
            ReviewMedia::Movie => Self::Movies,
            ReviewMedia::Series => Self::Tv,
            ReviewMedia::Music => Self::Music,
        }
    }
}

/// What a review row's `parsed_guess` column holds: the name the scan parsed
/// from the unit's files, by the library of its root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ParsedGuess {
    /// A movie file.
    Movie { title: String, year: Option<u16> },
    /// A TV episode file.
    Episode {
        series_title: String,
        season: u16,
        episode: u16,
        episode_title: Option<String>,
    },
    /// A music track file.
    Track {
        artist: String,
        album: String,
        album_year: Option<u16>,
        track_number: Option<u16>,
    },
}

impl ParsedGuess {
    /// The title the unit is named by: the movie's, the series' or the album's.
    #[must_use]
    pub fn title(&self) -> &str {
        match self {
            Self::Movie { title, .. } => title,
            Self::Episode { series_title, .. } => series_title,
            Self::Track { album, .. } => album,
        }
    }

    fn json(&self) -> String {
        let Ok(guess_json) = serde_json::to_string(self) else {
            unreachable!("invariant: a guess of string and number fields always serialises");
        };
        guess_json
    }
}

/// Persistence for the singleton `scan_run` row. The row is seeded by the
/// migration, so [`Self::get`] always resolves.
#[derive(Debug)]
pub struct ScanRunRepo<'a> {
    pool: &'a Pool,
}

impl<'a> ScanRunRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Read the current scan-job status. The singleton row is seeded by the
    /// migration, so this always returns a value.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] when the stored state is none of
    /// [`ScanPhase`]'s.
    pub async fn get(&self) -> Result<ScanRun, StorageError> {
        sqlx::query_as::<_, ScanRunRow>(
            "SELECT state, started_at, finished_at, cursor, total_seen, confident,
                    needs_review, no_match, tidied_albums, named_songs, error, updated_at
             FROM scan_run WHERE id = 1",
        )
        .fetch_one(self.pool.read())
        .await
        .map_err(StorageError::from)
        .and_then(ScanRunRow::into_run)
    }

    /// Single-flight guard: transition `idle`/`completed`/`cancelled`/`failed`
    /// → `running` and stamp `started_at`, ONLY when no scan is already
    /// `running`. Returns `true` when this caller won the guard, `false` when a
    /// scan was already running (the conditional-update rows-affected check).
    /// Winning also resets the per-run counters and clears the prior `error`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn try_start(&self, started_at: i64) -> Result<bool, StorageError> {
        let result = sqlx::query(
            "UPDATE scan_run
             SET state = 'running', started_at = ?1, finished_at = NULL, cursor = NULL,
                 total_seen = 0, confident = 0, needs_review = 0, no_match = 0,
                 tidied_albums = 0, named_songs = 0, error = NULL, updated_at = ?1
             WHERE id = 1 AND state <> 'running'",
        )
        .bind(started_at)
        .execute(self.pool.write())
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Overwrite the durable resume `cursor` (opaque JSON) and stamp
    /// `updated_at`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn save_cursor(&self, cursor: &str, updated_at: i64) -> Result<(), StorageError> {
        sqlx::query("UPDATE scan_run SET cursor = ?1, updated_at = ?2 WHERE id = 1")
            .bind(cursor)
            .bind(updated_at)
            .execute(self.pool.write())
            .await?;
        Ok(())
    }

    /// Fold one tick's counter deltas into the run summary and stamp
    /// `updated_at`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn add_progress(
        &self,
        progress: ScanProgress,
        updated_at: i64,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE scan_run
             SET total_seen = total_seen + ?1, confident = confident + ?2,
                 needs_review = needs_review + ?3, no_match = no_match + ?4,
                 updated_at = ?5
             WHERE id = 1",
        )
        .bind(progress.total_seen)
        .bind(progress.confident)
        .bind(progress.needs_review)
        .bind(progress.no_match)
        .bind(updated_at)
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Count one more album the run tidied up and stamp `updated_at`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn add_tidied_album(&self, updated_at: i64) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE scan_run SET tidied_albums = tidied_albums + 1, updated_at = ?1 WHERE id = 1",
        )
        .bind(updated_at)
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Count `songs` more songs the run wrote names into and stamp `updated_at`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn add_named_songs(&self, songs: u32, updated_at: i64) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE scan_run SET named_songs = named_songs + ?1, updated_at = ?2 WHERE id = 1",
        )
        .bind(songs)
        .bind(updated_at)
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// End the run as `end`, stamp `finished_at`, and record `error` when
    /// failing.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn finish(
        &self,
        end: ScanEnd,
        finished_at: i64,
        error: Option<&str>,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE scan_run
             SET state = ?1, finished_at = ?2, error = ?3, updated_at = ?2
             WHERE id = 1",
        )
        .bind(ScanPhase::from(end).as_str())
        .bind(finished_at)
        .bind(error)
        .execute(self.pool.write())
        .await?;
        Ok(())
    }
}

/// Persistence for the `scan_review_item` queue.
#[derive(Debug)]
pub struct ScanReviewItemRepo<'a> {
    pool: &'a Pool,
}

impl<'a> ScanReviewItemRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Enqueue an unmatched unit, keyed on its `path` and judged at `created_at`,
    /// and return the stored row. A pending row already at that path takes the
    /// new parse guess, candidates and judgement and keeps its `created_at`; an
    /// adopted or skipped row is left as it stands.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, [`StorageError::MalformedData`]
    /// or [`StorageError::Json`] for a stored value outside its type.
    pub async fn upsert(&self, item: &NewScanReviewItem) -> Result<ScanReviewItem, StorageError> {
        let guess_json = item.parsed_guess.as_ref().map(ParsedGuess::json);
        sqlx::query(
            "INSERT INTO scan_review_item
                 (media_type, path, parsed_guess, candidates, created_at, auto_judged_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(path) DO UPDATE SET
                 media_type = excluded.media_type,
                 parsed_guess = excluded.parsed_guess,
                 candidates = excluded.candidates,
                 auto_judged_at = excluded.created_at
             WHERE scan_review_item.state = 'pending'",
        )
        .bind(item.media_type.as_str())
        .bind(&item.path)
        .bind(guess_json)
        .bind(&item.candidates)
        .bind(item.created_at)
        .execute(self.pool.write())
        .await?;
        sqlx::query_as::<_, ScanReviewRow>(
            "SELECT id, media_type, path, parsed_guess, candidates, state,
                    created_at, resolved_at, last_refusal, last_refusal_at,
                    last_refusal_candidate, last_refusal_files, last_refusal_retryable
             FROM scan_review_item WHERE path = ?1",
        )
        .bind(&item.path)
        .fetch_one(self.pool.write())
        .await
        .map_err(StorageError::from)
        .and_then(ScanReviewRow::into_item)
    }

    /// The review row for a unit `path`, or `None`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] / [`StorageError::Json`] for a stored
    /// value outside its type.
    pub async fn by_path(&self, path: &str) -> Result<Option<ScanReviewItem>, StorageError> {
        sqlx::query_as::<_, ScanReviewRow>(
            "SELECT id, media_type, path, parsed_guess, candidates, state,
                    created_at, resolved_at, last_refusal, last_refusal_at,
                    last_refusal_candidate, last_refusal_files, last_refusal_retryable
             FROM scan_review_item WHERE path = ?1",
        )
        .bind(path)
        .fetch_optional(self.pool.read())
        .await
        .map_err(StorageError::from)
        .and_then(|row| row.map(ScanReviewRow::into_item).transpose())
    }

    /// The review row for a surrogate `id`, or `None`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure,
    /// [`StorageError::MalformedData`] for a stored state or library outside
    /// its type, or [`StorageError::Json`] for a stored guess that does not
    /// decode.
    pub async fn get(&self, id: i64) -> Result<Option<ScanReviewItem>, StorageError> {
        sqlx::query_as::<_, ScanReviewRow>(
            "SELECT id, media_type, path, parsed_guess, candidates, state,
                    created_at, resolved_at, last_refusal, last_refusal_at,
                    last_refusal_candidate, last_refusal_files, last_refusal_retryable
             FROM scan_review_item WHERE id = ?1",
        )
        .bind(id)
        .fetch_optional(self.pool.read())
        .await
        .map_err(StorageError::from)
        .and_then(|row| row.map(ScanReviewRow::into_item).transpose())
    }

    /// A bounded page of the pending review queue in enqueue (`id`) order: at
    /// most `limit` rows, skipping the first `offset`. Resolved rows are never
    /// listed.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] / [`StorageError::Json`] for a stored
    /// value outside its type.
    pub async fn list_pending(
        &self,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ScanReviewItem>, StorageError> {
        sqlx::query_as::<_, ScanReviewRow>(
            "SELECT id, media_type, path, parsed_guess, candidates, state,
                    created_at, resolved_at, last_refusal, last_refusal_at,
                    last_refusal_candidate, last_refusal_files, last_refusal_retryable
             FROM scan_review_item WHERE state = 'pending' ORDER BY id LIMIT ?1 OFFSET ?2",
        )
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
        .and_then(|rows| rows.into_iter().map(ScanReviewRow::into_item).collect())
    }

    /// The number of pending review rows — the review queue's total across all
    /// pages. Resolved rows are never counted.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn count_pending(&self) -> Result<u64, StorageError> {
        sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!: u32" FROM scan_review_item WHERE state = 'pending'"#
        )
        .fetch_one(self.pool.read())
        .await
        .map(u64::from)
        .map_err(StorageError::from)
    }

    /// Count the pending rows enqueued at or after `since` (Unix seconds).
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn count_pending_since(&self, since: i64) -> Result<u64, StorageError> {
        sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!: u32" FROM scan_review_item
               WHERE state = 'pending' AND created_at >= ?1"#,
            since,
        )
        .fetch_one(self.pool.read())
        .await
        .map(u64::from)
        .map_err(StorageError::from)
    }

    /// Count the rows decided (adopted or skipped) at or after `since` (Unix
    /// seconds).
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn count_resolved_since(&self, since: i64) -> Result<u64, StorageError> {
        sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!: u32" FROM scan_review_item
               WHERE state <> 'pending' AND resolved_at >= ?1"#,
            since,
        )
        .fetch_one(self.pool.read())
        .await
        .map(u64::from)
        .map_err(StorageError::from)
    }

    /// Resolve a pending review row to `state`, adopted or skipped, and stamp
    /// `resolved_at`. Returns `true` when this call resolved it, `false` when
    /// no pending row has that `id`; a row that is no longer pending is left as
    /// it stands.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn resolve(
        &self,
        id: i64,
        state: ReviewStatus,
        resolved_at: i64,
    ) -> Result<bool, StorageError> {
        debug_assert!(
            state != ReviewStatus::Pending,
            "precondition: a row resolves to adopted or skipped"
        );
        let result = sqlx::query(
            "UPDATE scan_review_item SET state = ?1, resolved_at = ?2
             WHERE id = ?3 AND state = 'pending'",
        )
        .bind(state.as_str())
        .bind(resolved_at)
        .bind(id)
        .execute(self.pool.write())
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Put back on the queue every adopted row among the units at `paths` of
    /// which the library records no file any more, its last refused Apply
    /// cleared, and return their paths. No other row changes; with none to put
    /// back nothing is written.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn reopen_undone(&self, paths: &[&str]) -> Result<Vec<String>, StorageError> {
        // A movie's unit is its file, any other a folder; `0` is the character after `/`, so the range holds what lies under it. The join is `CROSS` so that the units are gone through, not the queue.
        let undone = sqlx::query_scalar::<_, String>(
            "SELECT item.path FROM json_each(?1) AS unit
             CROSS JOIN scan_review_item AS item ON item.path = unit.value
             WHERE item.state = 'adopted'
               AND NOT EXISTS (SELECT 1 FROM movie_files AS file WHERE file.path = item.path)
               AND NOT EXISTS (SELECT 1 FROM episode_files AS file
                                WHERE item.path || '/' < file.path AND file.path < item.path || '0')
               AND NOT EXISTS (SELECT 1 FROM track_files AS file
                                WHERE item.path || '/' < file.path AND file.path < item.path || '0')",
        )
        .bind(serde_json::to_string(paths)?)
        .fetch_all(self.pool.read())
        .await?;
        if undone.is_empty() {
            return Ok(undone);
        }
        // `resolved_at` stays: it is what tells such a row from one never decided.
        sqlx::query_scalar::<_, String>(
            "UPDATE scan_review_item
             SET state = 'pending', last_refusal = NULL, last_refusal_at = NULL,
                 last_refusal_candidate = NULL, last_refusal_files = NULL,
                 last_refusal_retryable = 0
             WHERE state = 'adopted' AND path IN (SELECT value FROM json_each(?1))
             RETURNING path",
        )
        .bind(serde_json::to_string(&undone)?)
        .fetch_all(self.pool.write())
        .await
        .map_err(StorageError::from)
    }

    /// Replace the parse guess and the candidates of pending row `id` with
    /// `parsed_guess` and `candidates` (opaque JSON), together. Returns `true`
    /// when this call replaced them, `false` when no pending row has that
    /// `id`; a row that is no longer pending is left as it stands.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn replace_candidates(
        &self,
        id: i64,
        parsed_guess: Option<&ParsedGuess>,
        candidates: &str,
    ) -> Result<bool, StorageError> {
        let guess_json = parsed_guess.map(ParsedGuess::json);
        let result = sqlx::query(
            "UPDATE scan_review_item SET parsed_guess = ?1, candidates = ?2
             WHERE id = ?3 AND state = 'pending'",
        )
        .bind(guess_json)
        .bind(candidates)
        .bind(id)
        .execute(self.pool.write())
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Record `refusal` as the last refused Apply of pending row `id`, replacing
    /// any earlier one; a row that is no longer pending, or no row, is left as it
    /// stands.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn record_refusal(
        &self,
        id: i64,
        refusal: &ReviewRefusal,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE scan_review_item SET last_refusal = ?1, last_refusal_at = ?2,
                    last_refusal_candidate = ?3, last_refusal_files = ?4,
                    last_refusal_retryable = ?5
             WHERE id = ?6 AND state = 'pending'",
        )
        .bind(&refusal.message)
        .bind(refusal.refused_at)
        .bind(&refusal.candidate_id)
        .bind(&refusal.files)
        .bind(refusal.retryable)
        .bind(id)
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// The ids of the pending `media_type` rows due a judgement, oldest first:
    /// no automatic judgement stamped them, or the last one before
    /// `judged_before` (Unix seconds). A row whose adoption is undone is never
    /// due.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn due_pending(
        &self,
        media_type: ReviewMedia,
        judged_before: i64,
    ) -> Result<Vec<i64>, StorageError> {
        sqlx::query_scalar::<_, i64>(
            "SELECT id FROM scan_review_item
             WHERE state = 'pending' AND resolved_at IS NULL AND media_type = ?1
               AND (auto_judged_at IS NULL OR auto_judged_at < ?2)
             ORDER BY created_at, id",
        )
        .bind(media_type.as_str())
        .bind(judged_before)
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// Row `id` while it is pending and due a judgement (no automatic one
    /// stamped it, or the last one before `judged_before`), or `None`. A row
    /// whose adoption is undone is never due.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] / [`StorageError::Json`] for a stored
    /// value outside its type.
    pub async fn due(
        &self,
        id: i64,
        judged_before: i64,
    ) -> Result<Option<ScanReviewItem>, StorageError> {
        sqlx::query_as::<_, ScanReviewRow>(
            "SELECT id, media_type, path, parsed_guess, candidates, state,
                    created_at, resolved_at, last_refusal, last_refusal_at,
                    last_refusal_candidate, last_refusal_files, last_refusal_retryable
             FROM scan_review_item
             WHERE id = ?1 AND state = 'pending' AND resolved_at IS NULL
               AND (auto_judged_at IS NULL OR auto_judged_at < ?2)",
        )
        .bind(id)
        .bind(judged_before)
        .fetch_optional(self.pool.read())
        .await
        .map_err(StorageError::from)
        .and_then(|row| row.map(ScanReviewRow::into_item).transpose())
    }

    /// Stamp row `id` judged at `judged_at` (Unix seconds), whatever its state.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn mark_judged(&self, id: i64, judged_at: i64) -> Result<(), StorageError> {
        sqlx::query("UPDATE scan_review_item SET auto_judged_at = ?1 WHERE id = ?2")
            .bind(judged_at)
            .bind(id)
            .execute(self.pool.write())
            .await?;
        Ok(())
    }

    /// Clear the last refused Apply of pending row `id`; a row that is no longer
    /// pending, or no row, is left as it stands.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn clear_refusal(&self, id: i64) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE scan_review_item SET last_refusal = NULL, last_refusal_at = NULL,
                    last_refusal_candidate = NULL, last_refusal_files = NULL,
                    last_refusal_retryable = 0
             WHERE id = ?1 AND state = 'pending'",
        )
        .bind(id)
        .execute(self.pool.write())
        .await?;
        Ok(())
    }
}

#[derive(FromRow)]
struct ScanRunRow {
    state: String,
    started_at: Option<i64>,
    finished_at: Option<i64>,
    cursor: Option<String>,
    total_seen: i64,
    confident: i64,
    needs_review: i64,
    no_match: i64,
    tidied_albums: i64,
    named_songs: i64,
    error: Option<String>,
    updated_at: Option<i64>,
}

impl ScanRunRow {
    fn into_run(self) -> Result<ScanRun, StorageError> {
        ScanPhase::parse(&self.state).map(|state| ScanRun {
            state,
            started_at: self.started_at,
            finished_at: self.finished_at,
            cursor: self.cursor,
            total_seen: self.total_seen,
            confident: self.confident,
            needs_review: self.needs_review,
            no_match: self.no_match,
            tidied_albums: self.tidied_albums,
            named_songs: self.named_songs,
            error: self.error,
            updated_at: self.updated_at,
        })
    }
}

// The `scan_review_item` columns as stored, before the refusal columns are
// folded into one `Option<ReviewRefusal>`.
#[derive(FromRow)]
struct ScanReviewRow {
    id: i64,
    media_type: String,
    path: String,
    #[sqlx(rename = "parsed_guess")]
    guess_json: Option<String>,
    candidates: String,
    state: String,
    created_at: i64,
    resolved_at: Option<i64>,
    last_refusal: Option<String>,
    last_refusal_at: Option<i64>,
    last_refusal_candidate: Option<String>,
    last_refusal_files: Option<String>,
    last_refusal_retryable: bool,
}

impl ScanReviewRow {
    // The CHECKs keep the four refusal columns set
    // together; a row breaking them is a decode error, never part of a refusal.
    fn into_item(self) -> Result<ScanReviewItem, StorageError> {
        let media_type = ReviewMedia::parse(&self.media_type)?;
        let state = ReviewStatus::parse(&self.state)?;
        let parsed_guess = self
            .guess_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?;
        let last_refusal = match (
            self.last_refusal,
            self.last_refusal_at,
            self.last_refusal_candidate,
            self.last_refusal_files,
        ) {
            (Some(message), Some(refused_at), Some(candidate_id), Some(files)) => {
                Ok(Some(ReviewRefusal {
                    message,
                    refused_at,
                    candidate_id,
                    files,
                    retryable: self.last_refusal_retryable,
                }))
            }
            (None, None, None, None) => Ok(None),
            _ => Err(StorageError::Query {
                source: sqlx::Error::Decode(
                    format!(
                        "scan_review_item row {} has part of a refusal (its four columns disagree)",
                        self.id
                    )
                    .into(),
                ),
            }),
        };
        last_refusal.map(|last_refusal| ScanReviewItem {
            id: self.id,
            media_type,
            path: self.path,
            parsed_guess,
            candidates: self.candidates,
            state,
            created_at: self.created_at,
            resolved_at: self.resolved_at,
            last_refusal,
        })
    }
}

#[cfg(test)]
mod tests;
