//! Per-subscriber delivery health tracking.
//!
//! The handle is `Clone` and cheap to share across the bus and its workers; the
//! interior `Mutex` is held only for the synchronous snapshot/update and never
//! across an `.await`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use jiff::Timestamp;

/// How many recent outcomes [`SubscriberHealth`] retains.
pub const RECENT_CAPACITY: usize = 20;

/// The terminal outcome of one delivery attempt sequence to a subscriber.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryOutcome {
    /// Delivered with a 2xx response (possibly after retries).
    Delivered,
    /// Gave up after exhausting retries on retryable failures.
    Exhausted,
    /// Rejected by a non-retryable 4xx (the subscriber refused the event).
    Rejected,
}

/// One recorded delivery outcome with the instant it was recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutcomeRecord {
    /// What happened.
    pub outcome: DeliveryOutcome,
    /// When it was recorded.
    pub at: Timestamp,
}

#[derive(Debug, Default)]
struct Inner {
    last_success: Option<Timestamp>,
    last_failure: Option<Timestamp>,
    recent: VecDeque<OutcomeRecord>,
}

/// A cheap-to-clone handle to one subscriber's delivery-health state.
#[derive(Debug, Clone, Default)]
pub struct SubscriberHealth {
    inner: Arc<Mutex<Inner>>,
}

/// An immutable snapshot of a subscriber's health at one instant.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HealthSnapshot {
    /// Instant of the most recent successful delivery, if any.
    pub last_success: Option<Timestamp>,
    /// Instant of the most recent failed delivery, if any.
    pub last_failure: Option<Timestamp>,
    /// The most recent outcomes, oldest first, capped at [`RECENT_CAPACITY`].
    pub recent: Vec<OutcomeRecord>,
}

impl SubscriberHealth {
    /// A fresh health handle with no recorded outcomes.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a terminal delivery `outcome` at `at`.
    ///
    /// A poisoned mutex (a worker panicked mid-update) is recovered into rather
    /// than propagated — health tracking must never take the bus down, and the
    /// crate forbids `unwrap`/`expect` on the lock.
    pub fn record(&self, outcome: DeliveryOutcome, at: Timestamp) {
        let mut inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        match outcome {
            DeliveryOutcome::Delivered => inner.last_success = Some(at),
            DeliveryOutcome::Exhausted | DeliveryOutcome::Rejected => inner.last_failure = Some(at),
        }
        if inner.recent.len() == RECENT_CAPACITY {
            inner.recent.pop_front();
        }
        inner.recent.push_back(OutcomeRecord { outcome, at });
    }

    #[must_use]
    pub fn snapshot(&self) -> HealthSnapshot {
        let inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        HealthSnapshot {
            last_success: inner.last_success,
            last_failure: inner.last_failure,
            recent: inner.recent.iter().copied().collect(),
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use jiff::{SignedDuration, Timestamp};

    use super::{DeliveryOutcome, RECENT_CAPACITY, SubscriberHealth};

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_second(1_700_000_000 + secs).expect("time")
    }

    #[test]
    fn fresh_health_is_empty() {
        let snap = SubscriberHealth::new().snapshot();
        assert_eq!(None, snap.last_success);
        assert_eq!(None, snap.last_failure);
        assert!(snap.recent.is_empty());
    }

    #[test]
    fn success_sets_last_success_only() {
        let h = SubscriberHealth::new();
        h.record(DeliveryOutcome::Delivered, at(1));
        let snap = h.snapshot();
        assert_eq!(Some(at(1)), snap.last_success);
        assert_eq!(None, snap.last_failure);
        assert_eq!(1, snap.recent.len());
        assert_eq!(DeliveryOutcome::Delivered, snap.recent[0].outcome);
    }

    #[test]
    fn failure_outcomes_set_last_failure() {
        let h = SubscriberHealth::new();
        h.record(DeliveryOutcome::Exhausted, at(2));
        h.record(DeliveryOutcome::Rejected, at(3));
        let snap = h.snapshot();
        assert_eq!(None, snap.last_success);
        assert_eq!(Some(at(3)), snap.last_failure);
    }

    #[test]
    fn last_success_and_failure_track_independently() {
        let h = SubscriberHealth::new();
        h.record(DeliveryOutcome::Delivered, at(1));
        h.record(DeliveryOutcome::Exhausted, at(2));
        h.record(DeliveryOutcome::Delivered, at(3));
        let snap = h.snapshot();
        assert_eq!(Some(at(3)), snap.last_success);
        assert_eq!(Some(at(2)), snap.last_failure);
    }

    #[test]
    fn recent_ring_caps_at_capacity_keeping_newest() {
        let h = SubscriberHealth::new();
        let total = i64::try_from(RECENT_CAPACITY).expect("fits i64") + 5;
        for i in 0..total {
            h.record(DeliveryOutcome::Delivered, at(i));
        }
        let snap = h.snapshot();
        assert_eq!(RECENT_CAPACITY, snap.recent.len());
        let oldest_kept = at(total - i64::try_from(RECENT_CAPACITY).expect("fits i64"));
        assert_eq!(oldest_kept, snap.recent[0].at);
        assert_eq!(at(total - 1), snap.recent[RECENT_CAPACITY - 1].at);
    }

    #[test]
    fn recent_preserves_insertion_order() {
        let h = SubscriberHealth::new();
        let base = at(0);
        h.record(DeliveryOutcome::Delivered, base);
        h.record(
            DeliveryOutcome::Exhausted,
            base + SignedDuration::from_secs(1),
        );
        let snap = h.snapshot();
        assert_eq!(DeliveryOutcome::Delivered, snap.recent[0].outcome);
        assert_eq!(DeliveryOutcome::Exhausted, snap.recent[1].outcome);
    }
}
