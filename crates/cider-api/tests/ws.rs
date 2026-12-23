// The api key travels in the `Sec-WebSocket-Protocol` header (offered as `cider.v1, <api-key>`) — never in the URL — matching the browser client.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::io::ErrorKind;
use std::net::SocketAddr;
use std::time::Duration;

use cider_api::test_util::now;
use cider_api::ws::{LibraryAction, LibraryChange};
use cider_api::{ClientQueue, EventHub, RouterDeps, build_router};
use cider_common::auth::api_key::GeneratedApiKey;
use cider_common::auth::session::SessionStore as _;
use cider_core::{MediaType, Role};
use cider_search::{QueueItemView, QueueStateView};
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{SqliteSessionStore, Storage};
use cider_test_support::freeze_clock;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt as _;
use tokio_tungstenite::tungstenite::ClientRequestBuilder;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::http::{StatusCode, Uri};
use tokio_tungstenite::tungstenite::protocol::frame::Frame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

const WS_SUBPROTOCOL: &str = "cider.v1";
// The server's documented bound on how long an open socket keeps streaming after its credential is revoked.
const RECHECK_INTERVAL: Duration = Duration::from_secs(30);

// The largest payload a control frame may carry (RFC 6455 §5.5).
const MAX_CONTROL_PAYLOAD: usize = 125;

// Client pings encoded into one write of a flood.
const PINGS_PER_WRITE: usize = 8 * 1024;

// The event must arrive once the server's 16 MiB write cap is full, so the flood covers the cap plus the four kernel socket buffers either side of it.
const PING_FLOOD_BYTES: usize = 128 * 1024 * 1024;

// A server that stops reading client frames lets the kernel buffers fill, and the flood then stalls for good.
const FLOOD_WRITE_TIMEOUT: Duration = Duration::from_mins(1);

const FLOOD_END_TIMEOUT: Duration = Duration::from_mins(1);

struct Harness {
    addr: SocketAddr,
    hub: EventHub,
    api_key: String,
    user_id: i64,
    key_id: i64,
    session_id: String,
    storage: Storage,
    _dir: TempDir,
}

