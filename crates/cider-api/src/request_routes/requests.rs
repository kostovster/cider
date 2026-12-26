//! The request-user request endpoints.
//!
//! These live on the PUBLIC router behind
//! [`require_session`](crate::auth_routes::require_session); the mutations
//! additionally carry [`require_csrf`](crate::auth_routes::require_csrf).
//!
//! **Identity always comes from the authenticated session**, never the request
//! body: the `requester_id` is read off
//! [`AuthenticatedSession`](crate::auth_routes::AuthenticatedSession),
//! so a body that tries to set a different requester is structurally ignored
//! (there is no such field on the DTOs).

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_core::{
    Request, RequestStatus, RequestTarget, RequestTargetKind, SeasonPartial, TmdbId, TvdbId,
};
use cider_events::EventBus;
use cider_search::AdapterCache;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::change;
use crate::library_state::InFlight;
use crate::time;
use crate::ws::EventHub;

use super::ops::{self, RequestOps, require_request_ops};
use super::progress::{PortalProgressView, ProgressReads};
use super::take_back;

const ME_HISTORY_LIMIT: i64 = 200;

/// Body of `POST /api/request/movies`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateMovieRequest {
    /// TMDB id of the requested movie.
    pub tmdb_id: u32,
}

/// Body of `POST /api/request/series`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateSeriesRequest {
    /// TVDB id of the requested series (the natural key).
    pub tvdb_id: u32,
    /// Optional TMDB cross-reference.
    #[serde(default)]
    pub tmdb_id: Option<u32>,
    /// Optional partial-season selection — the season numbers requested. Absent
    /// or empty means the whole series.
    #[serde(default)]
    pub season_partial: Option<Vec<u16>>,
}

/// A request's lifecycle status on the wire, spelled as the storage contract
/// spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatusView {
    /// Awaiting an admin decision.
    Pending,
    /// Approved and not yet satisfied.
    Approved,
    /// Declined by an admin.
    Declined,
    /// Approved and since satisfied by an import.
    Completed,
}

impl From<RequestStatus> for RequestStatusView {
    fn from(status: RequestStatus) -> Self {
        match status {
            RequestStatus::Pending => Self::Pending,
            RequestStatus::Approved => Self::Approved,
            RequestStatus::Declined => Self::Declined,
            RequestStatus::Completed => Self::Completed,
        }
    }
}

impl From<RequestStatusView> for RequestStatus {
    fn from(status: RequestStatusView) -> Self {
        match status {
            RequestStatusView::Pending => Self::Pending,
            RequestStatusView::Approved => Self::Approved,
            RequestStatusView::Declined => Self::Declined,
            RequestStatusView::Completed => Self::Completed,
        }
    }
}

/// What a request asks for on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestKindView {
    /// A movie.
    Movie,
    /// A series.
    Series,
}

impl From<RequestTargetKind> for RequestKindView {
    fn from(kind: RequestTargetKind) -> Self {
        match kind {
            RequestTargetKind::Movie => Self::Movie,
            RequestTargetKind::Series => Self::Series,
        }
    }
}

/// What a requester can do with a request of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestActionView {
    /// Take it back.
    Cancel,
    /// Make the same request again, since what it brought is gone.
    AskAgain,
}

/// The wire view of one request — the caller's own request row projected for the
/// portal UI.
#[derive(Debug, Serialize, ToSchema)]
pub struct RequestView {
    /// Request id.
    pub id: i64,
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
    /// Decline reason, when declined.
    pub decline_reason: Option<String>,
    /// What the title is doing now, for an approved or completed request;
    /// `null` otherwise, and when a read fails.
    pub progress: Option<PortalProgressView>,
    /// What the caller can do with it now; `null` when nothing.
    #[schema(required = true)]
    pub action: Option<RequestActionView>,
}

impl RequestView {
    async fn read(request: Request, reads: &ProgressReads<'_>) -> Self {
        let progress = reads.of(&request).await.map(PortalProgressView::from);
        let action = if matches!(progress, Some(PortalProgressView::Gone)) {
            reads
                .admits_again(&request)
                .await
                .then_some(RequestActionView::AskAgain)
        } else {
            reads
                .can_be_taken_back(&request)
                .await
                .then_some(RequestActionView::Cancel)
        };
        Self::new(request, progress, action)
    }

    fn new(
        request: Request,
        progress: Option<PortalProgressView>,
        action: Option<RequestActionView>,
    ) -> Self {
        let target = TargetIds::from(request.target);
        let season_partial = season_numbers(request.partial);
        Self {
            id: request.id,
            kind: target.kind.into(),
            tmdb_id: target.tmdb,
            tvdb_id: target.tvdb,
            title: request.target_title,
            year: request.target_year,
            poster_url: request.target_poster_url,
            season_partial,
            status: request.status.into(),
            created_at: request.created_at,
            decline_reason: request.decline_reason,
            progress,
            action,
        }
    }
}

