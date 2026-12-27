//! Shared scaffolding for the route tests: a router over a fresh test database
//! with a seeded admin api key, the account, session and key seeds, and the
//! request helpers that read an answer back as JSON.

// allow-reason: a fixture that cannot be set up fails the test that asked for it.
#![allow(clippy::expect_used)]

use std::future;
use std::path::Path;
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use cider_common::auth::api_key::GeneratedApiKey;
use cider_common::auth::password::hash_password;
use cider_common::auth::session::SessionStore;
use cider_core::Role;
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{SqliteSessionStore, Storage};
use jiff::Timestamp;
use serde_json::Value;
use tower::ServiceExt;

use crate::router::{RouterDeps, build_router};

/// A router over a fresh test database holding one admin api key, which every
/// request sent through it carries.
pub struct AdminApi {
    pub router: Router,
    pub key: String,
    pub storage: Storage,
    _db: TestStorage,
}

impl AdminApi {
    /// Seeds the admin key, then builds the router over `deps`.
    pub async fn over(deps: impl FnOnce(Storage) -> RouterDeps) -> Self {
        let db = storage().await;
        let storage = db.storage.clone();
        let key = seed_admin_key(&storage).await;
        let (router, _token) = build_router(deps(storage.clone()));
        Self {
            router,
            key,
            storage,
            _db: db,
        }
    }

    /// Sends with `Content-Type: application/json` whether or not there is a body.
    pub async fn request(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.key))
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
            .expect("request");
        respond(&self.router, request).await
    }

    /// Sends with the JSON content type only when there is a body.
    pub async fn send(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        send(&self.router, method, uri, &[bearer(&self.key)], body).await
    }
}

/// A request carrying `headers`, and the JSON content type only with a body.
pub fn json_request(
    method: &str,
    uri: &str,
    headers: &[(&str, String)],
    body: Option<Value>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    if let Some(body) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        builder.body(Body::from(body.to_string())).expect("request")
    } else {
        builder.body(Body::empty()).expect("request")
    }
}

/// The answer's status and its body as JSON; `Null` for an empty or non-JSON body.
pub async fn respond(router: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let resp = router.clone().oneshot(request).await.expect("response");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

/// [`json_request`] answered by `router`, read by [`respond`].
pub async fn send(
    router: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, String)],
    body: Option<Value>,
) -> (StatusCode, Value) {
    respond(router, json_request(method, uri, headers, body)).await
}

/// Drives `request` through `router` until `file` leaves the disk, then drops
/// it as the time limit and a closed browser do.
///
/// # Panics
/// When the request is answered, or 10 s pass, before the file went.
pub async fn drop_once_gone(router: &Router, request: Request<Body>, file: &Path) {
    let mut answer = pin!(router.clone().oneshot(request));
    let gone = future::poll_fn(|cx| {
        if file.exists() {
            assert!(
                answer.as_mut().poll(cx).is_pending(),
                "the request was answered before the file went",
            );
            cx.waker().wake_by_ref();
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    });
    tokio::time::timeout(Duration::from_secs(10), gone)
        .await
        .expect("the file leaves the disk");
}

pub fn cookie(session_id: &str) -> (&'static str, String) {
    ("cookie", format!("cider_session={session_id}"))
}

pub fn csrf(token: &str) -> (&'static str, String) {
    ("x-csrf-token", token.to_owned())
}

pub fn bearer(key: &str) -> (&'static str, String) {
    ("authorization", format!("Bearer {key}"))
}

/// Stores admin `op` and an api key of it, returning the key's plaintext.
pub async fn seed_admin_key(storage: &Storage) -> String {
    let user = storage
        .users()
        .create("op", "h", Role::Admin, 1)
        .await
        .expect("user");
    let key = GeneratedApiKey::mint(RouterDeps::TEST_SIGNING_KEY);
    storage
        .api_keys()
        .create(user.id, "ci", &key.key_hash, &key.prefix, 1)
        .await
        .expect("store key");
    key.plaintext.to_string()
}

/// Stores a user signing in with `password`, created now, returning its id.
pub async fn seed_user(storage: &Storage, username: &str, password: &str, role: Role) -> i64 {
    let hash = hash_password(password).expect("hash");
    storage
        .users()
        .create(username, &hash, role, now())
        .await
        .expect("user")
        .id
}

/// Opens a day-long session for `user_id` now, returning its id and CSRF token.
pub async fn seed_session(storage: &Storage, user_id: i64) -> (String, String) {
    let session = SqliteSessionStore::new(storage.pool().clone())
        .create_session(user_id, 86_400, now(), None, None)
        .await
        .expect("session");
    (session.id, session.csrf_token)
}

/// Stores an api key of `user_id`, created now, returning its plaintext.
pub async fn seed_key(storage: &Storage, user_id: i64) -> String {
    let key = GeneratedApiKey::mint(RouterDeps::TEST_SIGNING_KEY);
    storage
        .api_keys()
        .create(user_id, "k", &key.key_hash, &key.prefix, now())
        .await
        .expect("store key");
    key.plaintext.to_string()
}

/// The wall clock in whole Unix seconds.
pub fn now() -> i64 {
    Timestamp::now().as_second()
}
