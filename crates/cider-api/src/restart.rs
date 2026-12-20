//! The in-place restart a settings save asks the server for.

use std::sync::Arc;

use tokio::sync::watch;

/// A restart of cider. Clones share one request: once any clone asks, every
/// waiter wakes, and asking again changes nothing.
#[derive(Debug, Clone)]
pub struct RestartTrigger {
    asked: Arc<watch::Sender<bool>>,
}

impl RestartTrigger {
    /// A trigger nobody has asked yet.
    #[must_use]
    pub fn new() -> Self {
        Self {
            asked: Arc::new(watch::Sender::new(false)),
        }
    }

    /// Ask for the restart.
    pub fn request(&self) {
        self.asked.send_replace(true);
    }

    /// Resolves once a restart was asked for, at once if it already was.
    pub async fn requested(&self) {
        let mut asked = self.asked.subscribe();
        let open = asked.wait_for(|asked| *asked).await.is_ok();
        debug_assert!(
            open,
            "invariant: self holds the sender, so the channel stays open"
        );
    }
}

impl Default for RestartTrigger {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used)]

    use std::time::Duration;

    use super::RestartTrigger;

    #[tokio::test]
    async fn a_waiter_wakes_once_a_clone_asks_for_the_restart() {
        let trigger = RestartTrigger::new();
        let waiter = tokio::spawn({
            let trigger = trigger.clone();
            async move { trigger.requested().await }
        });

        trigger.clone().request();

        tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("the waiter wakes once the restart is asked for")
            .expect("the waiter task completes");
    }

    #[tokio::test]
    async fn a_restart_asked_before_the_wait_resolves_it_at_once() {
        let trigger = RestartTrigger::new();
        trigger.request();
        trigger.request();

        tokio::time::timeout(Duration::from_secs(5), trigger.requested())
            .await
            .expect("an earlier request resolves the wait");
    }

    #[tokio::test(start_paused = true)]
    async fn nobody_asking_leaves_the_wait_pending() {
        let trigger = RestartTrigger::new();

        assert!(
            tokio::time::timeout(Duration::from_mins(1), trigger.requested())
                .await
                .is_err(),
            "with no request the wait never resolves",
        );
    }
}
