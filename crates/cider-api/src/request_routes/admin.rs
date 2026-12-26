//! The operator (admin) request endpoints.
//!
//! These live on the authed operator router, which takes an admin api key or an
//! admin session, so a `role=user` portal session cannot reach them.
//!
//! The approver is always [`Approver::Operator`], never read from the request
//! body, so an operator decision records `approved_by: "operator"` (or
//! `declined_by`) on its event and leaves the request's `decided_by` `NULL`.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::routing::{get, post};
use cider_common::api::{AppJson, AppQuery};
use cider_common::error::CiderError;
use cider_core::{Request, RequestStatus, RequestTarget};
use cider_requests::Approver;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::operator_routes::OperatorRoutes;
use crate::time;
use crate::ws::EventHub;

use super::ops::{self, RequestOps, require_request_ops};
use super::progress::{ProgressReads, RequestProgressView};
use super::requests::{self, RequestKindView, RequestStatusView, TargetIds};

const ROUTE_ADMIN_REQUESTS: &str = "/api/admin/requests";
const ROUTE_ADMIN_REQUEST_APPROVE: &str = "/api/admin/requests/{id}/approve";
const ROUTE_ADMIN_REQUEST_DECLINE: &str = "/api/admin/requests/{id}/decline";

/// Query parameters for `GET /api/admin/requests`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AdminRequestParams {
    /// Restrict to one lifecycle status (`pending` | `approved` | `declined` |
    /// `completed`). Absent lists every request.
    #[serde(default)]
    pub status: Option<String>,
    /// Free-text title substring the request must contain (matched literally,
    /// case-insensitive). Absent applies no title filter.
    #[serde(default)]
    pub q: Option<String>,
}

/// The wire view of one request for the admin queue — carries the requester id
/// (which the request-user view omits) and the decision audit fields.
#[derive(Debug, Serialize, ToSchema)]
pub struct AdminRequestView {
    /// Request id.
    pub id: i64,
    /// The request user who made the ask.
    pub requester_id: i64,
    /// `movie` or `series`.
    pub kind: RequestKindView,
    /// TMDB id, when the target carries one.
    pub tmdb_id: Option<u32>,
    /// TVDB id, for a series target.
    pub tvdb_id: Option<u32>,
    /// The target's title, snapshotted at create time.
    pub title: String,
    /// The target's year, snapshotted at create time, when known.
    pub year: Option<u16>,
    /// The target's poster URL, snapshotted at create time, when known.
    pub poster_url: Option<String>,
    /// Requested season numbers, for a partial-series request (empty otherwise).
    pub season_partial: Vec<u16>,
    /// Lifecycle status.
    pub status: RequestStatusView,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// Decision time, Unix seconds, when decided.
    pub decided_at: Option<i64>,
    /// The deciding request user's id, when a request user decided (NULL for an
    /// operator or auto decision).
    ///
    /// A NULL cannot be told apart further: whether the auto-approve rule or an
    /// operator decided survives only on the emitted event's `approved_by`
    /// label, never on this queryable row (an accepted limitation: the
    /// column is a `users` FK and neither actor is a request user).
    pub decided_by: Option<i64>,
    /// Decline reason, when declined.
    pub decline_reason: Option<String>,
    /// The library row of the requested title — the movie for a movie request,
    /// the series for a series request — when it is in the library. Resolved on
    /// every read, so a title deleted from the library reads `null` rather than
    /// pointing at an id a later add may reuse. A failed lookup also reads
    /// `null`: the link only decorates the row, so it never fails the queue or
    /// an approve / decline that has already committed.
    pub library_id: Option<i64>,
    /// What the title is doing now, for an approved or completed request;
    /// `null` otherwise, and when a read fails.
    pub progress: Option<RequestProgressView>,
}

impl AdminRequestView {
    fn new(
        request: Request,
        library_id: Option<i64>,
        progress: Option<RequestProgressView>,
    ) -> Self {
        let target = TargetIds::from(request.target);
        let season_partial = requests::season_numbers(request.partial);
        Self {
            id: request.id,
            requester_id: request.requester_id,
            kind: target.kind.into(),
            tmdb_id: target.tmdb,
            tvdb_id: target.tvdb,
            title: request.target_title,
            year: request.target_year,
            poster_url: request.target_poster_url,
            season_partial,
            status: request.status.into(),
            created_at: request.created_at,
            decided_at: request.decided_at,
            decided_by: request.decided_by,
            decline_reason: request.decline_reason,
            library_id,
            progress,
        }
    }
}

// The create-time title snapshot plus the kind and ids, so `q` needs no
// metadata lookup per request.
fn searchable(request: &Request) -> String {
    let target = TargetIds::from(request.target);
    format!(
        "{} {} {} {}",
        request.target_title,
        target.kind.as_str(),
        target.tmdb.map(|id| id.to_string()).unwrap_or_default(),
        target.tvdb.map(|id| id.to_string()).unwrap_or_default(),
    )
}

async fn resolve_library_id(
    storage: &cider_storage::Storage,
    request_id: i64,
    target: RequestTarget,
) -> Option<i64> {
    let found = match target {
        RequestTarget::Movie { tmdb_id } => storage
            .movies()
            .by_tmdb_id(tmdb_id)
            .await
            .map(|found| found.map(|movie| movie.id)),
        RequestTarget::Series { tvdb_id, .. } => storage
            .series()
            .by_tvdb_id(tvdb_id)
            .await
            .map(|found| found.map(|series| series.id)),
    };
    found.unwrap_or_else(|err| {
        tracing::warn!(request_id, error = %err, "failed to resolve a request's library link");
        None
    })
}

