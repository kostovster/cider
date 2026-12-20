//! In-memory per-IP login rate limiter.
//!
//! Throttles password-login attempts per source IP to blunt online guessing.
//! State is process-local and volatile — it resets on restart, which is
//! accepted for a single-operator self-hosted daemon. The tracked-IP
//! map is bounded and self-evicting so a flood of spoofed/rotating source IPs
//! cannot grow it without limit.

use std::collections::HashMap;
use std::net::IpAddr;

use parking_lot::Mutex;

// A bucket idle for longer than this is stale and may be evicted/reset.
const DEFAULT_WINDOW_SECS: i64 = 15 * 60;
const DEFAULT_FREE_ATTEMPTS: u32 = 5;
// Each subsequent failure doubles it (60, 120, 240, …).
const DEFAULT_BASE_BACKOFF_SECS: i64 = 60;
// Past this, insertion of a new IP is refused after an eviction sweep, bounding memory against IP-rotation floods.
const DEFAULT_MAX_TRACKED_IPS: usize = 100_000;
// Largest shift applied when doubling the backoff, so the `i64` lockout cannot overflow regardless of how many failures accrue.
const MAX_BACKOFF_SHIFT: u32 = 32;

/// Seconds the caller must wait before the next attempt is permitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryAfter {
    /// Seconds until the IP is allowed to attempt again.
    pub seconds: i64,
}

/// Tuning for [`LoginRateLimiter`]. All fields default to the module constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginRateLimitConfig {
    /// Sliding failure window, seconds.
    pub window_secs: i64,
    /// Failures allowed before backoff engages.
    pub free_attempts: u32,
    /// First backoff step, seconds; doubles per subsequent failure.
    pub base_backoff_secs: i64,
    /// Hard cap on tracked IPs.
    pub max_tracked_ips: usize,
}

