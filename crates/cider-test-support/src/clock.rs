//! A clock a test moves by itself.

use std::future::Future;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedReceiver;

/// Freeze the test's clock so only `tokio::time::advance` moves it.
///
/// It stays so until the returned sender drops, or for ten real seconds at
/// most; then it is a paused clock, which jumps to the next timer by itself.
///
/// # Panics
/// When the clock is frozen already or the runtime is not a current-thread one.
#[must_use]
pub fn freeze_clock() -> Sender<()> {
    // A paused clock jumps to the next timer whenever the runtime idles, and it
    // idles on every SQLite round-trip and request (served off the runtime),
    // which would fire a limit before the code under test asked anything. A
    // blocking task in flight inhibits that; the ten-second cap lets code that
    // never asks still meet its limit instead of hanging the test.
    tokio::time::pause();
    let (release, held) = mpsc::channel::<()>();
    tokio::task::spawn_blocking(move || {
        let _ = held.recv_timeout(Duration::from_secs(10));
    });
    release
}

/// Drive `work` on a frozen clock and move it once by `step`, as soon as
/// [`LENGTH_CHILD`](crate::media_files::LENGTH_CHILD) hangs on one of `files`;
/// it runs by itself from then on.
///
/// # Panics
/// When the clock is frozen already or the runtime is not a current-thread one.
// allow-reason: a test's own waiting task can only fail by a panic, which this passes on.
#[allow(clippy::expect_used)]
pub async fn past_a_hang<F>(work: F, files: &[PathBuf], step: Duration) -> F::Output
where
    F: Future,
{
    let hangs: Vec<PathBuf> = files
        .iter()
        .map(|file| PathBuf::from(format!("{}.hangs", file.display())))
        .collect();
    tokio::time::pause();
    // The clock stands still while a blocking task runs; the wait is bounded for
    // files nobody asks.
    let hung = tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        while !hangs.iter().any(|hangs| hangs.exists())
            && started.elapsed() < Duration::from_secs(10)
        {
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let move_once = async {
        hung.await.expect("the wait for the child");
        tokio::time::advance(step).await;
        tokio::time::resume();
    };
    tokio::join!(work, move_once).0
}

/// Drive `work` on a frozen clock and move it once by `step`, as soon as `asks`
/// counted `expected` of its requests.
pub async fn step_once_asked<F>(
    work: F,
    asks: &mut UnboundedReceiver<()>,
    expected: usize,
    step: Duration,
) -> F::Output
where
    F: Future,
{
    tokio::pin!(work);
    let mut waiting = expected;
    loop {
        tokio::select! {
            answer = &mut work => return answer,
            Some(()) = asks.recv(), if 0 < waiting => {
                waiting -= 1;
                if waiting == 0 {
                    tokio::time::advance(step).await;
                }
            }
        }
    }
}