async fn admin_view(
    storage: &cider_storage::Storage,
    reads: &ProgressReads<'_>,
    request: Request,
) -> AdminRequestView {
    let library_id = resolve_library_id(storage, request.id, request.target).await;
    let progress = reads.of(&request).await;
    AdminRequestView::new(request, library_id, progress)
}

/// Body of `POST /api/admin/requests/{id}/decline`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct DeclineRequestBody {
    /// Optional human-readable decline reason, recorded on the request and the
    /// emitted event.
    #[serde(default)]
    pub reason: Option<String>,
}

fn parse_status(status: Option<&str>) -> Result<Option<RequestStatus>, CiderError> {
    status
        .map(|raw| {
            RequestStatus::parse(raw)
                .ok_or_else(|| CiderError::BadRequest(format!("unknown request status {raw:?}")))
        })
        .transpose()
}

pub(crate) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(ROUTE_ADMIN_REQUESTS, get(list_requests))
        .route(ROUTE_ADMIN_REQUEST_APPROVE, post(approve_request))
        .route(ROUTE_ADMIN_REQUEST_DECLINE, post(decline_request))
}

/// `GET /api/admin/requests` — the review queue, optionally filtered by status
/// and/or a title substring.
#[utoipa::path(
    get,
    path = "/api/admin/requests",
    tag = "request-admin",
    params(AdminRequestParams),
    responses(
        (status = 200, description = "The request queue", body = [AdminRequestView]),
        (status = 400, description = "Unknown status filter")
    ),
    security(("api_key" = []))
)]
pub async fn list_requests(
    State(storage): State<cider_storage::Storage>,
    State(hub): State<EventHub>,
    params: AppQuery<AdminRequestParams>,
) -> Result<Json<Vec<AdminRequestView>>, CiderError> {
    let params = params.into_inner();
    let status = parse_status(params.status.as_deref())?;
    let needle = params.q.map(|q| q.to_lowercase());
    let rows = storage.requests().list(status).await?;
    let reads = ProgressReads::read(&storage, &hub, time::now_whole_second()).await;
    let mut views = Vec::with_capacity(rows.len());
    for row in rows {
        if needle
            .as_ref()
            .is_none_or(|needle| searchable(&row).to_lowercase().contains(needle))
        {
            views.push(admin_view(&storage, &reads, row).await);
        }
    }
    Ok(Json(views))
}

/// `POST /api/admin/requests/{id}/approve` — approve as the operator.
#[utoipa::path(
    post,
    path = "/api/admin/requests/{id}/approve",
    tag = "request-admin",
    params(("id" = i64, Path, description = "Request id")),
    responses(
        (status = 200, description = "The approved request", body = AdminRequestView),
        (status = 404, description = "No such request"),
        (status = 409, description = "Request is not pending"),
        (status = 422, description = "The metadata provider does not list a season asked for; the request stays pending"),
        (status = 502, description = "Library or metadata provider failure"),
        (status = 503, description = "Target library disabled or missing its root folder or quality profile")
    ),
    security(("api_key" = []))
)]
pub async fn approve_request(
    State(storage): State<cider_storage::Storage>,
    State(hub): State<EventHub>,
    State(event_bus): State<Arc<cider_events::EventBus>>,
    State(ops): State<Option<Arc<dyn RequestOps>>>,
    Path(id): Path<i64>,
) -> Result<Json<AdminRequestView>, CiderError> {
    let ops = Arc::clone(require_request_ops(ops.as_ref())?);
    let owned = storage.clone();
    let approved = ops::run_to_end(async move {
        ops::request_service(&owned, &event_bus, &ops)
            .approve_request(id, Approver::Operator, time::now_whole_second())
            .await
    })
    .await?;
    let reads = ProgressReads::read(&storage, &hub, time::now_whole_second()).await;
    Ok(Json(admin_view(&storage, &reads, approved).await))
}

/// `POST /api/admin/requests/{id}/decline` — decline with a reason.
#[utoipa::path(
    post,
    path = "/api/admin/requests/{id}/decline",
    tag = "request-admin",
    params(("id" = i64, Path, description = "Request id")),
    request_body = DeclineRequestBody,
    responses(
        (status = 200, description = "The declined request", body = AdminRequestView),
        (status = 404, description = "No such request"),
        (status = 409, description = "Request is not pending")
    ),
    security(("api_key" = []))
)]
pub async fn decline_request(
    State(storage): State<cider_storage::Storage>,
    State(event_bus): State<Arc<cider_events::EventBus>>,
    State(ops): State<Option<Arc<dyn RequestOps>>>,
    Path(id): Path<i64>,
    body: AppJson<DeclineRequestBody>,
) -> Result<Json<AdminRequestView>, CiderError> {
    let ops = require_request_ops(ops.as_ref())?;
    let declined = ops::request_service(&storage, &event_bus, ops)
        .decline_request(
            id,
            Approver::Operator,
            body.into_inner().reason,
            time::now_whole_second(),
        )
        .await?;
    let library_id = resolve_library_id(&storage, declined.id, declined.target).await;
    Ok(Json(AdminRequestView::new(declined, library_id, None)))
}

#[cfg(test)]
mod test;
