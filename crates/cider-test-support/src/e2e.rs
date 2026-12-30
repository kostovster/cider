//! End-to-end test harness — spawns `ciderd` as a subprocess against a
//! SQLite database in a temporary directory and waits for it to come up.
//!
//! Use from an integration test like:
//!
//! ```ignore
//! use cider_test_support::e2e::Harness;
//!
//! #[tokio::test]
//! async fn health_returns_ok() {
//!     let h = Harness::spawn(env!("CARGO_BIN_EXE_ciderd")).await.expect("spawn");
//!     let resp = reqwest::get(h.url("/health")).await.expect("get");
//!     assert!(resp.status().is_success());
//!     // Harness Drop kills the binary and removes the tempdir.
//! }
//! ```
//!
//! For a test that must seed the database before the binary opens it (e.g. an
//! api-key the binary authenticates against, or webhook subscribers the bus is
//! built from at startup), drive a [`Harness::builder`]: the builder allocates
//! the tempdir up front so the test can open the DB at [`HarnessBuilder::db_path`]
//! and stage files under [`HarnessBuilder::dir`], then [`HarnessBuilder::spawn`]
//! boots the binary against that same tempdir.

use std::io::{self, Read as _};
use std::iter;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tokio::process::{Child, Command};
use tokio::time::sleep;

const READY_POLL_INTERVAL_MS: u64 = 50;
const READY_TIMEOUT_MS: u64 = 10_000;
const HEALTH_PATH: &str = "/health";
const READY_PATH: &str = "/ready";
const CONFIG_FILENAME: &str = "ciderd.toml";
const DB_FILENAME: &str = "cider.db";
const LOOPBACK_IP: Ipv4Addr = Ipv4Addr::LOCALHOST;
const TEST_RUST_LOG: &str = "warn,ciderd=info,cider_api=info,cider_storage=info";
// `st` column value of a LISTEN row in `/proc/<pid>/net/tcp`.
const TCP_LISTEN_STATE: &str = "0A";
const TCP_ESTABLISHED_STATE: &str = "01";

/// Builder for a [`Harness`] that exposes its tempdir before the binary boots,
/// so a test can seed the SQLite database (and stage filesystem fixtures) the
/// binary will then open.
pub struct HarnessBuilder {
    binary_path: PathBuf,
    tempdir: TempDir,
    db_path: PathBuf,
    extra_toml: String,
    programs: Option<PathBuf>,
}

impl HarnessBuilder {
    fn new(binary_path: PathBuf) -> io::Result<Self> {
        let tempdir = TempDir::new()?;
        let db_path = tempdir.path().join(DB_FILENAME);
        Ok(Self {
            binary_path,
            tempdir,
            db_path,
            extra_toml: String::new(),
            programs: None,
        })
    }

    /// The tempdir backing the harness. Stage download/library fixtures here so
    /// the binary (same user, same filesystem) can hardlink across them.
    #[must_use]
    pub fn dir(&self) -> &Path {
        self.tempdir.path()
    }

    /// The SQLite file the binary will open. Seed it before [`Self::spawn`].
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Append `extra` to the generated config. The base config already pins
    /// `[storage].path`; pass full TOML blocks (the `[metadata.*]` base URLs,
    /// …) here.
    #[must_use]
    pub fn config(mut self, extra: &str) -> Self {
        if !self.extra_toml.is_empty() {
            self.extra_toml.push('\n');
        }
        self.extra_toml.push_str(extra);
        self
    }

    /// Let the binary look for the programs it runs in `folder` before the
    /// folders of the test's own `PATH`.
    #[must_use]
    pub fn programs_in(mut self, folder: PathBuf) -> Self {
        self.programs = Some(folder);
        self
    }

