// The queue page shows what the poll last read; one item is read from the clients. Neither answers a `422` for want of a client: `200 []` on the list, `404` on the item.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use axum::http::StatusCode;
use cider_api::test_util::AdminApi;
use cider_api::{ClientQueue, EventHub, RouterDeps};
use cider_common::settings_validation::EgressPolicy;
use cider_core::DownloadClientKind;
use cider_search::{AdapterCache, QueueItemView, QueueStateView};
use cider_storage::test_util::new_download_client;
use cider_test_support::mocks::{QBIT_INFO_HASH, qbittorrent_mock_preloaded};
use serde_json::Value;

async fn serve() -> (AdminApi, EventHub) {
    let hub = EventHub::new();
    let api = AdminApi::over(|storage| RouterDeps {
        events: hub.clone(),
        adapter_cache: AdapterCache::with_policy(EgressPolicy::new(true)),
        ..RouterDeps::for_tests(storage)
    })
    .await;
    (api, hub)
}

fn sample_item(id: &str) -> QueueItemView {
    QueueItemView {
        id: id.to_owned(),
        client_id: 1,
        name: "Show.S01E01".to_owned(),
        client: "qbittorrent".to_owned(),
        category: "tv".to_owned(),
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
        album_id: None,
        artist_id: None,
        title: None,
        artist: None,
    }
}

#[tokio::test]
async fn the_queue_lists_the_answering_clients_downloads_as_last_read() {
    let (h, hub) = serve().await;
    hub.publish_client_queue(1, ClientQueue::answering(vec![sample_item("abc")]));
    hub.publish_client_queue(2, ClientQueue::Unread);

    let (status, body) = h.send("GET", "/api/queue", None).await;

    assert_eq!(StatusCode::OK, status);
    assert_eq!(Some(1), body.as_array().map(Vec::len));
    assert_eq!("abc", body[0]["id"]);
    assert_eq!("qbittorrent", body[0]["client"]);
    assert_eq!(250, body[0]["speed_bytes_per_sec"]);
    h.storage.close().await;
}

#[tokio::test]
async fn list_queue_serves_album_and_artist_ids_for_music_items() {
    let (h, hub) = serve().await;
    let mut item = sample_item("music");
    item.album_id = Some(42);
    item.artist_id = Some(7);
    hub.publish_client_queue(1, ClientQueue::answering(vec![item]));

    let (status, body) = h.send("GET", "/api/queue", None).await;

    assert_eq!(StatusCode::OK, status);
    assert_eq!(42, body[0]["album_id"]);
    assert_eq!(7, body[0]["artist_id"]);
    h.storage.close().await;
}

#[tokio::test]
async fn list_queue_with_no_download_client_is_an_empty_200() {
    // A fresh instance with no download client has nothing to list; the SPA
    // renders "Queue 0", so the benign empty state must not be an error.
    let (h, _hub) = serve().await;

    let (status, body) = h.send("GET", "/api/queue", None).await;

    assert_eq!(StatusCode::OK, status);
    assert_eq!(Value::Array(Vec::new()), body);
    h.storage.close().await;
}

#[tokio::test]
async fn one_item_is_read_from_the_clients() {
    let (h, _hub) = serve().await;
    let qbittorrent = qbittorrent_mock_preloaded("cider", "Fight.Club.1999", "/downloads").await;
    h.storage
        .download_clients()
        .create(&new_download_client(
            "qbittorrent",
            DownloadClientKind::Qbittorrent,
            &qbittorrent.uri(),
        ))
        .await
        .expect("the client is stored");

    let (status, item) = h
        .send("GET", &format!("/api/queue/{QBIT_INFO_HASH}"), None)
        .await;
    let (missing, _body) = h.send("GET", "/api/queue/missing", None).await;

    assert_eq!(
        (StatusCode::OK, Some(QBIT_INFO_HASH), StatusCode::NOT_FOUND),
        (status, item["id"].as_str(), missing),
    );
    h.storage.close().await;
}

#[tokio::test]
async fn get_queue_item_with_no_download_client_is_not_found() {
    // No download client means no queue item can exist — the route's 404 arm,
    // matching its documented 200/404 contract.
    let (h, _hub) = serve().await;

    let (status, _body) = h.send("GET", "/api/queue/abc", None).await;

    assert_eq!(StatusCode::NOT_FOUND, status);
    h.storage.close().await;
}
