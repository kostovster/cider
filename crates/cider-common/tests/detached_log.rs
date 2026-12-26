// A detached work's error nobody waits for reaches the production log, with the request it came from.
// The single-threaded runtime runs the work's task only while a test awaits, so each step lands in the order written.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::time::Duration;

use cider_common::detached;
use cider_common::log_capture::LogCapture;
use tokio::sync::oneshot;
use tracing::Instrument as _;

const UNHEARD: &str = "its failure is not recorded";

#[tokio::test(flavor = "current_thread")]
async fn work_that_fails_after_its_caller_is_dropped_logs_its_error_with_its_request() {
    const MARKER: &str = "MARK_detached_failed_after_its_caller";
    let capture = LogCapture::ciderd();
    let (proceed, proceed_rx) = oneshot::channel::<()>();
    let (failing, failing_rx) = oneshot::channel::<()>();
    let caller = detached::run(async move {
        proceed_rx.await.expect("the test lets the work proceed");
        failing
            .send(())
            .expect("the test awaits the work's failure");
        Err::<(), _>(MARKER)
    })
    .instrument(tracing::warn_span!("request", route = "/MARK_route"));

    let cut = tokio::time::timeout(Duration::ZERO, caller).await;
    assert!(cut.is_err(), "the caller is dropped while the work waits");
    proceed
        .send(())
        .expect("the work outlives its dropped caller");
    failing_rx.await.expect("the work fails");

    assert!(
        capture.has_line_with(&["WARN", "/MARK_route", UNHEARD, MARKER]),
        "the failure nobody waits for is logged at warn with its error; log:\n{}",
        capture.text(),
    );
}

// The work can fail after the time limit fired but before the dropped caller
// took the error: dropping the caller then logs it.
#[tokio::test(flavor = "current_thread")]
async fn a_failure_its_dropped_caller_never_took_is_logged() {
    const MARKER: &str = "MARK_detached_failure_never_taken";
    let capture = LogCapture::ciderd();
    let (proceed, proceed_rx) = oneshot::channel::<()>();
    let (failing, failing_rx) = oneshot::channel::<()>();
    let mut caller = Box::pin(detached::run(async move {
        proceed_rx.await.expect("the test lets the work proceed");
        failing
            .send(())
            .expect("the test awaits the work's failure");
        Err::<(), _>(MARKER)
    }));

    let cut = tokio::time::timeout(Duration::ZERO, &mut caller).await;
    assert!(cut.is_err(), "the caller waits while the work waits");
    proceed.send(()).expect("the work is still running");
    failing_rx.await.expect("the work fails");
    assert!(
        !capture.has_line_with(&[MARKER]),
        "a failure its caller may still take is not logged",
    );
    drop(caller);

    assert!(
        capture.has_line_with(&["WARN", UNHEARD, MARKER]),
        "the failure the dropped caller never took is logged at warn with its error; log:\n{}",
        capture.text(),
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_failure_its_caller_took_is_not_logged() {
    const MARKER: &str = "MARK_detached_failure_taken";
    let capture = LogCapture::ciderd();

    let taken = detached::run(async { Err::<(), _>(MARKER) }).await;

    assert_eq!(Err(MARKER), taken);
    assert!(
        !capture.has_line_with(&[MARKER]),
        "the caller has the failure, so the log does not",
    );
}