    /// Spawn the binary against the seeded tempdir and poll `/health`.
    ///
    /// # Errors
    /// Returns any `io::Error` from config write / binary spawn / readiness
    /// polling.
    pub async fn spawn(self) -> io::Result<Harness> {
        let config_path = self.tempdir.path().join(CONFIG_FILENAME);
        write_config(&config_path, &self.db_path, &self.extra_toml)?;
        let mut cmd = Command::new(&self.binary_path);
        cmd.arg("--host")
            .arg(LOOPBACK_IP.to_string())
            .arg("--port")
            .arg("0")
            .arg("--config")
            .arg(&config_path)
            .env("RUST_LOG", TEST_RUST_LOG)
            // Drop child stdio entirely. Capturing pipes without draining them
            // risks a buffer-fill deadlock if ciderd produces > 64 KiB of log
            // output during the test.
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Ensure the OS reaps the child if the test panics between spawn and
            // shutdown.
            .kill_on_drop(true);

        if let Some(folder) = self.programs {
            let inherited = std::env::var_os("PATH").unwrap_or_default();
            let folders = iter::once(folder).chain(std::env::split_paths(&inherited));
            cmd.env(
                "PATH",
                std::env::join_paths(folders).map_err(io::Error::other)?,
            );
        }

        let mut child = spawn_after_exec(&mut cmd)?;
        let deadline = Instant::now() + Duration::from_millis(READY_TIMEOUT_MS);
        let port = wait_for_listener(&mut child, deadline).await?;
        let harness = Harness {
            child: Some(child),
            addr: loopback(port),
            _tempdir: self.tempdir,
        };
        harness.wait_until_ready(deadline).await?;
        Ok(harness)
    }
}

/// Live `ciderd` subprocess plus the tempdir holding its DB + config.
///
/// Dropping the harness sends SIGKILL to the binary and removes the
/// tempdir. Use [`Harness::shutdown`] for a graceful stop on test
/// success.
pub struct Harness {
    child: Option<Child>,
    addr: SocketAddr,
    // Held to keep the tempdir alive for the harness lifetime; the destructor side effect IS the point.
    _tempdir: TempDir,
}

impl Harness {
    /// Spawn `binary_path` against a freshly-allocated tempdir. Polls
    /// `/health` until 200 or the timeout fires.
    ///
    /// # Errors
    /// Returns any `io::Error` from tempdir / binary spawn / readiness
    /// polling.
    pub async fn spawn(binary_path: impl AsRef<Path>) -> io::Result<Self> {
        Self::builder(binary_path)?.spawn().await
    }

    /// Start a [`HarnessBuilder`] whose tempdir + DB path are available before
    /// the binary boots, for tests that seed the database first.
    ///
    /// # Errors
    /// Returns any `io::Error` from tempdir allocation.
    pub fn builder(binary_path: impl AsRef<Path>) -> io::Result<HarnessBuilder> {
        HarnessBuilder::new(binary_path.as_ref().to_path_buf())
    }

    /// The address the binary serves on now (`127.0.0.1:<port>`).
    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Base URL (`http://127.0.0.1:<port>`).
    #[must_use]
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Build `<base_url><path>`.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    /// Send SIGKILL and wait for exit. Idempotent.
    ///
    /// # Errors
    /// Returns the underlying `io::Error` if the child cannot be
    /// signalled or waited on.
    pub async fn shutdown(&mut self) -> io::Result<()> {
        if let Some(mut child) = self.child.take() {
            child.kill().await?;
            let _ = child.wait().await;
        }
        Ok(())
    }

    /// The `boot_id` the binary's `/ready` answers now.
    ///
    /// # Errors
    /// When `/ready` does not answer `200` with a boot id.
    pub async fn boot_id(&self) -> io::Result<String> {
        ready_boot_id(&self.url(READY_PATH))
            .await
            .ok_or_else(|| io::Error::other("/ready answered no boot id"))
    }

