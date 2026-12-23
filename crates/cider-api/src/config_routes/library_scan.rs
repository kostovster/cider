//! The `/api/library/scan` admin surface.
//!
//! Starts a library scan, reads its live status + counters, pages the pending
//! review queue, and applies a review decision (adopt a picked candidate in
//! place, or skip a unit).
//!
//! The walk is confined to the configured root folders server-side, so **no
//! request DTO carries a filesystem path**.
//!
//! A review `adopt` needs the metadata providers, which the API may not name,
//! so that one action routes through the [`ScanReviewExecutor`] port the
//! composition root implements. `skip` is storage-only and never touches the
//! port.

pub(crate) mod view;

use std::borrow::Cow;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Json;
use axum::extract::{Path as PathParam, State};
use cider_common::api::{AppJson, AppQuery};
use cider_common::error::CiderError;
use cider_core::CandidateRef;
use cider_storage::repo::{ParsedGuess, ReviewMedia, ReviewRefusal, ReviewStatus, ScanReviewItem};
use cider_storage::{Storage, StorageError};
use jiff::Timestamp;
use tokio::sync::{Mutex, MutexGuard, oneshot};
use tracing::Instrument as _;

use crate::ws::{EventHub, ScanDeferral, ScanRootView};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::{IntoParams, ToSchema};

use self::view::{
    AlbumAdoption, ReviewFilesView, ReviewRefusalView, UnrecordedFile, refused_files,
};

const ACTION_ADOPT: &str = "adopt";
const ACTION_SKIP: &str = "skip";

const DEFAULT_REVIEW_LIMIT: i64 = 50;
// The review list is paginated by contract: no request pulls the whole set.
const MAX_REVIEW_LIMIT: i64 = 200;

const MAX_SEARCH_QUERY_CHARS: usize = 200;

const SCAN_UNCONFIGURED: &str = "library scan is not configured on this server";

/// The scan-job status the UI polls — the singleton `scan_run` row without its
/// opaque durable cursor.
///
/// This is also the shape the `scan.progress` websocket frame mirrors, so the
/// review screen can drive one progress bar from either transport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ScanStatusView {
    /// Lifecycle state (`idle` / `running` / `completed` / `cancelled` /
    /// `failed`).
    pub state: String,
    /// When the current/last run started, Unix seconds, or `None`.
    pub started_at: Option<i64>,
    /// When the current/last run finished, Unix seconds, or `None`.
    pub finished_at: Option<i64>,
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
    /// Consecutive scan ticks the run has spent waiting — on a configured
    /// metadata provider that stopped answering, or on a setting the operator
    /// has not supplied; `0` when it is not waiting. Live engine state
    /// (in-memory, per process — no stored column), so an operator can tell a
    /// provider outage (counters frozen, this rising) from a hung scan.
    pub deferred: i64,
    /// What the run is waiting on: the provider that went silent, or every
    /// missing setting plus whether the other root folders are still being
    /// scanned, have nothing left to scan, or are waiting too. `None` when it is
    /// not waiting.
    pub waiting_on: Option<String>,
    /// Each root folder's progress this run, in root-folder order, without those
    /// removed since; empty until the run's first tick.
    pub roots: Vec<ScanRootView>,
}

/// What a search of a review row found: the row's folder read again, and the
/// candidates the search scored.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewSearch {
    /// How the row's folder reads now, `None` when it reads as nothing.
    pub parsed_guess: Option<ParsedGuess>,
    /// The candidates, in rank order.
    pub candidates: Vec<ReviewCandidate>,
}

/// One candidate of a review row, as the scan or a search scored it; also the
/// shape of each entry of the row's stored `candidates`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ReviewCandidate {
    /// The provider handle a decision names as its `candidate_id`
    /// (`tmdb:<n>`, `tvdb:<n>` or `mbid:<artist>:<release group>`).
    #[schema(value_type = String)]
    pub id: CandidateRef,
    /// The movie's, the series' or the album's title.
    pub title: String,
    /// The album's artist credit; `null` for a movie or a series.
    #[serde(default)]
    #[schema(required = true)]
    pub artist: Option<String>,
    /// The release or first-aired year, when the provider knows one.
    #[schema(required = true)]
    pub year: Option<u16>,
    /// The candidate's artwork: a movie's or a series' poster, an album's
    /// Cover Art Archive front cover; `null` when none is known.
    #[schema(required = true)]
    pub poster_url: Option<String>,
    /// The album's release kind (`Album`, `Ep`, `Single`, …); `null` for a
    /// movie or a series.
    #[serde(default)]
    #[schema(required = true)]
    pub release_type: Option<String>,
    /// How closely the candidate matches the folder, from 0 to 1.
    #[serde(rename = "score", alias = "title_score")]
    pub score: f64,
    /// What the score rests on.
    #[serde(default)]
    #[schema(required = true)]
    pub why: Option<MatchWhy>,
}

