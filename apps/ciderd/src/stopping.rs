//! The word that cider stops, and the tasks a shutdown waits for.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// The word that cider stops, given once and never taken back; every clone
/// hears it.
#[derive(Clone, Default)]
pub struct StopSignal(Arc<StopWord>);

#[derive(Default)]
struct StopWord {
    given: AtomicBool,
    told: Notify,
}

impl StopSignal {
    pub fn give(&self) {
        self.0.given.store(true, Ordering::Release);
        self.0.told.notify_waiters();
    }

    pub fn is_given(&self) -> bool {
        self.0.given.load(Ordering::Acquire)
    }

    /// Reads true once the word is given.
    pub fn flag(&self) -> &AtomicBool {
        &self.0.given
    }

    /// Ends once the word is given, at once when it already is.
    pub async fn given(&self) {
        // Made before the flag is read, so a word given in between still wakes it.
        let told = self.0.told.notified();
        if !self.is_given() {
            told.await;
        }
    }
}

/// The tasks a shutdown waits for, which share one [`StopSignal`].
#[must_use = "a shutdown that does not finish them may cut one between a record and its rename"]
#[derive(Default)]
pub struct AwaitedTasks {
    stop: StopSignal,
    running: Vec<AwaitedTask>,
}

impl AwaitedTasks {
    pub fn stop_signal(&self) -> StopSignal {
        self.stop.clone()
    }

    /// Start `task`, which the log names `label`.
    pub fn spawn<F>(&mut self, label: &'static str, task: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.running.push(AwaitedTask {
            label,
            handle: tokio::spawn(task),
        });
    }

    /// Wait for each task to end, in the order they were started, until
    /// `deadline`; one still running then is left behind.
    pub async fn finish(self, deadline: Instant) {
        for task in self.running {
            task.finish(deadline).await;
        }
    }
}

struct AwaitedTask {
    label: &'static str,
    handle: JoinHandle<()>,
}

impl AwaitedTask {
    async fn finish(self, deadline: Instant) {
        let Self { label, handle } = self;
        if !handle.is_finished() {
            tracing::info!(task = label, "the shutdown waits for a task to finish");
        }
        match tokio::time::timeout_at(deadline.into(), handle).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::error!(task = label, error = %err, "a task the shutdown waited for failed");
            }
            Err(_elapsed) => {
                tracing::warn!(
                    task = label,
                    "a task was still running at the shutdown deadline"
                );
            }
        }
    }
}

#[cfg(test)]
mod test;
