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
use cider_requests::RequestService;
use cider_search::{AdapterCache, SearchService};
use cider_storage::repo::LeftDownload;
use serde::{Deserialize, Serialize};
use tracing::Instrument as _;
use utoipa::ToSchema;

use crate::config_routes::time;
use crate::library_state;
use crate::ws::EventHub;

use super::ops::{self, RequestOps, require_request_ops};
use super::progress::{PortalProgressView, ProgressReads};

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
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
    )
)]
pub async fn create_movie_request(
    State(storage): State<cider_storage::Storage>,
    State(hub): State<EventHub>,
    State(event_bus): State<Arc<cider_events::EventBus>>,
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
        ops::request_service(&storage, &event_bus, ops),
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
        (status = 422, description = "No such series, or on auto-approve a season asked for that the provider does not list; the request then stays pending"),
        (status = 502, description = "Metadata provider failure, or a library add failure on auto-approve"),
        (status = 503, description = "TV library disabled, or missing its root folder or quality profile on auto-approve")
    )
)]
pub async fn create_series_request(
    State(storage): State<cider_storage::Storage>,
    State(hub): State<EventHub>,
    State(event_bus): State<Arc<cider_events::EventBus>>,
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
        ops::request_service(&storage, &event_bus, ops),
        session.user_id,
        target,
        partial,
    )
    .await
}

async fn create(
    storage: &cider_storage::Storage,
    hub: &EventHub,
    service: RequestService<'_>,
    user_id: i64,
    target: RequestTarget,
    partial: Option<SeasonPartial>,
) -> Result<(StatusCode, Json<RequestView>), CiderError> {
    let downloading = library_state::downloading_now(storage, hub).await?;
    let created = service
        .create_request(
            user_id,
            target,
            partial,
            &downloading,
            time::now_whole_second(),
        )
        .await?;
    let reads = ProgressReads::read(storage, hub, time::now_whole_second()).await;
    Ok((
        StatusCode::CREATED,
        Json(RequestView::read(created, &reads).await),
    ))
}

