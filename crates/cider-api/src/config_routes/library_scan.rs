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

pub(crate) mod decision;
pub(crate) mod port;
pub(crate) mod view;

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path as PathParam, State};
use cider_common::api::{AppJson, AppQuery};
use cider_common::error::CiderError;
use cider_storage::Storage;
use cider_storage::repo::{ReviewStatus, ScanReviewItem};
use jiff::Timestamp;
use tokio::sync::oneshot;
use tracing::Instrument as _;

use crate::ws::{EventHub, ScanDeferral};

use self::decision::Decision;
use self::port::{ScanReviewError, ScanReviewExecutor};
use self::view::{
    ReviewDecisionRequest, ReviewDecisionView, ReviewFilesView, ReviewItemView, ReviewPage,
    ReviewPageParams, ReviewSearchRequest, ScanStatusView,
};

pub use self::decision::{ReviewDecisionLock, adopt_review_item, relist};
pub use self::port::ReviewQuery;

const ACTION_ADOPT: &str = "adopt";
const ACTION_SKIP: &str = "skip";

const DEFAULT_REVIEW_LIMIT: i64 = 50;
// The review list is paginated by contract: no request pulls the whole set.
const MAX_REVIEW_LIMIT: i64 = 200;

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

async fn listed_view(
    executor: &dyn ScanReviewExecutor,
    item: ScanReviewItem,
) -> Result<ReviewItemView, CiderError> {
    let folder = executor
        .folders(std::slice::from_ref(&item))
        .await?
        .pop()
        .ok_or_else(|| CiderError::Internal("no folder was read for the row".to_owned()))?;
    view::to_review_item_view(item, folder)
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
        .map(|(row, folder)| view::to_review_item_view(row, folder))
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
        .map(view::refused_files)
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
    let replaced = decision::relist(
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
    let decided = decision::decide(storage, executor, decisions, item_id, decision);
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
