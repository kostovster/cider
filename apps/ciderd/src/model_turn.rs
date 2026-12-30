//! Whose turn it is at the models: a Test of the settings goes before the work
//! on the subtitles.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::{Notify, RwLock};

/// The turns at the models, which the pieces of a title take side by side and a
/// Test takes alone. Clones share them.
#[derive(Clone, Default)]
pub struct ModelTurn(Arc<Turn>);

#[derive(Default)]
struct Turn {
    // Fair: a Test that waits for it goes before every piece that comes later.
    models: RwLock<()>,
    waiting_tests: AtomicUsize,
    test_came: Notify,
}

impl ModelTurn {
    /// Cut the pieces under way, then run `work` with no piece beside it.
    pub async fn for_a_test<F>(&self, work: F) -> F::Output
    where
        F: Future,
    {
        let waiting = WaitingTest::announce(&self.0);
        let _alone = self.0.models.write().await;
        // Gone before the turn is, or the next piece would take this Test for one that still waits.
        drop(waiting);
        work.await
    }

    /// Run `work` beside other pieces; `None` when a Test cut it.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the loop that makes subtitles takes it")
    )]
    pub async fn for_a_piece<F>(&self, work: F) -> Option<F::Output>
    where
        F: Future,
    {
        let _beside = self.0.models.read().await;
        tokio::select! {
            // An answer that is there is kept, whoever waits.
            biased;
            done = work => Some(done),
            () = self.0.a_test_waits() => None,
        }
    }
}

impl Turn {
    async fn a_test_waits(&self) {
        // Made before the count is read, so a Test that comes in between still wakes it.
        let came = self.test_came.notified();
        if self.waiting_tests.load(Ordering::Acquire) == 0 {
            came.await;
        }
    }
}

// A Test given up while it waits is counted no longer.
struct WaitingTest<'turn>(&'turn Turn);

impl<'turn> WaitingTest<'turn> {
    fn announce(turn: &'turn Turn) -> Self {
        turn.waiting_tests.fetch_add(1, Ordering::AcqRel);
        turn.test_came.notify_waiters();
        Self(turn)
    }
}

impl Drop for WaitingTest<'_> {
    fn drop(&mut self) {
        self.0.waiting_tests.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod test;