/// The wire-projected ids of a [`RequestTarget`]: the kind plus whichever
/// external ids it carries.
pub(super) struct TargetIds {
    pub kind: RequestTargetKind,
    /// TMDB id, when the target carries one.
    pub tmdb: Option<u32>,
    /// TVDB id, for a series target.
    pub tvdb: Option<u32>,
}

impl From<RequestTarget> for TargetIds {
    fn from(target: RequestTarget) -> Self {
        let kind = target.kind();
        match target {
            RequestTarget::Movie { tmdb_id } => Self {
                kind,
                tmdb: Some(tmdb_id.get()),
                tvdb: None,
            },
            RequestTarget::Series { tvdb_id, tmdb_id } => Self {
                kind,
                tmdb: tmdb_id.map(TmdbId::get),
                tvdb: Some(tvdb_id.get()),
            },
        }
    }
}

pub(super) fn season_numbers(partial: Option<SeasonPartial>) -> Vec<u16> {
    partial
        .map(|partial| partial.season_numbers.into_iter().collect())
        .unwrap_or_default()
}

/// `POST /api/request/movies` — request a movie by TMDB id.
///
/// The requester is the authenticated session user, never a body field.
#[utoipa::path(
    post,
    path = "/api/request/movies",
    tag = "request-portal",
    request_body = CreateMovieRequest,
    responses(
        (status = 201, description = "Request created", body = RequestView),
        (status = 400, description = "Malformed body or an invalid TMDB id"),
        (status = 401, description = "No active request session"),
        (status = 403, description = "CSRF check failed"),
        (status = 409, description = "The movie is not open to request (held, downloading or already requested)"),
        (status = 422, description = "No such movie"),
        (status = 502, description = "Metadata provider failure, or a library add failure on auto-approve"),
        (status = 503, description = "Movie library disabled, or missing its root folder or quality profile on auto-approve")
    ),
    security(("session_cookie" = []))
)]
pub async fn create_movie_request(
    State(storage): State<cider_storage::Storage>,
    State(hub): State<EventHub>,
    State(event_bus): State<Arc<EventBus>>,
    State(ops): State<Option<Arc<dyn RequestOps>>>,
    axum::Extension(session): axum::Extension<crate::auth_routes::AuthenticatedSession>,
    body: AppJson<CreateMovieRequest>,
) -> Result<(StatusCode, Json<RequestView>), CiderError> {
    let ops = require_request_ops(ops.as_ref())?;
    let tmdb_id = TmdbId::try_from(body.into_inner().tmdb_id)
        .map_err(|e| CiderError::BadRequest(e.to_string()))?;
    let target = RequestTarget::Movie { tmdb_id };
    create(
        &storage,
        &hub,
        event_bus,
        Arc::clone(ops),
        session.user_id,
        target,
        None,
    )
    .await
}

/// `POST /api/request/series` — request a series by TVDB id.
///
/// The requester is the authenticated session user, never a body field.
#[utoipa::path(
    post,
    path = "/api/request/series",
    tag = "request-portal",
    request_body = CreateSeriesRequest,
    responses(
        (status = 201, description = "Request created", body = RequestView),
        (status = 400, description = "Malformed body or an invalid TVDB or TMDB id"),
        (status = 401, description = "No active request session"),
        (status = 403, description = "CSRF check failed"),
        (status = 409, description = "The series, or a season asked for, is not open to request (held, downloading or already requested)"),
        (status = 422, description = "No such series, or a season asked for that neither the provider nor the library lists, and then no request is created; on auto-approve also a season the provider stopped listing since it was last read, and then the request stays pending"),
        (status = 502, description = "Metadata provider failure, or a library add failure on auto-approve"),
        (status = 503, description = "TV library disabled, or missing its root folder or quality profile on auto-approve")
    ),
    security(("session_cookie" = []))
)]
pub async fn create_series_request(
    State(storage): State<cider_storage::Storage>,
    State(hub): State<EventHub>,
    State(event_bus): State<Arc<EventBus>>,
    State(ops): State<Option<Arc<dyn RequestOps>>>,
    axum::Extension(session): axum::Extension<crate::auth_routes::AuthenticatedSession>,
    body: AppJson<CreateSeriesRequest>,
) -> Result<(StatusCode, Json<RequestView>), CiderError> {
    let ops = require_request_ops(ops.as_ref())?;
    let body = body.into_inner();
    let series_key =
        TvdbId::try_from(body.tvdb_id).map_err(|e| CiderError::BadRequest(e.to_string()))?;
    let cross_ref = body
        .tmdb_id
        .map(TmdbId::try_from)
        .transpose()
        .map_err(|e| CiderError::BadRequest(e.to_string()))?;
    let target = RequestTarget::Series {
        tvdb_id: series_key,
        tmdb_id: cross_ref,
    };
    let partial = body
        .season_partial
        .filter(|seasons| !seasons.is_empty())
        .map(|seasons| SeasonPartial {
            season_numbers: seasons.into_iter().collect::<BTreeSet<u16>>(),
        });
    create(
        &storage,
        &hub,
        event_bus,
        Arc::clone(ops),
        session.user_id,
        target,
        partial,
    )
    .await
}

