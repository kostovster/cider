use std::collections::BTreeSet;

use super::{
    EventHub, LibraryAction, LibraryChange, MissingSearchProgress, ScanProgressPayload,
    ServerEvent, joining_frames,
};
use cider_search::{QueueItemView, QueueStateView};

use crate::client_queues::ClientQueue;
use crate::scan_live::NamingView;
use crate::search_missing::SearchMissingSummary;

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

fn sample_progress() -> ScanProgressPayload {
    ScanProgressPayload {
        state: "running".to_owned(),
        total_seen: 12,
        confident: 7,
        needs_review: 4,
        no_match: 1,
        tidied_albums: 3,
        named_songs: 36,
        current_root: Some("/movies".to_owned()),
        current_unit: Some("/movies/The.Matrix.1999".to_owned()),
        deferred: 0,
        waiting_on: None,
        roots: Vec::new(),
        naming: Some(NamingView {
            done: 36,
            total: 40,
        }),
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
    assert_eq!(3, json["payload"]["tidied_albums"]);
    assert_eq!(36, json["payload"]["named_songs"]);
    assert_eq!(
        serde_json::json!({"done": 36, "total": 40}),
        json["payload"]["naming"],
    );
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
