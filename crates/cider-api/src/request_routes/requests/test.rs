#![allow(clippy::too_many_lines)]
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use cider_core::{
    GrabStatus, GrabTargetKind, Request as CoreRequest, RequestStatus, RequestTarget, TmdbId,
    TvdbId,
};
use cider_search::{QueueItemView, QueueStateView};
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{GrabTarget, GrabbedBy, NewGrab, UserUpdate};
use std::sync::Arc;
use tower::ServiceExt;

use crate::client_queues::ClientQueue;
use crate::request_routes::test_fake::FakeRequestOps;
use crate::request_routes::test_harness::{
    PORTAL_SENTENCE, SESSION_COOKIE, is_monitored, json_body, leave_during_the_add,
    router_with_portal, router_with_request_ops, seed_approved_movie_waiting_for_cinemas,
    seed_library_movie, seed_user_session, waiting_line,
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
        let served =
            serde_json::to_value(RequestView::new(request(target), None, None)).expect("serialize");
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
async fn a_request_whose_browser_left_during_the_add_is_still_approved() {
    let ops = Arc::new(FakeRequestOps::new());
    let gate = ops.hold_the_add();
    let (app, _key, storage, _dir) = router_with_request_ops(Some(ops)).await;
    let (session, csrf, user_id) = seed_user_session(&storage, 7).await;
    storage
        .users()
        .update_guarded(
            user_id,
            &UserUpdate {
                auto_approve: Some(true),
                ..UserUpdate::default()
            },
        )
        .await
        .expect("the member's requests approve themselves");
    seed_library_movie(&storage, 550, false, false).await;

    leave_during_the_add(
        app.oneshot(authed_mutation(
            "POST",
            "/api/request/movies",
            &session,
            &csrf,
            Some(r#"{"tmdb_id":550}"#),
        )),
        gate,
    )
    .await;

    let statuses: Vec<RequestStatus> = storage
        .requests()
        .history(user_id, 10)
        .await
        .expect("history")
        .into_iter()
        .map(|request| request.status)
        .collect();
    assert_eq!(
        (vec![RequestStatus::Approved], true),
        (statuses, is_monitored(&storage, 550).await),
        "the stored request is approved and its movie monitored",
    );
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
async fn cancel_another_users_request_answers_as_an_unknown_id_does() {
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

    let mut answers = Vec::new();
    for id in [9_999, a_request] {
        let response = app
            .clone()
            .oneshot(authed_mutation(
                "DELETE",
                &format!("/api/request/me/requests/{id}"),
                &session_b,
                &csrf_b,
                None,
            ))
            .await
            .expect("a cancel");
        answers.push((response.status(), json_body(response).await));
    }
    assert_eq!(
        (StatusCode::NOT_FOUND, &answers[0]),
        (answers[0].0, &answers[1]),
        "a member who tries ids learns nothing of another's request",
    );
    assert!(
        storage
            .requests()
            .by_id(a_request)
            .await
            .expect("by_id")
            .is_some(),
        "A's request must survive B's cancel",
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