async fn create(
    storage: &cider_storage::Storage,
    hub: &EventHub,
    event_bus: Arc<EventBus>,
    ops: Arc<dyn RequestOps>,
    user_id: i64,
    target: RequestTarget,
    partial: Option<SeasonPartial>,
) -> Result<(StatusCode, Json<RequestView>), CiderError> {
    let in_flight = InFlight::read(storage, hub).await?;
    let owned = storage.clone();
    let created = change::run_to_end(async move {
        ops::request_service(&owned, &event_bus, &ops)
            .create_request(
                user_id,
                target,
                partial,
                in_flight.titles(),
                time::now_whole_second(),
            )
            .await
            .map_err(CiderError::from)
    })
    .await?;
    let reads = ProgressReads::read(storage, hub, time::now_whole_second()).await;
    Ok((
        StatusCode::CREATED,
        Json(RequestView::read(created, &reads).await),
    ))
}

#[derive(PartialEq, Eq, Hash)]
struct Asked {
    title: RequestTarget,
    seasons: Option<SeasonPartial>,
}

impl Asked {
    fn by(request: &Request) -> Self {
        Self {
            title: request.target.by_own_id(),
            seasons: request.partial.clone(),
        }
    }
}

/// `GET /api/request/me/requests` — the caller's own requests, newest first,
/// of several for the same title and seasons only the newest.
///
/// Scoped to the session user via `RequestRepo::history`, so another user's
/// requests are never visible.
#[utoipa::path(
    get,
    path = "/api/request/me/requests",
    tag = "request-portal",
    responses(
        (status = 200, description = "The caller's own requests", body = [RequestView]),
        (status = 401, description = "No active request session")
    ),
    security(("session_cookie" = []))
)]
pub async fn my_requests(
    State(storage): State<cider_storage::Storage>,
    State(hub): State<EventHub>,
    axum::Extension(session): axum::Extension<crate::auth_routes::AuthenticatedSession>,
) -> Result<Json<Vec<RequestView>>, CiderError> {
    let rows = storage
        .requests()
        .history(session.user_id, ME_HISTORY_LIMIT)
        .await?;
    let reads = ProgressReads::read(&storage, &hub, time::now_whole_second()).await;
    let mut listed = HashSet::new();
    let mut views = Vec::with_capacity(rows.len());
    for row in rows {
        if listed.insert(Asked::by(&row)) {
            views.push(RequestView::read(row, &reads).await);
        }
    }
    Ok(Json(views))
}

/// `DELETE /api/request/me/requests/{id}` — take an own request back.
///
/// Until something it asks for has arrived: a title only this request added
/// leaves the library, of any other title what the approval switched on goes
/// off, and the downloads started for it leave their clients after the answer.
#[utoipa::path(
    delete,
    path = "/api/request/me/requests/{id}",
    tag = "request-portal",
    params(("id" = i64, Path, description = "Request id")),
    responses(
        (status = 204, description = "Request taken back"),
        (status = 401, description = "No active request session"),
        (status = 403, description = "CSRF check failed"),
        (status = 404, description = "The caller has no such request"),
        (status = 409, description = "Something it asks for has already arrived or is being added right now, or the request was declined; nothing changed")
    ),
    security(("session_cookie" = []))
)]
pub async fn cancel_my_request(
    State(storage): State<cider_storage::Storage>,
    State(clients): State<AdapterCache>,
    State(event_bus): State<Arc<EventBus>>,
    State(ops): State<Option<Arc<dyn RequestOps>>>,
    axum::Extension(session): axum::Extension<crate::auth_routes::AuthenticatedSession>,
    Path(id): Path<i64>,
) -> Result<StatusCode, CiderError> {
    let ops = require_request_ops(ops.as_ref())?;
    let taken_back = ops::request_service(&storage, &event_bus, ops)
        .take_back(id, session.user_id)
        .await?;
    take_back::follow_up(&storage, &clients, taken_back);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod test;
