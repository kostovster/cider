//! Per-host token-bucket rate limiter.
//!
//! Each host gets at most `capacity` tokens per `refill_period`. It limits calls
//! per window, not calls in flight.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use tokio::time::Instant;

// A single acquire that has waited this many full windows without a token emits one warning, so a pathological wait is visible in logs.
const OVERDUE_WARN_PERIODS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BucketConfig {
    /// Burst capacity: tokens available at the start of each window. A
    /// [`NonZeroU32`] because a zero-capacity bucket could never serve a
    /// single acquire.
    pub capacity: NonZeroU32,
    /// Wall-clock window between anchored full refills.
    pub refill_period: Duration,
}

/// Per-host token-bucket rate limiter. Cloneable; the underlying state is
/// `Arc`-shared so multiple tasks can hold their own handle.
#[derive(Clone)]
pub struct PerHostBucket {
    inner: Arc<Inner>,
}

struct Inner {
    config: BucketConfig,
    hosts: Mutex<HashMap<String, Arc<Mutex<HostBucket>>>>,
}

struct HostBucket {
    available: u32,
    last_refill: Instant,
}

impl PerHostBucket {
    /// New limiter with uniform per-host policy.
    #[must_use]
    pub fn new(config: BucketConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                hosts: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Consume one token for `host`, waiting until one is available; callers on
    /// one host are served in the order they called. Cancel-safe: a cancelled
    /// caller takes no token. A host seen for the first time starts full.
    pub async fn acquire(&self, host: &str) {
        let capacity = self.inner.config.capacity.get();
        let period = self.inner.config.refill_period;
        let overdue = period.saturating_mul(OVERDUE_WARN_PERIODS);
        let started = Instant::now();
        let bucket = self.host_bucket(host).await;
        // The caller being served keeps the host's lock while it sleeps to the
        // window, and tokio's lock passes to callers in the order they asked, so
        // one that asks again after every request queues behind those waiting.
        let turn = bucket.lock();
        tokio::pin!(turn);
        let (mut state, mut warned) =
            match tokio::time::timeout_at(started + overdue, turn.as_mut()).await {
                Ok(state) => (state, false),
                Err(_elapsed) => {
                    warn_overdue(host, started);
                    (turn.await, true)
                }
            };
        loop {
            let now = Instant::now();
            // An anchored full reset, never a drip: the window restarts at the
            // first acquire after it closed, so the rate stays at or below
            // `capacity` per period, the side a provider's terms allow.
            if state.last_refill + period <= now {
                state.available = capacity;
                state.last_refill = now;
            }
            if 0 < state.available {
                state.available -= 1;
                break;
            }
            if !warned && overdue <= started.elapsed() {
                warn_overdue(host, started);
                warned = true;
            }
            tokio::time::sleep_until(state.last_refill + period).await;
        }
    }

    async fn host_bucket(&self, host: &str) -> Arc<Mutex<HostBucket>> {
        let mut hosts = self.inner.hosts.lock().await;
        let bucket = Arc::clone(hosts.entry(host.to_owned()).or_insert_with(|| {
            Arc::new(Mutex::new(HostBucket {
                available: self.inner.config.capacity.get(),
                last_refill: Instant::now(),
            }))
        }));
        drop(hosts);
        bucket
    }
}

fn warn_overdue(host: &str, started: Instant) {
    tracing::warn!(
        host,
        waited = ?started.elapsed(),
        "rate-limit acquire has waited more than {OVERDUE_WARN_PERIODS} refill windows",
    );
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::num::NonZeroU32;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tokio::time::Instant;

    use super::{BucketConfig, PerHostBucket};

    const HOST: &str = "example.com";

    fn limiter(capacity: u32, refill_period: Duration) -> PerHostBucket {
        PerHostBucket::new(BucketConfig {
            capacity: NonZeroU32::new(capacity).expect("test capacity is nonzero"),
            refill_period,
        })
    }

    #[tokio::test(start_paused = true)]
    async fn cold_start_serves_capacity_immediately() {
        const CAPACITY: u32 = 4;
        let limiter = limiter(CAPACITY, Duration::from_mins(1));
        let start = Instant::now();
        for _ in 0..CAPACITY {
            tokio::time::timeout(Duration::from_secs(1), limiter.acquire(HOST))
                .await
                .expect("a cold acquire within capacity must not block");
        }
        assert_eq!(
            start.elapsed(),
            Duration::ZERO,
            "serving within capacity must not advance the clock",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn burst_then_next_waits_one_period() {
        const PERIOD: Duration = Duration::from_mins(1);
        let limiter = limiter(2, PERIOD);
        limiter.acquire(HOST).await;
        limiter.acquire(HOST).await;
        // A sub-period budget expires before the third acquire can complete,
        // proving it blocks; dropping that timed-out future also exercises
        // cancel-safety (a cancelled waiter holds nothing).
        let early = tokio::time::timeout(
            PERIOD.saturating_sub(Duration::from_secs(1)),
            limiter.acquire(HOST),
        )
        .await;
        assert!(
            early.is_err(),
            "third acquire must block until a full window passes"
        );
        // Once the window closes the next acquire completes promptly.
        tokio::time::timeout(Duration::from_secs(2), limiter.acquire(HOST))
            .await
            .expect("acquire completes after the refill window");
    }

    #[tokio::test(start_paused = true)]
    async fn exhausting_one_host_leaves_another_instant() {
        let limiter = limiter(1, Duration::from_mins(1));
        limiter.acquire("a.example").await;
        let start = Instant::now();
        tokio::time::timeout(Duration::from_secs(1), limiter.acquire("b.example"))
            .await
            .expect("a different host has an independent bucket");
        assert_eq!(
            start.elapsed(),
            Duration::ZERO,
            "an exhausted host must not throttle an untouched one",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn single_capacity_enforces_period_spacing() {
        // MusicBrainz shape: capacity 1, one-second window. Three sequential
        // acquires must complete exactly one window apart on the paused clock.
        const PERIOD: Duration = Duration::from_secs(1);
        let limiter = limiter(1, PERIOD);
        let start = Instant::now();
        limiter.acquire(HOST).await;
        assert_eq!(
            start.elapsed(),
            Duration::ZERO,
            "first acquire is immediate"
        );
        limiter.acquire(HOST).await;
        assert_eq!(start.elapsed(), PERIOD, "second acquire waits one window");
        limiter.acquire(HOST).await;
        assert_eq!(
            start.elapsed(),
            PERIOD * 2,
            "third acquire waits a second window"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_waiters_all_complete_across_windows() {
        const PERIOD: Duration = Duration::from_secs(1);
        const WAITERS: usize = 5;
        let limiter = limiter(1, PERIOD);
        limiter.acquire(HOST).await;
        let handles: Vec<_> = (0..WAITERS)
            .map(|_| {
                let limiter = limiter.clone();
                tokio::spawn(async move { limiter.acquire(HOST).await })
            })
            .collect();
        for handle in handles {
            tokio::time::timeout(Duration::from_mins(1), handle)
                .await
                .expect("every waiter completes within the successive windows")
                .expect("waiter task joins cleanly");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn waiters_are_served_in_the_order_they_asked() {
        // A caller waiting for the next window is served before one that asks
        // only when the window opens, so a loop asking again after each request
        // cannot keep taking the token from a caller already waiting.
        const PERIOD: Duration = Duration::from_secs(1);
        let limiter = limiter(1, PERIOD);
        limiter.acquire(HOST).await;
        let served = Arc::new(Mutex::new(Vec::new()));
        let caller = |label: &'static str, asks_after: Duration| {
            let limiter = limiter.clone();
            let served = Arc::clone(&served);
            tokio::spawn(async move {
                tokio::time::sleep(asks_after).await;
                limiter.acquire(HOST).await;
                served.lock().expect("the order lock").push(label);
            })
        };
        let at_the_window = caller("asked at the window", PERIOD);
        let waiting = caller("waiting before it", PERIOD / 10);
        at_the_window.await.expect("the caller joins cleanly");
        waiting.await.expect("the caller joins cleanly");
        assert_eq!(
            *served.lock().expect("the order lock"),
            ["waiting before it", "asked at the window"],
        );
    }

    #[test]
    fn zero_capacity_is_unconstructible() {
        // `BucketConfig.capacity` is a `NonZeroU32`, so `BucketConfig { capacity: 0, .. }`
        // does not compile — a permanently-wedged zero-token bucket is unrepresentable
        // rather than a runtime guard. This pins that guarantee at the type boundary.
        assert!(
            NonZeroU32::new(0).is_none(),
            "zero cannot inhabit NonZeroU32, so capacity 0 cannot reach a bucket",
        );
    }
}
