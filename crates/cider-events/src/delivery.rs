//! CloudEvent HTTP delivery with the fixed 5s / 30s / 5min retry schedule.
//!
//! The schedule is fixed (not exponential) so cider-http's exponential
//! `retry::with_backoff` does not fit; the attempt loop lives here.
//!
//! The bearer token is read only to set the header and is never logged; delivery
//! `tracing` records the subscriber name, event type, and status — never the
//! token or the payload.

use std::time::Duration;

use cider_common::redact;
use cider_common::settings_validation::EgressPolicy;
use cider_http::client::{Builder, RedirectPolicy};
use cider_http::egress::EgressGuard;
use cider_http::error::{self, HttpError};
use reqwest::Client;
use tokio::sync::Semaphore;
use tokio::time::sleep;

use crate::envelope::CloudEvent;
use crate::health::DeliveryOutcome;
use crate::subscriber::Subscriber;
use crate::url::address_block_reason;

/// The fixed inter-attempt waits: 5s, then 30s, then 5min. Four attempts in
/// all — the first plus a retry after each wait.
pub const RETRY_SCHEDULE: &[Duration] = &[
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_mins(5),
];

const HEADER_AUTHORIZATION: &str = "Authorization";
const BEARER_PREFIX: &str = "Bearer ";

async fn attempt(
    client: &Client,
    subscriber: &Subscriber,
    event: &CloudEvent,
) -> Result<(), HttpError> {
    let mut request = client.post(subscriber.url.as_str()).json(event);
    if let Some(bearer) = &subscriber.bearer {
        request = request.header(
            HEADER_AUTHORIZATION,
            format!("{BEARER_PREFIX}{}", bearer.expose()),
        );
    }
    error::send_ok(request).await.map(drop)
}

/// Deliver `event` to `subscriber` over `client`, retrying retryable failures on
/// `schedule`; each attempt holds one of `attempts`' permits, which must be open.
///
/// `schedule[i]` is the wait *before* the `(i + 1)`-th retry. Returns the
/// terminal [`DeliveryOutcome`]: [`DeliveryOutcome::Delivered`] on a 2xx,
/// [`DeliveryOutcome::Rejected`] on a non-retryable 4xx or a destination the
/// egress guard refuses, or [`DeliveryOutcome::Exhausted`] when retries run out.
pub async fn deliver(
    client: &Client,
    subscriber: &Subscriber,
    event: &CloudEvent,
    schedule: &[Duration],
    attempts: &Semaphore,
) -> DeliveryOutcome {
    debug_assert!(!attempts.is_closed(), "precondition: attempts is open");
    let mut waits = schedule.iter();
    loop {
        let Ok(permit) = attempts.acquire().await else {
            unreachable!("precondition: attempts is open");
        };
        let attempted = attempt(client, subscriber, event).await;
        drop(permit);
        match attempted {
            Ok(()) => {
                tracing::debug!(
                    subscriber = %subscriber.name,
                    event_type = %event.event_type,
                    event_id = %event.id,
                    "webhook delivered",
                );
                break DeliveryOutcome::Delivered;
            }
            Err(HttpError::EgressRefused(refused)) => {
                tracing::warn!(
                    subscriber = %subscriber.name,
                    event_type = %event.event_type,
                    error = %redact::log_excerpt(refused.reason()),
                    "webhook destination refused by cider's egress policy (non-retryable)",
                );
                break DeliveryOutcome::Rejected;
            }
            Err(err) if !err.is_retryable() => {
                tracing::warn!(
                    subscriber = %subscriber.name,
                    event_type = %event.event_type,
                    error = %redact::log_excerpt(&err.to_string()),
                    "webhook rejected by subscriber (non-retryable)",
                );
                break DeliveryOutcome::Rejected;
            }
            Err(err) => {
                if let Some(wait) = waits.next() {
                    tracing::warn!(
                        subscriber = %subscriber.name,
                        event_type = %event.event_type,
                        wait_ms = wait.as_millis(),
                        error = %redact::log_excerpt(&err.to_string()),
                        "webhook delivery failed; retrying after wait",
                    );
                    sleep(*wait).await;
                } else {
                    tracing::error!(
                        subscriber = %subscriber.name,
                        event_type = %event.event_type,
                        error = %redact::log_excerpt(&err.to_string()),
                        "webhook delivery exhausted all retries",
                    );
                    break DeliveryOutcome::Exhausted;
                }
            }
        }
    }
}

/// The HTTP client webhook delivery POSTs through.
///
/// It follows no redirects, so a 3xx from a malicious or misconfigured
/// subscriber is never followed into an SSRF probe, and it carries a
/// connect-time egress guard that judges every address a subscriber hostname
/// resolves to exactly as [`crate::SafeWebhookUrl`] judges a literal — against
/// `policy`'s live opt-in — so a name resolving to loopback or the
/// cloud-metadata address is never dialled.
///
/// # Errors
/// Returns [`reqwest::Error`] if the TLS backend fails to initialise.
pub fn delivery_client(policy: EgressPolicy) -> Result<Client, reqwest::Error> {
    Builder::new()
        .with_redirect_policy(RedirectPolicy::None)
        .with_egress_guard(EgressGuard::new(move |ip| {
            address_block_reason(ip, policy.allow_private())
        }))
        .build()
}

#[cfg(test)]
mod test;
