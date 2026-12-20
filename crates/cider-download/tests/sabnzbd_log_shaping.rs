#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_common::config::SecretString;
use cider_common::log_capture::LogCapture;
use cider_download::{
    CategoryWrites, DownloadClient, DownloadClientAuthKind, DownloadClientConfig,
    DownloadClientKind,
};
use url::Url;
use wiremock::matchers::query_param;
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn no_log_line_carries_the_api_key() {
    const KEY: &str = "MARKkeyb3f1c0de";
    let capture = LogCapture::ciderd();
    let server = MockServer::builder().start().await;
    serve_truncated(&server, KEY, List::Queue).await;
    let client = sabnzbd(&server, "MARKkeyclient", KEY);

    client.queue().await.expect("the queue reads");
    Mock::given(query_param("mode", "queue"))
        .respond_with(ResponseTemplate::new(500).set_body_string(format!("echo {KEY}")))
        .with_priority(1)
        .mount(&server)
        .await;
    client.health().await.expect_err("SABnzbd fails");

    assert!(
        capture.has_line_with(&["MARKkeyclient", "SABnzbd listed only part"]),
        "the adapter logged; captured:\n{}",
        capture.text(),
    );
    assert!(
        !capture.text().contains(KEY),
        "no line carries the key; captured:\n{}",
        capture.text(),
    );
}

#[tokio::test]
async fn a_truncated_list_warns() {
    let capture = LogCapture::ciderd();
    let server = MockServer::builder().start().await;
    serve_truncated(&server, "SAB_TEST_KEY", List::Queue).await;

    let items = sabnzbd(&server, "MARKtruncated", "SAB_TEST_KEY")
        .queue()
        .await
        .expect("the queue reads");

    assert_eq!(1, items.len(), "the listed slot is still reported");
    assert!(
        capture.has_line_with(&[
            "MARKtruncated",
            "SABnzbd listed only part",
            "list=\"queue\"",
            "listed=1",
            "total=250",
        ]),
        "the cut list is named with its counts; captured:\n{}",
        capture.text(),
    );
}

#[tokio::test]
async fn a_truncated_history_warns() {
    let capture = LogCapture::ciderd();
    let server = MockServer::builder().start().await;
    serve_truncated(&server, "SAB_TEST_KEY", List::History).await;

    let items = sabnzbd(&server, "MARKhistorycut", "SAB_TEST_KEY")
        .queue()
        .await
        .expect("the queue reads");

    assert_eq!(1, items.len(), "the queued slot is still reported");
    assert!(
        capture.has_line_with(&[
            "MARKhistorycut",
            "SABnzbd listed only part",
            "list=\"history\"",
            "listed=0",
            "total=250",
        ]),
        "the cut history is named with its counts; captured:\n{}",
        capture.text(),
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum List {
    Queue,
    History,
}

async fn serve_truncated(server: &MockServer, key: &str, cut: List) {
    // Assembled from `queue-downloading.json`: `noofslots_total` raised to 250
    // when the queue is the cut list.
    let queue_total = if cut == List::Queue { 250 } else { 1 };
    let queue = fixture("queue-downloading.json").replace(
        "\"noofslots_total\": 1",
        &format!("\"noofslots_total\": {queue_total}"),
    );
    // Assembled: SABnzbd's history reply with no rows, claiming 250 when it is
    // the cut list.
    let history_total = if cut == List::History { 250 } else { 0 };
    let history = serde_json::json!({"history": {"noofslots": history_total, "slots": []}});
    for (mode, template) in [
        (
            "queue",
            ResponseTemplate::new(200).set_body_raw(queue, "application/json"),
        ),
        ("history", ResponseTemplate::new(200).set_body_json(history)),
        (
            "fullstatus",
            ResponseTemplate::new(200).set_body_raw(fixture("fullstatus.json"), "application/json"),
        ),
    ] {
        Mock::given(query_param("mode", mode))
            .and(query_param("apikey", key))
            .respond_with(template)
            .mount(server)
            .await;
    }
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/sabnzbd/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("the fixture reads")
}

fn sabnzbd(server: &MockServer, name: &str, key: &str) -> Box<dyn DownloadClient> {
    cider_download::build(
        DownloadClientKind::Sabnzbd,
        DownloadClientConfig {
            password: Some(SecretString::new(key)),
            category_writes: CategoryWrites::CreateWhenMissing,
            ..DownloadClientConfig::for_test(
                name,
                Url::parse(&server.uri()).expect("server url"),
                DownloadClientAuthKind::ApiKey,
            )
        },
    )
    .expect("build the SABnzbd client")
}
