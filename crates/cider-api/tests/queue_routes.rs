// A warm cache must still answer `200` (proving the cached path is taken without a client round-trip), while a cold cache treats the missing client as a normal empty state — `200 []` on the list, `404` on the item — never a `422`.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use axum::http::StatusCode;
use cider_api::test_util::AdminApi;
use cider_api::{EventHub, RouterDeps};
use cider_search::{QueueItemView, QueueSnapshot, QueueStateView};
use serde_json::Value;

async fn serve() -> (AdminApi, EventHub) {
    let hub = EventHub::new();
    let api = AdminApi::over(|storage| RouterDeps {
        events: hub.clone(),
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
async fn list_queue_serves_warm_cache_without_a_client_fetch() {
    let (h, hub) = serve().await;
    hub.publish_queue(
        QueueSnapshot::Complete(vec![sample_item("abc")]),
        h.storage.grab_mark(),
    );

    let (status, body) = h.send("GET", "/api/queue", None).await;

    assert_eq!(StatusCode::OK, status);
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
    hub.publish_queue(QueueSnapshot::Complete(vec![item]), h.storage.grab_mark());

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
async fn get_queue_item_serves_warm_cache_hit() {
    let (h, hub) = serve().await;
    hub.publish_queue(
        QueueSnapshot::Complete(vec![sample_item("abc"), sample_item("def")]),
        h.storage.grab_mark(),
    );

    let (status, body) = h.send("GET", "/api/queue/def", None).await;

    assert_eq!(StatusCode::OK, status);
    assert_eq!("def", body["id"]);
    h.storage.close().await;
}

#[tokio::test]
async fn a_partial_snapshot_serves_the_queue_page_but_not_one_item() {
    let (h, hub) = serve().await;
    hub.publish_queue(
        QueueSnapshot::Partial(vec![sample_item("abc")]),
        h.storage.grab_mark(),
    );

    let (list_status, list) = h.send("GET", "/api/queue", None).await;
    let (item_status, _item) = h.send("GET", "/api/queue/abc", None).await;

    assert_eq!(
        (StatusCode::OK, "abc", StatusCode::NOT_FOUND),
        (
            list_status,
            list[0]["id"].as_str().unwrap_or_default(),
            item_status
        ),
        "the queue page reads the partial snapshot; the item route reads the clients live, \
         and with none enabled finds no item",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn get_queue_item_warm_cache_miss_is_not_found() {
    let (h, hub) = serve().await;
    hub.publish_queue(
        QueueSnapshot::Complete(vec![sample_item("abc")]),
        h.storage.grab_mark(),
    );

    let (status, _body) = h.send("GET", "/api/queue/missing", None).await;

    assert_eq!(StatusCode::NOT_FOUND, status);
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
