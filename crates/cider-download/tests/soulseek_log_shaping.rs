// A peer's user, folder and file names are text from outside cider and must reach the production log escaped: a right-to-left override logged raw reorders the line it sits on.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use cider_common::config::SecretString;
use cider_common::log_capture::LogCapture;
use cider_common::path::encode_path_segment;
use cider_download::{
    DownloadClient, DownloadClientAuthKind, DownloadClientConfig, DownloadClientId,
    DownloadClientKind, DownloadHandle,
};
use tempfile::TempDir;
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// The right-to-left override, which reorders the text after it.
const OVERRIDE: char = '\u{202e}';

#[tokio::test]
async fn the_queue_view_logs_a_hostile_peer_and_folder_escaped_and_bounded() {
    let capture = LogCapture::ciderd();
    let server = MockServer::builder().start().await;
    let folder = format!(r"Music\MARKq{OVERRIDE}{}", "x".repeat(600));
    serve_downloads(
        &server,
        serde_json::json!([{"username": format!("MARKq{OVERRIDE}peer"), "directories": [
            {"directory": folder, "files": [
                {"id": "f1", "filename": format!(r"{folder}\01.flac"),
                 "state": "Completed, Succeeded", "size": 1, "bytesTransferred": 1}
            ]}
        ]}]),
    )
    .await;

    // With no downloads directory the queue view cannot place the folder, so it
    // omits it and logs the peer and folder it left out.
    let items = soulseek(&server, None).queue().await.expect("queue");

    assert!(items.is_empty(), "the unplaceable folder is omitted");
    assert!(
        capture.has_line_with(&[
            "cannot reconstruct the content path",
            r"MARKq\u{202e}peer",
            r"MARKq\u{202e}xxxx",
            "…",
        ]),
        "the peer and folder are logged escaped, the long folder cut; captured:\n{}",
        capture.text(),
    );
    assert!(
        !logs_raw_override(capture, "MARKq"),
        "no raw override reaches the log; captured:\n{}",
        capture.text(),
    );
    assert!(
        !capture
            .text()
            .lines()
            .any(|line| line.contains("MARKq") && line.contains(&"x".repeat(600))),
        "the peer-authored folder name is bounded, never logged whole; captured:\n{}",
        capture.text(),
    );
}

#[tokio::test]
async fn a_removal_logs_the_folder_it_leaves_escaped() {
    let capture = LogCapture::ciderd();
    let downloads = TempDir::new().expect("tempdir");
    let server = MockServer::builder().start().await;
    // The batch's transfer records are already gone, so the removal has no file
    // list and logs the folder it leaves on disk.
    serve_downloads(&server, serde_json::json!([])).await;
    let handle = DownloadHandle {
        client_id: DownloadClientId::new(1),
        external_id: format!(
            "slsk://peer/{}",
            encode_path_segment(&format!(r"Music\MARKr{OVERRIDE}folder"))
        ),
    };

    soulseek(&server, Some(downloads.path()))
        .remove(&handle, true)
        .await
        .expect("a batch with no records has nothing to delete");

    assert!(
        capture.has_line_with(&[
            "no transfer records left to list its files",
            r"MARKr\u{202e}folder",
        ]),
        "the folder is logged escaped; captured:\n{}",
        capture.text(),
    );
    assert!(
        !logs_raw_override(capture, "MARKr"),
        "no raw override reaches the log; captured:\n{}",
        capture.text(),
    );
}

fn logs_raw_override(capture: &LogCapture, marker: &str) -> bool {
    capture
        .text()
        .lines()
        .any(|line| line.contains(marker) && line.contains(OVERRIDE))
}

async fn serve_downloads(server: &MockServer, users: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(users))
        .mount(server)
        .await;
}

fn soulseek(server: &MockServer, downloads_dir: Option<&Path>) -> Box<dyn DownloadClient> {
    cider_download::build(
        DownloadClientKind::Soulseek,
        DownloadClientConfig {
            password: Some(SecretString::new("k")),
            downloads_dir: downloads_dir.map(|dir| dir.to_str().expect("utf-8 tempdir").to_owned()),
            ..DownloadClientConfig::for_test(
                "slskd",
                Url::parse(&server.uri()).expect("server url"),
                DownloadClientAuthKind::Subnet,
            )
        },
    )
    .expect("build the Soulseek client")
}
