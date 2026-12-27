// These spawn the real `ciderd` with drained stdio pipes: the shared harness nulls the child's stdio and forces `RUST_LOG`.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use std::io::{Read, Write as _};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cider_api::music_routes::handlers::MUSIC_DISABLED;
use cider_api::series_routes::handlers::SERIES_DISABLED;
use cider_core::Role;
use cider_test_support::e2e::{self, listening_port};

const LOOPBACK: &str = "127.0.0.1";
const READY_TIMEOUT: Duration = Duration::from_secs(20);
const READY_POLL: Duration = Duration::from_millis(50);
const LOG_FLUSH_GRACE: Duration = Duration::from_millis(750);
const PROBE_READ_TIMEOUT: Duration = Duration::from_secs(5);
// An admin-only route with an id segment, requested with no credentials (so the auth layer rejects it) and a credential-shaped query string that must never reach the log.
const UNCREDENTIALED_PROBE_PATH: &str = "/api/movies/42?apikey=MARK_e2e_query_secret";
// `tracing`'s default formatter renders `bootstrap_token = %token` as `bootstrap_token=<value>`.
const BOOTSTRAP_TOKEN_FIELD: &str = "bootstrap_token=";
const MOVIES_DISABLED: &str =
    "movie library disabled: set a TMDB API key in Settings → Media servers";

// No `RUST_LOG` so the production default EnvFilter is in force.
#[test]
fn bootstrap_token_is_visible_under_the_default_log_filter() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("cider.db");
    let config_path = write_min_config(dir.path(), &db_path);

    let logs = run_ciderd_and_collect_logs(&config_path, None, |_port| {});

    assert!(
        logs.iter().any(|line| line.contains(BOOTSTRAP_TOKEN_FIELD)),
        "the first-run bootstrap token must be greppable under the default filter \
         (docker logs | grep bootstrap_token); captured logs:\n{}",
        logs.join("\n"),
    );
}

#[tokio::test]
async fn bootstrap_token_is_not_logged_when_a_credentialed_admin_exists() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("cider.db");

    // Seed a credentialed admin BEFORE the binary opens the DB, closing the
    // first-run gate. The predicate is `password_hash LIKE '$argon2%'`, so an
    // argon2-prefixed placeholder hash is credentialed.
    {
        cider_storage::test_util::seed_at(&db_path);
        let storage = cider_storage::Storage::open(&db_path)
            .await
            .expect("open db for seeding");
        storage
            .users()
            .create(
                "admin",
                "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzYWx0$Zm9vYmFyYmF6cXV4Y29ycmVjdA",
                Role::Admin,
                1,
            )
            .await
            .expect("seed credentialed admin");
        assert!(
            storage
                .users()
                .credentialed_admin_exists()
                .await
                .expect("gate query"),
            "the seeded admin must close the bootstrap gate",
        );
        storage.close().await;
    }

    let config_path = write_min_config(dir.path(), &db_path);

    let logs = run_ciderd_and_collect_logs(
        &config_path,
        Some("warn,ciderd=info,cider_api=info,tower_http=info"),
        |_port| {},
    );

    assert!(
        !logs.iter().any(|line| line.contains(BOOTSTRAP_TOKEN_FIELD)),
        "a provisioned server (credentialed admin present) must not log an inert \
         bootstrap token; captured logs:\n{}",
        logs.join("\n"),
    );
}

// With `RUST_LOG=off` even the otherwise-always-visible `ciderd starting` startup line is suppressed; were the override ignored, that line (and the token) would leak through.
#[test]
fn rust_log_off_suppresses_the_default_filter_startup_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("cider.db");
    let config_path = write_min_config(dir.path(), &db_path);

    let logs = run_ciderd_and_collect_logs(&config_path, Some("off"), |_port| {});

    assert!(
        !logs.iter().any(|line| line.contains("ciderd starting")),
        "RUST_LOG=off must suppress the default-filter startup line, proving the env \
         override still wins; captured logs:\n{}",
        logs.join("\n"),
    );
}

// A request rejected with a 4xx leaves no line: any client can drive one, so a scanner must not be able to flood the capped container log.
#[test]
fn rejected_request_stays_out_of_the_default_log() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("cider.db");
    let config_path = write_min_config(dir.path(), &db_path);

    let mut status_line = String::new();
    let logs = run_ciderd_and_collect_logs(&config_path, None, |port| {
        status_line = get_status_line(port, UNCREDENTIALED_PROBE_PATH);
    });

    assert!(
        status_line.starts_with("HTTP/1.1 401"),
        "the uncredentialed probe must be rejected with 401; got {status_line:?}",
    );
    assert!(
        !logs.iter().any(|line| {
            line.contains("route=/api/movies/{id}")
                || line.contains("status=401")
                || line.contains("MARK_e2e_query_secret")
        }),
        "a 4xx must leave no line under the default filter; captured logs:\n{}",
        logs.join("\n"),
    );
}

