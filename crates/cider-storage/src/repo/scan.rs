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
    /// When the operator resolved the row, Unix seconds, or `None` while
    /// pending.
    pub resolved_at: Option<i64>,
    /// The last refused Apply of the row, or `None` when none was refused.
    pub last_refusal: Option<ReviewRefusal>,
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
                    needs_review, no_match, error, updated_at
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
                 error = NULL, updated_at = ?1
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
    /// `judged_before` (Unix seconds).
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
             WHERE state = 'pending' AND media_type = ?1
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
    /// stamped it, or the last one before `judged_before`), or `None`.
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
             WHERE id = ?1 AND state = 'pending'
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
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use crate::test_util::{TestStorage, storage};

    use crate::error::StorageError;

    use super::{
        NewScanReviewItem, ParsedGuess, ReviewMedia, ReviewRefusal, ReviewStatus, ScanEnd,
        ScanPhase, ScanProgress,
    };

    fn show_guess() -> ParsedGuess {
        ParsedGuess::Episode {
            series_title: "Show".to_owned(),
            season: 1,
            episode: 1,
            episode_title: None,
        }
    }

    fn no_match_unit(path: &str) -> NewScanReviewItem {
        NewScanReviewItem {
            media_type: ReviewMedia::Series,
            path: path.to_owned(),
            parsed_guess: Some(show_guess()),
            candidates: "[]".to_owned(),
            created_at: 1,
        }
    }

    #[tokio::test]
    async fn fresh_scan_run_is_idle() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let run = storage.scan_run().get().await.expect("get");
        assert_eq!(
            ScanPhase::Idle,
            run.state,
            "a fresh install has never scanned"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_stored_state_no_scan_phase_names_fails_the_read() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query("UPDATE scan_run SET state = 'paused' WHERE id = 1")
            .execute(storage.pool().write())
            .await
            .expect("store a state the CHECK allows and nothing writes");
        let read = storage.scan_run().get().await;
        assert!(
            matches!(read, Err(StorageError::MalformedData(_))),
            "a paused run is no ScanPhase, got {read:?}"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn try_start_wins_on_a_fresh_run() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let won = storage.scan_run().try_start(1_000).await.expect("start");
        assert!(won, "the first start wins the single-flight guard");
        storage.close().await;
    }

    #[tokio::test]
    async fn try_start_transitions_state_to_running() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage.scan_run().try_start(1_000).await.expect("start");
        let run = storage.scan_run().get().await.expect("get");
        assert_eq!(
            ScanPhase::Running,
            run.state,
            "winning the guard marks the run running"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn try_start_refuses_a_second_concurrent_scan() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage.scan_run().try_start(1_000).await.expect("first");
        let second = storage.scan_run().try_start(2_000).await.expect("second");
        assert!(
            !second,
            "a second start loses the guard while one is running"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn finish_rearms_the_single_flight_guard() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage.scan_run().try_start(1_000).await.expect("start");
        storage
            .scan_run()
            .finish(ScanEnd::Completed, 2_000, None)
            .await
            .expect("finish");
        let restart = storage.scan_run().try_start(3_000).await.expect("restart");
        assert!(restart, "a completed run can be started again");
        storage.close().await;
    }

    #[tokio::test]
    async fn a_stored_cancelled_run_reads_and_starts_again() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query("UPDATE scan_run SET state = 'cancelled' WHERE id = 1")
            .execute(storage.pool().write())
            .await
            .expect("store a cancelled run");
        let run = storage.scan_run().get().await.expect("get");
        assert_eq!(
            ScanPhase::Cancelled,
            run.state,
            "a stored cancelled run still reads"
        );
        let restart = storage.scan_run().try_start(3_000).await.expect("restart");
        assert!(restart, "a cancelled run can be started again");
        storage.close().await;
    }

    #[tokio::test]
    async fn save_cursor_round_trips_the_resume_stamp() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage.scan_run().try_start(1_000).await.expect("start");
        storage
            .scan_run()
            .save_cursor(r#"{"root_folder_id":2,"unit_offset":7}"#, 1_100)
            .await
            .expect("save cursor");
        let run = storage.scan_run().get().await.expect("get");
        assert_eq!(
            Some(r#"{"root_folder_id":2,"unit_offset":7}"#.to_owned()),
            run.cursor,
            "the durable resume cursor survives a re-read",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn add_progress_accumulates_the_run_counters() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage.scan_run().try_start(1_000).await.expect("start");
        storage
            .scan_run()
            .add_progress(
                ScanProgress {
                    total_seen: 3,
                    confident: 2,
                    needs_review: 1,
                    no_match: 0,
                },
                1_100,
            )
            .await
            .expect("first tick");
        storage
            .scan_run()
            .add_progress(
                ScanProgress {
                    total_seen: 2,
                    confident: 0,
                    needs_review: 1,
                    no_match: 1,
                },
                1_200,
            )
            .await
            .expect("second tick");
        let run = storage.scan_run().get().await.expect("get");
        assert_eq!(5, run.total_seen, "counters accumulate across ticks");
        storage.close().await;
    }

    #[tokio::test]
    async fn upsert_enqueues_a_pending_review_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let row = storage
            .scan_review_items()
            .upsert(&no_match_unit("/tv/Show (2019)"))
            .await
            .expect("upsert");
        assert_eq!(
            ReviewStatus::Pending,
            row.state,
            "a freshly enqueued unit is pending"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_stored_guess_no_parsed_guess_reads_fails_the_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let row = storage
            .scan_review_items()
            .upsert(&no_match_unit("/tv/Show (2019)"))
            .await
            .expect("upsert");
        sqlx::query("UPDATE scan_review_item SET parsed_guess = ?1 WHERE id = ?2")
            .bind(r#"{"type":"bogus"}"#)
            .bind(row.id)
            .execute(storage.pool().write())
            .await
            .expect("store a guess of no known type");
        let read = storage.scan_review_items().get(row.id).await;
        assert!(
            matches!(read, Err(StorageError::Json { .. })),
            "a guess of no known type is no ParsedGuess, got {read:?}"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn upsert_is_idempotent_on_the_unit_path() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .scan_review_items()
            .upsert(&no_match_unit("/tv/Show (2019)"))
            .await
            .expect("first");
        storage
            .scan_review_items()
            .upsert(&no_match_unit("/tv/Show (2019)"))
            .await
            .expect("second");
        let count = storage
            .scan_review_items()
            .count_pending()
            .await
            .expect("count");
        assert_eq!(
            1, count,
            "a re-scan never double-enqueues the same unit path"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn count_pending_since_counts_only_pending_rows_from_that_time() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let reviews = storage.scan_review_items();
        let mut ids = Vec::new();
        for (path, created_at) in [("/tv/Old", 100), ("/tv/New", 200), ("/tv/Done", 300)] {
            let row = reviews
                .upsert(&NewScanReviewItem {
                    created_at,
                    ..no_match_unit(path)
                })
                .await
                .expect("upsert");
            ids.push(row.id);
        }
        reviews
            .resolve(ids[2], ReviewStatus::Skipped, 400)
            .await
            .expect("resolve");

        assert_eq!(
            (1, 2, 0),
            (
                reviews.count_pending_since(200).await.expect("since 200"),
                reviews.count_pending_since(100).await.expect("since 100"),
                reviews.count_pending_since(201).await.expect("since 201"),
            ),
            "only pending rows created at or after the time count",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn upsert_refreshes_a_pending_row_with_the_new_candidates() {
        // A unit first written as a no-match (empty candidates) and later
        // re-searched must show the operator the candidates the second search
        // found, not the stale absence of them.
        let TestStorage { storage, dir: _dir } = storage().await;
        let first = storage
            .scan_review_items()
            .upsert(&no_match_unit("/tv/Show (2019)"))
            .await
            .expect("first");
        let refreshed = storage
            .scan_review_items()
            .upsert(&NewScanReviewItem {
                candidates: r#"[{"id":"tvdb:1"}]"#.to_owned(),
                created_at: 9_999,
                ..no_match_unit("/tv/Show (2019)")
            })
            .await
            .expect("second");
        assert_eq!(
            r#"[{"id":"tvdb:1"}]"#, refreshed.candidates,
            "the re-search replaced the empty candidate list",
        );
        assert_eq!(
            first.created_at, refreshed.created_at,
            "created_at is the unit's enqueue time and does not move",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn upsert_leaves_a_resolved_row_untouched() {
        // The `WHERE state = 'pending'` guard: a rescan must never re-open a
        // decision the operator already made.
        let TestStorage { storage, dir: _dir } = storage().await;
        let row = storage
            .scan_review_items()
            .upsert(&no_match_unit("/tv/Show (2019)"))
            .await
            .expect("enqueue");
        storage
            .scan_review_items()
            .resolve(row.id, ReviewStatus::Skipped, 5_000)
            .await
            .expect("resolve");
        let after = storage
            .scan_review_items()
            .upsert(&NewScanReviewItem {
                candidates: r#"[{"id":"tvdb:1"}]"#.to_owned(),
                ..no_match_unit("/tv/Show (2019)")
            })
            .await
            .expect("rescan");
        assert_eq!(
            ReviewStatus::Skipped,
            after.state,
            "the operator's decision stands",
        );
        assert_eq!(
            "[]", after.candidates,
            "and nothing about the resolved row was rewritten",
        );
        assert_eq!(
            Some(5_000),
            after.resolved_at,
            "including when it was decided",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn no_match_unit_is_stored_with_empty_candidates() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let row = storage
            .scan_review_items()
            .upsert(&no_match_unit("/tv/Show (2019)"))
            .await
            .expect("upsert");
        assert_eq!(
            "[]", row.candidates,
            "a no-match unit carries an empty candidate list"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn by_path_finds_the_per_unit_resume_record() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .scan_review_items()
            .upsert(&no_match_unit("/tv/Show (2019)"))
            .await
            .expect("upsert");
        let found = storage
            .scan_review_items()
            .by_path("/tv/Show (2019)")
            .await
            .expect("by_path");
        assert!(
            found.is_some(),
            "an enqueued unit is a completed-unit resume record"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn get_by_id_finds_the_row_and_misses_an_unknown_id() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let row = storage
            .scan_review_items()
            .upsert(&no_match_unit("/tv/Show (2019)"))
            .await
            .expect("upsert");
        let found = storage.scan_review_items().get(row.id).await.expect("get");
        assert_eq!(
            Some(row.id),
            found.map(|item| item.id),
            "get resolves the row the decision endpoint names"
        );
        let missing = storage.scan_review_items().get(999_999).await.expect("get");
        assert!(
            missing.is_none(),
            "an unknown id is a 404 for the decision endpoint"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn list_is_paginated() {
        let TestStorage { storage, dir: _dir } = storage().await;
        for n in 0..5 {
            storage
                .scan_review_items()
                .upsert(&no_match_unit(&format!("/tv/Show {n}")))
                .await
                .expect("upsert");
        }
        let page = storage
            .scan_review_items()
            .list_pending(2, 0)
            .await
            .expect("list");
        assert_eq!(
            2,
            page.len(),
            "the review list returns a bounded page, never the full set"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn list_and_count_return_only_pending_rows() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let reviews = storage.scan_review_items();
        let mut ids = Vec::new();
        for n in 0..4 {
            let row = reviews
                .upsert(&no_match_unit(&format!("/tv/Show {n}")))
                .await
                .expect("upsert");
            ids.push(row.id);
        }
        reviews
            .resolve(ids[0], ReviewStatus::Adopted, 2_000)
            .await
            .expect("adopt the first row");
        reviews
            .resolve(ids[2], ReviewStatus::Skipped, 2_000)
            .await
            .expect("skip the third row");
        let listed: Vec<i64> = reviews
            .list_pending(10, 0)
            .await
            .expect("list")
            .into_iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(
            vec![ids[1], ids[3]],
            listed,
            "the queue lists only the pending rows, in enqueue order",
        );
        assert_eq!(
            2,
            reviews.count_pending().await.expect("count"),
            "the queue's total counts only the pending rows",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn resolve_marks_a_row_terminal() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let row = storage
            .scan_review_items()
            .upsert(&no_match_unit("/tv/Show (2019)"))
            .await
            .expect("upsert");
        storage
            .scan_review_items()
            .resolve(row.id, ReviewStatus::Skipped, 2_000)
            .await
            .expect("resolve");
        let reread = storage
            .scan_review_items()
            .by_path("/tv/Show (2019)")
            .await
            .expect("by_path")
            .expect("row");
        assert_eq!(
            ReviewStatus::Skipped,
            reread.state,
            "a resolved row leaves the pending queue"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn resolve_leaves_a_row_that_is_no_longer_pending_as_it_stands() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let reviews = storage.scan_review_items();
        let row = reviews
            .upsert(&no_match_unit("/tv/Show (2019)"))
            .await
            .expect("upsert");
        let first = reviews
            .resolve(row.id, ReviewStatus::Skipped, 2_000)
            .await
            .expect("the first decision resolves the row");
        let decided = reviews.get(row.id).await.expect("get");
        let second = reviews
            .resolve(row.id, ReviewStatus::Adopted, 3_000)
            .await
            .expect("a second decision on the same row");
        assert_eq!(
            (true, false, decided),
            (first, second, reviews.get(row.id).await.expect("get")),
            "the first decision and its time stand; a row no longer pending is not resolved again, \
             and the call says so",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn record_refusal_keeps_the_last_refused_apply_on_a_pending_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let reviews = storage.scan_review_items();
        let row = reviews
            .upsert(&no_match_unit("/music/Artist/Album"))
            .await
            .expect("upsert");
        let first = ReviewRefusal {
            message: "the metadata provider did not answer".to_owned(),
            refused_at: 2_000,
            candidate_id: "mbid:a:b".to_owned(),
            files: "[]".to_owned(),
            retryable: true,
        };
        let last = ReviewRefusal {
            message: "no file in the folder was recorded on the chosen album".to_owned(),
            refused_at: 3_000,
            candidate_id: "mbid:c:d".to_owned(),
            files: r#"[{"file":"01 - Track.flac","reason":"its tags name another album"}]"#
                .to_owned(),
            retryable: false,
        };
        reviews
            .record_refusal(row.id, &first)
            .await
            .expect("the first refusal is recorded");
        reviews
            .record_refusal(row.id, &last)
            .await
            .expect("the second refusal is recorded");
        let reread = reviews.get(row.id).await.expect("get").expect("row");
        assert_eq!(
            (None, Some(last), ReviewStatus::Pending),
            (row.last_refusal, reread.last_refusal, reread.state),
            "a fresh row carries no refusal, and the last refused Apply replaces the one before \
             while the row stays pending",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn record_refusal_leaves_a_resolved_row_as_it_stands() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let reviews = storage.scan_review_items();
        let row = reviews
            .upsert(&no_match_unit("/music/Artist/Album"))
            .await
            .expect("upsert");
        reviews
            .resolve(row.id, ReviewStatus::Adopted, 2_000)
            .await
            .expect("resolve");
        let decided = reviews.get(row.id).await.expect("get");
        reviews
            .record_refusal(
                row.id,
                &ReviewRefusal {
                    message: "late refusal".to_owned(),
                    refused_at: 3_000,
                    candidate_id: "mbid:a:b".to_owned(),
                    files: "[]".to_owned(),
                    retryable: false,
                },
            )
            .await
            .expect("record_refusal on a resolved row");
        assert_eq!(
            decided,
            reviews.get(row.id).await.expect("get"),
            "a refusal never lands on a row that is no longer pending",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn clear_refusal_clears_only_a_pending_rows_refusal() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let reviews = storage.scan_review_items();
        let refusal = ReviewRefusal {
            message: "the metadata provider did not answer".to_owned(),
            refused_at: 2_000,
            candidate_id: "mbid:a:b".to_owned(),
            files: "[]".to_owned(),
            retryable: true,
        };
        let mut rows = Vec::new();
        for path in ["/music/Artist/Pending", "/music/Artist/Resolved"] {
            let row = reviews.upsert(&no_match_unit(path)).await.expect("upsert");
            reviews
                .record_refusal(row.id, &refusal)
                .await
                .expect("record_refusal");
            rows.push(row.id);
        }
        reviews
            .resolve(rows[1], ReviewStatus::Skipped, 3_000)
            .await
            .expect("resolve");
        for id in &rows {
            reviews.clear_refusal(*id).await.expect("clear_refusal");
        }
        let mut refusals = Vec::new();
        for id in &rows {
            refusals.push(
                reviews
                    .get(*id)
                    .await
                    .expect("get")
                    .expect("row")
                    .last_refusal,
            );
        }
        assert_eq!(
            vec![None, Some(refusal)],
            refusals,
            "the pending row's refusal is cleared; a row no longer pending keeps its own",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn replace_candidates_replaces_only_a_pending_rows_candidates() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let reviews = storage.scan_review_items();
        let pending = reviews
            .upsert(&no_match_unit("/music/Artist/Album"))
            .await
            .expect("upsert");
        let resolved = reviews
            .upsert(&no_match_unit("/music/Artist/Other"))
            .await
            .expect("upsert");
        reviews
            .resolve(resolved.id, ReviewStatus::Skipped, 2_000)
            .await
            .expect("resolve");
        let searched = r#"[{"id":"mbid:a:b"}]"#;
        let guess = ParsedGuess::Track {
            artist: "Artist".to_owned(),
            album: "Album".to_owned(),
            album_year: None,
            track_number: None,
        };
        let replaced = (
            reviews
                .replace_candidates(pending.id, Some(&guess), searched)
                .await
                .expect("replace on a pending row"),
            reviews
                .replace_candidates(resolved.id, Some(&guess), searched)
                .await
                .expect("replace on a resolved row"),
        );
        let pending = reviews.get(pending.id).await.expect("get").expect("row");
        let resolved = reviews.get(resolved.id).await.expect("get").expect("row");
        assert_eq!(
            (
                (true, false),
                (Some(guess), searched.to_owned()),
                (Some(show_guess()), "[]".to_owned()),
            ),
            (
                replaced,
                (pending.parsed_guess, pending.candidates),
                (resolved.parsed_guess, resolved.candidates),
            ),
            "a pending row takes the new guess and candidates; a resolved one keeps its own",
        );
        storage.close().await;
    }

    fn music_unit(path: &str, created_at: i64) -> NewScanReviewItem {
        NewScanReviewItem {
            media_type: ReviewMedia::Music,
            path: path.to_owned(),
            parsed_guess: None,
            candidates: "[]".to_owned(),
            created_at,
        }
    }

    #[tokio::test]
    async fn a_row_the_scan_writes_is_judged() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let reviews = storage.scan_review_items();
        reviews
            .upsert(&music_unit("/music/Artist/Album", 1))
            .await
            .expect("upsert");

        assert_eq!(
            Vec::<i64>::new(),
            reviews
                .due_pending(ReviewMedia::Music, 1)
                .await
                .expect("due"),
            "a row the scan writes carries its judgement",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_row_judged_before_the_cutoff_is_due_again_and_one_judged_since_is_not() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let reviews = storage.scan_review_items();
        let stale = reviews
            .upsert(&music_unit("/music/Artist/Stale", 1))
            .await
            .expect("upsert")
            .id;
        let fresh = reviews
            .upsert(&music_unit("/music/Artist/Fresh", 2))
            .await
            .expect("upsert")
            .id;
        reviews.mark_judged(stale, 99).await.expect("mark judged");
        reviews.mark_judged(fresh, 100).await.expect("mark judged");

        assert_eq!(
            (vec![stale], Some(stale), None),
            (
                reviews
                    .due_pending(ReviewMedia::Music, 100)
                    .await
                    .expect("due"),
                reviews
                    .due(stale, 100)
                    .await
                    .expect("due")
                    .map(|row| row.id),
                reviews
                    .due(fresh, 100)
                    .await
                    .expect("due")
                    .map(|row| row.id),
            ),
            "a row last judged before the cutoff is due again; one judged at the cutoff is not",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_due_rows_are_the_pending_ones_of_the_media_oldest_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let reviews = storage.scan_review_items();
        let mut ids = Vec::new();
        for (path, created_at) in [
            ("/music/Artist/Newer", 3),
            ("/music/Artist/Older", 2),
            ("/music/Artist/Resolved", 1),
            ("/music/Artist/Judged", 1),
        ] {
            ids.push(
                reviews
                    .upsert(&music_unit(path, created_at))
                    .await
                    .expect("upsert")
                    .id,
            );
        }
        reviews
            .upsert(&no_match_unit("/tv/Show (2019)"))
            .await
            .expect("upsert");
        sqlx::query("UPDATE scan_review_item SET auto_judged_at = NULL WHERE path <> ?1")
            .bind("/music/Artist/Judged")
            .execute(storage.pool().write())
            .await
            .expect("forget the judgements");
        reviews
            .resolve(ids[2], ReviewStatus::Skipped, 5)
            .await
            .expect("resolve");

        assert_eq!(
            (vec![ids[1], ids[0]], vec![Some(ids[1]), None, None]),
            (
                reviews
                    .due_pending(ReviewMedia::Music, 1)
                    .await
                    .expect("due"),
                vec![
                    reviews.due(ids[1], 1).await.expect("due").map(|row| row.id),
                    reviews.due(ids[2], 1).await.expect("due").map(|row| row.id),
                    reviews.due(ids[3], 1).await.expect("due").map(|row| row.id),
                ],
            ),
            "only the pending music rows no judgement stamped are due, oldest first, and a \
             resolved row or one judged at the cutoff reads as none",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn mark_judged_takes_a_row_out_of_the_due_ones() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let reviews = storage.scan_review_items();
        let id = reviews
            .upsert(&music_unit("/music/Artist/Album", 1))
            .await
            .expect("upsert")
            .id;
        sqlx::query("UPDATE scan_review_item SET auto_judged_at = NULL")
            .execute(storage.pool().write())
            .await
            .expect("forget the judgement");

        reviews.mark_judged(id, 9).await.expect("mark judged");

        assert_eq!(
            (Vec::<i64>::new(), None),
            (
                reviews
                    .due_pending(ReviewMedia::Music, 9)
                    .await
                    .expect("due"),
                reviews.due(id, 9).await.expect("due"),
            ),
            "a row stamped at the cutoff is no longer due",
        );
        storage.close().await;
    }
}
