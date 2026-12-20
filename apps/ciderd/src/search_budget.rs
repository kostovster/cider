use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

/// Overall budget for a multi-query search-monitored request. Stays **below**
/// `cider-api`'s `REQUEST_TIMEOUT_SECS` (30s), so the request returns whatever
/// completed: partial results, never a whole-request 503.
pub const SEARCH_MONITORED_BUDGET: Duration = Duration::from_secs(25);

/// The time a search that cuts every indexer at its budget still waits for its
/// fan-outs past that budget: the window in which the indexers the budget cut
/// are reported as timed out. [`SEARCH_MONITORED_BUDGET`] plus this grace stays
/// below the router timeout.
pub const BUDGET_GRACE: Duration = Duration::from_secs(1);

/// Poll every future in `futures` concurrently within one task until they all
/// resolve or `budget` elapses, returning the results collected so far and
/// whether the deadline was hit.
///
/// Each awaited future is expected to carry
/// its own inner cap, so `budget` is the
/// backstop for the *aggregate*, not a substitute for per-call timeouts.
pub async fn gather_until_deadline<F, T>(
    futures: impl IntoIterator<Item = F>,
    budget: Duration,
) -> (Vec<T>, bool)
where
    F: Future<Output = T>,
{
    let mut pinned: Vec<Pin<Box<F>>> = futures.into_iter().map(Box::pin).collect();
    let mut done: Vec<Option<T>> = (0..pinned.len()).map(|_| None).collect();
    let mut remaining = pinned.len();
    let sleep = tokio::time::sleep(budget);
    tokio::pin!(sleep);
    let timed_out = poll_fn(|cx| {
        for (idx, future) in pinned.iter_mut().enumerate() {
            if done[idx].is_some() {
                continue;
            }
            if let Poll::Ready(value) = future.as_mut().poll(cx) {
                done[idx] = Some(value);
                remaining -= 1;
            }
        }
        if remaining == 0 {
            return Poll::Ready(false);
        }
        if sleep.as_mut().poll(cx).is_ready() {
            return Poll::Ready(true);
        }
        Poll::Pending
    })
    .await;
    (done.into_iter().flatten().collect(), timed_out)
}

#[cfg(test)]
pub mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::future::Future;
    use std::time::Duration;

    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
    use wiremock::{Request, Respond, ResponseTemplate};

    use super::{BUDGET_GRACE, SEARCH_MONITORED_BUDGET, gather_until_deadline};

    // Freeze the test clock so only `tokio::time::advance` moves it, until the returned sender drops or for ten real seconds at most; after that the paused clock auto-advances again.
    pub fn freeze_clock() -> std::sync::mpsc::Sender<()> {
        // A paused clock auto-advances to the next timer whenever the runtime
        // idles, and it idles on every SQLite round-trip and indexer request
        // (served off the runtime), which would fire a search's budget before
        // the search asked its indexers. A blocking task in flight inhibits
        // auto-advance; the ten-second cap lets a search that never asks its
        // indexer still end at its budget instead of hanging the test.
        tokio::time::pause();
        let (release, held) = std::sync::mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || {
            let _ = held.recv_timeout(Duration::from_secs(10));
        });
        release
    }

    pub struct StalledFeed(UnboundedSender<()>);

    impl Respond for StalledFeed {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            let _ = self.0.send(());
            ResponseTemplate::new(200)
                .set_body_string(r#"<?xml version="1.0"?><rss><channel></channel></rss>"#)
                .set_delay(Duration::from_mins(1))
        }
    }

    pub fn stalled_feed() -> (StalledFeed, UnboundedReceiver<()>) {
        let (asked, asks) = unbounded_channel();
        (StalledFeed(asked), asks)
    }

    pub async fn step_once_asked<F: Future>(
        search: F,
        asks: &mut UnboundedReceiver<()>,
        expected: usize,
        step: Duration,
    ) -> F::Output {
        tokio::pin!(search);
        let mut waiting = expected;
        loop {
            tokio::select! {
                answer = &mut search => return answer,
                Some(()) = asks.recv(), if 0 < waiting => {
                    waiting -= 1;
                    if waiting == 0 {
                        tokio::time::advance(step).await;
                    }
                }
            }
        }
    }

    async fn after(secs: u64, value: u8) -> u8 {
        tokio::time::sleep(Duration::from_secs(secs)).await;
        value
    }

    #[test]
    fn budget_stays_below_the_router_timeout() {
        // The router's REQUEST_TIMEOUT_SECS is 30s; the aggregate budget, and the
        // grace past it, must leave headroom for the response to serialize
        // before the layer fires.
        assert!(
            SEARCH_MONITORED_BUDGET + BUDGET_GRACE <= Duration::from_secs(28),
            "the budget plus its grace leaves headroom below the router's 30 s timeout",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn returns_all_results_when_every_future_beats_the_budget() {
        let futures = (0..5_u8).map(|i| after(1, i));
        let (mut results, timed_out) =
            gather_until_deadline(futures, Duration::from_secs(10)).await;
        assert!(!timed_out);
        results.sort_unstable();
        assert_eq!(vec![0, 1, 2, 3, 4], results);
    }

    #[tokio::test(start_paused = true)]
    async fn returns_partial_results_and_flags_a_hit_when_the_budget_elapses() {
        // Two quick futures resolve; one hangs past the budget. The gather
        // returns the two quick results and reports the deadline was hit,
        // rather than discarding everything.
        let futures = vec![after(1, 0), after(1, 1), after(60, 99)];
        let (mut results, timed_out) = gather_until_deadline(futures, Duration::from_secs(5)).await;
        assert!(timed_out);
        results.sort_unstable();
        assert_eq!(vec![0, 1], results);
    }
}