impl ReviewCandidate {
    /// The candidates a review row's stored `candidates` lists.
    ///
    /// # Errors
    /// The decode error of a stored list that is not one.
    pub fn decode_list(stored: &str) -> Result<Vec<Self>, serde_json::Error> {
        serde_json::from_str(stored)
    }

    /// `candidates` as a review row stores them.
    #[must_use]
    pub fn encode_list(candidates: &[Self]) -> String {
        let Ok(stored) = serde_json::to_string(candidates) else {
            unreachable!(
                "invariant: a list of candidates of string, number and enum fields always serialises"
            );
        };
        stored
    }
}

/// What a candidate's score rests on: whether its artist, title and year agree
/// with the folder's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MatchWhy {
    /// The credited artist against the folder artist; `null` for a movie or a
    /// series.
    #[schema(required = true)]
    pub artist: Option<Agreement>,
    /// The title against the folder's title.
    pub title: Agreement,
    /// The year rule's verdict against the folder's year.
    pub year: YearAgreement,
}

/// Whether one part of a candidate agrees with the folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Agreement {
    Matches,
    Differs,
}

impl Agreement {
    #[must_use]
    pub const fn of(agrees: bool) -> Self {
        if agrees { Self::Matches } else { Self::Differs }
    }
}

/// The year rule's verdict on a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum YearAgreement {
    /// Its year is within one of the folder's.
    Matches,
    /// Its year is further off, or it has none while the folder has one.
    Differs,
    /// The folder carries no year, so the rule does not apply.
    Unknown,
}

/// The library a review row's unit belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMediaView {
    /// A movie file.
    Movie,
    /// A series directory.
    Series,
    /// An artist and album directory.
    Music,
}

impl From<ReviewMedia> for ReviewMediaView {
    fn from(media: ReviewMedia) -> Self {
        match media {
            ReviewMedia::Movie => Self::Movie,
            ReviewMedia::Series => Self::Series,
            ReviewMedia::Music => Self::Music,
        }
    }
}

/// One review-queue row as the review screen reads it.
///
/// `parsed_guess` is the name the scan parsed from the unit, tagged by its
/// `type` (`movie`, `episode` or `track`); `candidates` is empty for a no-match
/// unit.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ReviewItemView {
    /// Surrogate row id — the handle a decision names.
    pub id: i64,
    /// `movie` / `series` / `music`.
    pub media_type: ReviewMediaView,
    /// The match-unit key (movie file / series directory / album directory).
    pub path: String,
    /// Decoded parse output, or `None`.
    pub parsed_guess: Option<Value>,
    /// The ranked candidates; empty for a no-match unit.
    pub candidates: Vec<ReviewCandidate>,
    /// Enqueue time, Unix seconds.
    pub created_at: i64,
    /// The row's last refused Apply, or `None` when none was refused.
    pub last_refusal: Option<ReviewRefusalView>,
    /// What the unit's folder holds now.
    pub folder: FolderView,
}

/// What a review row's folder holds when the row is read: its importable
/// files, their total size and their formats.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct FolderView {
    /// The folder's importable files; 0 when the folder is gone.
    pub file_count: usize,
    /// Their total size in bytes.
    pub size_bytes: u64,
    /// Their formats (`FLAC`, `MP3`, `MKV`, …), the most common first.
    pub formats: Vec<String>,
}

/// A bounded page of the pending review queue, in enqueue order.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ReviewPage {
    /// This page's rows.
    pub items: Vec<ReviewItemView>,
    /// Pending review rows across all pages.
    pub total: u64,
    /// The applied page size.
    pub limit: i64,
    /// The applied row offset.
    pub offset: i64,
}

/// The `?limit=&offset=` query on the review-list endpoint.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ReviewPageParams {
    /// Page size (defaults to `DEFAULT_REVIEW_LIMIT`, capped at
    /// `MAX_REVIEW_LIMIT`).
    #[serde(default)]
    pub limit: Option<i64>,
    /// Row offset (defaults to 0).
    #[serde(default)]
    pub offset: Option<i64>,
}

