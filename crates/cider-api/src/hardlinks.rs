//! Whether imports from each download client into each root folder hard-link,
//! as last checked.

use std::sync::{Arc, Mutex, PoisonError};

use jiff::Timestamp;
use tokio::sync::Notify;

/// Whether imports from one download client into one root folder hard-link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardlinkVerdict {
    /// A real hard link from the client's downloads folder succeeded.
    Linked,
    /// The link was refused across devices: imports into the root copy.
    Copies,
    /// The pair could not be tested, and why.
    Untested {
        /// What kept the pair from being tested.
        reason: String,
    },
}

/// One (download client, root folder) hard-link check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardlinkCheck {
    /// The download client's name.
    pub client: String,
    /// The root folder's row id.
    pub root_folder_id: i64,
    /// The root folder's path.
    pub root: String,
    /// The client's downloads folder as cider reads it, or `None` when the
    /// client could not say.
    pub downloads: Option<String>,
    /// Whether imports from the client into the root hard-link.
    pub verdict: HardlinkVerdict,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HardlinkRound {
    pub checked_at: Option<i64>,
    pub checks: Vec<HardlinkCheck>,
}

/// The last round of hard-link checks, and the wish for another. Clones share
/// both.
#[derive(Debug, Clone, Default)]
pub struct Hardlinks {
    round: Arc<Mutex<HardlinkRound>>,
    wanted: Arc<Notify>,
}

impl Hardlinks {
    /// Record a round of hard-link checks, run now, replacing what was there.
    pub fn record(&self, checks: Vec<HardlinkCheck>) {
        let round = HardlinkRound {
            checked_at: Some(Timestamp::now().as_second()),
            checks,
        };
        *self.round.lock().unwrap_or_else(PoisonError::into_inner) = round;
    }

    /// The hard-link checks as last recorded; empty until the first check.
    #[must_use]
    pub fn checks(&self) -> Vec<HardlinkCheck> {
        self.round().checks
    }

    pub(crate) fn round(&self) -> HardlinkRound {
        self.round
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Ask for the hard-link checks to run again: a download client or root
    /// folder changed. Requests made before the checker waits again collapse
    /// into one.
    pub fn request_check(&self) {
        self.wanted.notify_one();
    }

    /// Wait until the hard-link checks are asked to run again.
    pub async fn check_requested(&self) {
        self.wanted.notified().await;
    }
}

#[cfg(test)]
mod test {
    use std::time::Duration;

    use jiff::Timestamp;

    use super::Hardlinks;

    #[test]
    fn a_hardlink_round_records_when_it_ran() {
        let hardlinks = Hardlinks::default();
        let before = hardlinks.round().checked_at;
        let start = Timestamp::now().as_second();

        hardlinks.record(Vec::new());

        let at = hardlinks.round().checked_at.expect("the round's time");
        assert_eq!(None, before, "no round has run yet");
        assert!(
            (start..=Timestamp::now().as_second()).contains(&at),
            "{at} is when the round was recorded"
        );
    }

    #[tokio::test]
    async fn a_check_request_made_before_the_wait_still_wakes_it() {
        let hardlinks = Hardlinks::default();
        hardlinks.request_check();
        hardlinks.request_check();

        let woke = tokio::time::timeout(Duration::from_secs(5), hardlinks.check_requested())
            .await
            .is_ok();
        let woke_again =
            tokio::time::timeout(Duration::from_millis(50), hardlinks.check_requested())
                .await
                .is_ok();

        assert_eq!(
            (true, false),
            (woke, woke_again),
            "requests made while nothing waits wake the next wait once",
        );
    }
}
