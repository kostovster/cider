#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::collections::BTreeSet;

use super::{
    EventHub, LibraryAction, LibraryChange, LibraryMediaView, MissingSearchProgress,
    ScanProgressPayload, ServerEvent, extract_subprotocol_key, joining_frames,
};
use axum::http::HeaderMap;
use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
use cider_core::MediaType;
use cider_search::{QueueItemView, QueueStateView};
use jiff::Timestamp;
use serde_json::Value;

use crate::client_queues::ClientQueue;
use crate::search_missing::SearchMissingSummary;

#[test]
fn every_media_type_round_trips_through_its_library_view_and_serves_its_storage_string() {
    let round_trips: Vec<(MediaType, Value)> = MediaType::ALL
        .into_iter()
        .map(|media| {
            let view = LibraryMediaView::from(media);
            (
                MediaType::from(view),
                serde_json::to_value(view).expect("serialises"),
            )
        })
        .collect();
    assert_eq!(
        MediaType::ALL
            .into_iter()
            .map(|media| (media, Value::from(media.as_str())))
            .collect::<Vec<_>>(),
        round_trips,
        "each library comes back as itself and is served as the string storage keeps",
    );
}

fn headers_with_protocol(value: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        SEC_WEBSOCKET_PROTOCOL,
        value.parse().expect("valid header value"),
    );
    headers
}

fn sample_item() -> QueueItemView {
    QueueItemView {
        id: "abc".to_owned(),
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

#[test]
fn extracts_api_key_from_subprotocol_after_marker() {
    let headers = headers_with_protocol("cider.v1, ck_the-key");
    assert_eq!(
        Some("ck_the-key".to_owned()),
        extract_subprotocol_key(&headers)
    );
}

#[test]
fn extracts_api_key_when_marker_follows_key() {
    let headers = headers_with_protocol("ck_the-key, cider.v1");
    assert_eq!(
        Some("ck_the-key".to_owned()),
        extract_subprotocol_key(&headers)
    );
}

#[test]
fn marker_only_yields_no_key() {
    let headers = headers_with_protocol("cider.v1");
    assert_eq!(None, extract_subprotocol_key(&headers));
}

#[test]
fn missing_header_yields_no_key() {
    assert_eq!(None, extract_subprotocol_key(&HeaderMap::new()));
}

#[test]
fn queue_update_serializes_with_dotted_type_tag() {
    let event = ServerEvent::QueueUpdate(vec![sample_item()]);
    let json = serde_json::to_value(&event).expect("serialize");
    assert_eq!("queue.update", json["type"]);
    assert_eq!("abc", json["payload"][0]["id"]);
    assert_eq!("Show.S01E01", json["payload"][0]["name"]);
}

#[test]
fn a_socket_opened_later_is_sent_the_downloads_as_last_read() {
    let hub = EventHub::new();
    let before = joining_frames(&hub);
    hub.publish_client_queue(1, ClientQueue::answering(vec![sample_item()]));

    assert_eq!(
        (
            Vec::new(),
            vec![ServerEvent::QueueUpdate(vec![sample_item()])]
        ),
        (before, joining_frames(&hub)),
    );
}

#[test]
fn each_frame_holds_every_answering_client_s_downloads_until_one_fails_or_leaves() {
    let hub = EventHub::new();
    let mut frames = hub.subscribe();
    let other = QueueItemView {
        id: "other".to_owned(),
        client_id: 2,
        ..sample_item()
    };

    hub.publish_client_queue(2, ClientQueue::answering(vec![other]));
    hub.publish_client_queue(1, ClientQueue::answering(vec![sample_item()]));
    hub.publish_client_queue(1, ClientQueue::answering(vec![sample_item()]));
    hub.publish_client_queue(2, ClientQueue::Unread);
    hub.publish_client_queue(2, ClientQueue::Unread);
    hub.keep_clients(&BTreeSet::from([1, 2]));
    hub.keep_clients(&BTreeSet::from([2]));

    let mut sent = Vec::new();
    while let Ok(ServerEvent::QueueUpdate(items)) = frames.try_recv() {
        sent.push(items.into_iter().map(|item| item.id).collect::<Vec<_>>());
    }
    assert_eq!(
        vec![vec!["other"], vec!["abc", "other"], vec!["abc"], vec![]],
        sent,
        "a client that answers the same, stays unread or stays enabled sends no frame",
    );
}

#[test]
fn a_hardlink_round_records_when_it_ran() {
    let hub = EventHub::new();
    let before = hub.hardlink_round().checked_at;
    let start = Timestamp::now().as_second();

    hub.set_hardlinks(Vec::new());

    let at = hub.hardlink_round().checked_at.expect("the round's time");
    assert_eq!(None, before, "no round has run yet");
    assert!(
        (start..=Timestamp::now().as_second()).contains(&at),
        "{at} is when the round was recorded"
    );
}

#[tokio::test]
async fn a_hardlink_probe_request_made_before_the_wait_still_wakes_it() {
    let hub = EventHub::new();
    hub.request_hardlink_probe();
    hub.request_hardlink_probe();

    let woke = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        hub.hardlink_probe_requested(),
    )
    .await
    .is_ok();
    let woke_again = tokio::time::timeout(
        std::time::Duration::from_millis(50),
        hub.hardlink_probe_requested(),
    )
    .await
    .is_ok();

    assert_eq!(
        (true, false),
        (woke, woke_again),
        "requests made while nothing waits wake the next wait once",
    );
}

fn sample_progress() -> ScanProgressPayload {
    ScanProgressPayload {
        state: "running".to_owned(),
        total_seen: 12,
        confident: 7,
        needs_review: 4,
        no_match: 1,
        current_root: Some("/movies".to_owned()),
        current_unit: Some("/movies/The.Matrix.1999".to_owned()),
        deferred: 0,
        waiting_on: None,
        roots: Vec::new(),
    }
}

#[test]
fn scan_progress_serializes_with_dotted_type_tag() {
    // The SPA keys on `scan.progress` + the payload counters; the wire
    // shape is a frozen FE/BE contract.
    let event = ServerEvent::ScanProgress(sample_progress());
    let json = serde_json::to_value(&event).expect("serialize");
    assert_eq!("scan.progress", json["type"]);
    assert_eq!(12, json["payload"]["total_seen"]);
    assert_eq!(7, json["payload"]["confident"]);
    assert_eq!("running", json["payload"]["state"]);
}

#[test]
fn missing_search_progress_serializes_with_dotted_type_tag() {
    let json = serde_json::to_value(ServerEvent::MissingSearchProgress(
        MissingSearchProgress::start(3),
    ))
    .expect("serialise");
    assert_eq!(
        (
            serde_json::json!("missing_search.progress"),
            serde_json::json!(3)
        ),
        (
            json["type"].clone(),
            json["payload"]["artists_total"].clone()
        ),
        "the frame is tagged missing_search.progress and carries the run's payload",
    );
}

#[test]
fn a_socket_joining_mid_run_gets_the_latest_progress_and_none_after_the_run() {
    let hub = EventHub::new();
    let started = MissingSearchProgress::start(2);
    let halfway = started.artist_done(SearchMissingSummary::default());

    let first_start = hub.try_start_missing_search(started);
    hub.publish_missing_search(halfway);
    let mid_run = joining_frames(&hub);
    let second_start = hub.try_start_missing_search(MissingSearchProgress::start(1));
    hub.publish_missing_search(halfway.artist_done(SearchMissingSummary::default()));
    let after_run = joining_frames(&hub);

    assert_eq!(
        (
            true,
            vec![ServerEvent::MissingSearchProgress(halfway)],
            false,
            Vec::new()
        ),
        (first_start, mid_run, second_start, after_run),
        "a running run is replayed and holds the slot; a finished one replays nothing",
    );
}

#[tokio::test]
async fn subscriber_receives_scan_progress() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    hub.publish_scan_progress(sample_progress());
    let event = rx.recv().await.expect("event");
    assert_eq!(ServerEvent::ScanProgress(sample_progress()), event);
}

