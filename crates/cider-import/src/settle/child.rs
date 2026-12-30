//! Runs a program as a bounded child process, the `ciderd` binary asked about a
//! file among them.

use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{self, Pid, Resource, Rlimit};
use tokio::io::AsyncReadExt as _;
use tokio::process::{Child, Command};

const TIMEOUT: Duration = Duration::from_secs(30);
// What a panic ends a process with: this code where it unwinds, SIGABRT where it
// aborts, as the release build does. A child that reports an error itself ends
// with another code.
const PANICKED: i32 = 101;
const SIGABRT: i32 = 6;
const SIGSEGV: i32 = 11;
const CRASHES: [i32; 2] = [SIGABRT, SIGSEGV];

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
        let mut command = Command::new(&self.binary);
        command
            .arg(subcommand)
            .args(options)
            .arg("--")
            .arg(file)
            .stdin(Stdio::null());
        let bounds = Bounds {
            time: TIMEOUT,
            answer: limit,
            memory: None,
        };
        run(command, bounds).await
    }
}

// What a child may take before it is given up: its time, the bytes it writes
// and the address space it maps.
#[derive(Debug, Clone, Copy)]
pub struct Bounds {
    pub time: Duration,
    pub answer: u64,
    pub memory: Option<u64>,
}

// What `command` writes, run within `bounds` to an end with success.
pub async fn run(mut command: Command, bounds: Bounds) -> Result<Vec<u8>, Failure> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(Failure::Spawn)?;
    if let Some(most) = bounds.memory {
        bound_memory(&child, most).map_err(Failure::Bound)?;
    }
    // A child given up is dropped, which kills it and leaves its end to the
    // runtime: one stuck in a read of a silent disk ends no sooner than that.
    tokio::time::timeout(bounds.time, output_of(&mut child, bounds.answer))
        .await
        .unwrap_or(Err(Failure::TimedOut(bounds.time)))
}

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error("the child process did not start: {0}")]
    Spawn(#[source] io::Error),
    #[error("the child process's memory could not be bounded: {0}")]
    Bound(#[source] io::Error),
    #[error("the child process's output did not read: {0}")]
    Read(#[source] io::Error),
    #[error("the child process's end did not read: {0}")]
    Wait(#[source] io::Error),
    #[error("the child process ran past {0:?} and was stopped")]
    TimedOut(Duration),
    #[error("the child process wrote more than its answer can take")]
    Oversize,
    #[error("the child process ended with {0}")]
    Exited(ExitStatus),
    #[error("the child process wrote another form than its answer's")]
    Malformed,
}

impl Failure {
    // Whether the file broke its reader: the child crashed on it or answered
    // nonsense. Any other failure is of this machine and says nothing of the file.
    pub fn is_of_the_file(&self) -> bool {
        match self {
            Self::Oversize | Self::Malformed => true,
            Self::Exited(status) => {
                status.code() == Some(PANICKED)
                    || status
                        .signal()
                        .is_some_and(|signal| CRASHES.contains(&signal))
            }
            Self::Spawn(_) | Self::Bound(_) | Self::Read(_) | Self::Wait(_) | Self::TimedOut(_) => {
                false
            }
        }
    }
}

fn bound_memory(child: &Child, most: u64) -> io::Result<()> {
    let limit = Rlimit {
        current: Some(most),
        maximum: Some(most),
    };
    child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw)
        .map_or(Ok(()), |id| {
            match process::prlimit(Some(id), Resource::As, limit) {
                // One that has already ended needs no bound.
                Err(Errno::SRCH) => Ok(()),
                bounded => bounded.map(|_before| ()).map_err(io::Error::from),
            }
        })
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

#[cfg(test)]
mod test {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use tokio::process::Command;

    use super::{Bounds, Failure};

    const UNREAPABLE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/unreapable-child.py"
    );

    const LIMIT: Duration = Duration::from_secs(30);

    #[tokio::test]
    async fn a_child_that_cannot_be_reaped_is_killed_and_given_up_at_its_timeout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("film.mkv");
        let beside = |end: &str| PathBuf::from(format!("{}.{end}", file.display()));
        let mut command = Command::new(UNREAPABLE);
        command.arg(&file);
        let bounds = Bounds {
            time: LIMIT,
            answer: 20,
            memory: None,
        };
        tokio::time::pause();
        let hangs = beside("hangs");
        // The clock stands still while a blocking task runs.
        let stuck = tokio::task::spawn_blocking(move || {
            until(|| hangs.exists());
            std::fs::read_to_string(hangs).expect("the child's process id")
        });
        let step = async {
            let pid = stuck.await.expect("the wait for the child");
            tokio::time::advance(LIMIT + Duration::from_secs(1)).await;
            pid
        };

        let (answered, pid) = tokio::join!(super::run(command, bounds), step);

        let process = PathBuf::from(format!("/proc/{pid}/stat"));
        until(|| state(&process).is_none_or(|state| state == 'Z'));
        let left = state(&process);
        std::fs::write(beside("let-go"), b"").expect("let the child go");
        tokio::time::resume();
        for _wait in 0..1_000 {
            if process.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        assert!(
            matches!(answered, Err(Failure::TimedOut(LIMIT))),
            "{answered:?}",
        );
        assert_eq!(
            (Some('Z'), false),
            (left, process.exists()),
            "killed and still unreaped when the answer came, reaped once it could be",
        );
    }

    #[tokio::test]
    async fn a_child_meets_its_memory_bound() {
        const WAITS_FOR_ITS_BOUND: &str = r#"until [ "$(ulimit -v)" = 1048576 ]; do :; done"#;
        let mut command = Command::new("sh");
        command.args(["-c", WAITS_FOR_ITS_BOUND]);
        let bounds = Bounds {
            time: LIMIT,
            answer: 0,
            memory: Some(1 << 30),
        };

        let answered = super::run(command, bounds).await;

        assert!(
            answered.is_ok(),
            "the child reads its bound, in KiB, as its own limit: {answered:?}",
        );
    }

    fn until(done: impl Fn() -> bool) {
        let started = Instant::now();
        while !done() && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    // The process's one-letter state, after its parenthesised name.
    fn state(process: &Path) -> Option<char> {
        let stat = std::fs::read_to_string(process).ok()?;
        stat.rsplit_once(") ")?.1.chars().next()
    }
}
