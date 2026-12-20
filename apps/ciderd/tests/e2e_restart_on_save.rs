// A metadata, Plex or Jellyfin settings save that passes its probe restarts
// cider: the real binary starts again in place and serves on its port. The
// daemon runs with drained stdio pipes so the second start line is observable.
// Neither an open `/ws` socket nor a half-sent request holds the restart.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use serde_json::json;
use tokio::io::AsyncWriteExt as _;
use tokio_tungstenite::tungstenite::Message;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use cider_storage::Storage;
use cider_test_support::ApiClient;
use cider_test_support::e2e;
use cider_test_support::scan_fixture;

const HMAC_KEY: &str = "e2e-restart-on-save-hmac-key";
const LOOPBACK: &str = "127.0.0.1";
const START_LINE: &str = "ciderd starting";
const LISTEN_TIMEOUT: Duration = Duration::from_secs(20);
const RESTART_TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(50);
// Well inside RESTART_TIMEOUT, so a drain the bound cuts still restarts in time.
const SHUTDOWN_TIMEOUT_SECS: u64 = 2;
const SEED_UNIX: i64 = 1_700_000_000;
const JELLYFIN_IDENTITY: &str = include_str!(
    "../../../crates/cider-mediaserver/tests/fixtures/jellyfin/system-info-public.json"
);
const JELLYFIN_LIBRARIES: &str =
    include_str!("../../../crates/cider-mediaserver/tests/fixtures/jellyfin/virtual-folders.json");

#[tokio::test]
async fn a_metadata_save_restarts_cider() {
    let tmdb = scan_fixture::tmdb_scan_mock().await;
    let daemon = Daemon::start(&format!(
        "[metadata.tmdb]\nbase_url = \"{uri}/3/\"\nimage_base_url = \"{uri}/img/\"\n",
        uri = tmdb.uri(),
    ))
    .await;

    daemon
        .client()
        .put_json(
            "/api/metadata-settings",
            &json!({
                "tmdb_api_key": "test-key",
                "tmdb_region": "US",
                "musicbrainz_user_agent": null,
            }),
            reqwest::StatusCode::OK,
        )
        .await;

    daemon.assert_restarted_and_serving().await;
}

#[tokio::test]
async fn an_open_live_socket_does_not_hold_the_restart() {
    let plex = plex_server().await;
    let daemon = Daemon::start("").await;
    let mut socket = daemon::open_ws(loopback(daemon.port), &daemon.api_key).await;

    save_plex(&daemon, &plex).await;
    daemon.assert_restarted_and_serving().await;

    // Frames the first process sent before it went are read past.
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(message)) = socket.next().await {
            if matches!(message, Message::Close(_)) {
                return;
            }
        }
    })
    .await;
    assert!(
        ended.is_ok(),
        "the socket the first process upgraded ends with that process",
    );
}

#[tokio::test]
async fn a_half_sent_request_does_not_hold_the_restart() {
    let plex = plex_server().await;
    let daemon = Daemon::start("").await;
    // An unauthenticated client sends part of a request head and goes quiet.
    let mut slow = tokio::net::TcpStream::connect(loopback(daemon.port))
        .await
        .expect("connect to ciderd");
    slow.write_all(b"GET /ready HTTP/1.1\r\nHost: cider\r\n")
        .await
        .expect("send a partial request head");
    let client_port = slow.local_addr().expect("the slow client's address").port();
    daemon::eventually(LISTEN_TIMEOUT, POLL, async || {
        if e2e::has_read_all_sent_from(daemon.child.id(), client_port) {
            Ok(())
        } else {
            Err(format!(
                "ciderd never read the partial request head; captured logs:\n{}",
                daemon.captured(),
            ))
        }
    })
    .await;

    save_plex(&daemon, &plex).await;

    daemon.assert_restarted_and_serving().await;
    drop(slow);
}

async fn plex_server() -> MockServer {
    let plex = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/:/prefs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "MediaContainer": {} })))
        .mount(&plex)
        .await;
    plex
}

async fn save_plex(daemon: &Daemon, plex: &MockServer) {
    daemon
        .client()
        .put_json(
            "/api/plex-settings",
            &json!({ "url": plex.uri(), "token": "plex-token", "movies_section": "1" }),
            reqwest::StatusCode::OK,
        )
        .await;
}

#[tokio::test]
async fn a_jellyfin_save_restarts_cider() {
    let jellyfin = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/System/Info/Public"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(JELLYFIN_IDENTITY, "application/json"),
        )
        .mount(&jellyfin)
        .await;
    Mock::given(method("GET"))
        .and(path("/Library/VirtualFolders"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(JELLYFIN_LIBRARIES, "application/json"),
        )
        .mount(&jellyfin)
        .await;
    let daemon = Daemon::start("").await;

    daemon
        .client()
        .put_json(
            "/api/jellyfin-settings",
            &json!({ "url": jellyfin.uri(), "api_key": "jellyfin-key" }),
            reqwest::StatusCode::OK,
        )
        .await;

    daemon.assert_restarted_and_serving().await;
}

