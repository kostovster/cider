//! How a review decision changes its row: one decision at a time, on a pending
//! row only, and a refused Adopt kept on the row.

use std::sync::Arc;

use cider_common::error::CiderError;
use cider_core::CandidateRef;
use cider_storage::repo::{ParsedGuess, ReviewStatus};
use cider_storage::{Storage, StorageError};
use jiff::Timestamp;
use tokio::sync::{Mutex, MutexGuard};

use super::port::{ScanReviewError, ScanReviewExecutor};
use super::view::{ReviewCandidate, ReviewDecisionView};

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

pub(super) enum Decision {
    Adopt(CandidateRef),
    Skip,
}

pub(super) async fn decide(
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
