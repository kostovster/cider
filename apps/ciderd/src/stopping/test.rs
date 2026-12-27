use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures_util::FutureExt as _;

use super::{AwaitedTasks, StopSignal};

const BOUND: Duration = Duration::from_mins(1);

#[tokio::test(start_paused = true)]
async fn the_shutdown_waits_for_every_task_that_still_runs() {
    let ended = Arc::new(AtomicUsize::new(0));
    let mut awaited = AwaitedTasks::default();
    for lasts in [BOUND / 2, BOUND / 4, BOUND / 3] {
        let ended = Arc::clone(&ended);
        awaited.spawn("a task", async move {
            tokio::time::sleep(lasts).await;
            ended.fetch_add(1, Ordering::AcqRel);
        });
    }

    awaited.finish(Instant::now() + BOUND).await;

    assert_eq!(
        3,
        ended.load(Ordering::Acquire),
        "every task ran to its end before the shutdown went on",
    );
}

#[tokio::test(start_paused = true)]
async fn the_shutdown_leaves_a_task_at_the_deadline_and_warns() {
    let capture = crate::acquire::shared::test::capture();
    let running = Arc::new(());
    let held = Arc::clone(&running);
    let mut awaited = AwaitedTasks::default();
    awaited.spawn("a task that never ends", async move {
        std::future::pending::<()>().await;
        drop(held);
    });

    awaited.finish(Instant::now() + BOUND).await;

    assert_eq!(
        (2, true),
        (
            Arc::strong_count(&running),
            capture.has_line_with(&[
                "WARN",
                "a task was still running at the shutdown deadline",
                "task=\"a task that never ends\"",
            ]),
        ),
        "the shutdown went on while the task still ran, and says so; log:\n{}",
        capture.text(),
    );
}

#[tokio::test]
async fn the_word_reaches_who_waits_for_it_and_who_asks_later() {
    let stop = StopSignal::default();
    let heard = stop.clone();
    let mut waiting = pin!(async { tokio::join!(stop.given(), heard.given()) });
    let before = (
        waiting.as_mut().now_or_never().is_some(),
        heard.is_given(),
        heard.flag().load(Ordering::Acquire),
    );

    stop.give();

    assert_eq!(
        ((false, false, false), (true, true, true, true)),
        (
            before,
            (
                waiting.now_or_never().is_some(),
                heard.given().now_or_never().is_some(),
                heard.is_given(),
                heard.flag().load(Ordering::Acquire),
            ),
        ),
        "before the word nobody hears it; after it both who waited, and who asks only then",
    );
}
