// How each download ended is told once: only one that could not be removed asks for a hand.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::time::Duration;

use cider_common::log_capture::LogCapture;
use cider_common::settings_validation::EgressPolicy;
use cider_core::DownloadClientKind;
use cider_search::AdapterCache;
use cider_storage::test_util::{self, TestStorage, storage};
use cider_storage::{LeftDownload, LeftDownloads, NewGrab, Storage};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REMOVED: &str = "feedface00000000000000000000000000000001";
const SHARED: &str = "feedface00000000000000000000000000000002";
const UNREACHED: &str = "feedface00000000000000000000000000000003";
// Nothing listens there.
const DEAD_CLIENT: &str = "http://127.0.0.1:1";

#[tokio::test]
async fn each_left_download_is_told_of_once_and_only_a_failed_removal_asks_for_a_hand() {
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbit = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&qbit)
        .await;
    let answering = client(&storage, "answering", &qbit.uri()).await;
    let dead = client(&storage, "dead", DEAD_CLIENT).await;
    storage
        .grab_history()
        .insert(&NewGrab {
            download_client: answering,
            external_id: Some(SHARED.to_owned()),
            ..test_util::new_grab("rid-shared", "Shared", 1)
        })
        .await
        .expect("another title's open grab");
    let left = LeftDownloads(BTreeSet::from([
        left_on(answering, REMOVED),
        left_on(answering, SHARED),
        left_on(dead, UNREACHED),
    ]));

    cider_search::remove_left_downloads(
        &storage,
        &AdapterCache::with_policy(EgressPolicy::new(true)),
        left,
    );

    let expected = [
        [" INFO ", "left its client with its files", REMOVED],
        [" INFO ", "another grab waits on it", SHARED],
        [" WARN ", "remove it there by hand", UNREACHED],
    ];
    tokio::time::timeout(Duration::from_secs(20), async {
        while !expected.iter().all(|line| capture.has_line_with(line)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_elapsed| panic!("a line is missing; log:\n{}", capture.text()));
    let asking_for_a_hand = capture
        .text()
        .lines()
        .filter(|line| line.contains("by hand"))
        .count();
    assert_eq!(1, asking_for_a_hand, "log:\n{}", capture.text());
}

fn left_on(download_client: i64, external_id: &str) -> LeftDownload {
    LeftDownload {
        download_client,
        external_id: external_id.to_owned(),
    }
}

async fn client(storage: &Storage, name: &str, url: &str) -> i64 {
    storage
        .download_clients()
        .create(&test_util::new_download_client(
            name,
            DownloadClientKind::Qbittorrent,
            url,
        ))
        .await
        .expect("a client")
        .id
}
