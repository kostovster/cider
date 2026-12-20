#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_test_support::Harness;

#[tokio::test]
async fn ciderd_boots_and_serves_health_ready_version() {
    let binary = env!("CARGO_BIN_EXE_ciderd");
    let mut harness = Harness::spawn(binary)
        .await
        .expect("ciderd should spawn and become ready");

    let client = reqwest::Client::new();

    let resp = client
        .get(harness.url("/health"))
        .send()
        .await
        .expect("health request");
    assert_eq!(reqwest::StatusCode::OK, resp.status());
    let body: serde_json::Value = resp.json().await.expect("health json");
    assert_eq!("ok", body["status"]);
    assert_eq!("ciderd", body["service"]);

    let resp = client
        .get(harness.url("/ready"))
        .send()
        .await
        .expect("ready request");
    assert_eq!(reqwest::StatusCode::OK, resp.status());
    let body: serde_json::Value = resp.json().await.expect("ready json");
    assert_eq!("ready", body["status"]);

    let resp = client
        .get(harness.url("/api/version"))
        .send()
        .await
        .expect("version request");
    assert_eq!(reqwest::StatusCode::OK, resp.status());
    let body: serde_json::Value = resp.json().await.expect("version json");
    assert!(body["version"].as_str().is_some());

    harness.shutdown().await.expect("shutdown");
}
