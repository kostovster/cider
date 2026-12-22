//! A clock a test moves by itself.

use std::future::Future;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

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

/// Drive `work` on a [frozen](freeze_clock) clock and move it once by `step`,
/// as soon as `asks` counted `expected` of its requests.
pub async fn step_once_asked<F: Future>(
    work: F,
    asks: &mut UnboundedReceiver<()>,
    expected: usize,
    step: Duration,
) -> F::Output {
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
