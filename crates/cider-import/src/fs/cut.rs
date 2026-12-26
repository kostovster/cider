//! Ending work between two of its file steps, as a killed process ends it.

use std::cell::RefCell;
use std::future::Future;
use std::sync::Arc;

use tokio::sync::Notify;

struct Cut {
    steps_left: usize,
    reached: Arc<Notify>,
}

thread_local! {
    static CUT: RefCell<Option<Cut>> = const { RefCell::new(None) };
}

/// Run `work` for `steps` file steps and drop it before the next one, so
/// nothing of it runs any further; `None` when it was cut off so. Its runtime
/// must poll it on the calling thread alone.
pub async fn after<W>(steps: usize, work: W) -> Option<W::Output>
where
    W: Future,
{
    let reached = Arc::new(Notify::new());
    CUT.set(Some(Cut {
        steps_left: steps,
        reached: Arc::clone(&reached),
    }));
    let ended = tokio::select! {
        biased;
        output = work => Some(output),
        () = reached.notified() => None,
    };
    CUT.set(None);
    ended
}

/// How many file steps `work` takes, run to its end.
pub async fn steps_of<W>(work: W) -> usize
where
    W: Future,
{
    CUT.set(Some(Cut {
        steps_left: usize::MAX,
        reached: Arc::default(),
    }));
    work.await;
    CUT.take()
        .map_or(0, |cut| usize::MAX.strict_sub(cut.steps_left))
}

/// The start of one file step; it never returns once the cut is reached.
pub async fn step() {
    let cut = CUT.with_borrow_mut(|cut| {
        cut.as_mut().is_some_and(|cut| {
            let left = cut.steps_left.checked_sub(1);
            cut.steps_left = left.unwrap_or_default();
            if left.is_none() {
                cut.reached.notify_one();
            }
            left.is_none()
        })
    });
    if cut {
        std::future::pending::<()>().await;
    }
}