// The rejected request's line names its method and matched route template — which proves the production router hands the logging layer the matched route — and never the query string.
#[test]
fn rejected_request_names_its_route_when_request_logging_is_enabled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("cider.db");
    let config_path = write_min_config(dir.path(), &db_path);

    let mut status_line = String::new();
    let logs = run_ciderd_and_collect_logs(
        &config_path,
        Some("warn,ciderd=info,cider_common=info"),
        |port| {
            status_line = get_status_line(port, UNCREDENTIALED_PROBE_PATH);
        },
    );

    assert!(
        status_line.starts_with("HTTP/1.1 401"),
        "the uncredentialed probe must be rejected with 401; got {status_line:?}",
    );
    assert!(
        logs.iter().any(|line| {
            line.contains("request completed")
                && line.contains("status=401")
                && line.contains("method=GET")
                && line.contains("route=/api/movies/{id}")
        }),
        "the rejected request's line must carry its matched route; captured logs:\n{}",
        logs.join("\n"),
    );
    assert!(
        !logs
            .iter()
            .any(|line| line.contains("MARK_e2e_query_secret")),
        "the query string must not reach the log; captured logs:\n{}",
        logs.join("\n"),
    );
}

#[test]
fn a_dark_library_boot_warn_names_the_settings_label() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("cider.db");
    let config_path = write_min_config(dir.path(), &db_path);

    let logs = run_ciderd_and_collect_logs(&config_path, None, |_port| {});

    for sentence in [MOVIES_DISABLED, MUSIC_DISABLED, SERIES_DISABLED] {
        assert!(
            logs.iter()
                .any(|line| line.contains(" WARN ") && line.contains(sentence)),
            "a dark library's boot WARN reads {sentence:?}; captured logs:\n{}",
            logs.join("\n"),
        );
    }
    assert!(
        !logs.iter().any(|line| line.contains("[metadata.")),
        "no boot line names a TOML key; captured logs:\n{}",
        logs.join("\n"),
    );
}

#[test]
fn a_first_start_on_a_bare_database_name_puts_its_files_into_the_working_directory() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_path = write_min_config(dir.path(), Path::new("cider.db"));

    run_ciderd_and_collect_logs(&config_path, None, |_port| {});

    for name in ["cider.db", "instance_key", "api_key_pepper"] {
        assert!(
            dir.path().join(name).is_file(),
            "{name} lies in the working directory"
        );
    }
}

// Runs in the folder of `config_path`; `probe` must not panic: the child is killed only after it returns.
fn run_ciderd_and_collect_logs<P>(
    config_path: &Path,
    rust_log: Option<&str>,
    probe: P,
) -> Vec<String>
where
    P: FnOnce(u16),
{
    let mut command = Command::new(env!("CARGO_BIN_EXE_ciderd"));
    command
        .arg("--host")
        .arg(LOOPBACK)
        .arg("--port")
        .arg("0")
        .arg("--config")
        .arg(config_path)
        .current_dir(config_path.parent().expect("the config lies in a folder"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match rust_log {
        Some(value) => {
            command.env("RUST_LOG", value);
        }
        None => {
            command.env_remove("RUST_LOG");
        }
    }

    let mut child = command.spawn().expect("spawn ciderd");
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let stdout = child.stdout.take().expect("child stdout pipe");
    let stderr = child.stderr.take().expect("child stderr pipe");
    let readers = [
        daemon::spawn_line_reader(stdout, Arc::clone(&lines)),
        daemon::spawn_line_reader(stderr, Arc::clone(&lines)),
    ];

    let deadline = Instant::now() + READY_TIMEOUT;
    let mut port = None;
    while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
        port = listening_port(child.id());
        if port.is_some() {
            break;
        }
        thread::sleep(READY_POLL);
    }
    if let Some(port) = port {
        probe(port);
    }
    // Let the startup (and probe) log lines drain through the reader threads.
    thread::sleep(LOG_FLUSH_GRACE);

    let _ = child.kill();
    let _ = child.wait();
    for reader in readers {
        let _ = reader.join();
    }

    let captured = lines.lock().expect("captured lines lock").clone();
    assert!(
        port.is_some(),
        "ciderd never listened within {READY_TIMEOUT:?}; captured logs:\n{}",
        captured.join("\n"),
    );
    captured
}

// Never a panic, so the caller can still stop the child.
fn get_status_line(port: u16, path: &str) -> String {
    TcpStream::connect((LOOPBACK, port))
        .and_then(|mut stream| {
            stream.set_read_timeout(Some(PROBE_READ_TIMEOUT))?;
            write!(
                stream,
                "GET {path} HTTP/1.1\r\nHost: {LOOPBACK}\r\nConnection: close\r\n\r\n"
            )?;
            let mut response = String::new();
            stream.read_to_string(&mut response)?;
            Ok(response.lines().next().unwrap_or_default().to_owned())
        })
        .unwrap_or_else(|err| format!("GET {path} failed: {err}"))
}

fn write_min_config(dir: &Path, db_path: &Path) -> PathBuf {
    let config_path = dir.join("ciderd.toml");
    e2e::write_config(&config_path, db_path, "").expect("write config");
    config_path
}
