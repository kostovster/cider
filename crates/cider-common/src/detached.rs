//! Work that goes on when nobody waits for it any more.

use std::fmt::Display;
use std::panic;

use tracing::{Instrument as _, Span};

/// Run `work` to its end whatever happens to the caller, and return its outcome.
///
/// Dropping the returned future stops only the wait. An error nobody waits for
/// any more is logged at `warn`; a panic in `work` resumes in the caller. Only
/// the end of the process stops `work` before its own.
pub async fn run<F, T, E>(work: F) -> Result<T, E>
where
    F: Future<Output = Result<T, E>> + Send + 'static,
    T: Send + 'static,
    E: Display + Send + 'static,
{
    // Only a panic in `work` fails the join: the handle is never aborted, and
    // once the runtime shuts down it cancels the task but no longer polls this
    // caller, so a cancelled join never reaches `into_panic`.
    tokio::spawn(async move { work.await.map_err(Unheard::new) }.in_current_span())
        .await
        .unwrap_or_else(|joined| panic::resume_unwind(joined.into_panic()))
        .map_err(Unheard::hear)
}

// tokio drops what a task returns once nobody holds its handle, so an error
// dropped in here is one its caller never took.
struct Unheard<E>
where
    E: Display,
{
    err: Option<E>,
    span: Span,
}

impl<E> Unheard<E>
where
    E: Display,
{
    fn new(err: E) -> Self {
        Self {
            err: Some(err),
            span: Span::current(),
        }
    }

    fn hear(mut self) -> E {
        let Some(err) = self.err.take() else {
            unreachable!("invariant: an error is heard once")
        };
        err
    }
}

impl<E> Drop for Unheard<E>
where
    E: Display,
{
    fn drop(&mut self) {
        if let Some(err) = self.err.take() {
            self.span.in_scope(|| {
                tracing::warn!(
                    error = %err,
                    "work a request started failed after the request was dropped; its failure is not recorded",
                );
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::oneshot;

    use super::run;

    // The router's time limit drops a request wherever it is; what it started
    // must still reach its end.
    #[tokio::test]
    async fn detached_work_runs_to_its_end_after_its_caller_is_dropped() {
        let (proceed, proceed_rx) = oneshot::channel::<()>();
        let (finished, finished_rx) = oneshot::channel::<()>();
        let caller = run(async move {
            proceed_rx.await.expect("the test lets the work proceed");
            finished.send(()).expect("the test awaits the work's end");
            Ok::<(), String>(())
        });

        let cut = tokio::time::timeout(Duration::ZERO, caller).await;

        assert!(cut.is_err(), "the caller is dropped while the work waits");
        proceed
            .send(())
            .expect("the work outlives its dropped caller");
        finished_rx
            .await
            .expect("the work runs to its end after its caller was dropped");
    }

    #[tokio::test]
    async fn detached_work_hands_its_outcome_to_its_caller() {
        for outcome in [Ok(7), Err("no movie exists".to_owned())] {
            let handed = run({
                let outcome = outcome.clone();
                async move { outcome }
            })
            .await;

            assert_eq!(outcome, handed, "the caller gets what the work returned");
        }
    }

    fn panicking_work() -> Result<(), String> {
        panic!("MARK_detached_work_panicked")
    }

    #[tokio::test]
    async fn a_panic_in_detached_work_resumes_in_its_caller() {
        let caller = tokio::spawn(run(async { panicking_work() }));

        let joined = caller
            .await
            .expect_err("the work's panic reaches its caller");

        assert_eq!(
            Some(&"MARK_detached_work_panicked"),
            joined.into_panic().downcast_ref::<&str>(),
            "the caller panics with the work's own payload",
        );
    }
}