    /// Wait until the binary has restarted itself in place, its `/ready`
    /// answering a boot id other than `before`, and serve from the port it
    /// listens on now.
    ///
    /// # Errors
    /// When the binary does not answer as restarted within the boot timeout.
    pub async fn await_restart(&mut self, before: &str) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_millis(READY_TIMEOUT_MS);
        let pid = self.child.as_ref().and_then(Child::id);
        loop {
            if let Some(port) = pid.and_then(listening_port) {
                let addr = loopback(port);
                if ready_boot_id(&format!("http://{addr}{READY_PATH}"))
                    .await
                    .is_some_and(|now| now != before)
                {
                    self.addr = addr;
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other(format!(
                    "ciderd did not answer as restarted within {READY_TIMEOUT_MS}ms",
                )));
            }
            sleep(Duration::from_millis(READY_POLL_INTERVAL_MS)).await;
        }
    }

    async fn wait_until_ready(&self, deadline: Instant) -> io::Result<()> {
        let client = reqwest::Client::new();
        let url = self.url(HEALTH_PATH);
        loop {
            if Instant::now() >= deadline {
                return Err(io::Error::other(format!(
                    "ciderd did not become ready at {url} within {READY_TIMEOUT_MS}ms",
                )));
            }
            if let Ok(resp) = client.get(&url).send().await
                && resp.status().is_success()
            {
                return Ok(());
            }
            sleep(Duration::from_millis(READY_POLL_INTERVAL_MS)).await;
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Best-effort kill; if the runtime is already gone the
            // process exits with the parent.
            let _ = child.start_kill();
        }
    }
}

async fn ready_boot_id(url: &str) -> Option<String> {
    let response = reqwest::get(url).await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: serde_json::Value = response.json().await.ok()?;
    body.get("boot_id")?.as_str().map(str::to_owned)
}

const fn loopback(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(LOOPBACK_IP), port)
}

/// Write the config `ciderd` boots from: `[storage]` at `db_path`, then
/// `extra_toml`.
///
/// # Errors
/// Returns the `io::Error` of the file write.
pub fn write_config(config_path: &Path, db_path: &Path, extra_toml: &str) -> io::Result<()> {
    let cfg = format!(
        "[storage]\npath = \"{}\"\n{extra_toml}",
        toml_escape(db_path)
    );
    std::fs::write(config_path, cfg)
}

/// `path` as the body of a TOML basic string.
#[must_use]
pub fn toml_escape(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

// Spawn `cmd` and return once the child has finished exec, so it no longer holds any of this process's close-on-exec descriptors (a test's mock-server listeners included) that `listening_port` would report as the child's.
fn spawn_after_exec(cmd: &mut Command) -> io::Result<Child> {
    // `spawn` can return mid-exec. Exec closes the child's copy of this
    // close-on-exec write end along with every other inherited descriptor, and
    // the kernel defers releasing each until the child returns to user space, so
    // end-of-file on the read end means all of them are gone, whatever their fd
    // order. The wait blocks this thread for no longer than that exec, like
    // `spawn` itself.
    let (mut exec_done, write_end) = io::pipe()?;
    let spawned = cmd.spawn();
    drop(write_end);
    let child = spawned?;
    exec_done.read_to_end(&mut Vec::new())?;
    Ok(child)
}

// The binary is spawned with `--port 0` and binds an ephemeral port itself, so no port is picked, released, and left for another process to take before the binary binds it.
async fn wait_for_listener(child: &mut Child, deadline: Instant) -> io::Result<u16> {
    let pid = child
        .id()
        .ok_or_else(|| io::Error::other("ciderd exited before it could be polled"))?;
    loop {
        if let Some(port) = listening_port(pid) {
            return Ok(port);
        }
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "ciderd exited ({status}) before it listened"
            )));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other(format!(
                "ciderd did not listen within {READY_TIMEOUT_MS}ms"
            )));
        }
        sleep(Duration::from_millis(READY_POLL_INTERVAL_MS)).await;
    }
}