async fn serve() -> Harness {
    let TestStorage { storage, dir } = storage().await;
    let user = storage
        .users()
        .create("op", "h", Role::Admin, 1)
        .await
        .expect("user");
    let key = GeneratedApiKey::mint(RouterDeps::TEST_SIGNING_KEY);
    let key_row = storage
        .api_keys()
        .create(user.id, "ci", &key.key_hash, &key.prefix, 1)
        .await
        .expect("store key");
    let session = SqliteSessionStore::new(storage.pool().clone())
        .create_session(user.id, 86_400, now(), None, None)
        .await
        .expect("session");

    let hub = EventHub::new();
    let (router, _token) = build_router(RouterDeps {
        events: hub.clone(),
        ..RouterDeps::for_tests(storage.clone())
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    Harness {
        addr,
        hub,
        api_key: key.plaintext.to_string(),
        user_id: user.id,
        key_id: key_row.id,
        session_id: session.id,
        storage,
        _dir: dir,
    }
}

fn ws_request(addr: SocketAddr, subprotocols: &[&str]) -> ClientRequestBuilder {
    let uri: Uri = format!("ws://{addr}/ws").parse().expect("uri");
    let mut builder = ClientRequestBuilder::new(uri);
    for proto in subprotocols {
        builder = builder.with_sub_protocol(*proto);
    }
    builder
}

fn ws_session_request(addr: SocketAddr, session_id: &str) -> ClientRequestBuilder {
    ws_request(addr, &[WS_SUBPROTOCOL]).with_header("cookie", format!("cider_session={session_id}"))
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

// The socket arms its recheck timer before that snapshot goes out, so once it arrives the recheck is due one interval from now, whatever the scheduling.
async fn connect_streaming(h: &Harness, request: ClientRequestBuilder) -> Socket {
    h.hub
        .publish_client_queue(1, ClientQueue::answering(vec![sample_item()]));
    let (mut socket, _response) = tokio_tungstenite::connect_async(request)
        .await
        .expect("handshake");
    let msg = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("the snapshot arrived")
        .expect("stream item")
        .expect("ws message");
    assert!(
        matches!(msg, Message::Text(_)),
        "an admitted socket opens with the cached snapshot, got {msg:?}",
    );
    socket
}

// The next event, the server's own pings passed over.
async fn next_event(socket: &mut Socket) -> Value {
    loop {
        let msg = tokio::time::timeout(RECHECK_INTERVAL, socket.next())
            .await
            .expect("an event arrived within one recheck interval")
            .expect("stream item")
            .expect("ws message");
        match msg {
            Message::Text(text) => return serde_json::from_str(&text).expect("an event is JSON"),
            Message::Ping(_) => {}
            other => panic!("the socket must keep streaming, got {other:?}"),
        }
    }
}

// Tokio rounds a timer's deadline up to the next millisecond and the clock's reading down, so a step of exactly the interval can stop just short of the recheck.
async fn step_one_recheck() {
    tokio::time::advance(RECHECK_INTERVAL + Duration::from_millis(1)).await;
}

async fn close_code_after_recheck(socket: &mut Socket) -> Option<CloseCode> {
    step_one_recheck().await;
    let msg = tokio::time::timeout(RECHECK_INTERVAL, socket.next())
        .await
        .expect("the socket answered within one more recheck interval")
        .expect("stream item")
        .expect("ws message");
    match msg {
        Message::Close(frame) => frame.map(|frame| frame.code),
        _ => None,
    }
}

async fn frames_until_end(socket: &mut Socket) -> Vec<Message> {
    let mut frames = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(frame)) = socket.next().await {
            frames.push(frame);
        }
    })
    .await
    .expect("the server ended the socket within five seconds");
    frames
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
        speed_bytes_per_sec: 0,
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

// The sample a read later, so its frame says something new.
fn moved_item() -> QueueItemView {
    QueueItemView {
        downloaded_bytes: 600,
        ..sample_item()
    }
}

#[tokio::test]
async fn authed_client_receives_queue_update() {
    let h = serve().await;
    let request = ws_request(h.addr, &[WS_SUBPROTOCOL, &h.api_key]);
    let (mut socket, response) = tokio_tungstenite::connect_async(request)
        .await
        .expect("handshake");
    assert_eq!(
        101,
        response.status().as_u16(),
        "expected 101 switching protocols"
    );
    // The server must echo only the marker subprotocol, never the key.
    let negotiated = response
        .headers()
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok());
    assert_eq!(Some(WS_SUBPROTOCOL), negotiated);

    h.hub
        .publish_client_queue(1, ClientQueue::answering(vec![sample_item()]));

    let msg = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
        .await
        .expect("recv did not time out")
        .expect("stream item")
        .expect("ws message");
    let text = match msg {
        Message::Text(text) => text,
        other => panic!("expected text frame, got {other:?}"),
    };
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!("queue.update", parsed["type"]);
    assert_eq!("abc", parsed["payload"][0]["id"]);
    assert_eq!("Show.S01E01", parsed["payload"][0]["name"]);

    h.storage.close().await;
}

#[tokio::test]
async fn late_joiner_gets_cached_snapshot_immediately() {
    let h = serve().await;
    h.hub
        .publish_client_queue(1, ClientQueue::answering(vec![sample_item()]));

    let request = ws_request(h.addr, &[WS_SUBPROTOCOL, &h.api_key]);
    let (mut socket, _response) = tokio_tungstenite::connect_async(request)
        .await
        .expect("handshake");

    let msg = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
        .await
        .expect("recv did not time out")
        .expect("stream item")
        .expect("ws message");
    let text = match msg {
        Message::Text(text) => text,
        other => panic!("expected text frame, got {other:?}"),
    };
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!("queue.update", parsed["type"]);

    h.storage.close().await;
}

#[tokio::test]
async fn wrong_api_key_is_rejected() {
    let h = serve().await;
    let request = ws_request(
        h.addr,
        &[WS_SUBPROTOCOL, "ck_definitely-not-a-valid-key-aaaaaaaaa"],
    );
    let result = tokio_tungstenite::connect_async(request).await;
    assert!(result.is_err(), "wrong key must not upgrade");
    h.storage.close().await;
}