#[test]
fn publish_scan_progress_does_not_touch_the_queue_cache() {
    let hub = EventHub::new();
    hub.publish_scan_progress(sample_progress());
    assert_eq!(None, hub.client_queues().items());
}

#[test]
fn library_update_serializes_with_dotted_type_tag() {
    // The SPA keys on `library.update` + the payload's contract
    // strings; the wire shape is part of the FE/BE contract.
    let event = ServerEvent::LibraryUpdate(LibraryChange::new(
        cider_core::MediaType::Movies,
        LibraryAction::Added,
        42,
    ));
    let json = serde_json::to_value(&event).expect("serialize");
    assert_eq!("library.update", json["type"]);
    assert_eq!("movies", json["payload"]["media_type"]);
    assert_eq!("added", json["payload"]["action"]);
    assert_eq!(42, json["payload"]["id"]);
}

#[tokio::test]
async fn subscriber_receives_library_update() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    let change = LibraryChange::new(cider_core::MediaType::Tv, LibraryAction::Removed, 7);
    hub.publish_library(change.clone());
    let event = rx.recv().await.expect("event");
    assert_eq!(ServerEvent::LibraryUpdate(change), event);
}

#[test]
fn publish_library_does_not_touch_the_queue_cache() {
    let hub = EventHub::new();
    hub.publish_library(LibraryChange::new(
        cider_core::MediaType::Music,
        LibraryAction::Added,
        1,
    ));
    assert_eq!(None, hub.client_queues().items());
}
