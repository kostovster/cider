//! Hand-rolled retry with exponential backoff.
//!
//! Wraps an async closure that yields `Result<T, HttpError>` and
//! retries on retryable errors per [`HttpError::is_retryable`], up to
//! `RetryPolicy::max_attempts` times, except a `429`, which it returns at
//! once with its `Retry-After` for the caller to wait out. The backoff curve
//! is exponential with a configurable base and ceiling.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::time::sleep;

use crate::error::HttpError;

/// Default per-call retry policy: 3 attempts, 200 ms base, 5 s cap.
pub const DEFAULT_POLICY: RetryPolicy = RetryPolicy {
    max_attempts: 3,
    base_backoff_ms: 200,
    max_backoff_ms: 5_000,
};

// Maximum left-shift on `u64::MAX` before behaviour is undefined; the backoff calculation saturates the shift count at this value.
const MAX_BACKOFF_SHIFT: u32 = u64::BITS - 1;

// 0.25 = ±25 % spread, which breaks tight synchronisation without noticeably increasing tail latency.
const JITTER_FRACTION_NUMERATOR: u64 = 25;
const JITTER_FRACTION_DENOMINATOR: u64 = 100;

// The `+ 1` applied alongside makes the upper bound inclusive.
const JITTER_HALF_WINDOW_FACTOR: u64 = 2;

// Uses wall-clock nanoseconds since the Unix epoch as a cheap entropy source — sufficient for de-synchronising concurrent retry waves across one process.
fn apply_jitter(base: Duration) -> Duration {
    let base_ms = u64::try_from(base.as_millis()).unwrap_or(u64::MAX);
    let spread = base_ms * JITTER_FRACTION_NUMERATOR / JITTER_FRACTION_DENOMINATOR;
    if spread == 0 {
        return base;
    }
    let entropy_nanos: u64 = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| {
        u64::try_from(d.as_nanos() & u128::from(u64::MAX)).unwrap_or(0)
    });
    let window = spread
        .saturating_mul(JITTER_HALF_WINDOW_FACTOR)
        .saturating_add(1);
    let offset = entropy_nanos % window;
    let signed_offset = i64::try_from(offset).unwrap_or(0) - i64::try_from(spread).unwrap_or(0);
    let final_ms = i64::try_from(base_ms).unwrap_or(i64::MAX) + signed_offset;
    let clamped = u64::try_from(final_ms.max(0)).unwrap_or(0);
    Duration::from_millis(clamped)
}

/// Retry-loop tuning parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Total attempts (including the first). `1` = no retry.
    pub max_attempts: u32,
    /// First backoff in milliseconds. Doubles on each subsequent attempt.
    pub base_backoff_ms: u64,
    /// Backoff ceiling in milliseconds. The doubled value is clamped here.
    pub max_backoff_ms: u64,
}

impl RetryPolicy {
    /// Structural invariant: base backoff cannot exceed the ceiling, and
    /// at least one attempt must be permitted (zero attempts would be a
    /// no-op call that never executes `op`).
    #[must_use]
    pub const fn invariant_held(&self) -> bool {
        self.base_backoff_ms <= self.max_backoff_ms && self.max_attempts >= 1
    }

    /// Backoff for the `attempt`-th retry (0-indexed: 0 = after first
    /// failure, 1 = after second, …).
    #[must_use]
    pub const fn backoff(self, attempt: u32) -> Duration {
        let shift = if attempt > MAX_BACKOFF_SHIFT {
            MAX_BACKOFF_SHIFT
        } else {
            attempt
        };
        let doubled = self.base_backoff_ms.saturating_mul(1_u64 << shift);
        let clamped = if doubled > self.max_backoff_ms {
            self.max_backoff_ms
        } else {
            doubled
        };
        Duration::from_millis(clamped)
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        DEFAULT_POLICY
    }
}