#[tokio::test]
async fn no_subprotocol_header_is_rejected() {
    let h = serve().await;
    let request = ws_request(h.addr, &[]);
    let result = tokio_tungstenite::connect_async(request).await;
    assert!(
        result.is_err(),
        "absent subprotocol header must not upgrade"
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_revoked_api_key_closes_the_open_socket() {
    let h = serve().await;
    let mut socket = connect_streaming(&h, ws_request(h.addr, &[WS_SUBPROTOCOL, &h.api_key])).await;
    let _frozen = freeze_clock();

    assert!(
        h.storage
            .api_keys()
            .delete_for_user(h.user_id, h.key_id)
            .await
            .expect("revoke key"),
        "the key was revoked",
    );

    assert_eq!(
        Some(CloseCode::Policy),
        close_code_after_recheck(&mut socket).await,
        "a socket whose api key was revoked is closed at the next recheck",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_revoked_session_closes_the_open_socket() {
    let h = serve().await;
    let mut socket = connect_streaming(&h, ws_session_request(h.addr, &h.session_id)).await;
    let _frozen = freeze_clock();

    SqliteSessionStore::new(h.storage.pool().clone())
        .revoke_session(&h.session_id)
        .await
        .expect("revoke session");

    assert_eq!(
        Some(CloseCode::Policy),
        close_code_after_recheck(&mut socket).await,
        "a socket whose session was revoked is closed at the next recheck",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_demoted_admin_closes_the_open_socket() {
    let h = serve().await;
    let mut socket = connect_streaming(&h, ws_session_request(h.addr, &h.session_id)).await;
    let _frozen = freeze_clock();

    assert!(
        h.storage
            .api_keys()
            .delete_for_user(h.user_id, h.key_id)
            .await
            .expect("revoke key"),
        "an admin's keys are revoked before its demotion",
    );
    let demoted = h
        .storage
        .users()
        .update_guarded(
            h.user_id,
            &cider_storage::UserUpdate {
                role: Some(Role::User),
                ..cider_storage::UserUpdate::default()
            },
        )
        .await
        .expect("demote admin");
    assert_eq!(cider_storage::UserUpdateOutcome::Updated, demoted);

    assert_eq!(
        Some(CloseCode::Policy),
        close_code_after_recheck(&mut socket).await,
        "a socket whose owner is no longer an admin is closed at the next recheck",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_valid_credential_keeps_the_socket_open_past_a_recheck() {
    let h = serve().await;
    let mut socket = connect_streaming(&h, ws_request(h.addr, &[WS_SUBPROTOCOL, &h.api_key])).await;
    let _frozen = freeze_clock();

    // One step only: stepping again while this recheck is still on SQLite
    // would jump past the pool's acquire timeout and fail it spuriously. The
    // recheck is due before the publish, and the socket runs a due recheck
    // before its next frame, so the frame proves the recheck passed.
    step_one_recheck().await;
    h.hub
        .publish_client_queue(1, ClientQueue::answering(vec![moved_item()]));

    assert_eq!("queue.update", next_event(&mut socket).await["type"]);
    h.storage.close().await;
}

#[tokio::test]
async fn a_socket_with_nothing_to_say_is_pinged_at_each_recheck() {
    let h = serve().await;
    let mut socket = connect_streaming(&h, ws_request(h.addr, &[WS_SUBPROTOCOL, &h.api_key])).await;
    let _frozen = freeze_clock();

    step_one_recheck().await;
    let msg = tokio::time::timeout(RECHECK_INTERVAL, socket.next())
        .await
        .expect("the server spoke within one recheck interval")
        .expect("stream item")
        .expect("ws message");

    assert!(
        matches!(msg, Message::Ping(_)),
        "a proxy takes a socket that stays silent for dead, got {msg:?}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_socket_that_lagged_ends_with_the_newest_queue_though_nothing_changes_any_more() {
    // More than the hub keeps for a subscriber.
    const LATER_EVENTS: i64 = 100;
    let h = serve().await;
    let mut socket = connect_streaming(&h, ws_request(h.addr, &[WS_SUBPROTOCOL, &h.api_key])).await;

    // The socket's task runs only once this test awaits, so it finds the queue frame dropped.
    h.hub
        .publish_client_queue(1, ClientQueue::answering(vec![moved_item()]));
    for id in 1..=LATER_EVENTS {
        h.hub.publish_library(LibraryChange::new(
            MediaType::Movies,
            LibraryAction::Changed,
            id,
        ));
    }

    let mut queue = None;
    loop {
        let event = next_event(&mut socket).await;
        if event["type"] == "queue.update" {
            queue = Some(event["payload"].clone());
        } else if event["payload"]["id"] == LATER_EVENTS {
            break;
        }
    }
    assert_eq!(
        Some(serde_json::to_value([moved_item()]).expect("the queue serialises")),
        queue,
        "the queue the page is left with is the newest",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_client_close_is_answered_and_ends_the_socket() {
    let h = serve().await;
    let mut socket = connect_streaming(&h, ws_request(h.addr, &[WS_SUBPROTOCOL, &h.api_key])).await;

    socket.close(None).await.expect("the close frame is sent");

    let frames = frames_until_end(&mut socket).await;
    assert!(
        frames
            .iter()
            .any(|frame| matches!(frame, Message::Close(_))),
        "the server answers a client close with its own close frame, got {frames:?}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_client_ping_is_answered_with_a_pong() {
    let h = serve().await;
    let mut socket = connect_streaming(&h, ws_request(h.addr, &[WS_SUBPROTOCOL, &h.api_key])).await;

    socket
        .send(Message::Ping("are-you-there".into()))
        .await
        .expect("the ping is sent");

    let msg = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("the server answered within five seconds")
        .expect("stream item")
        .expect("ws message");
    assert_eq!(
        Message::Pong("are-you-there".into()),
        msg,
        "a ping is answered with a pong echoing its payload",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn an_oversized_client_message_ends_the_socket() {
    let h = serve().await;
    let mut socket = connect_streaming(&h, ws_request(h.addr, &[WS_SUBPROTOCOL, &h.api_key])).await;

    tokio::time::timeout(
        Duration::from_secs(5),
        socket.send(Message::Binary(vec![0_u8; 8 * 1024].into())),
    )
    .await
    .expect("the oversized message was handed to the socket within five seconds")
    .expect("the oversized message is sent");

    frames_until_end(&mut socket).await;
    h.storage.close().await;
}

#[tokio::test]
async fn a_client_that_disconnects_ends_its_socket() {
    let h = serve().await;
    let mut socket = connect_streaming(&h, ws_request(h.addr, &[WS_SUBPROTOCOL, &h.api_key])).await;

    socket
        .get_mut()
        .shutdown()
        .await
        .expect("the client's sending half is shut down");

    frames_until_end(&mut socket).await;
    h.storage.close().await;
}

#[tokio::test]
async fn a_client_that_pings_without_reading_is_cut_off_at_the_write_cap() {
    let h = serve().await;
    let mut socket = connect_streaming(&h, ws_request(h.addr, &[WS_SUBPROTOCOL, &h.api_key])).await;
    let mut ping = Frame::ping(vec![0_u8; MAX_CONTROL_PAYLOAD]);
    ping.header_mut().mask = Some([0_u8; 4]);
    let mut frame = Vec::new();
    ping.format(&mut frame).expect("the ping frame encodes");
    let flood = frame.repeat(PINGS_PER_WRITE);
    let stream = socket.get_mut();

    tokio::time::timeout(FLOOD_WRITE_TIMEOUT, async {
        for _ in 0..PING_FLOOD_BYTES / flood.len() {
            stream
                .write_all(&flood)
                .await
                .expect("the server keeps reading pings");
        }
    })
    .await
    .expect("the server read the flood within a minute");
    h.hub
        .publish_client_queue(1, ClientQueue::answering(vec![moved_item()]));

    let ended = tokio::time::timeout(
        FLOOD_END_TIMEOUT,
        tokio::io::copy(stream, &mut tokio::io::sink()),
    )
    .await
    .expect("the event that no longer fits under the write cap ended the socket");
    assert!(
        ended.as_ref().map_or_else(
            |err| err.kind() == ErrorKind::ConnectionReset,
            |_bytes| true
        ),
        "the server closed the socket, or reset it over pings still in flight, got {ended:?}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_recheck_lookup_error_closes_the_open_socket() {
    let h = serve().await;
    let mut socket = connect_streaming(&h, ws_session_request(h.addr, &h.session_id)).await;
    let _frozen = freeze_clock();

    cider_test_support::fault::drop_table(&h.storage, "sessions").await;

    assert_eq!(
        Some(CloseCode::Error),
        close_code_after_recheck(&mut socket).await,
        "a credential that cannot be rechecked fails closed",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_session_lookup_error_fails_the_handshake_closed() {
    // The session lookup erroring must not fall through to the api-key tier: the
    // handshake carries a valid key too, and still must not upgrade.
    let h = serve().await;
    cider_test_support::fault::drop_table(&h.storage, "sessions").await;
    let request = ws_session_request(h.addr, &h.session_id).with_sub_protocol(h.api_key.clone());
    let status = match tokio_tungstenite::connect_async(request).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => response.status(),
        other => panic!("a session lookup error must fail the handshake closed, got {other:?}"),
    };
    assert_eq!(
        StatusCode::INTERNAL_SERVER_ERROR,
        status,
        "the handshake fails on the lookup error itself",
    );
    h.storage.close().await;
}
