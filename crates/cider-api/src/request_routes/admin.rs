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
use cider_common::api::{AppJson, AppQuery};
use cider_common::error::CiderError;
use cider_core::{Request, RequestStatus, RequestTarget};
use cider_requests::Approver;
use cider_search::AdapterCache;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::config_routes::time;
use crate::ws::EventHub;

use super::ops::{self, RequestOps, require_request_ops};
use super::progress::{ProgressReads, RequestProgressView};
use super::requests::{self, RequestKindView, RequestStatusView, TargetIds};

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
    State(clients): State<AdapterCache>,
    State(hub): State<EventHub>,
    params: AppQuery<AdminRequestParams>,
) -> Result<Json<Vec<AdminRequestView>>, CiderError> {
    let params = params.into_inner();
    let status = parse_status(params.status.as_deref())?;
    let needle = params.q.map(|q| q.to_lowercase());
    let rows = storage.requests().list(status).await?;
    let reads = ProgressReads::read(&storage, &clients, &hub, time::now_whole_second()).await;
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
    State(clients): State<AdapterCache>,
    State(hub): State<EventHub>,
    State(event_bus): State<Arc<cider_events::EventBus>>,
    State(ops): State<Option<Arc<dyn RequestOps>>>,
    Path(id): Path<i64>,
) -> Result<Json<AdminRequestView>, CiderError> {
    let ops = require_request_ops(ops.as_ref())?;
    let approved = ops::request_service(&storage, &event_bus, ops)
        .approve_request(id, Approver::Operator, time::now_whole_second())
        .await?;
    let reads = ProgressReads::read(&storage, &clients, &hub, time::now_whole_second()).await;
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
mod test {
    #![allow(
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::panic,
        clippy::too_many_lines
    )]
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use cider_core::{Request as CoreRequest, RequestStatus, RequestTarget, TmdbId, TvdbId};
    use cider_storage::Storage;
    use jiff::Timestamp;
    use tower::ServiceExt;

    use crate::request_routes::test_harness::{
        json_body, router_with_portal, seed_approved_movie_waiting_for_cinemas, seed_library_movie,
        seed_user, waiting_line,
    };

    use super::{AdminRequestView, searchable};

    fn movie_request(title: &str) -> CoreRequest {
        CoreRequest {
            id: 1,
            requester_id: 7,
            target: RequestTarget::Movie {
                tmdb_id: TmdbId::try_from(550_u32).expect("tmdb"),
            },
            target_title: title.to_owned(),
            target_year: Some(1999),
            target_poster_url: None,
            status: RequestStatus::Pending,
            partial: None,
            created_at: 100,
            decided_at: None,
            decided_by: None,
            decline_reason: None,
            turned_on_new_seasons: false,
        }
    }

    #[test]
    fn searchable_matches_a_title_substring() {
        let haystack = searchable(&movie_request("Fight Club")).to_lowercase();
        assert!(haystack.contains("fight"), "title substring must match");
        assert!(haystack.contains("club"));
        assert!(
            !haystack.contains("matrix"),
            "an unrelated needle must not match"
        );
    }

    #[test]
    fn searchable_still_matches_on_kind_and_ids() {
        let haystack = searchable(&movie_request("Fight Club")).to_lowercase();
        assert!(haystack.contains("movie"), "kind still searchable");
        assert!(haystack.contains("550"), "tmdb id still searchable");
    }

    #[test]
    fn admin_view_serves_each_target_kind_as_its_word() {
        let series = CoreRequest {
            target: RequestTarget::Series {
                tvdb_id: TvdbId::try_from(81189_u32).expect("tvdb"),
                tmdb_id: None,
            },
            ..movie_request("Breaking Bad")
        };
        for (request, kind) in [(movie_request("Fight Club"), "movie"), (series, "series")] {
            let served = serde_json::to_value(AdminRequestView::new(request, None, None))
                .expect("serialize");
            assert_eq!(serde_json::json!(kind), served["kind"]);
        }
    }

    #[tokio::test]
    async fn admin_approve_records_operator_and_adds_to_library() {
        let (app, key, storage, _dir) = router_with_portal().await;
        let user_id = seed_user(&storage, "ivan").await;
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

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/admin/requests/{}/approve", created.id))
                    .header(header::AUTHORIZATION, format!("Bearer {key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("approve");
        assert_eq!(StatusCode::OK, resp.status());
        let stored = storage
            .requests()
            .by_id(created.id)
            .await
            .expect("by_id")
            .expect("present");
        assert_eq!(RequestStatus::Approved, stored.status);
        assert_eq!(
            None, stored.decided_by,
            "an operator approval stores no decider user FK",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn admin_decline_records_the_reason() {
        let (app, key, storage, _dir) = router_with_portal().await;
        let user_id = seed_user(&storage, "ivan").await;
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

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/admin/requests/{}/decline", created.id))
                    .header(header::AUTHORIZATION, format!("Bearer {key}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"reason":"out of scope"}"#))
                    .unwrap(),
            )
            .await
            .expect("decline");
        assert_eq!(StatusCode::OK, resp.status());
        let stored = storage
            .requests()
            .by_id(created.id)
            .await
            .expect("by_id")
            .expect("present");
        assert_eq!(RequestStatus::Declined, stored.status);
        assert_eq!(Some("out of scope".to_owned()), stored.decline_reason);
        storage.close().await;
    }

    #[tokio::test]
    async fn the_operator_sees_why_an_approved_request_has_not_arrived() {
        let (app, key, storage, _dir) = router_with_portal().await;
        let user_id = seed_user(&storage, "sam").await;
        let in_cinemas = seed_approved_movie_waiting_for_cinemas(&storage, user_id, 20).await;

        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/admin/requests?status=approved")
                    .header(header::AUTHORIZATION, format!("Bearer {key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("list");
        assert_eq!(StatusCode::OK, resp.status());
        let body = json_body(resp).await;

        assert_eq!(
            (
                "waiting_for_release".to_owned(),
                "cinema".to_owned(),
                in_cinemas.strftime("%Y-%m-%d").to_string(),
            ),
            waiting_line(&body),
            "the approved row carries the title's real state, not a blanket awaiting-import: {body}",
        );
        storage.close().await;
    }

    async fn seed_two_requests(storage: &Storage) -> i64 {
        let user_id = seed_user(storage, "ivan").await;
        storage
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
            .expect("movie request");
        let series = storage
            .requests()
            .create(&cider_storage::NewRequest {
                requester_id: user_id,
                target: cider_core::RequestTarget::Series {
                    tvdb_id: cider_core::TvdbId::try_from(81189u32).unwrap(),
                    tmdb_id: None,
                },
                target_title: "Breaking Bad".to_owned(),
                target_year: Some(2008),
                target_poster_url: None,
                partial: None,
                created_at: 2,
            })
            .await
            .expect("series request");
        storage
            .requests()
            .decide(
                series.id,
                &cider_storage::RequestDecision {
                    from: RequestStatus::Pending,
                    status: RequestStatus::Declined,
                    decided_at: 3,
                    decided_by: None,
                    decline_reason: Some("nope".to_owned()),
                },
            )
            .await
            .expect("decline");
        user_id
    }

    async fn get_admin(app: &axum::Router, key: &str, uri: &str) -> (StatusCode, String) {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(header::AUTHORIZATION, format!("Bearer {key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("get");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        (status, String::from_utf8(bytes.to_vec()).expect("utf-8"))
    }

    #[tokio::test]
    async fn admin_list_requests_filters_by_status() {
        let (app, key, storage, _dir) = router_with_portal().await;
        seed_two_requests(&storage).await;

        // No filter → both the movie (pending) and the series (declined).
        let (status, all) = get_admin(&app, &key, "/api/admin/requests").await;
        assert_eq!(StatusCode::OK, status);
        assert!(all.contains("550") && all.contains("81189"), "{all}");

        // status=pending → only the movie.
        let (_s, pending) = get_admin(&app, &key, "/api/admin/requests?status=pending").await;
        assert!(pending.contains("550"), "{pending}");
        assert!(!pending.contains("81189"), "{pending}");

        let (_s, filtered) = get_admin(&app, &key, "/api/admin/requests?q=81189").await;
        assert!(filtered.contains("81189"), "{filtered}");
        assert!(!filtered.contains("550"), "{filtered}");
        storage.close().await;
    }

    #[tokio::test]
    async fn admin_list_requests_with_unknown_status_is_400() {
        let (app, key, storage, _dir) = router_with_portal().await;
        let (status, _body) = get_admin(&app, &key, "/api/admin/requests?status=bogus").await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        storage.close().await;
    }

    // The `library_id` each row of `GET /api/admin/requests` carries, keyed
    // by the row's external id (`tmdb_id` for a movie, `tvdb_id` for a series).
    async fn admin_library_ids(
        app: &axum::Router,
        key: &str,
    ) -> std::collections::HashMap<u64, serde_json::Value> {
        let (status, body) = get_admin(app, key, "/api/admin/requests").await;
        assert_eq!(StatusCode::OK, status, "{body}");
        let rows: Vec<serde_json::Value> = serde_json::from_str(&body).expect("json");
        rows.into_iter()
            .map(|row| {
                let external = row["tvdb_id"]
                    .as_u64()
                    .or_else(|| row["tmdb_id"].as_u64())
                    .expect("external id");
                (external, row["library_id"].clone())
            })
            .collect()
    }

    #[tokio::test]
    async fn admin_list_requests_links_each_tracked_title_to_its_library_row() {
        let (app, key, storage, _dir) = router_with_portal().await;
        seed_two_requests(&storage).await;
        seed_library_movie(&storage, 550, true, false).await;
        let movie = storage
            .movies()
            .by_tmdb_id(cider_core::TmdbId::try_from(550u32).expect("tmdb"))
            .await
            .expect("movie lookup")
            .expect("movie row");
        let root = storage
            .root_folders()
            .create(&cider_storage::NewRootFolder {
                path: "/data/tv".to_owned(),
                media_type: cider_core::MediaType::Tv,
                created_at: Timestamp::now(),
            })
            .await
            .expect("tv root");
        let profile = storage
            .quality_profiles()
            .list()
            .await
            .expect("profiles")
            .into_iter()
            .find(|r| r.profile.media_type == cider_core::MediaType::Tv)
            .expect("seeded tv profile");
        let series = storage
            .series()
            .create(&cider_storage::NewSeries {
                tvdb_id: cider_core::TvdbId::try_from(81189u32).expect("tvdb"),
                tmdb_id: None,
                imdb_id: None,
                title: "Breaking Bad".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(2008),
                status: cider_core::SeriesStatus::Ended,
                overview: None,
                network: None,
                poster_url: None,
                backdrop_url: None,
                quality_profile_id: profile.id,
                root_folder_id: root.id,
                path: None,
                added_at: Timestamp::now(),
            })
            .await
            .expect("series");

        let linked = admin_library_ids(&app, &key).await;
        assert_eq!(serde_json::json!(movie.id), linked[&550]);
        assert_eq!(serde_json::json!(series.id), linked[&81189]);

        storage
            .movies()
            .delete(movie.id)
            .await
            .expect("delete movie");
        let after_delete = admin_library_ids(&app, &key).await;
        assert_eq!(
            serde_json::Value::Null,
            after_delete[&550],
            "a title deleted from the library must not link to its freed id"
        );
        assert_eq!(serde_json::json!(series.id), after_delete[&81189]);
        storage.close().await;
    }

    #[tokio::test]
    async fn admin_list_requests_reads_null_when_the_library_lookup_fails() {
        let (app, key, storage, _dir) = router_with_portal().await;
        seed_two_requests(&storage).await;
        seed_library_movie(&storage, 550, true, false).await;
        cider_test_support::fault::rename_column(&storage, "movies", "genres", "genres_gone").await;

        let linked = admin_library_ids(&app, &key).await;
        assert_eq!(
            serde_json::Value::Null,
            linked[&550],
            "a failed library lookup must read null, not fail the queue"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn admin_approve_response_links_a_tracked_title() {
        let (app, key, storage, _dir) = router_with_portal().await;
        seed_library_movie(&storage, 550, true, false).await;
        let movie = storage
            .movies()
            .by_tmdb_id(cider_core::TmdbId::try_from(550u32).expect("tmdb"))
            .await
            .expect("movie lookup")
            .expect("movie row");
        let user_id = seed_user(&storage, "ivan").await;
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

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/admin/requests/{}/approve", created.id))
                    .header(header::AUTHORIZATION, format!("Bearer {key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("approve");
        assert_eq!(StatusCode::OK, resp.status());
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let view: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(serde_json::json!(movie.id), view["library_id"]);
        storage.close().await;
    }
}