/// The `POST /api/library/scan/review` body.
///
/// `deny_unknown_fields` so a stray key is a 400. There is intentionally **no
/// path field** — a decision names a review row by its `item_id`, never a
/// filesystem path.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewDecisionRequest {
    /// The review row this decision resolves.
    pub item_id: i64,
    /// `adopt` (pick a candidate → adopt in place) or `skip` (ignore the unit).
    pub action: String,
    /// The picked candidate's provider id (`tmdb` / `tvdb` / `mbid`, stringified
    /// uniformly). Required for `adopt`, ignored for `skip`.
    #[serde(default)]
    pub candidate_id: Option<String>,
}

/// The `POST /api/library/scan/review/{id}/search` body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewSearchRequest {
    /// The title to search for: 1 to 200 characters once trimmed.
    pub query: String,
}

/// A title to search a review row's provider for: trimmed, 1 to 200
/// characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewQuery(String);

impl ReviewQuery {
    /// `raw` trimmed, or a `400` when it is empty or longer than 200
    /// characters.
    ///
    /// # Errors
    /// [`CiderError::BadRequest`] naming the bound.
    pub fn parse(raw: &str) -> Result<Self, CiderError> {
        let title = raw.trim();
        if title.is_empty() || MAX_SEARCH_QUERY_CHARS < title.chars().count() {
            return Err(CiderError::BadRequest(format!(
                "the title to search for must be 1 to {MAX_SEARCH_QUERY_CHARS} characters"
            )));
        }
        Ok(Self(title.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What a review Adopt recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdoptionOutcome {
    /// A music unit, recorded on an album.
    Album(AlbumAdoption),
    /// A series or movie unit.
    Recorded,
}

/// What a review decision did, tagged by `state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReviewDecisionView {
    /// The unit was skipped.
    Skipped,
    /// The series or movie unit was adopted.
    Adopted,
    /// The music unit was adopted onto an album.
    AlbumAdopted(AlbumAdoption),
}

impl ReviewDecisionView {
    const fn resolution(&self) -> ReviewStatus {
        match self {
            Self::Skipped => ReviewStatus::Skipped,
            Self::Adopted | Self::AlbumAdopted(_) => ReviewStatus::Adopted,
        }
    }
}

impl From<AdoptionOutcome> for ReviewDecisionView {
    fn from(outcome: AdoptionOutcome) -> Self {
        match outcome {
            AdoptionOutcome::Album(album) => Self::AlbumAdopted(album),
            AdoptionOutcome::Recorded => Self::Adopted,
        }
    }
}

/// A review-`adopt` failure surfaced by the [`ScanReviewExecutor`].
#[derive(Debug)]
pub enum ScanReviewError {
    /// The picked candidate's provider media type has no configured
    /// collaborator, so the adoption cannot resolve or add the entity. Carries a
    /// constant operator sentence saying what has to be configured before the
    /// surface serves.
    Unconfigured(&'static str),
    /// The `candidate_id` does not name a resolvable candidate for the row
    /// (malformed, or absent from the row's candidate set).
    UnknownCandidate(String),
    /// The adoption recorded none of the unit's files: none matched the picked
    /// candidate, it lists nothing to match, every one duplicates a track that
    /// already holds a file, or every one is already recorded for another
    /// episode or movie. Carries the operator sentence saying why.
    NoFileMatched {
        /// The operator sentence the refusal answers.
        message: Cow<'static, str>,
        /// Each file the adoption left out, with its cause; empty when the
        /// refusal names no file.
        files: Vec<UnrecordedFile>,
    },
    /// The metadata provider did not answer a lookup the adoption needs; nothing
    /// was recorded. Carries a constant operator sentence; the provider's own
    /// detail is logged where the lookup failed.
    ProviderFailed(&'static str),
    /// Adding the picked series or movie collides with a row the library holds
    /// that is not the candidate's; nothing was recorded. Carries a constant
    /// operator sentence naming the conflict.
    Conflict(&'static str),
    /// The row's folder holds no file to adopt any more, or lies under no root
    /// folder; nothing was recorded. Carries a constant operator sentence saying
    /// what to do.
    FolderMissing(&'static str),
    /// The row cannot be searched as it stands. Carries a constant operator
    /// sentence saying why.
    Unsearchable(&'static str),
    /// The adoption itself failed (provider lookup, add sink, or the in-place
    /// adopt seam).
    Failed(String),
}

impl ScanReviewError {
    /// The refusal of `candidate_id` on a review row that does not list it.
    #[must_use]
    pub fn unlisted(candidate_id: &str) -> Self {
        Self::UnknownCandidate(format!(
            "`{candidate_id}` is not among the review row's candidates"
        ))
    }

    /// This refusal of an adoption under `candidate_id` at `refused_at` (Unix
    /// seconds) as its review row keeps it, and the error it answers.
    #[must_use]
    pub fn kept(self, candidate_id: String, refused_at: i64) -> KeptRefusal {
        let files = match &self {
            Self::NoFileMatched { files, .. } => files.as_slice(),
            _ => &[],
        };
        let Ok(files) = serde_json::to_string(files) else {
            unreachable!(
                "invariant: a list of files with their reasons and causes always serialises"
            );
        };
        let answer = CiderError::from(self);
        KeptRefusal {
            refusal: ReviewRefusal {
                message: answer.public_message(),
                refused_at,
                candidate_id,
                files,
                retryable: answer.status().is_server_error(),
            },
            answer,
        }
    }
}

impl From<ScanReviewError> for CiderError {
    fn from(err: ScanReviewError) -> Self {
        match err {
            ScanReviewError::Unconfigured(reason) => Self::Unavailable(reason),
            ScanReviewError::UnknownCandidate(reason) => Self::BadRequest(reason),
            ScanReviewError::NoFileMatched { message, .. } => {
                Self::Unprocessable(message.into_owned())
            }
            ScanReviewError::Unsearchable(reason) => Self::Unprocessable(reason.to_owned()),
            ScanReviewError::ProviderFailed(reason) => Self::Upstream(reason.to_owned()),
            ScanReviewError::Conflict(reason) | ScanReviewError::FolderMissing(reason) => {
                Self::Conflict(reason.to_owned())
            }
            ScanReviewError::Failed(reason) => Self::Internal(reason),
        }
    }
}

/// A refused adoption as its review row keeps it, beside the error it answers.
#[derive(Debug)]
pub struct KeptRefusal {
    /// What the review row keeps.
    pub refusal: ReviewRefusal,
    /// What the refused request answers.
    pub answer: CiderError,
}

/// The one review action that needs the metadata providers: adopt a picked
/// candidate for a review row in place.
#[async_trait]
pub trait ScanReviewExecutor: Send + Sync {
    /// Adopt the review `item`'s unit in place under the operator-picked
    /// `candidate`, reaching the same terminal DB state a confident scan
    /// adopt reaches, and answer what it recorded. Does **not** resolve the
    /// review row.
    ///
    /// # Errors
    /// The [`ScanReviewError`] variant naming why the adoption recorded nothing.
    async fn adopt(
        &self,
        item: &ScanReviewItem,
        candidate: &CandidateRef,
        now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError>;

    /// What each of `items`' folders holds now, in `items`' order.
    ///
    /// # Errors
    /// [`ScanReviewError::Failed`] when a folder could not be read.
    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError>;

    /// The files of `item`'s folder, by name, with the tags read from each
    /// music file.
    ///
    /// # Errors
    /// [`ScanReviewError::Unconfigured`] without the scan engine;
    /// [`ScanReviewError::Failed`] when the files could not be read.
    async fn files(&self, item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError>;

    /// `item`'s folder read again, and the candidates a search of its provider
    /// for `query` finds under that reading, scored and ranked as the scan's;
    /// none when none clears the floor.
    ///
    /// # Errors
    /// [`ScanReviewError::Unconfigured`], [`ScanReviewError::ProviderFailed`],
    /// or [`ScanReviewError::Unsearchable`] for a music folder whose reading and
    /// files name no artist.
    async fn search(
        &self,
        item: &ScanReviewItem,
        query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError>;
}

/// A [`ScanReviewExecutor`] that reports every adoption, file listing and
/// search as unconfigured and every folder as empty.
///
/// The null object for a router built without the scan collaborators. Fails
/// closed — a review `adopt` against it is a `503`, never a silent success.
#[derive(Debug, Clone, Copy)]
pub struct NullScanReviewExecutor;

#[async_trait]
impl ScanReviewExecutor for NullScanReviewExecutor {
    async fn adopt(
        &self,
        _item: &ScanReviewItem,
        _candidate: &CandidateRef,
        _now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(SCAN_UNCONFIGURED))
    }

    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        Ok(vec![FolderView::default(); items.len()])
    }

    async fn files(&self, _item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(SCAN_UNCONFIGURED))
    }

    async fn search(
        &self,
        _item: &ScanReviewItem,
        _query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(SCAN_UNCONFIGURED))
    }
}

/// The lock review decisions take turns on, one at a time. Clones share one
/// lock.
#[derive(Debug, Clone, Default)]
pub struct ReviewDecisionLock(Arc<Mutex<()>>);

impl ReviewDecisionLock {
    /// Wait for a turn; it lasts while the guard lives.
    pub async fn turn(&self) -> MutexGuard<'_, ()> {
        self.0.lock().await
    }
}

enum Decision {
    Adopt(CandidateRef),
    Skip,
}

async fn current_status(
    storage: &Storage,
    events: &EventHub,
) -> Result<ScanStatusView, CiderError> {
    let run = storage.scan_run().get().await?;
    let folders = storage.root_folders().list().await?;
    let deferral: ScanDeferral = events.scan_deferral();
    Ok(ScanStatusView {
        state: run.state.as_str().to_owned(),
        started_at: run.started_at,
        finished_at: run.finished_at,
        total_seen: run.total_seen,
        confident: run.confident,
        needs_review: run.needs_review,
        no_match: run.no_match,
        error: run.error,
        updated_at: run.updated_at,
        deferred: deferral.deferred,
        waiting_on: deferral.waiting_on,
        roots: events.scan_roots(run.started_at, &folders),
    })
}

fn guess_value(guess: &ParsedGuess) -> Value {
    let Ok(guess_value) = serde_json::to_value(guess) else {
        unreachable!("invariant: a guess of string and number fields always serialises");
    };
    guess_value
}

fn to_review_item_view(
    row: ScanReviewItem,
    folder: FolderView,
) -> Result<ReviewItemView, CiderError> {
    let candidates =
        ReviewCandidate::decode_list(&row.candidates).map_err(|source| CiderError::StoredData {
            what: "stored candidates is not valid JSON",
            source,
        })?;
    Ok(ReviewItemView {
        id: row.id,
        media_type: row.media_type.into(),
        path: row.path,
        parsed_guess: row.parsed_guess.as_ref().map(guess_value),
        candidates,
        created_at: row.created_at,
        last_refusal: row
            .last_refusal
            .map(ReviewRefusalView::try_from)
            .transpose()?,
        folder,
    })
}

async fn listed_view(
    executor: &dyn ScanReviewExecutor,
    item: ScanReviewItem,
) -> Result<ReviewItemView, CiderError> {
    let folder = executor
        .folders(std::slice::from_ref(&item))
        .await?
        .pop()
        .ok_or_else(|| CiderError::Internal("no folder was read for the row".to_owned()))?;
    to_review_item_view(item, folder)
}

async fn decide(
    storage: Storage,
    executor: Arc<dyn ScanReviewExecutor>,
    decisions: ReviewDecisionLock,
    item_id: i64,
    decision: Decision,
) -> Result<ReviewDecisionView, CiderError> {
    let _turn = decisions.turn().await;
    let item = storage
        .scan_review_items()
        .get(item_id)
        .await?
        .ok_or(CiderError::NotFound)?;
    // Single-decision guard: only a pending item can be resolved, so a repeat
    // adopt never re-invokes provider lookups + adoption and an adopt/skip
    // re-flip is refused (409) before the executor runs.
    if item.state != ReviewStatus::Pending {
        return Err(CiderError::Conflict(format!(
            "review item {} is already {}; only a pending item can be resolved",
            item.id,
            item.state.as_str()
        )));
    }
    let now = Timestamp::now();
    let view = match decision {
        Decision::Adopt(candidate) => match executor.adopt(&item, &candidate, now).await {
            Ok(outcome) => Ok(outcome.into()),
            Err(refused) => {
                Err(keep_refusal(&storage, item.id, candidate.to_string(), refused).await)
            }
        },
        Decision::Skip => Ok(ReviewDecisionView::Skipped),
    }?;
    // The scan resolves a row it adopted itself without taking a turn here.
    let resolved = storage
        .scan_review_items()
        .resolve(item.id, view.resolution(), now.as_second())
        .await?;
    if resolved {
        Ok(view)
    } else {
        Err(CiderError::Conflict(format!(
            "review item {} is already resolved; only a pending item can be resolved",
            item.id
        )))
    }
}

/// Adopt pending review row `item_id` onto `candidate` as an operator's Adopt
/// does, taking its turn on `decisions`.
///
/// # Errors
/// The [`CiderError`] the Adopt answers; a refused Adopt is kept on the row.
pub async fn adopt_review_item(
    storage: Storage,
    executor: Arc<dyn ScanReviewExecutor>,
    decisions: ReviewDecisionLock,
    item_id: i64,
    candidate: CandidateRef,
) -> Result<ReviewDecisionView, CiderError> {
    decide(
        storage,
        executor,
        decisions,
        item_id,
        Decision::Adopt(candidate),
    )
    .await
}

async fn keep_refusal(
    storage: &Storage,
    item_id: i64,
    candidate_id: String,
    refused: ScanReviewError,
) -> CiderError {
    let kept = refused.kept(candidate_id, Timestamp::now().as_second());
    // The refusal still answers the decision; only the row misses it.
    if let Err(err) = storage
        .scan_review_items()
        .record_refusal(item_id, &kept.refusal)
        .await
    {
        tracing::error!(item_id, error = %err, "a refused review decision could not be kept on its row");
    }
    kept.answer
}

/// Store a fresh reading and `candidates` on pending review row `id`, on its
/// turn on `decisions`; `false` when the row is no longer pending.
///
/// # Errors
/// [`StorageError`] when the row could not be written.
pub async fn relist(
    storage: &Storage,
    decisions: &ReviewDecisionLock,
    id: i64,
    parsed_guess: Option<&ParsedGuess>,
    candidates: &[ReviewCandidate],
) -> Result<bool, StorageError> {
    let stored = ReviewCandidate::encode_list(candidates);
    // A decision running on the row finishes before its reading and candidates change.
    let _turn = decisions.turn().await;
    storage
        .scan_review_items()
        .replace_candidates(id, parsed_guess, &stored)
        .await
}

/// Start a library scan.
///
/// Single-flight: transitions the singleton `scan_run` row to `running` only
/// when no scan is already in flight; a re-trigger while a scan runs is a `409`
/// (never a second concurrent walk). The already-spawned background
/// loop observes the state and begins walking.
#[utoipa::path(
    post, path = "/api/library/scan", tag = "library_scan",
    responses(
        (status = 200, description = "Scan started; the current status", body = ScanStatusView),
        (status = 409, description = "A scan is already running"),
    ),
    security(("api_key" = []))
)]
pub async fn start_scan(
    State(storage): State<Storage>,
    State(events): State<EventHub>,
) -> Result<Json<ScanStatusView>, CiderError> {
    let now = Timestamp::now().as_second();
    let started = storage.scan_run().try_start(now).await?;
    if !started {
        return Err(CiderError::Conflict(
            "a library scan is already running".to_owned(),
        ));
    }
    Ok(Json(current_status(&storage, &events).await?))
}

/// Read the current scan status + counters.
#[utoipa::path(
    get, path = "/api/library/scan", tag = "library_scan",
    responses((status = 200, description = "The current scan status", body = ScanStatusView)),
    security(("api_key" = []))
)]
pub async fn scan_status(
    State(storage): State<Storage>,
    State(events): State<EventHub>,
) -> Result<Json<ScanStatusView>, CiderError> {
    Ok(Json(current_status(&storage, &events).await?))
}

/// A bounded page of the pending review queue, in enqueue order.
#[utoipa::path(
    get, path = "/api/library/scan/review", tag = "library_scan",
    params(ReviewPageParams),
    responses((status = 200, description = "A page of pending review rows", body = ReviewPage)),
    security(("api_key" = []))
)]
pub async fn list_scan_review(
    State(storage): State<Storage>,
    State(executor): State<Arc<dyn ScanReviewExecutor>>,
    params: AppQuery<ReviewPageParams>,
) -> Result<Json<ReviewPage>, CiderError> {
    let params = params.into_inner();
    let limit = params
        .limit
        .unwrap_or(DEFAULT_REVIEW_LIMIT)
        .clamp(1, MAX_REVIEW_LIMIT);
    let offset = params.offset.unwrap_or(0).max(0);
    let rows = storage
        .scan_review_items()
        .list_pending(limit, offset)
        .await?;
    let total = storage.scan_review_items().count_pending().await?;
    let folders = executor.folders(&rows).await?;
    debug_assert_eq!(rows.len(), folders.len(), "one folder per listed row");
    let items = rows
        .into_iter()
        .zip(folders)
        .map(|(row, folder)| to_review_item_view(row, folder))
        .collect::<Result<Vec<_>, CiderError>>()?;
    Ok(Json(ReviewPage {
        items,
        total,
        limit,
        offset,
    }))
}