struct Daemon {
    child: Child,
    lines: Arc<Mutex<Vec<String>>>,
    readers: Vec<JoinHandle<()>>,
    api_key: String,
    port: u16,
    _dir: tempfile::TempDir,
}

impl Daemon {
    async fn start(extra_toml: &str) -> Self {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let db_path = dir.path().join("cider.db");
        let api_key = seed(&db_path).await;
        let config_path = write_config(dir.path(), &db_path, extra_toml);

        let mut child = Command::new(env!("CARGO_BIN_EXE_ciderd"))
            .arg("--host")
            .arg(LOOPBACK)
            .arg("--port")
            .arg("0")
            .arg("--config")
            .arg(&config_path)
            .env("RUST_LOG", "ciderd=info")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn ciderd");
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let readers = vec![
            daemon::spawn_line_reader(child.stdout.take().expect("stdout"), Arc::clone(&lines)),
            daemon::spawn_line_reader(child.stderr.take().expect("stderr"), Arc::clone(&lines)),
        ];
        let port = await_listening(&mut child, &lines).await;
        let daemon = Self {
            child,
            lines,
            readers,
            api_key,
            port,
            _dir: dir,
        };
        daemon.await_ready(daemon.port).await;
        daemon
    }

    fn client(&self) -> ApiClient {
        ApiClient::new(loopback(self.port), self.api_key.clone())
    }

    fn starts(&self) -> usize {
        self.lines
            .lock()
            .expect("lines lock")
            .iter()
            .filter(|line| line.contains(START_LINE))
            .count()
    }

    fn captured(&self) -> String {
        self.lines.lock().expect("lines lock").join("\n")
    }

    async fn assert_restarted_and_serving(mut self) {
        let deadline = Instant::now() + RESTART_TIMEOUT;
        while self.starts() < 2 && Instant::now() < deadline {
            tokio::time::sleep(POLL).await;
        }
        assert_eq!(
            2,
            self.starts(),
            "the save restarts cider, so `{START_LINE}` is logged a second time; captured logs:\n{}",
            self.captured(),
        );
        let port = await_listening(&mut self.child, &self.lines).await;
        self.await_ready(port).await;
        assert_eq!(
            reqwest::StatusCode::OK,
            ApiClient::new(loopback(port), self.api_key.clone())
                .get_status("/api/root-folders")
                .await,
            "the restarted cider serves the API again",
        );
    }

    async fn await_ready(&self, port: u16) {
        let url = format!("http://{LOOPBACK}:{port}/ready");
        daemon::eventually(LISTEN_TIMEOUT, POLL, async || {
            if let Ok(response) = reqwest::get(&url).await
                && response.status().is_success()
            {
                Ok(())
            } else {
                Err(format!(
                    "ciderd never answered /ready on {port}; captured logs:\n{}",
                    self.captured(),
                ))
            }
        })
        .await;
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

fn loopback(port: u16) -> SocketAddr {
    format!("{LOOPBACK}:{port}").parse().expect("socket addr")
}

async fn await_listening(child: &mut Child, lines: &Arc<Mutex<Vec<String>>>) -> u16 {
    daemon::eventually(LISTEN_TIMEOUT, POLL, async || {
        if let Some(port) = e2e::listening_port(child.id()) {
            return Ok(port);
        }
        let exited = child.try_wait().expect("poll ciderd");
        let message = format!(
            "ciderd did not listen (exit: {exited:?}); captured logs:\n{}",
            lines.lock().expect("lines lock").join("\n"),
        );
        assert!(exited.is_none(), "{message}");
        Err(message)
    })
    .await
}

async fn seed(db_path: &Path) -> String {
    cider_storage::test_util::seed_at(db_path);
    let storage = Storage::open(db_path).await.expect("open seed db");
    let api_key = boot_inputs::seed_api_key(&storage, HMAC_KEY).await;
    boot_inputs::seed_boot_inputs(&storage, db_path, HMAC_KEY, &boot_inputs::keyless()).await;
    boot_inputs::allow_private_egress(&storage, SEED_UNIX, |_| {}).await;
    storage.close().await;
    api_key
}

fn write_config(dir: &Path, db_path: &Path, extra_toml: &str) -> PathBuf {
    let config_path = dir.join("ciderd.toml");
    let contents = format!(
        "shutdown_timeout_secs = {SHUTDOWN_TIMEOUT_SECS}\n\n[storage]\npath = \"{}\"\n\n{extra_toml}",
        e2e::toml_escape(db_path),
    );
    std::fs::write(&config_path, contents).expect("write config");
    config_path
}