/// Invoke `op` repeatedly with exponential backoff until it succeeds
/// or the policy's attempt budget is exhausted; a `429` is never retried.
///
/// `op` must be a closure returning a fresh future each call —
/// retrying necessarily re-runs the request from scratch (request
/// bodies cannot be reused once consumed by reqwest).
///
/// # Errors
/// Returns the final [`HttpError`] from the last attempt when retries
/// exhaust without success.
pub async fn with_backoff<F, Fut, T>(policy: RetryPolicy, mut op: F) -> Result<T, HttpError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, HttpError>>,
{
    debug_assert!(policy.invariant_held());
    let mut attempt: u32 = 0;
    let outcome: Result<T, HttpError> = loop {
        match op().await {
            Ok(value) => break Ok(value),
            Err(err) => {
                attempt += 1;
                // Asking again at once only keeps a rate limit alive.
                if attempt >= policy.max_attempts || !err.is_retryable() || err.is_rate_limit() {
                    break Err(err);
                }
                let base = policy.backoff(attempt - 1);
                let wait = apply_jitter(base);
                tracing::debug!(
                    attempt,
                    wait_ms = wait.as_millis(),
                    error = %err,
                    "retrying http request after backoff"
                );
                sleep(wait).await;
            }
        }
    };
    outcome
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use super::{RetryPolicy, with_backoff};
    use crate::error::HttpError;
    use crate::test_util;
    use reqwest::StatusCode;

    #[test]
    fn backoff_doubles_then_caps() {
        let policy = RetryPolicy {
            max_attempts: 10,
            base_backoff_ms: 100,
            max_backoff_ms: 500,
        };
        assert_eq!(Duration::from_millis(100), policy.backoff(0));
        assert_eq!(Duration::from_millis(200), policy.backoff(1));
        assert_eq!(Duration::from_millis(400), policy.backoff(2));
        // 800 → clamped to 500
        assert_eq!(Duration::from_millis(500), policy.backoff(3));
        assert_eq!(Duration::from_millis(500), policy.backoff(4));
    }

    #[test]
    fn invariant_held_accepts_well_formed_policies() {
        assert!(super::DEFAULT_POLICY.invariant_held());
        assert!(test_util::fast_retry(1).invariant_held());
        assert!(test_util::fast_retry(10).invariant_held());
    }

    #[test]
    fn invariant_held_rejects_zero_attempts_or_inverted_window() {
        let zero_attempts = RetryPolicy {
            max_attempts: 0,
            base_backoff_ms: 1,
            max_backoff_ms: 2,
        };
        let inverted = RetryPolicy {
            max_attempts: 3,
            base_backoff_ms: 10,
            max_backoff_ms: 1,
        };
        assert!(!zero_attempts.invariant_held());
        assert!(!inverted.invariant_held());
    }

    #[test]
    fn backoff_saturates_on_large_attempt_index() {
        let policy = RetryPolicy {
            max_attempts: 100,
            base_backoff_ms: 1,
            max_backoff_ms: 10,
        };
        assert_eq!(Duration::from_millis(10), policy.backoff(70));
    }

    #[tokio::test]
    async fn returns_first_success_without_retry() {
        let calls = Arc::new(AtomicU32::new(0));
        let calls_clone = Arc::clone(&calls);
        let result: Result<u32, HttpError> = with_backoff(test_util::fast_retry(3), move || {
            let c = Arc::clone(&calls_clone);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Ok(7)
            }
        })
        .await;
        assert!(matches!(result, Ok(7)));
        assert_eq!(1, calls.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn retries_on_retryable_failures_up_to_budget() {
        let calls = Arc::new(AtomicU32::new(0));
        let calls_clone = Arc::clone(&calls);
        let result: Result<u32, HttpError> = with_backoff(test_util::fast_retry(3), move || {
            let c = Arc::clone(&calls_clone);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Err(HttpError::Upstream {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    body: String::new(),
                    retry_after: None,
                    challenged: false,
                })
            }
        })
        .await;
        assert!(matches!(result, Err(HttpError::Upstream { .. })));
        assert_eq!(3, calls.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_rate_limit_is_returned_without_a_retry() {
        let calls = Arc::new(AtomicU32::new(0));
        let calls_clone = Arc::clone(&calls);
        let result: Result<u32, HttpError> = with_backoff(test_util::fast_retry(3), move || {
            let c = Arc::clone(&calls_clone);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Err(HttpError::Upstream {
                    status: StatusCode::TOO_MANY_REQUESTS,
                    body: String::new(),
                    retry_after: Some(Duration::from_secs(30)),
                    challenged: false,
                })
            }
        })
        .await;
        assert_eq!(
            Some(Duration::from_secs(30)),
            result.expect_err("a 429 fails").retry_after(),
        );
        assert_eq!(1, calls.load(Ordering::SeqCst), "a 429 is asked once");
    }

    #[tokio::test]
    async fn does_not_retry_non_retryable_failures() {
        let calls = Arc::new(AtomicU32::new(0));
        let calls_clone = Arc::clone(&calls);
        let result: Result<u32, HttpError> = with_backoff(test_util::fast_retry(5), move || {
            let c = Arc::clone(&calls_clone);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Err(HttpError::Upstream {
                    status: StatusCode::BAD_REQUEST,
                    body: String::new(),
                    retry_after: None,
                    challenged: false,
                })
            }
        })
        .await;
        assert!(matches!(result, Err(HttpError::Upstream { .. })));
        assert_eq!(1, calls.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn success_after_transient_failure() {
        let calls = Arc::new(AtomicU32::new(0));
        let calls_clone = Arc::clone(&calls);
        let result: Result<u32, HttpError> = with_backoff(test_util::fast_retry(5), move || {
            let c = Arc::clone(&calls_clone);
            async move {
                let n = c.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    Err(HttpError::Connect("dns".into()))
                } else {
                    Ok(42)
                }
            }
        })
        .await;
        assert!(matches!(result, Ok(42)));
        assert_eq!(3, calls.load(Ordering::SeqCst));
    }
}
