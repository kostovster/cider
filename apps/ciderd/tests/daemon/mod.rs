// What an e2e test does with a running ciderd: wait for it, read its output,
// open its live socket and check what it filed.

use std::io::{BufRead, BufReader, Read};
use std::net::SocketAddr;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cider_test_support::ApiClient;
use reqwest::StatusCode;
use tokio_tungstenite::tungstenite::ClientRequestBuilder;
use tokio_tungstenite::tungstenite::http::Uri;

// What `probe` answers once it answers `Ok`, asking every `every`; panics with
// its last message once `within` has passed.
pub async fn eventually<T>(
    within: Duration,
    every: Duration,
    mut probe: impl AsyncFnMut() -> Result<T, String>,
) -> T {
    let deadline = Instant::now() + within;
    loop {
        match probe().await {
            Ok(value) => return value,
            Err(message) => {
                assert!(Instant::now() < deadline, "{message}");
                tokio::time::sleep(every).await;
            }
        }
    }
}

pub async fn await_event(client: &ApiClient, path: &str, event: &str) {
    // Four import-poll ticks: the import lands on the first tick after the grab.
    eventually(
        Duration::from_secs(20),
        Duration::from_millis(200),
        async || {
            let history = client.get_json(path, StatusCode::OK).await;
            if history
                .as_array()
                .expect("history array")
                .iter()
                .any(|row| row["event"] == event)
            {
                Ok(())
            } else {
                Err(format!("no {event} row at {path} within 20s: {history}"))
            }
        },
    )
    .await;
}

pub fn spawn_line_reader<R: Read + Send + 'static>(
    stream: R,
    sink: Arc<Mutex<Vec<String>>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        for line in BufReader::new(stream).lines() {
            match line {
                Ok(text) => sink.lock().expect("sink lock").push(text),
                Err(_) => break,
            }
        }
    })
}

pub type WsSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

// A `/ws` socket authenticated by the api key, offered as the second
// `Sec-WebSocket-Protocol` entry after the `cider.v1` marker.
pub async fn open_ws(addr: SocketAddr, api_key: &str) -> WsSocket {
    let uri: Uri = format!("ws://{addr}/ws").parse().expect("ws uri");
    let request = ClientRequestBuilder::new(uri)
        .with_sub_protocol("cider.v1")
        .with_sub_protocol(api_key);
    let (socket, _response) = tokio_tungstenite::connect_async(request)
        .await
        .expect("the /ws handshake succeeds");
    socket
}

pub fn assert_hardlinked(source: &Path, dest: &Path) {
    let src_meta = std::fs::metadata(source).expect("source metadata");
    let dst_meta = std::fs::metadata(dest).expect("dest metadata");
    assert_eq!(
        (src_meta.dev(), src_meta.ino()),
        (dst_meta.dev(), dst_meta.ino()),
        "import must hardlink (shared inode), not copy",
    );
    assert!(
        dst_meta.nlink() >= 2,
        "a hardlinked file has a link count of at least 2, got {}",
        dst_meta.nlink(),
    );
    assert!(source.exists(), "the source download is left in place");
}