/// One pending review row, as the queue lists it.
#[utoipa::path(
    get, path = "/api/library/scan/review/{id}", tag = "library_scan",
    params(("id" = i64, Path, description = "Review row id")),
    responses(
        (status = 200, description = "The pending row", body = ReviewItemView),
        (status = 404, description = "No review row with that id"),
        (status = 409, description = "The row is already adopted or skipped"),
    ),
    security(("api_key" = []))
)]
pub async fn get_scan_review_item(
    State(storage): State<Storage>,
    State(executor): State<Arc<dyn ScanReviewExecutor>>,
    PathParam(id): PathParam<i64>,
) -> Result<Json<ReviewItemView>, CiderError> {
    let item = storage
        .scan_review_items()
        .get(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    if item.state != ReviewStatus::Pending {
        return Err(CiderError::Conflict(format!(
            "review item {} is already {}",
            item.id,
            item.state.as_str()
        )));
    }
    listed_view(executor.as_ref(), item).await.map(Json)
}

/// The files of one review row's folder, by name, with the tags read from
/// each music file.
#[utoipa::path(
    get, path = "/api/library/scan/review/{id}/files", tag = "library_scan",
    params(("id" = i64, Path, description = "Review row id")),
    responses(
        (status = 200, description = "The folder's files, at most 100 of them", body = ReviewFilesView),
        (status = 404, description = "No review row with that id"),
        (status = 503, description = "The library scan is not configured"),
    ),
    security(("api_key" = []))
)]
pub async fn list_scan_review_files(
    State(storage): State<Storage>,
    State(executor): State<Arc<dyn ScanReviewExecutor>>,
    PathParam(id): PathParam<i64>,
) -> Result<Json<ReviewFilesView>, CiderError> {
    let item = storage
        .scan_review_items()
        .get(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    let refused = item
        .last_refusal
        .as_ref()
        .map(refused_files)
        .transpose()?
        .unwrap_or_default();
    let files = executor.files(&item).await?;
    Ok(Json(files.naming_causes(refused)))
}

/// Search another title for one pending review row: its candidates become the
/// search's, and the row is answered as listed.
#[utoipa::path(
    post, path = "/api/library/scan/review/{id}/search", tag = "library_scan",
    params(("id" = i64, Path, description = "Review row id")),
    request_body = ReviewSearchRequest,
    responses(
        (status = 200, description = "The row with the search's candidates", body = ReviewItemView),
        (status = 400, description = "An empty or overlong title, or a stray field"),
        (status = 404, description = "No review row with that id"),
        (status = 409, description = "The row is not pending"),
        (status = 422, description = "A music row whose folder names no artist"),
        (status = 502, description = "The metadata provider did not answer"),
        (status = 503, description = "The row's library is disabled"),
    ),
    security(("api_key" = []))
)]
pub async fn search_scan_review(
    State(storage): State<Storage>,
    State(executor): State<Arc<dyn ScanReviewExecutor>>,
    State(decisions): State<ReviewDecisionLock>,
    PathParam(id): PathParam<i64>,
    body: AppJson<ReviewSearchRequest>,
) -> Result<Json<ReviewItemView>, CiderError> {
    let query = ReviewQuery::parse(&body.into_inner().query)?;
    let reviews = storage.scan_review_items();
    let item = reviews.get(id).await?.ok_or(CiderError::NotFound)?;
    if item.state != ReviewStatus::Pending {
        return Err(not_pending(&item));
    }
    let searched = executor.search(&item, &query).await?;
    let replaced = relist(
        &storage,
        &decisions,
        item.id,
        searched.parsed_guess.as_ref(),
        &searched.candidates,
    )
    .await?;
    if !replaced {
        return Err(not_pending(&item));
    }
    let item = reviews.get(id).await?.ok_or(CiderError::NotFound)?;
    listed_view(executor.as_ref(), item).await.map(Json)
}