impl Default for LoginRateLimitConfig {
    fn default() -> Self {
        Self {
            window_secs: DEFAULT_WINDOW_SECS,
            free_attempts: DEFAULT_FREE_ATTEMPTS,
            base_backoff_secs: DEFAULT_BASE_BACKOFF_SECS,
            max_tracked_ips: DEFAULT_MAX_TRACKED_IPS,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    failures: u32,
    last_failure_at: i64,
}

/// Per-IP login throttle. Clock is injected (`now` in Unix seconds) so the
/// limiter is deterministic and testable without a real clock.
#[derive(Debug)]
pub struct LoginRateLimiter {
    config: LoginRateLimitConfig,
    buckets: Mutex<HashMap<IpAddr, Bucket>>,
}

impl LoginRateLimiter {
    #[must_use]
    pub fn new(config: LoginRateLimitConfig) -> Self {
        Self {
            config,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Whether `ip` may attempt a login at `now`. `Err(RetryAfter)` while the IP
    /// is in backoff; `Ok(())` otherwise (including when a stale window has
    /// elapsed since the last failure).
    ///
    /// # Errors
    /// Returns [`RetryAfter`] carrying the seconds remaining until the IP's
    /// backoff lockout elapses.
    pub fn check(&self, ip: IpAddr, now: i64) -> Result<(), RetryAfter> {
        let guard = self.buckets.lock();
        match guard.get(&ip) {
            Some(bucket) if !self.window_elapsed(bucket, now) => self
                .lockout_remaining(bucket, now)
                .map_or(Ok(()), |seconds| Err(RetryAfter { seconds })),
            _ => Ok(()),
        }
    }

    /// Record a failed attempt for `ip` at `now`, advancing its backoff. Resets
    /// the failure count first if the previous window has fully elapsed. Evicts
    /// stale buckets and refuses growth past the cap when inserting a new IP.
    pub fn record_failure(&self, ip: IpAddr, now: i64) {
        let mut guard = self.buckets.lock();
        if let Some(bucket) = guard.get_mut(&ip) {
            bucket.failures = if self.window_elapsed(bucket, now) {
                1
            } else {
                bucket.failures.saturating_add(1)
            };
            bucket.last_failure_at = now;
        } else {
            self.insert_new_bucket(&mut guard, ip, now);
        }
    }

    // Only while the map is below its cap — bounding growth under an IP flood.
    fn insert_new_bucket(&self, buckets: &mut HashMap<IpAddr, Bucket>, ip: IpAddr, now: i64) {
        self.evict_stale(buckets, now);
        if buckets.len() < self.config.max_tracked_ips {
            buckets.insert(
                ip,
                Bucket {
                    failures: 1,
                    last_failure_at: now,
                },
            );
        }
    }

    /// Clear `ip`'s failure state after a successful login.
    pub fn record_success(&self, ip: IpAddr) {
        self.buckets.lock().remove(&ip);
    }

    fn window_elapsed(&self, bucket: &Bucket, now: i64) -> bool {
        now.saturating_sub(bucket.last_failure_at) >= self.config.window_secs
    }

    fn lockout_remaining(&self, bucket: &Bucket, now: i64) -> Option<i64> {
        let over = bucket.failures.checked_sub(self.config.free_attempts)?;
        if over == 0 {
            return None;
        }
        let shift = (over - 1).min(MAX_BACKOFF_SHIFT);
        let lockout = self.config.base_backoff_secs.saturating_mul(1_i64 << shift);
        let unlock_at = bucket.last_failure_at.saturating_add(lockout);
        let remaining = unlock_at.saturating_sub(now);
        (remaining > 0).then_some(remaining)
    }

    fn evict_stale(&self, buckets: &mut HashMap<IpAddr, Bucket>, now: i64) {
        buckets.retain(|_ip, bucket| !self.window_elapsed(bucket, now));
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{LoginRateLimitConfig, LoginRateLimiter, RetryAfter};
    use std::net::{IpAddr, Ipv4Addr};

    fn ip(last_octet: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, last_octet))
    }

    fn limiter() -> LoginRateLimiter {
        LoginRateLimiter::new(LoginRateLimitConfig::default())
    }

    #[test]
    fn fresh_ip_is_allowed() {
        let rl = limiter();
        assert_eq!(Ok(()), rl.check(ip(1), 0));
    }

    #[test]
    fn within_free_allowance_stays_allowed() {
        let rl = limiter();
        for t in 0..5 {
            rl.record_failure(ip(1), t);
        }
        assert_eq!(
            Ok(()),
            rl.check(ip(1), 5),
            "5 failures is the free allowance"
        );
    }

    #[test]
    fn sixth_failure_engages_base_backoff() {
        let rl = limiter();
        for _ in 0..6 {
            rl.record_failure(ip(1), 0);
        }
        assert_eq!(
            Err(RetryAfter { seconds: 60 }),
            rl.check(ip(1), 0),
            "the failure past the free allowance locks out for the base backoff",
        );
    }

    #[test]
    fn backoff_doubles_per_failure() {
        let rl = limiter();
        for _ in 0..6 {
            rl.record_failure(ip(1), 0);
        }
        assert_eq!(Err(RetryAfter { seconds: 60 }), rl.check(ip(1), 0));
        rl.record_failure(ip(1), 0);
        assert_eq!(Err(RetryAfter { seconds: 120 }), rl.check(ip(1), 0));
        rl.record_failure(ip(1), 0);
        assert_eq!(Err(RetryAfter { seconds: 240 }), rl.check(ip(1), 0));
    }

    #[test]
    fn remaining_decreases_as_clock_advances() {
        let rl = limiter();
        for _ in 0..6 {
            rl.record_failure(ip(1), 0);
        }
        assert_eq!(Err(RetryAfter { seconds: 40 }), rl.check(ip(1), 20));
        assert_eq!(Ok(()), rl.check(ip(1), 60), "lockout elapsed");
    }

    #[test]
    fn success_resets_backoff() {
        let rl = limiter();
        for _ in 0..6 {
            rl.record_failure(ip(1), 0);
        }
        assert!(rl.check(ip(1), 0).is_err());
        rl.record_success(ip(1));
        assert_eq!(Ok(()), rl.check(ip(1), 0), "success clears the bucket");
    }

    #[test]
    fn window_elapsed_resets_failure_count() {
        let rl = limiter();
        for _ in 0..6 {
            rl.record_failure(ip(1), 0);
        }
        // A failure after the 15-minute window restarts the count at 1.
        rl.record_failure(ip(1), 15 * 60);
        assert_eq!(
            Ok(()),
            rl.check(ip(1), 15 * 60),
            "post-window failure is back in the free zone"
        );
    }

    #[test]
    fn distinct_ips_are_tracked_independently() {
        let rl = limiter();
        for _ in 0..6 {
            rl.record_failure(ip(1), 0);
        }
        assert!(rl.check(ip(1), 0).is_err());
        assert_eq!(Ok(()), rl.check(ip(2), 0), "a different IP is unaffected");
    }

    #[test]
    fn map_stays_bounded_under_ip_flood() {
        const CAP: usize = 64;
        let rl = LoginRateLimiter::new(LoginRateLimitConfig {
            max_tracked_ips: CAP,
            ..LoginRateLimitConfig::default()
        });
        // Insert far more distinct IPs than the cap, all at the same instant so
        // none are evictable as stale.
        let flood = u32::try_from(CAP).expect("cap fits u32") * 10;
        for i in 0..flood {
            let octets = i.to_be_bytes();
            let addr = IpAddr::V4(Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]));
            rl.record_failure(addr, 0);
        }
        assert!(
            rl.buckets.lock().len() <= CAP,
            "tracked-IP map must never exceed the cap",
        );
    }

    #[test]
    fn stale_buckets_are_evicted_to_make_room() {
        const CAP: usize = 4;
        let rl = LoginRateLimiter::new(LoginRateLimitConfig {
            max_tracked_ips: CAP,
            ..LoginRateLimitConfig::default()
        });
        for i in 0..CAP {
            let octet = u8::try_from(i).expect("cap fits u8");
            rl.record_failure(ip(octet), 0);
        }
        assert_eq!(CAP, rl.buckets.lock().len());
        // Far in the future every existing bucket is stale; a new IP evicts them.
        rl.record_failure(ip(200), 100 * 60);
        let (len, has_fresh) = {
            let guard = rl.buckets.lock();
            (guard.len(), guard.contains_key(&ip(200)))
        };
        assert!(len <= CAP);
        assert!(has_fresh, "fresh insert survives the sweep");
    }
}
