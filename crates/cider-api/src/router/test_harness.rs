#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::middleware::{self, Next};
use cider_common::auth::ratelimit::{LoginRateLimitConfig, LoginRateLimiter};
use cider_storage::Storage;
use cider_storage::test_util::{TestStorage, storage};
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt;

use crate::movie_routes::test_fake::FakeMovieLibrary;
use crate::music_routes::test_fake::FakeArtistLibrary;
use crate::request_routes::test_fake::{FakeBrowseProvider, FakeRequestOps};
use crate::series_routes::test_fake::FakeSeriesLibrary;
use crate::state::ApiState;
use crate::test_util::seed_admin_key;

use super::{RouterDeps, build_router};

pub const USERINFO_URLS: [&str; 3] = [
    "http://user:pass@media.example.com:8096",
    "http://user@media.example.com:8096",
    "http://:pass@media.example.com:8096",
];

const METHODS: [Method; 9] = [
    Method::GET,
    Method::HEAD,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
    Method::OPTIONS,
    Method::TRACE,
    Method::CONNECT,
];

// Every method and uri the operator routes register, each path parameter
// filled with `1`. The methods are read from the registrations themselves: a
// route layer answers 204 for each registered method, so no handler runs, and
// an unregistered one falls through to 405.
pub async fn operator_requests(storage: &Storage) -> Vec<(Method, String)> {
    let state = ApiState::new(
        deps(storage.clone()),
        Arc::new(LoginRateLimiter::new(LoginRateLimitConfig::default())),
        None,
    );
    let mut requests = Vec::new();
    let registered = middleware::from_fn(|_request: Request<Body>, _next: Next| async {
        StatusCode::NO_CONTENT
    });
    for (path, methods) in super::operator_routes().0 {
        let probe = Router::new()
            .route(path, methods.route_layer(registered.clone()))
            .with_state(state.clone());
        let uri = filled(path);
        let before = requests.len();
        for method in METHODS {
            let status = probe
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method.clone())
                        .uri(&uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .expect("the probe answers")
                .status();
            if status == StatusCode::NO_CONTENT {
                requests.push((method, uri.clone()));
            }
        }
        assert!(
            before < requests.len(),
            "{uri} reaches a registered method of {path}"
        );
    }
    requests
}

pub fn deps(storage: Storage) -> RouterDeps {
    RouterDeps {
        movies: Some(Arc::new(FakeMovieLibrary::default())),
        series: Some(Arc::new(FakeSeriesLibrary::default())),
        artists: Some(Arc::new(FakeArtistLibrary::default())),
        request_ops: Some(Arc::new(FakeRequestOps::new())),
        browse: Some(Arc::new(FakeBrowseProvider::new())),
        ..RouterDeps::for_tests(storage)
    }
}

pub async fn router() -> (Router, Storage, TempDir) {
    let (router, storage, dir, _token) = router_with_bootstrap_token().await;
    (router, storage, dir)
}

pub async fn router_with_bootstrap_token() -> (Router, Storage, TempDir, String) {
    let TestStorage { storage, dir } = storage().await;
    let (router, token) = build_router(deps(storage.clone()));
    (router, storage, dir, token.to_string())
}

pub async fn authed_router_over(
    deps: impl FnOnce(Storage) -> RouterDeps,
) -> (Router, String, Storage, TempDir) {
    let TestStorage { storage, dir } = storage().await;
    let key = seed_admin_key(&storage).await;
    let (router, _token) = build_router(deps(storage.clone()));
    (router, key, storage, dir)
}

pub async fn authed_router() -> (Router, String, Storage, TempDir) {
    authed_router_over(deps).await
}

pub fn auth(key: &str) -> (header::HeaderName, String) {
    (header::AUTHORIZATION, format!("Bearer {key}"))
}

pub async fn settings_req(
    app: Router,
    method: &str,
    uri: &str,
    key: &str,
    body: Option<&str>,
) -> (StatusCode, String) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {key}"));
    let request = match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_owned()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.oneshot(request).await.expect("response");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8(bytes.to_vec()).expect("utf-8"))
}

pub fn json(body: &str) -> Value {
    serde_json::from_str(body).expect("json body")
}

pub async fn assert_userinfo_refused(sentence: &str, uris: &[(&str, &str)], secret_field: &str) {
    let (app, key, storage, _dir) = authed_router().await;
    for url in USERINFO_URLS {
        let body = format!(r#"{{"url":"{url}","{secret_field}":"k"}}"#);
        for (method, uri) in uris {
            let (status, response) =
                settings_req(app.clone(), method, uri, &key, Some(&body)).await;
            assert_eq!(
                StatusCode::BAD_REQUEST,
                status,
                "{method} {uri} must refuse {url}: {response}"
            );
            assert!(
                response.contains(sentence),
                "{method} {uri} names the fix for {url}: {response}"
            );
        }
    }
    storage.close().await;
}

fn filled(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            if segment.starts_with('{') {
                "1"
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}