fn not_pending(item: &ScanReviewItem) -> CiderError {
    CiderError::Conflict(format!(
        "review item {} is no longer pending; only a pending item can be searched",
        item.id
    ))
}

/// Apply one review decision.
///
/// Pick a candidate → adopt the unit in place, or skip → ignore it. Both resolve
/// the review row; `adopt` additionally drives the in-place adoption seam
/// through the `ScanReviewExecutor` port. A refused `adopt` leaves the row
/// pending and keeps its message on the row as `last_refusal`, even when the
/// client is gone by then; a `candidate_id` that does not parse answers `400`
/// before the row is read and is not kept.
#[utoipa::path(
    post, path = "/api/library/scan/review", tag = "library_scan",
    request_body = ReviewDecisionRequest,
    responses(
        (status = 200, description = "The decision was applied; what it did, and for an album adopt what it recorded", body = ReviewDecisionView),
        (status = 400, description = "Unknown action, adopt without a candidate, an unlisted candidate, or a candidate whose artist or release group the metadata provider does not know"),
        (status = 404, description = "No review row with that id"),
        (status = 409, description = "The review row is already resolved; or adding the picked series or movie collides with a row the library holds that is not the candidate's, or the row's folder holds no file to adopt or lies under no root folder, both of which leave the row pending"),
        (status = 422, description = "Adopt: no file of the unit matched the chosen candidate, the candidate lists no tracks, every file of the unit duplicates a track that already holds a file, or every file is already recorded for another episode or movie; the message says which, for an album naming each refused file's cause; the row stays pending"),
        (status = 502, description = "Adopt: the metadata provider failed; the row stays pending"),
        (status = 503, description = "Adopt: the candidate's library is disabled"),
    ),
    security(("api_key" = []))
)]
pub async fn apply_scan_review(
    State(storage): State<Storage>,
    State(executor): State<Arc<dyn ScanReviewExecutor>>,
    State(decisions): State<ReviewDecisionLock>,
    body: AppJson<ReviewDecisionRequest>,
) -> Result<Json<ReviewDecisionView>, CiderError> {
    let request = body.into_inner();
    let action = request.action.as_str();
    if action != ACTION_ADOPT && action != ACTION_SKIP {
        return Err(CiderError::BadRequest(format!(
            "action must be `{ACTION_ADOPT}` or `{ACTION_SKIP}`; got `{action}`"
        )));
    }
    let picked = request.candidate_id.as_deref().filter(|id| !id.is_empty());
    if action == ACTION_ADOPT && picked.is_none() {
        return Err(CiderError::BadRequest(
            "an adopt decision requires a candidate_id".to_owned(),
        ));
    }
    let decision = if action == ACTION_ADOPT {
        let picked = picked.unwrap_or_default();
        Decision::Adopt(picked.parse().map_err(|malformed| {
            tracing::debug!(candidate_id = picked, error = %malformed, "a review decision's candidate id does not parse");
            CiderError::from(ScanReviewError::unlisted(picked))
        })?)
    } else {
        Decision::Skip
    };
    let item_id = request.item_id;
    let (reply, outcome) = oneshot::channel();
    let decided = decide(storage, executor, decisions, item_id, decision);
    // A decision runs on a task of its own: a client that disconnects, or a
    // proxy that gives up waiting, drops this request but never stops an
    // adoption half way.
    tokio::spawn(
        async move {
            // With the client gone nobody sees the request log's line for
            // cider's own failure or a provider's, so it is logged here at that
            // line's level.
            if let Err(Err(err)) = reply.send(decided.await) {
                match err {
                    CiderError::Internal(_) | CiderError::StoredData { .. } => {
                        tracing::error!(item_id, error = %err.log_text(), "a review decision whose client left failed");
                    }
                    CiderError::Upstream(_) => {
                        tracing::warn!(item_id, error = %err.log_text(), "a review decision whose client left failed");
                    }
                    _ => {}
                }
            }
        }
        .in_current_span(),
    );
    // The decision drops its reply unanswered only when it panicked.
    outcome
        .await
        .unwrap_or_else(|_closed| {
            tracing::error!(item_id, "a review decision did not complete");
            Err(CiderError::Internal(
                "review decision did not complete".to_owned(),
            ))
        })
        .map(Json)
}