/// The IPv4 TCP port process `pid` is listening on, if any.
///
/// Linux-only; returns `None` on any read failure, so a caller polls it until
/// the process has bound.
/// A child still inside exec reports this process's close-on-exec listeners as
/// its own, so read a just-spawned child only once its exec has finished.
#[must_use]
pub fn listening_port(pid: u32) -> Option<u16> {
    owned_tcp_rows(pid)?
        .into_iter()
        .find_map(|row| (row.state == TCP_LISTEN_STATE).then_some(row.local_port))
}

/// Whether process `pid` holds the accepted end of a connection from local
/// port `client_port` and has read every byte sent on it. Linux-only; `false`
/// on any read failure.
#[must_use]
pub fn has_read_all_sent_from(pid: u32, client_port: u16) -> bool {
    owned_tcp_rows(pid).is_some_and(|rows| {
        rows.iter().any(|row| {
            row.state == TCP_ESTABLISHED_STATE
                && row.remote_port == client_port
                && row.unread_bytes == 0
        })
    })
}

struct TcpRow {
    local_port: u16,
    remote_port: u16,
    state: String,
    unread_bytes: u64,
}

// The rows of `/proc/<pid>/net/tcp` whose socket inode is one of the process's
// own fds, so a connection still waiting in the listener's backlog is absent.
fn owned_tcp_rows(pid: u32) -> Option<Vec<TcpRow>> {
    let socket_inodes: Vec<String> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .ok()?
        .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
        .filter_map(|target| {
            target
                .to_str()?
                .strip_prefix("socket:[")?
                .strip_suffix(']')
                .map(str::to_owned)
        })
        .collect();
    let table = std::fs::read_to_string(format!("/proc/{pid}/net/tcp")).ok()?;
    Some(
        table
            .lines()
            .skip(1)
            .filter_map(|row| {
                let columns: Vec<&str> = row.split_whitespace().collect();
                let inode = columns.get(9)?;
                if !socket_inodes.iter().any(|owned| owned == inode) {
                    return None;
                }
                let port =
                    |address: &str| u16::from_str_radix(address.rsplit_once(':')?.1, 16).ok();
                Some(TcpRow {
                    local_port: port(columns.get(1)?)?,
                    remote_port: port(columns.get(2)?)?,
                    state: (*columns.get(3)?).to_owned(),
                    unread_bytes: u64::from_str_radix(columns.get(4)?.rsplit_once(':')?.1, 16)
                        .ok()?,
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod test {
    use std::io;
    use std::net::TcpListener;
    use std::os::fd::OwnedFd;
    use std::process::Stdio;

    use tokio::process::{Child, Command};

    use super::{LOOPBACK_IP, listening_port, spawn_after_exec};

    fn idle_child(stdin: Stdio) -> Child {
        spawn_after_exec(
            Command::new("sleep")
                .arg("30")
                .stdin(stdin)
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )
        .expect("spawn sleep")
    }

    async fn stop(mut child: Child) {
        child.kill().await.expect("kill");
    }

    #[tokio::test]
    async fn listening_port_reads_the_port_of_a_listener_the_process_holds() {
        let listener = TcpListener::bind((LOOPBACK_IP, 0)).expect("bind");
        let port = listener.local_addr().expect("local addr").port();
        let child = idle_child(Stdio::from(OwnedFd::from(listener)));

        let found = listening_port(child.id().expect("child pid"));
        stop(child).await;

        assert_eq!(Some(port), found);
    }

    #[tokio::test]
    async fn listening_port_ignores_a_listener_another_process_holds() {
        let _foreign = TcpListener::bind((LOOPBACK_IP, 0)).expect("bind");
        let child = idle_child(Stdio::null());

        let found = listening_port(child.id().expect("child pid"));
        stop(child).await;

        assert_eq!(None, found);
    }

    #[tokio::test]
    async fn spawn_after_exec_returns_the_error_of_a_command_that_cannot_start() {
        let err = spawn_after_exec(&mut Command::new("/nonexistent/cider-no-such-binary"))
            .expect_err("a missing binary cannot start");

        assert_eq!(io::ErrorKind::NotFound, err.kind());
    }
}
