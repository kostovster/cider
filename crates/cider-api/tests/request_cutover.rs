#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_api::test_util::{self, cookie, now};
use cider_api::{RouterDeps, build_router};
use cider_core::Role;
use cider_storage::Storage;
use cider_storage::test_util::{TestStorage, storage};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt as _;

use axum::body::Body;
use axum::http::{Request, StatusCode};

struct Harness {
    router: axum::Router,
    storage: Storage,
    _dir: TempDir,
}

async fn harness() -> Harness {
    let TestStorage { storage, dir } = storage().await;
    let (router, _token) = build_router(RouterDeps::for_tests(storage.clone()));
    Harness {
        router,
        storage,
        _dir: dir,
    }
}

impl Harness {
    async fn seed_user(&self, username: &str, role: Role) -> i64 {
        self.storage
            .users()
            .create(username, "!seed", role, now())
            .await
            .expect("user")
            .id
    }

    async fn seed_session(&self, user_id: i64) -> String {
        test_util::seed_session(&self.storage, user_id).await.0
    }

    async fn send(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&'static str, String)],
        body: Option<Value>,
    ) -> StatusCode {
        test_util::send(&self.router, method, uri, headers, body)
            .await
            .0
    }
}

#[tokio::test]
async fn portal_me_is_reachable_with_a_unified_session_cookie() {
    let h = harness().await;
    let uid = h.seed_user("ivan", Role::User).await;
    let sid = h.seed_session(uid).await;
    let status = h
        .send("GET", "/api/request/me", &[cookie(&sid)], None)
        .await;
    assert_eq!(
        StatusCode::OK,
        status,
        "the portal must authenticate a role=user via the unified cider_session cookie",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn sso_start_route_is_gone() {
    let h = harness().await;
    let status = h
        .send("POST", "/api/request/sso/start", &[], Some(json!({})))
        .await;
    assert_eq!(
        StatusCode::NOT_FOUND,
        status,
        "the Plex SSO start route must be removed by the cutover",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn sso_poll_route_is_gone() {
    let h = harness().await;
    let status = h
        .send("POST", "/api/request/sso/poll", &[], Some(json!({})))
        .await;
    assert_eq!(
        StatusCode::NOT_FOUND,
        status,
        "the Plex SSO poll route must be removed by the cutover",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn portal_mutation_without_csrf_is_forbidden() {
    let h = harness().await;
    let uid = h.seed_user("ivan", Role::User).await;
    let sid = h.seed_session(uid).await;
    let status = h
        .send(
            "POST",
            "/api/request/movies",
            &[cookie(&sid)],
            Some(json!({"tmdb_id": 550})),
        )
        .await;
    assert_eq!(
        StatusCode::FORBIDDEN,
        status,
        "a portal mutation without CSRF must be forbidden under the unified session",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn portal_logout_clears_both_cookies_without_secure_over_plain_http() {
    // End-to-end proof of the clear-cookie wiring on the portal surface: a
    // CSRF-valid logout from an untrusted plain-http peer clears both unified
    // cookies, and (no trusted proxy) neither carries Secure — the same scheme
    // resolution the operator surface uses, driven by the injected ConnectInfo.
    use axum::extract::ConnectInfo;
    use axum::http::header::SET_COOKIE;
    use std::net::SocketAddr;

    let h = harness().await;
    let uid = h.seed_user("ivan", Role::User).await;
    let (sid, csrf) = test_util::seed_session(&h.storage, uid).await;
    let peer: SocketAddr = "192.168.1.50:40000".parse().expect("peer addr");
    let request = Request::builder()
        .method("POST")
        .uri("/api/request/logout")
        .header("cookie", format!("cider_session={sid}"))
        .header("x-csrf-token", csrf)
        .extension(ConnectInfo(peer))
        .body(Body::empty())
        .expect("request");
    let resp = h.router.clone().oneshot(request).await.expect("response");
    assert_eq!(
        StatusCode::NO_CONTENT,
        resp.status(),
        "a CSRF-valid portal logout succeeds under the unified session",
    );
    let cookies: Vec<String> = resp
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_owned))
        .collect();
    assert_eq!(
        2,
        cookies.len(),
        "logout clears both unified cookies: {cookies:?}",
    );
    assert!(
        cookies.iter().all(|c| c.contains("Max-Age=0")),
        "logout expires both cookies immediately: {cookies:?}",
    );
    assert!(
        cookies.iter().all(|c| !c
            .split(';')
            .map(str::trim)
            .any(|attr| attr.eq_ignore_ascii_case("Secure"))),
        "over plain http with no trusted proxy the cleared cookies must omit Secure: {cookies:?}",
    );
    h.storage.close().await;
}