#[cfg(test)]
mod tests {
    use cider_storage::repo::{ReviewMedia, ReviewStatus, ScanReviewItem};

    use super::{FolderView, ReviewMediaView, to_review_item_view};

    #[test]
    fn each_review_library_is_served_as_storage_spells_it() {
        let libraries = [ReviewMedia::Movie, ReviewMedia::Series, ReviewMedia::Music];

        assert_eq!(
            libraries
                .iter()
                .map(|media| serde_json::json!(media.as_str()))
                .collect::<Vec<_>>(),
            libraries
                .iter()
                .map(|&media| serde_json::to_value(ReviewMediaView::from(media)))
                .collect::<Result<Vec<_>, _>>()
                .expect("a library serialises"),
            "the wire spells each review library as its stored column does",
        );
    }

    #[test]
    fn a_corrupt_stored_candidates_value_keeps_its_decode_error_as_the_source() {
        let row = ScanReviewItem {
            id: 1,
            media_type: ReviewMedia::Movie,
            path: "/movies/Film (2020)/Film.mkv".to_owned(),
            parsed_guess: None,
            candidates: "not json".to_owned(),
            state: ReviewStatus::Pending,
            created_at: 1,
            resolved_at: None,
            last_refusal: None,
        };
        let folder = FolderView {
            file_count: 0,
            size_bytes: 0,
            formats: Vec::new(),
        };

        let err = to_review_item_view(row, folder).expect_err("corrupt candidates do not decode");

        assert_eq!(
            (500, "internal", "internal server error".to_owned(), true),
            (
                err.status().as_u16(),
                err.code(),
                err.public_message(),
                std::error::Error::source(&err)
                    .is_some_and(<dyn std::error::Error>::is::<serde_json::Error>),
            ),
            "a stored value that does not decode is cider's 500 and keeps the decode error: {err:?}",
        );
    }
}
