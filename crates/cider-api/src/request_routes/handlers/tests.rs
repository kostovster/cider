#![allow(clippy::expect_used, clippy::unwrap_used)]
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use cider_common::auth::session::SessionStore;
use cider_storage::SqliteSessionStore;
use tower::ServiceExt;

use crate::request_routes::test_harness::{
    api_key, cookie, router_with_portal, seed_session, seed_user,
};
use crate::router::test_harness::operator_requests;

use super::SESSION_COOKIE;

// Every operator route returns 401/403 when presented a VALID
// NON-ADMIN (portal-tier) session cookie and NO api key — a non-admin
// session never operates the data surface (the admin gate answers 403;
// an admin session is a separate, legitimately-accepted credential).
#[tokio::test]
async fn every_admin_route_rejects_a_request_session_cookie() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session_id, _csrf) = seed_session(&storage, uid).await;
    let (cname, cvalue) = cookie(SESSION_COOKIE, &session_id);
    for (method, uri) in operator_requests(&storage).await {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(&method)
                    .uri(&uri)
                    .header(cname.clone(), cvalue.clone())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("response");
        assert!(
            matches!(
                resp.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ),
            "{method} {uri} accepted a request cookie as operator auth (status {})",
            resp.status(),
        );
    }
    storage.close().await;
}

// `/api/request/me` + `/api/request/logout` reject an api key in lieu of
// a session cookie — the operator scheme must never satisfy the request
// scheme (no fallthrough).
#[tokio::test]
async fn request_routes_do_not_accept_an_api_key() {
    let (app, key, storage, _dir) = router_with_portal().await;
    let (name, value) = api_key(&key);
    let me = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/request/me")
                .header(name.clone(), value.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("me response");
    assert_eq!(
        StatusCode::UNAUTHORIZED,
        me.status(),
        "/api/request/me accepted an api key in lieu of a session",
    );

    let logout = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/request/logout")
                .header(name, value)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("logout response");
    assert_eq!(
        StatusCode::UNAUTHORIZED,
        logout.status(),
        "/api/request/logout accepted an api key in lieu of a session",
    );
    storage.close().await;
}

// With BOTH a valid api key AND a valid request cookie: an operator
// route succeeds as operator; `/api/request/me` resolves identity from
// the COOKIE only and never elevates.
#[tokio::test]
async fn both_credentials_resolve_via_own_scheme_only() {
    let (app, key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session_id, _csrf) = seed_session(&storage, uid).await;
    let (kname, kvalue) = api_key(&key);
    let (cname, cvalue) = cookie(SESSION_COOKIE, &session_id);

    // Operator route: api key wins, cookie is irrelevant → 200.
    let op = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/indexers")
                .header(kname.clone(), kvalue.clone())
                .header(cname.clone(), cvalue.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("operator response");
    assert_eq!(
        StatusCode::OK,
        op.status(),
        "operator route must succeed via api key even with a request cookie present",
    );

    // Request route: identity comes from the cookie, never the api key.
    let me = app
        .oneshot(
            Request::builder()
                .uri("/api/request/me")
                .header(kname, kvalue)
                .header(cname, cvalue)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("me response");
    assert_eq!(StatusCode::OK, me.status());
    let bytes = axum::body::to_bytes(me.into_body(), usize::MAX)
        .await
        .expect("body");
    let text = std::str::from_utf8(&bytes).expect("utf-8");
    assert!(
        text.contains("\"username\":\"seed\""),
        "/me must resolve the COOKIE's request user, not the operator: {text}",
    );
    storage.close().await;
}

#[tokio::test]
async fn me_without_session_is_401() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/request/me")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("response");
    assert_eq!(StatusCode::UNAUTHORIZED, resp.status());
    storage.close().await;
}

// Logout with a valid session but a missing/forged CSRF token is
// rejected; after a valid logout the session is gone server-side and a
// replayed cookie 401s.
#[tokio::test]
async fn logout_enforces_csrf_then_revokes_server_side() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session_id, csrf) = seed_session(&storage, uid).await;

    // Missing CSRF header → 403.
    let no_csrf = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/request/logout")
                .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                    [127, 0, 0, 1],
                    9000,
                ))))
                .header(header::COOKIE, format!("{SESSION_COOKIE}={session_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("no-csrf response");
    assert_eq!(StatusCode::FORBIDDEN, no_csrf.status());

    // Wrong CSRF header → 403.
    let forged = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/request/logout")
                .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                    [127, 0, 0, 1],
                    9000,
                ))))
                .header(header::COOKIE, format!("{SESSION_COOKIE}={session_id}"))
                .header("x-csrf-token", "wrong-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("forged response");
    assert_eq!(StatusCode::FORBIDDEN, forged.status());

    // Correct CSRF header (matching the session's token) → 204.
    let ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/request/logout")
                .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                    [127, 0, 0, 1],
                    9000,
                ))))
                .header(header::COOKIE, format!("{SESSION_COOKIE}={session_id}"))
                .header("x-csrf-token", csrf.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("logout response");
    assert_eq!(StatusCode::NO_CONTENT, ok.status());

    // A replayed cookie now 401s on /me — the session was revoked
    // server-side.
    let replay = app
        .oneshot(
            Request::builder()
                .uri("/api/request/me")
                .header(header::COOKIE, format!("{SESSION_COOKIE}={session_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("replay response");
    assert_eq!(StatusCode::UNAUTHORIZED, replay.status());
    storage.close().await;
}

// Operator (api-key) routes are CSRF-exempt: a state-changing operator
// request with no CSRF token still succeeds (the api key is not sent
// ambiently by a browser).
#[tokio::test]
async fn operator_routes_are_csrf_exempt() {
    let (app, key, storage, _dir) = router_with_portal().await;
    let (name, value) = api_key(&key);
    // A POST create with a valid api key and NO CSRF header → not 403.
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/root-folders")
                .header(name, value)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"path":"/data/movies","media_type":"movies"}"#,
                ))
                .unwrap(),
        )
        .await
        .expect("create response");
    assert_ne!(
        StatusCode::FORBIDDEN,
        resp.status(),
        "operator routes must be CSRF-exempt",
    );
    storage.close().await;
}

#[tokio::test]
async fn expired_session_is_rejected() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    // ttl=1 seeded at epoch 1 → expires_at=2, long past the wall clock the
    // middleware reads, so the session is already expired.
    let store = SqliteSessionStore::new(storage.pool().clone());
    let session_id = store
        .create_session(uid, 1, 1, None, None)
        .await
        .expect("session")
        .id;
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/request/me")
                .header(header::COOKIE, format!("{SESSION_COOKIE}={session_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("response");
    assert_eq!(StatusCode::UNAUTHORIZED, resp.status());
    storage.close().await;
}
