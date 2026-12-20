#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cider_api::RouterDeps;
use cider_api::test_util::AdminApi;
use serde_json::json;
use tower::ServiceExt as _;

async fn serve() -> AdminApi {
    AdminApi::over(RouterDeps::for_tests).await
}

#[tokio::test]
async fn get_reports_incomplete_on_a_fresh_install() {
    let h = serve().await;
    let (status, body) = h.request("GET", "/api/setup/status", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(json!(false), body["has_root_folder"]);
    assert_eq!(json!(false), body["has_download_client"]);
    assert_eq!(json!(false), body["has_indexer"]);
    assert_eq!(json!(false), body["has_metadata_provider"]);
    assert_eq!(json!(false), body["has_titles"]);
    assert_eq!(json!(null), body["completed_at"], "wizard never completed");
    h.storage.close().await;
}

#[tokio::test]
async fn put_latches_completion_one_way() {
    let h = serve().await;
    let (status, latched) = h.request("PUT", "/api/setup/status", None).await;
    assert_eq!(StatusCode::OK, status);
    let first = latched["completed_at"].as_i64().expect("completed_at set");

    // A second PUT never overwrites the latched time, and GET reflects it.
    let (status, _relatched) = h.request("PUT", "/api/setup/status", None).await;
    assert_eq!(StatusCode::OK, status);
    let (status, reread) = h.request("GET", "/api/setup/status", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        first,
        reread["completed_at"].as_i64().expect("still set"),
        "the completion latch is one-way",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn setup_status_routes_require_authentication() {
    let h = serve().await;
    for method in ["GET", "PUT"] {
        let request = Request::builder()
            .method(method)
            .uri("/api/setup/status")
            .body(Body::empty())
            .expect("request");
        let resp = h.router.clone().oneshot(request).await.expect("response");
        assert_eq!(
            StatusCode::UNAUTHORIZED,
            resp.status(),
            "{method} /api/setup/status is admin-gated",
        );
    }
    h.storage.close().await;
}
