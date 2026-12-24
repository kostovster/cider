//! The [`ScanReviewExecutor`] port the scan engine implements, and what it takes
//! and answers.

use std::borrow::Cow;

use async_trait::async_trait;
use cider_common::error::CiderError;
use cider_core::CandidateRef;
use cider_storage::repo::{ParsedGuess, ReviewRefusal, ScanReviewItem};
use jiff::Timestamp;

use super::view::{
    AlbumAdoption, FolderView, ReviewCandidate, ReviewDecisionView, ReviewFilesView, UnrecordedFile,
};

const MAX_SEARCH_QUERY_CHARS: usize = 200;

const SCAN_UNCONFIGURED: &str = "library scan is not configured on this server";

/// What a search of a review row found: the row's folder read again, and the
/// candidates the search scored.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewSearch {
    /// How the row's folder reads now, `None` when it reads as nothing.
    pub parsed_guess: Option<ParsedGuess>,
    /// The candidates, in rank order.
    pub candidates: Vec<ReviewCandidate>,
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

/// What the scan review asks of the scan engine for its rows: adopt a picked
/// candidate in place, search the metadata provider for a title, and read the
/// folders and their files.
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

impl From<AdoptionOutcome> for ReviewDecisionView {
    fn from(outcome: AdoptionOutcome) -> Self {
        match outcome {
            AdoptionOutcome::Album(album) => Self::AlbumAdopted(album),
            AdoptionOutcome::Recorded => Self::Adopted,
        }
    }
}
