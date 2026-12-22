// The data surface accepts EITHER a valid admin api key (byte-identical to today, no CSRF demand) OR an admin session cookie (mutations additionally pass the session-bound CSRF guard; non-admin sessions get 403).

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;

use cider_api::music_routes::test_fake::FakeArtistLibrary;
use cider_api::test_util::{self, bearer, cookie, csrf};
use cider_api::{EventHub, RouterDeps, build_router};
use cider_core::Role;
use cider_search::{QueueItemView, QueueSnapshot, QueueStateView};
use cider_storage::Storage;
use cider_storage::test_util::{TestStorage, storage};
use serde_json::Value;
use tempfile::TempDir;

use axum::http::StatusCode;

struct Harness {
    router: axum::Router,
    hub: EventHub,
    storage: Storage,
    _dir: TempDir,
}

async fn harness() -> Harness {
    let TestStorage { storage, dir } = storage().await;
    let hub = EventHub::new();
    let (router, _token) = build_router(RouterDeps {
        events: hub.clone(),
        artists: Some::<Arc<dyn cider_api::ArtistLibrary>>(Arc::new(FakeArtistLibrary::default())),
        ..RouterDeps::for_tests(storage.clone())
    });
    Harness {
        router,
        hub,
        storage,
        _dir: dir,
    }
}

impl Harness {
    async fn seed_user(&self, username: &str, password: &str, role: Role) -> i64 {
        test_util::seed_user(&self.storage, username, password, role).await
    }

    async fn seed_session(&self, user_id: i64) -> (String, String) {
        test_util::seed_session(&self.storage, user_id).await
    }

    async fn seed_key(&self, user_id: i64) -> String {
        test_util::seed_key(&self.storage, user_id).await
    }

    async fn send(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&'static str, String)],
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        test_util::send(&self.router, method, uri, headers, body).await
    }
}

// A latchable queue snapshot so `GET /api/queue` can answer `200` from the warm cache without a live download-client fetch (a cold cache is a `422`).
fn sample_queue_item() -> QueueItemView {
    QueueItemView {
        id: "abc".to_owned(),
        client_id: 1,
        name: "Album.Release".to_owned(),
        client: "qbittorrent".to_owned(),
        category: "music".to_owned(),
        progress: 0.5,
        state: QueueStateView::Downloading,
        size_bytes: 1000,
        downloaded_bytes: 500,
        speed_bytes_per_sec: 250,
        eta_secs: Some(120),
        save_path: "/dl".to_owned(),
        movie_id: None,
        series_id: None,
        poster_url: None,
        album_id: Some(1),
        artist_id: Some(1),
        title: None,
        artist: None,
    }
}

#[tokio::test]
async fn admin_session_reaches_artists_get() {
    let h = harness().await;
    let uid = h.seed_user("op", "pw", Role::Admin).await;
    let (sid, _csrf) = h.seed_session(uid).await;
    let (status, _body) = h.send("GET", "/api/artists", &[cookie(&sid)], None).await;
    assert_eq!(
        StatusCode::OK,
        status,
        "an admin session cookie must reach GET /api/artists",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn admin_session_reaches_queue_get() {
    let h = harness().await;
    let uid = h.seed_user("op", "pw", Role::Admin).await;
    let (sid, _csrf) = h.seed_session(uid).await;
    h.hub.publish_queue(
        QueueSnapshot::Complete(vec![sample_queue_item()]),
        h.storage.grab_mark(),
    );
    let (status, _body) = h.send("GET", "/api/queue", &[cookie(&sid)], None).await;
    assert_eq!(
        StatusCode::OK,
        status,
        "an admin session cookie must reach GET /api/queue",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn admin_session_reaches_indexers_get() {
    let h = harness().await;
    let uid = h.seed_user("op", "pw", Role::Admin).await;
    let (sid, _csrf) = h.seed_session(uid).await;
    let (status, _body) = h.send("GET", "/api/indexers", &[cookie(&sid)], None).await;
    assert_eq!(
        StatusCode::OK,
        status,
        "an admin session cookie must reach GET /api/indexers",
    );
    h.storage.close().await;
}

// The mutation passes auth + CSRF and reaches the handler (a non-401/403 status).

#[tokio::test]
async fn admin_session_mutation_with_csrf_clears_auth() {
    let h = harness().await;
    let uid = h.seed_user("op", "pw", Role::Admin).await;
    let (sid, token) = h.seed_session(uid).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/queue/abc/pause",
            &[cookie(&sid), csrf(&token)],
            None,
        )
        .await;
    assert!(
        status != StatusCode::UNAUTHORIZED && status != StatusCode::FORBIDDEN,
        "a CSRF-bearing admin session mutation must clear auth, got {status}",
    );
    h.storage.close().await;
}

// The request clears session auth but the CSRF guard rejects it with 403 — the
// same status `require_csrf` returns today for a CSRF-less admin mutation.

#[tokio::test]
async fn admin_session_mutation_without_csrf_is_forbidden() {
    let h = harness().await;
    let uid = h.seed_user("op", "pw", Role::Admin).await;
    let (sid, _token) = h.seed_session(uid).await;
    let (status, _body) = h
        .send("POST", "/api/queue/abc/pause", &[cookie(&sid)], None)
        .await;
    assert_eq!(
        StatusCode::FORBIDDEN,
        status,
        "a session mutation with no CSRF header must be rejected by the CSRF guard",
    );
    h.storage.close().await;
}

// Session auth resolves
// the user as role=user and the admin gate returns 403 (mirroring the keys-are-
// admin-only rule).

#[tokio::test]
async fn non_admin_session_is_forbidden_on_data_surface() {
    let h = harness().await;
    let uid = h.seed_user("viewer", "pw", Role::User).await;
    let (sid, _csrf) = h.seed_session(uid).await;
    let (status, _body) = h.send("GET", "/api/indexers", &[cookie(&sid)], None).await;
    assert_eq!(
        StatusCode::FORBIDDEN,
        status,
        "a non-admin session must be forbidden on the data surface",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn admin_key_reaches_indexers_get() {
    let h = harness().await;
    let uid = h.seed_user("op", "pw", Role::Admin).await;
    let key = h.seed_key(uid).await;
    let (status, _body) = h.send("GET", "/api/indexers", &[bearer(&key)], None).await;
    assert_eq!(
        StatusCode::OK,
        status,
        "a valid admin api key must still reach the data surface",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn admin_key_mutation_without_csrf_is_accepted() {
    let h = harness().await;
    let uid = h.seed_user("op", "pw", Role::Admin).await;
    let key = h.seed_key(uid).await;
    let (status, _body) = h
        .send("POST", "/api/queue/abc/pause", &[bearer(&key)], None)
        .await;
    assert!(
        status != StatusCode::UNAUTHORIZED && status != StatusCode::FORBIDDEN,
        "an api-key mutation must never be CSRF-gated, got {status}",
    );
    h.storage.close().await;
}
