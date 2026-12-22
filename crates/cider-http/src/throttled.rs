//! Rate-limited, retried request execution.
//!
//! A [`Runner`] pairs a [`PerHostBucket`] with a [`RetryPolicy`]: every
//! attempt, the first and each retry, takes a token for its host before it
//! runs, so a retry is throttled exactly like a first request.

use std::future::Future;

use cider_common::base_url::BaseUrl;

use crate::egress::EgressGuard;
use crate::error::HttpError;
use crate::rate_limit::PerHostBucket;
use crate::retry::{self, RetryPolicy};

/// Runs request attempts under one rate limiter and one retry policy.
#[derive(Clone)]
pub struct Runner {
    limiter: PerHostBucket,
    policy: RetryPolicy,
}

impl Runner {
    #[must_use]
    pub const fn new(limiter: PerHostBucket, policy: RetryPolicy) -> Self {
        Self { limiter, policy }
    }

    /// Run `op` under the retry policy, taking a token for `host` before every
    /// attempt.
    ///
    /// # Errors
    /// The last attempt's [`HttpError`] once the retry policy gives up.
    pub async fn run<F, Fut, T>(&self, host: &str, mut op: F) -> Result<T, HttpError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, HttpError>>,
    {
        retry::with_backoff(self.policy, || {
            let attempt = op();
            async move {
                self.limiter.acquire(host).await;
                attempt.await
            }
        })
        .await
    }

    /// [`Self::run`] keyed by `url`'s host, once `guard` has judged `url`'s
    /// IP-literal host; a hostname is left to the guard's resolver.
    ///
    /// # Errors
    /// [`HttpError::EgressRefused`] before any attempt when `guard` refuses
    /// the literal; otherwise as [`Self::run`].
    pub async fn run_guarded<F, Fut, T>(
        &self,
        guard: &EgressGuard,
        url: &BaseUrl,
        op: F,
    ) -> Result<T, HttpError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, HttpError>>,
    {
        match guard.literal_refusal(url.as_url()) {
            Some(refused) => Err(HttpError::EgressRefused(refused)),
            None => self.run(url.host(), op).await,
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::num::NonZeroU32;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use reqwest::StatusCode;
    use tokio::time::Instant;

    use cider_common::base_url::BaseUrl;

    use super::Runner;
    use crate::egress::EgressGuard;
    use crate::error::HttpError;
    use crate::rate_limit::{BucketConfig, PerHostBucket};
    use crate::retry::RetryPolicy;

    const HOST: &str = "provider.example";
    const WINDOW: Duration = Duration::from_secs(1);

    fn runner(max_attempts: u32) -> Runner {
        Runner::new(
            PerHostBucket::new(BucketConfig {
                capacity: NonZeroU32::MIN,
                refill_period: WINDOW,
            }),
            RetryPolicy {
                max_attempts,
                base_backoff_ms: 1,
                max_backoff_ms: 1,
            },
        )
    }

    fn server_error() -> HttpError {
        HttpError::Upstream {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            body: String::new(),
            retry_after: None,
            challenged: false,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_retry_waits_for_a_second_token() {
        let attempts = Arc::new(AtomicU32::new(0));
        let start = Instant::now();
        let outcome = runner(2)
            .run(HOST, || {
                let attempts = Arc::clone(&attempts);
                async move {
                    if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                        Err(server_error())
                    } else {
                        Ok(())
                    }
                }
            })
            .await;
        assert!(outcome.is_ok(), "the retry succeeds: {outcome:?}");
        assert_eq!(
            2,
            attempts.load(Ordering::SeqCst),
            "the failed attempt was retried once"
        );
        assert!(
            WINDOW <= start.elapsed(),
            "the retry waited for the capacity-1 bucket's next window, took {:?}",
            start.elapsed(),
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_first_attempt_takes_the_one_token_without_waiting() {
        let start = Instant::now();
        let outcome: Result<u8, HttpError> = runner(1).run(HOST, || async { Ok(7) }).await;
        assert_eq!(
            7,
            outcome.expect("the attempt succeeds"),
            "the attempt's value is returned"
        );
        assert_eq!(
            Duration::ZERO,
            start.elapsed(),
            "the first attempt took its token without waiting"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_last_error_is_returned_once_the_policy_gives_up() {
        let attempts = Arc::new(AtomicU32::new(0));
        let outcome: Result<(), HttpError> = runner(3)
            .run(HOST, || {
                let attempts = Arc::clone(&attempts);
                async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    Err(server_error())
                }
            })
            .await;
        assert!(
            matches!(outcome, Err(HttpError::Upstream { status, .. }) if status == StatusCode::INTERNAL_SERVER_ERROR),
            "the last attempt's 500 is returned"
        );
        assert_eq!(
            3,
            attempts.load(Ordering::SeqCst),
            "every attempt the policy allows was made"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_literal_the_guard_refuses_is_refused_before_any_attempt() {
        let attempts = AtomicU32::new(0);
        let guard = EgressGuard::new(|ip| Some(format!("{ip} is refused")));
        let url = BaseUrl::parse("http://192.168.1.10:32400").expect("a base url");
        let outcome: Result<(), HttpError> = runner(3)
            .run_guarded(&guard, &url, || {
                attempts.fetch_add(1, Ordering::SeqCst);
                async { Ok(()) }
            })
            .await;
        assert!(
            matches!(&outcome, Err(HttpError::EgressRefused(refused)) if refused.reason() == "192.168.1.10 is refused"),
            "the guard's refusal is returned: {outcome:?}"
        );
        assert_eq!(0, attempts.load(Ordering::SeqCst), "no attempt was made");
    }
}
