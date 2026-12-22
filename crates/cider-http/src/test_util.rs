//! Retry policies, rate-limit buckets and an egress guard for tests that build
//! an outbound client.

use std::net::{IpAddr, Ipv4Addr};
use std::num::NonZeroU32;
use std::time::Duration;

use tokio::time;

use crate::egress::{EgressGuard, EgressRefused};
use crate::rate_limit::{BucketConfig, PerHostBucket};
use crate::retry::RetryPolicy;

const FAST_BASE_BACKOFF_MS: u64 = 1;
const FAST_MAX_BACKOFF_MS: u64 = 2;

const ROOMY_CAPACITY: NonZeroU32 = match NonZeroU32::new(100) {
    Some(capacity) => capacity,
    None => unreachable!(),
};
const ROOMY_REFILL: Duration = Duration::from_mins(1);

const UNREFILLED_WINDOW: Duration = Duration::from_hours(1);

/// A policy of `max_attempts` attempts whose backoff starts at 1 ms and is
/// capped at 2 ms.
#[must_use]
pub const fn fast_retry(max_attempts: u32) -> RetryPolicy {
    debug_assert!(0 < max_attempts, "precondition: at least one attempt");
    RetryPolicy {
        max_attempts,
        base_backoff_ms: FAST_BASE_BACKOFF_MS,
        max_backoff_ms: FAST_MAX_BACKOFF_MS,
    }
}

/// A bucket of 100 tokens a minute per host, which no test's requests drain.
#[must_use]
pub fn roomy_bucket() -> PerHostBucket {
    PerHostBucket::new(BucketConfig {
        capacity: ROOMY_CAPACITY,
        refill_period: ROOMY_REFILL,
    })
}

/// A bucket of `capacity` tokens per host that no test sees refill.
#[must_use]
pub fn unrefilled_bucket(capacity: NonZeroU32) -> PerHostBucket {
    PerHostBucket::new(BucketConfig {
        capacity,
        refill_period: UNREFILLED_WINDOW,
    })
}

/// Takes a token for `host` when one is left now; `false` when none is.
pub async fn has_a_token_left(bucket: &PerHostBucket, host: &str) -> bool {
    time::timeout(Duration::ZERO, bucket.acquire(host))
        .await
        .is_ok()
}

/// A guard's refusal of `127.0.0.1` worded `reason`.
#[must_use]
pub fn egress_refused(reason: &str) -> EgressRefused {
    let address = IpAddr::from(Ipv4Addr::LOCALHOST);
    EgressRefused::new(address.to_string(), address, reason.to_owned())
}

/// A guard permitting every address, loopback mock servers included.
#[must_use]
pub fn open_egress() -> EgressGuard {
    EgressGuard::new(|_address| None)
}
