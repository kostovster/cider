// One enabled download client takes every connection and never answers.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use cider_api::music_routes::test_fake::FakeArtistLibrary;
use cider_api::series_routes::test_fake::FakeSeriesLibrary;
use cider_api::test_util::AdminApi;
use cider_api::{ClientQueue, EventHub, RouterDeps};
use cider_common::settings_validation::EgressPolicy;
use cider_core::{DownloadClientKind, GrabStatus, GrabTargetKind};
use cider_search::AdapterCache;
use cider_storage::test_util::{new_download_client, seed_title};
use cider_storage::{GrabTarget, GrabbedBy, NewGrab};
use cider_test_support::{freeze_clock, step_once_asked};
use futures_util::future::join_all;
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const SHOWN_WITHIN: Duration = Duration::from_secs(3);
// The client's own limit.
const REFUSED_WITHIN: Duration = Duration::from_secs(10);
// Past the 5 s a prompt read gives a client.
const PAST_THE_LIMIT: Duration = Duration::from_secs(6);

struct Hanging {
    api: AdminApi,
    hub: EventHub,
    client: i64,
    server: MockServer,
    asks: UnboundedReceiver<()>,
}

async fn beside_a_hanging_client() -> Hanging {
    let server = MockServer::start().await;
    let (asked, asks) = unbounded_channel();
    Mock::given(any())
        .respond_with(move |_request: &Request| {
            asked.send(()).ok();
            ResponseTemplate::new(200).set_delay(Duration::from_hours(1))
        })
        .mount(&server)
        .await;
    let hub = EventHub::new();
    let api = AdminApi::over(|storage| RouterDeps {
        adapter_cache: AdapterCache::with_policy(EgressPolicy::new(true)),
        events: hub.clone(),
        series: Some(Arc::new(FakeSeriesLibrary::default())),
        artists: Some(Arc::new(FakeArtistLibrary::default())),
        ..RouterDeps::for_tests(storage)
    })
    .await;
    let client = store_client(&api, "Hangs", &server.uri()).await;
    for kind in [
        GrabTargetKind::Movie,
        GrabTargetKind::Series,
        GrabTargetKind::Album,
    ] {
        seed_title(&api.storage, GrabTarget { kind, id: 1 }).await;
    }
    Hanging {
        api,
        hub,
        client,
        server,
        asks,
    }
}

async fn store_client(api: &AdminApi, name: &str, url: &str) -> i64 {
    api.storage
        .download_clients()
        .create(&new_download_client(
            name,
            DownloadClientKind::Qbittorrent,
            url,
        ))
        .await
        .expect("the client is stored")
        .id
}

async fn answered(
    api: &AdminApi,
    method: &str,
    uri: &str,
    within: Duration,
) -> Option<(StatusCode, Value)> {
    tokio::time::timeout(within, api.send(method, uri, None))
        .await
        .ok()
}

#[tokio::test]
async fn no_page_waits_for_a_client_that_never_answers() {
    const SHOWN: [&str; 9] = [
        "/api/home",
        "/api/movies",
        "/api/movies/1/acquisition",
        "/api/series",
        "/api/artists",
        "/api/albums",
        "/api/albums/1/acquisition",
        "/api/queue",
        "/api/admin/requests",
    ];
    let hanging = beside_a_hanging_client().await;
    let api = &hanging.api;
    // An acquisition read asks what is downloading only while a grab is open.
    for kind in [GrabTargetKind::Movie, GrabTargetKind::Album] {
        open_grab(api, hanging.client, kind).await;
    }

    let answers = join_all(SHOWN.map(|uri| async move {
        (
            uri,
            answered(api, "GET", uri, SHOWN_WITHIN)
                .await
                .map(|(status, _body)| status),
        )
    }))
    .await;

    assert_eq!(
        SHOWN.map(|uri| (uri, Some(StatusCode::OK))).to_vec(),
        answers
    );
}

#[tokio::test]
async fn a_title_grabbed_on_another_client_downloads_at_once() {
    let hanging = beside_a_hanging_client().await;
    let answering = store_client(&hanging.api, "Answers", "http://127.0.0.1:1").await;
    hanging
        .hub
        .publish_client_queue(hanging.client, ClientQueue::Unread);
    hanging.hub.publish_client_queue(
        answering,
        ClientQueue::Answered {
            items: Vec::new(),
            newest_grab: 0,
        },
    );
    open_grab(&hanging.api, answering, GrabTargetKind::Album).await;

    let album = answered(&hanging.api, "GET", "/api/albums", SHOWN_WITHIN)
        .await
        .map(|(_status, albums)| albums[0]["state"].clone());

    assert_eq!(Some(Value::from("downloading")), album);
}

async fn open_grab(api: &AdminApi, client: i64, kind: GrabTargetKind) {
    api.storage
        .grab_history()
        .insert(&NewGrab {
            release_id: format!("release-{kind:?}"),
            title: "Just.Grabbed".to_owned(),
            indexer: None,
            download_client: client,
            external_id: Some(format!("handle-{kind:?}")),
            target: None,
            media_target: Some(GrabTarget { kind, id: 1 }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 1,
        })
        .await
        .expect("the grab is recorded");
}

#[tokio::test]
async fn a_read_that_decides_says_within_seconds_which_client_does_not_answer() {
    const DECIDES: [(&str, &str); 4] = [
        ("GET", "/api/queue/abc"),
        ("POST", "/api/queue/abc/pause"),
        ("POST", "/api/queue/abc/resume"),
        ("DELETE", "/api/queue/abc"),
    ];
    let mut hanging = beside_a_hanging_client().await;

    let _frozen = freeze_clock();
    let answers = step_once_asked(
        join_all(DECIDES.map(|(method, uri)| answered(&hanging.api, method, uri, REFUSED_WITHIN))),
        &mut hanging.asks,
        DECIDES.len(),
        PAST_THE_LIMIT,
    )
    .await;

    assert_eq!(
        vec![Some(no_answer_from(&hanging.server.address().to_string())); DECIDES.len()],
        answers
    );
    assert!(
        hanging
            .api
            .storage
            .download_clients()
            .by_id(hanging.client)
            .await
            .expect("the client reads")
            .is_some_and(|client| client.unread_since.is_none()),
        "a request that gave up is no verdict on the client"
    );
}

#[tokio::test]
async fn a_client_that_takes_no_connection_is_refused_in_the_same_words() {
    let api = AdminApi::over(|storage| RouterDeps {
        adapter_cache: AdapterCache::with_policy(EgressPolicy::new(true)),
        ..RouterDeps::for_tests(storage)
    })
    .await;
    store_client(&api, "Off", "http://127.0.0.1:1").await;

    let answer = answered(&api, "POST", "/api/queue/abc/pause", REFUSED_WITHIN).await;

    assert_eq!(Some(no_answer_from("127.0.0.1:1")), answer);
}

// What a Test of the client says of the same silence.
fn no_answer_from(address: &str) -> (StatusCode, Value) {
    let message = format!(
        "No answer from {address}. Is qBittorrent running there? If cider runs in Docker, use the \
         server's network address."
    );
    (
        StatusCode::GATEWAY_TIMEOUT,
        serde_json::json!({ "code": "no_answer", "message": message }),
    )
}
