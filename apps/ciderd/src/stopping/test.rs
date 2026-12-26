use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::AwaitedTasks;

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