// What a request asks for, by the title's own key: a series is known by its
// TVDB id alone, whatever cross-reference a request carries.
fn asked(request: &Request) -> (RequestTarget, Option<SeasonPartial>) {
    let target = match request.target {
        RequestTarget::Movie { .. } => request.target,
        RequestTarget::Series { tvdb_id, .. } => RequestTarget::Series {
            tvdb_id,
            tmdb_id: None,
        },
    };
    (target, request.partial.clone())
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
    )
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
        if listed.insert(asked(&row)) {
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
        (status = 403, description = "Not the caller's request, or CSRF check failed"),
        (status = 404, description = "No such request"),
        (status = 409, description = "Something it asks for has already arrived or is being added right now, or the request was declined; nothing changed")
    )
)]
pub async fn cancel_my_request(
    State(storage): State<cider_storage::Storage>,
    State(clients): State<AdapterCache>,
    State(event_bus): State<Arc<cider_events::EventBus>>,
    State(ops): State<Option<Arc<dyn RequestOps>>>,
    axum::Extension(session): axum::Extension<crate::auth_routes::AuthenticatedSession>,
    Path(id): Path<i64>,
) -> Result<StatusCode, CiderError> {
    let ops = require_request_ops(ops.as_ref())?;
    let downloads = ops::request_service(&storage, &event_bus, ops)
        .take_back(id, session.user_id)
        .await?;
    if !downloads.is_empty() {
        tokio::spawn(remove_downloads(storage, clients, downloads).in_current_span());
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_downloads(
    storage: cider_storage::Storage,
    clients: AdapterCache,
    downloads: Vec<LeftDownload>,
) {
    let service = SearchService::new(&storage, clients);
    for LeftDownload {
        download_client,
        external_id,
    } in downloads
    {
        if let Err(err) = service
            .remove_on_client(download_client, &external_id, true)
            .await
        {
            tracing::warn!(
                download_client,
                external_id,
                error = %err,
                "a request taken back retired its open grab; the download stays on its client, remove it there by hand",
            );
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::panic,
        clippy::too_many_lines
    )]
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use cider_core::{
        GrabStatus, GrabTargetKind, Request as CoreRequest, RequestStatus, RequestTarget, TmdbId,
        TvdbId,
    };
    use cider_search::{QueueItemView, QueueStateView};
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{GrabTarget, GrabbedBy, NewGrab};
    use std::sync::Arc;
    use tower::ServiceExt;

    use crate::client_queues::ClientQueue;
    use crate::request_routes::test_harness::{
        PORTAL_SENTENCE, SESSION_COOKIE, json_body, router_with_portal, router_with_request_ops,
        seed_approved_movie_waiting_for_cinemas, seed_library_movie, seed_user_session,
        waiting_line,
    };
    use crate::router::test_harness::deps;
    use crate::router::{RouterDeps, build_router};
    use crate::ws::EventHub;

    use super::{RequestStatusView, RequestView};

    #[test]
    fn every_status_is_served_as_its_storage_string() {
        for status in RequestStatus::ALL {
            let served = serde_json::to_value(RequestStatusView::from(status)).expect("serialize");
            assert_eq!(serde_json::json!(status.as_str()), served);
        }
    }

    #[test]
    fn request_view_carries_the_snapshot_fields() {
        let request = CoreRequest {
            id: 3,
            requester_id: 7,
            target: RequestTarget::Series {
                tvdb_id: TvdbId::try_from(81189_u32).expect("tvdb"),
                tmdb_id: None,
            },
            target_title: "Breaking Bad".to_owned(),
            target_year: Some(2008),
            target_poster_url: Some("https://image.example/bb.jpg".to_owned()),
            status: RequestStatus::Pending,
            partial: None,
            created_at: 100,
            decided_at: None,
            decided_by: None,
            decline_reason: None,
            turned_on_new_seasons: false,
        };
        let view = RequestView::new(request, None, None);
        assert_eq!("Breaking Bad", view.title);
        assert_eq!(Some(2008), view.year);
        assert_eq!(
            Some("https://image.example/bb.jpg".to_owned()),
            view.poster_url
        );
    }

    #[test]
    fn request_view_serves_each_target_kind_as_its_word() {
        let request = |target| CoreRequest {
            id: 3,
            requester_id: 7,
            target,
            target_title: "Title".to_owned(),
            target_year: None,
            target_poster_url: None,
            status: RequestStatus::Pending,
            partial: None,
            created_at: 100,
            decided_at: None,
            decided_by: None,
            decline_reason: None,
            turned_on_new_seasons: false,
        };
        let movie = RequestTarget::Movie {
            tmdb_id: TmdbId::try_from(550_u32).expect("tmdb"),
        };
        let series = RequestTarget::Series {
            tvdb_id: TvdbId::try_from(81189_u32).expect("tvdb"),
            tmdb_id: None,
        };
        for (target, kind) in [(movie, "movie"), (series, "series")] {
            let served = serde_json::to_value(RequestView::new(request(target), None, None))
                .expect("serialize");
            assert_eq!(serde_json::json!(kind), served["kind"]);
        }
    }

    // Build a state-changing portal request carrying a valid session cookie
    // and the matching `X-CSRF-Token` header — the pair a real browser sends
    // so the CSRF + session layers both pass.
    fn authed_mutation(
        method: &str,
        uri: &str,
        session_id: &str,
        csrf: &str,
        body: Option<&str>,
    ) -> Request<Body> {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, format!("{SESSION_COOKIE}={session_id}"))
            .header("x-csrf-token", csrf);
        if body.is_some() {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        let body = body.map_or_else(Body::empty, |json| Body::from(json.to_owned()));
        builder.body(body).unwrap()
    }

    #[tokio::test]
    async fn create_movie_request_uses_the_session_user_not_the_body() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let (session, csrf, user_id) = seed_user_session(&storage, 7).await;

        // The body carries an attacker-chosen requester_id / decided_by; the
        // DTO has no such field, so they are structurally ignored — the row's
        // requester is the SESSION user.
        let resp = app
            .oneshot(authed_mutation(
                "POST",
                "/api/request/movies",
                &session,
                &csrf,
                Some(r#"{"tmdb_id":550,"requester_id":9999,"decided_by":1}"#),
            ))
            .await
            .expect("create response");
        assert_eq!(StatusCode::CREATED, resp.status());

        let rows = storage
            .requests()
            .history(user_id, 10)
            .await
            .expect("history");
        assert_eq!(1, rows.len(), "exactly one request written");
        assert_eq!(
            user_id, rows[0].requester_id,
            "requester is the session user, never the body's 9999",
        );
        assert_eq!(RequestStatus::Pending, rows[0].status);
        storage.close().await;
    }

    #[tokio::test]
    async fn create_series_request_with_partial_is_pending() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let (session, csrf, user_id) = seed_user_session(&storage, 7).await;

        let resp = app
            .oneshot(authed_mutation(
                "POST",
                "/api/request/series",
                &session,
                &csrf,
                Some(r#"{"tvdb_id":81189,"season_partial":[1,2]}"#),
            ))
            .await
            .expect("create response");
        assert_eq!(StatusCode::CREATED, resp.status());
        let rows = storage
            .requests()
            .history(user_id, 10)
            .await
            .expect("history");
        assert_eq!(1, rows.len());
        assert_eq!(RequestStatus::Pending, rows[0].status);
        storage.close().await;
    }

    #[tokio::test]
    async fn duplicate_request_is_409() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let (session, csrf, _user_id) = seed_user_session(&storage, 7).await;
        let first = app
            .clone()
            .oneshot(authed_mutation(
                "POST",
                "/api/request/movies",
                &session,
                &csrf,
                Some(r#"{"tmdb_id":550}"#),
            ))
            .await
            .expect("first");
        assert_eq!(StatusCode::CREATED, first.status());

        let dup = app
            .oneshot(authed_mutation(
                "POST",
                "/api/request/movies",
                &session,
                &csrf,
                Some(r#"{"tmdb_id":550}"#),
            ))
            .await
            .expect("dup");
        assert_eq!(StatusCode::CONFLICT, dup.status());
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_whose_download_is_in_flight_is_409_and_writes_no_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let hub = EventHub::new();
        let (app, _token) = build_router(RouterDeps {
            events: hub.clone(),
            ..deps(storage.clone())
        });
        let (session, csrf, user_id) = seed_user_session(&storage, 7).await;
        seed_library_movie(&storage, 550, false, false).await;
        let movie_id = storage
            .movies()
            .by_tmdb_id(TmdbId::try_from(550_u32).expect("tmdb"))
            .await
            .expect("movie read")
            .expect("movie row")
            .id;
        storage
            .grab_history()
            .insert(&NewGrab {
                release_id: "release-h".to_owned(),
                title: "Fight.Club.1999.1080p".to_owned(),
                indexer: None,
                download_client: 1,
                external_id: Some("h".to_owned()),
                target: None,
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: movie_id,
                }),
                by: GrabbedBy::Cider,
                status: GrabStatus::Grabbed,
                grabbed_at: 2,
            })
            .await
            .expect("open grab");
        hub.publish_client_queue(
            1,
            ClientQueue::answering(vec![QueueItemView {
                id: "h".to_owned(),
                client_id: 1,
                name: "Fight.Club.1999.1080p".to_owned(),
                client: "qbittorrent".to_owned(),
                category: "cider".to_owned(),
                progress: 0.4,
                state: QueueStateView::Downloading,
                size_bytes: 1000,
                downloaded_bytes: 400,
                speed_bytes_per_sec: 0,
                eta_secs: None,
                save_path: "/dl".to_owned(),
                movie_id: Some(movie_id),
                series_id: None,
                poster_url: None,
                album_id: None,
                artist_id: None,
                title: None,
                artist: None,
            }]),
        );

        let resp = app
            .oneshot(authed_mutation(
                "POST",
                "/api/request/movies",
                &session,
                &csrf,
                Some(r#"{"tmdb_id":550}"#),
            ))
            .await
            .expect("create response");

        assert_eq!(
            (StatusCode::CONFLICT, 0),
            (
                resp.status(),
                storage
                    .requests()
                    .history(user_id, 10)
                    .await
                    .expect("history")
                    .len(),
            ),
            "a movie downloading now is not open to request, and no row is written",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn malformed_id_is_400() {
        // A tmdb id of 0 fails the `TmdbId` newtype's positivity check — a
        // clean 400, never a panic.
        let (app, _key, storage, _dir) = router_with_portal().await;
        let (session, csrf, _user_id) = seed_user_session(&storage, 7).await;
        let resp = app
            .oneshot(authed_mutation(
                "POST",
                "/api/request/movies",
                &session,
                &csrf,
                Some(r#"{"tmdb_id":0}"#),
            ))
            .await
            .expect("create response");
        assert_eq!(StatusCode::BAD_REQUEST, resp.status());
        storage.close().await;
    }

    #[tokio::test]
    async fn unknown_target_is_422() {
        // A metadata provider that reports the id absent → the create 422s
        // (UnknownTarget → Unprocessable). Build a router whose wired
        // request-ops fake marks tmdb 550 absent.
        use crate::request_routes::test_fake::FakeRequestOps;
        let fake = Arc::new(FakeRequestOps::new());
        fake.mark_movie_absent(550);
        let TestStorage { storage, dir: _dir } = storage().await;
        let ops: Arc<dyn crate::request_routes::RequestOps> = fake;
        let (app, _token) = build_router(RouterDeps {
            movies: Some(Arc::new(
                crate::movie_routes::test_fake::FakeMovieLibrary::default(),
            )),
            request_ops: Some(ops),
            ..RouterDeps::for_tests(storage.clone())
        });
        let (session, csrf, _user_id) = seed_user_session(&storage, 7).await;
        let resp = app
            .oneshot(authed_mutation(
                "POST",
                "/api/request/movies",
                &session,
                &csrf,
                Some(r#"{"tmdb_id":550}"#),
            ))
            .await
            .expect("create response");
        assert_eq!(StatusCode::UNPROCESSABLE_ENTITY, resp.status());
        storage.close().await;
    }

    #[tokio::test]
    async fn create_request_without_csrf_is_403() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let (session, _csrf, _user_id) = seed_user_session(&storage, 7).await;
        // Valid session cookie but NO X-CSRF-Token header → 403.
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/request/movies")
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={session}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"tmdb_id":550}"#))
                    .unwrap(),
            )
            .await
            .expect("no-csrf create");
        assert_eq!(StatusCode::FORBIDDEN, resp.status());
        storage.close().await;
    }

    #[tokio::test]
    async fn request_create_routes_reject_an_api_key() {
        // The public request mutations must NOT accept an operator api key in
        // lieu of a session (symmetric with the operator-route gate). An
        // api-key-only POST 401s at the session layer.
        let (app, key, storage, _dir) = router_with_portal().await;
        for (method, uri) in [
            ("POST", "/api/request/movies"),
            ("POST", "/api/request/series"),
            ("GET", "/api/request/me/requests"),
            ("DELETE", "/api/request/me/requests/1"),
            ("GET", "/api/request/browse/movies"),
            ("GET", "/api/request/browse/series"),
            ("GET", "/api/request/browse/movies/550"),
            ("GET", "/api/request/browse/series/81189"),
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header(header::AUTHORIZATION, format!("Bearer {key}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .expect("response");
            assert_eq!(
                StatusCode::UNAUTHORIZED,
                resp.status(),
                "{method} {uri} accepted an api key in lieu of a session",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn unwired_request_routes_answer_503_naming_the_setting() {
        let (app, key, storage, _dir) = router_with_request_ops(None).await;
        let (session, csrf, _user_id) = seed_user_session(&storage, 7).await;
        let calls = [
            authed_mutation(
                "POST",
                "/api/request/movies",
                &session,
                &csrf,
                Some(r#"{"tmdb_id":550}"#),
            ),
            authed_mutation(
                "POST",
                "/api/request/series",
                &session,
                &csrf,
                Some(r#"{"tvdb_id":81189}"#),
            ),
            Request::builder()
                .method("POST")
                .uri("/api/admin/requests/1/approve")
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
            Request::builder()
                .method("POST")
                .uri("/api/admin/requests/1/decline")
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"reason":"out of scope"}"#))
                .unwrap(),
        ];
        for request in calls {
            let route = format!("{} {}", request.method(), request.uri());
            let resp = app.clone().oneshot(request).await.expect("response");
            let status = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body");
            let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json body");
            assert_eq!(
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    serde_json::json!({ "code": "unavailable", "message": PORTAL_SENTENCE }),
                ),
                (status, body),
                "{route} with no request ops wired answers 503 naming the setting",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn me_requests_lists_only_the_callers_own() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let (session_a, csrf_a, _a) = seed_user_session(&storage, 7).await;
        let (session_b, csrf_b, _b) = seed_user_session(&storage, 8).await;
        // A requests tmdb 550; B requests tmdb 603.
        app.clone()
            .oneshot(authed_mutation(
                "POST",
                "/api/request/movies",
                &session_a,
                &csrf_a,
                Some(r#"{"tmdb_id":550}"#),
            ))
            .await
            .expect("a create");
        app.clone()
            .oneshot(authed_mutation(
                "POST",
                "/api/request/movies",
                &session_b,
                &csrf_b,
                Some(r#"{"tmdb_id":603}"#),
            ))
            .await
            .expect("b create");

        // B's /me/requests must show only B's request (tmdb 603), never A's.
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/request/me/requests")
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={session_b}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("me requests");
        assert_eq!(StatusCode::OK, resp.status());
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let text = std::str::from_utf8(&bytes).expect("utf-8");
        let tmdb_ids: Vec<i64> = serde_json::from_str::<Vec<serde_json::Value>>(text)
            .expect("json array")
            .iter()
            .filter_map(|r| r["tmdb_id"].as_i64())
            .collect();
        assert!(tmdb_ids.contains(&603), "B sees their own request: {text}");
        assert!(
            !tmdb_ids.contains(&550),
            "B must not see A's request: {text}"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn cancel_own_pending_request_removes_it() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let (session, csrf, user_id) = seed_user_session(&storage, 7).await;
        app.clone()
            .oneshot(authed_mutation(
                "POST",
                "/api/request/movies",
                &session,
                &csrf,
                Some(r#"{"tmdb_id":550}"#),
            ))
            .await
            .expect("create");
        let id = storage
            .requests()
            .history(user_id, 1)
            .await
            .expect("history")[0]
            .id;

        let resp = app
            .oneshot(authed_mutation(
                "DELETE",
                &format!("/api/request/me/requests/{id}"),
                &session,
                &csrf,
                None,
            ))
            .await
            .expect("cancel");
        assert_eq!(StatusCode::NO_CONTENT, resp.status());
        assert!(
            storage.requests().by_id(id).await.expect("by_id").is_none(),
            "the cancelled request is gone",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn cancel_another_users_request_is_403() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let (session_a, csrf_a, user_a) = seed_user_session(&storage, 7).await;
        let (session_b, csrf_b, _user_b) = seed_user_session(&storage, 8).await;
        app.clone()
            .oneshot(authed_mutation(
                "POST",
                "/api/request/movies",
                &session_a,
                &csrf_a,
                Some(r#"{"tmdb_id":550}"#),
            ))
            .await
            .expect("a create");
        let a_request = storage
            .requests()
            .history(user_a, 1)
            .await
            .expect("history")[0]
            .id;

        // B tries to cancel A's request → 403, and the row survives.
        let resp = app
            .oneshot(authed_mutation(
                "DELETE",
                &format!("/api/request/me/requests/{a_request}"),
                &session_b,
                &csrf_b,
                None,
            ))
            .await
            .expect("cross-user cancel");
        assert_eq!(StatusCode::FORBIDDEN, resp.status());
        assert!(
            storage
                .requests()
                .by_id(a_request)
                .await
                .expect("by_id")
                .is_some(),
            "A's request must survive B's forbidden cancel",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn cancel_a_non_pending_request_is_409_naming_the_status_and_keeps_it() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let (session, csrf, user_id) = seed_user_session(&storage, 7).await;
        let created = storage
            .requests()
            .create(&cider_storage::NewRequest {
                requester_id: user_id,
                target: cider_core::RequestTarget::Movie {
                    tmdb_id: cider_core::TmdbId::try_from(550u32).unwrap(),
                },
                target_title: "Fight Club".to_owned(),
                target_year: Some(1999),
                target_poster_url: None,
                partial: None,
                created_at: 1,
            })
            .await
            .expect("create");
        // Decline it so it is no longer Pending.
        storage
            .requests()
            .decide(
                created.id,
                &cider_storage::RequestDecision {
                    from: RequestStatus::Pending,
                    status: RequestStatus::Declined,
                    decided_at: 2,
                    decided_by: None,
                    decline_reason: Some("no".to_owned()),
                },
            )
            .await
            .expect("decline");

        let resp = app
            .oneshot(authed_mutation(
                "DELETE",
                &format!("/api/request/me/requests/{}", created.id),
                &session,
                &csrf,
                None,
            ))
            .await
            .expect("cancel");
        assert_eq!(StatusCode::CONFLICT, resp.status());
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json body");
        assert!(
            value["message"]
                .as_str()
                .expect("message string")
                .contains("declined"),
            "the 409 names the request's current status: {value}",
        );
        assert_eq!(
            Some(RequestStatus::Declined),
            storage
                .requests()
                .by_id(created.id)
                .await
                .expect("by_id")
                .map(|request| request.status),
            "the declined request survives the cancel",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn cancel_an_absent_request_is_404() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let (session, csrf, _user_id) = seed_user_session(&storage, 7).await;
        let resp = app
            .oneshot(authed_mutation(
                "DELETE",
                "/api/request/me/requests/9999",
                &session,
                &csrf,
                None,
            ))
            .await
            .expect("cancel absent");
        assert_eq!(StatusCode::NOT_FOUND, resp.status());
        storage.close().await;
    }

    #[tokio::test]
    async fn a_requester_sees_a_status_line_under_an_approved_request() {
        let (app, _key, storage, _dir) = router_with_portal().await;
        let (session, _csrf, user_id) = seed_user_session(&storage, 7).await;
        let in_cinemas = seed_approved_movie_waiting_for_cinemas(&storage, user_id, 20).await;

        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/request/me/requests")
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={session}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("my requests");
        assert_eq!(StatusCode::OK, resp.status());
        let body = json_body(resp).await;

        assert_eq!(
            (
                "waiting_for_release".to_owned(),
                "cinema".to_owned(),
                in_cinemas.strftime("%Y-%m-%d").to_string(),
            ),
            waiting_line(&body),
            "the requester reads why the approved movie has not arrived: {body}",
        );
        storage.close().await;
    }
}
