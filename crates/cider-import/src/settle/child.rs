//! Asks the `ciderd` binary about a file in a bounded child process.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::AsyncReadExt as _;
use tokio::process::{Child, Command};

const TIMEOUT: Duration = Duration::from_secs(30);

/// The `ciderd` binary, whose hidden subcommands each read one file in a child
/// process.
#[derive(Debug, Clone)]
pub struct Program {
    binary: PathBuf,
}

impl Program {
    pub const fn new(binary: PathBuf) -> Self {
        Self { binary }
    }

    // What `subcommand` writes for `file`: at most `limit` bytes, written by a
    // child that ended with success within `TIMEOUT`.
    pub(crate) async fn ask(
        &self,
        subcommand: &str,
        options: &[String],
        file: &Path,
        limit: u64,
    ) -> Result<Vec<u8>, Failure> {
        let mut child = Command::new(&self.binary)
            .arg(subcommand)
            .args(options)
            .arg("--")
            .arg(file)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(Failure::Spawn)?;
        let answered = tokio::time::timeout(TIMEOUT, output_of(&mut child, limit))
            .await
            .unwrap_or(Err(Failure::TimedOut));
        if answered.is_err() {
            child.kill().await.unwrap_or_else(
                |err| tracing::debug!(error = %err, "the child process was already gone"),
            );
        }
        answered
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error("the child process did not start")]
    Spawn(#[source] io::Error),
    #[error("the child process's output did not read")]
    Read(#[source] io::Error),
    #[error("the child process's end did not read")]
    Wait(#[source] io::Error),
    #[error("the child process ran past {TIMEOUT:?} and was stopped")]
    TimedOut,
    #[error("the child process wrote more than its answer can take")]
    Oversize,
    #[error("the child process ended with {0}")]
    Exited(ExitStatus),
    #[error("the child process wrote another form than its answer's")]
    Malformed,
}

async fn output_of(child: &mut Child, limit: u64) -> Result<Vec<u8>, Failure> {
    let mut output = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        // One byte past the limit tells an answer that fills it from a longer one.
        stdout
            .take(limit + 1)
            .read_to_end(&mut output)
            .await
            .map_err(Failure::Read)?;
    }
    if u64::try_from(output.len()).is_ok_and(|written| written <= limit) {
        let status = child.wait().await.map_err(Failure::Wait)?;
        status
            .success()
            .then_some(output)
            .ok_or(Failure::Exited(status))
    } else {
        Err(Failure::Oversize)
    }
}
