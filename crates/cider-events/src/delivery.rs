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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::time::Duration;

    use cider_common::settings_validation::EgressPolicy;
    use jiff::Timestamp;
    use tokio::sync::Semaphore;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{RETRY_SCHEDULE, deliver, delivery_client};
    use crate::envelope::CloudEvent;
    use crate::event::{Event, FilePayload, MediaImported};
    use crate::health::DeliveryOutcome;
    use crate::subscriber::{BearerToken, Subscriber};
    use crate::url::SafeWebhookUrl;
    use cider_core::{QualityTier, TmdbId};
    use url::Url;

    const HOOK_PATH: &str = "/cider-events";

    // Via the test-only trusted constructor (`parse` correctly rejects loopback).
    fn test_url(raw: &str) -> SafeWebhookUrl {
        SafeWebhookUrl::from_url_trusted(Url::parse(raw).expect("valid test url"))
    }

    // A capture server on its own listener. `MockServer::start` draws from a
    // process-global pool that recycles a listener to the next test the moment
    // this one drops it, so a delivery still in flight at teardown is recorded
    // against whichever capture now holds that port — breaking its exact
    // attempt count.
    async fn capture_server() -> MockServer {
        MockServer::builder().start().await
    }

    fn fast_schedule() -> Vec<Duration> {
        vec![Duration::from_millis(1), Duration::from_millis(1)]
    }

    fn event() -> CloudEvent {
        let domain = Event::MediaImported(MediaImported {
            movie_id: 42,
            tmdb_id: TmdbId::try_from(550_i64).expect("tmdb"),
            title: "Fight Club".to_owned(),
            year: Some(1999),
            file: FilePayload::new("/lib/x.mkv".to_owned(), 1024, QualityTier::BluRay1080p),
        });
        let time = Timestamp::from_second(1_700_000_000).expect("time");
        domain.as_cloudevents_at(time).expect("envelope")
    }

    fn subscriber(server: &MockServer, bearer: Option<BearerToken>) -> Subscriber {
        Subscriber::new(
            "test",
            test_url(&format!("{}{HOOK_PATH}", server.uri())),
            bearer,
            vec!["cider.media.*".to_owned()],
        )
    }

    fn client() -> reqwest::Client {
        cider_http::client::Builder::new()
            .build()
            .expect("client build")
    }

    #[tokio::test]
    async fn delivers_and_posts_cloudevents_envelope() {
        let server = capture_server().await;
        Mock::given(method("POST"))
            .and(path(HOOK_PATH))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let outcome = deliver(
            &client(),
            &subscriber(&server, None),
            &event(),
            RETRY_SCHEDULE,
            &Semaphore::new(1),
        )
        .await;
        assert_eq!(DeliveryOutcome::Delivered, outcome);

        let received = server.received_requests().await.expect("requests");
        assert_eq!(1, received.len());
        let body: CloudEvent =
            serde_json::from_slice(&received[0].body).expect("body is a CloudEvent");
        assert_eq!("1.0", body.specversion);
        assert_eq!("cider", body.source);
        assert_eq!("cider.media.imported.v1", body.event_type);
        assert_eq!("application/json", body.datacontenttype);
        assert_eq!("movie/42", body.subject);
        assert_eq!(42, body.data["movie_id"].as_i64().expect("movie_id"));
        assert!(
            uuid::Uuid::parse_str(&body.id).is_ok(),
            "id must be a uuid: {}",
            body.id,
        );
    }

    #[tokio::test]
    async fn attaches_bearer_when_configured() {
        let server = capture_server().await;
        Mock::given(method("POST"))
            .and(path(HOOK_PATH))
            .and(header("Authorization", "Bearer s3cr3t"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let sub = subscriber(&server, Some(BearerToken::new("s3cr3t")));
        let outcome = deliver(
            &client(),
            &sub,
            &event(),
            RETRY_SCHEDULE,
            &Semaphore::new(1),
        )
        .await;
        assert_eq!(DeliveryOutcome::Delivered, outcome);
    }

    #[tokio::test]
    async fn retries_two_500s_then_succeeds_on_third() {
        let server = capture_server().await;
        // First two attempts 500, third 200. up_to_n_times scopes a mock to a
        // fixed number of matches; mounting the 500 first makes it win for the
        // first two requests, then the 200 mock serves the rest.
        Mock::given(method("POST"))
            .and(path(HOOK_PATH))
            .respond_with(ResponseTemplate::new(500))
            .up_to_n_times(2)
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(HOOK_PATH))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let outcome = deliver(
            &client(),
            &subscriber(&server, None),
            &event(),
            &fast_schedule(),
            &Semaphore::new(1),
        )
        .await;
        assert_eq!(DeliveryOutcome::Delivered, outcome);
        assert_eq!(3, server.received_requests().await.expect("requests").len());
    }

    #[tokio::test]
    async fn exhausts_after_all_attempts_fail() {
        let server = capture_server().await;
        Mock::given(method("POST"))
            .and(path(HOOK_PATH))
            .respond_with(ResponseTemplate::new(503))
            .expect(3)
            .mount(&server)
            .await;

        let outcome = deliver(
            &client(),
            &subscriber(&server, None),
            &event(),
            &fast_schedule(),
            &Semaphore::new(1),
        )
        .await;
        assert_eq!(DeliveryOutcome::Exhausted, outcome);
        assert_eq!(3, server.received_requests().await.expect("requests").len());
    }

    #[tokio::test]
    async fn non_retryable_4xx_is_rejected_without_retry() {
        let server = capture_server().await;
        Mock::given(method("POST"))
            .and(path(HOOK_PATH))
            .respond_with(ResponseTemplate::new(400))
            .expect(1)
            .mount(&server)
            .await;

        let outcome = deliver(
            &client(),
            &subscriber(&server, None),
            &event(),
            &fast_schedule(),
            &Semaphore::new(1),
        )
        .await;
        assert_eq!(DeliveryOutcome::Rejected, outcome);
        assert_eq!(1, server.received_requests().await.expect("requests").len());
    }

    // The client the bus delivers through, so a 3xx from a malicious or misconfigured subscriber is never followed (SSRF amplification guard).
    fn no_redirect_client() -> reqwest::Client {
        delivery_client(EgressPolicy::new(true)).expect("client build")
    }

    // A subscriber that 302s to a cross-host target would otherwise let an attacker redirect-amplify delivery into an SSRF probe.
    #[tokio::test]
    async fn delivery_does_not_follow_redirects() {
        let server = capture_server().await;
        Mock::given(method("POST"))
            .and(path(HOOK_PATH))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", "http://cross-host.invalid/landing"),
            )
            .expect(1)
            .mount(&server)
            .await;

        let outcome = deliver(
            &no_redirect_client(),
            &subscriber(&server, None),
            &event(),
            &fast_schedule(),
            &Semaphore::new(1),
        )
        .await;

        assert_eq!(
            DeliveryOutcome::Rejected,
            outcome,
            "an unfollowed 302 is a non-2xx, non-retryable terminal outcome",
        );
        assert_eq!(
            1,
            server.received_requests().await.expect("requests").len(),
            "only the initial POST is made; the redirect is not followed",
        );
    }

    #[tokio::test]
    async fn rate_limit_429_is_retried() {
        let server = capture_server().await;
        Mock::given(method("POST"))
            .and(path(HOOK_PATH))
            .respond_with(ResponseTemplate::new(429))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(HOOK_PATH))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let outcome = deliver(
            &client(),
            &subscriber(&server, None),
            &event(),
            &fast_schedule(),
            &Semaphore::new(1),
        )
        .await;
        assert_eq!(DeliveryOutcome::Delivered, outcome);
        assert_eq!(2, server.received_requests().await.expect("requests").len());
    }

    // A subscriber hostname is judged by what it resolves to: `localhost`
    // resolves to loopback, which webhook delivery refuses even with private
    // targets opted in, so the delivery client never connects — the
    // subscriber's server sees nothing and the refusal is not retried.
    #[tokio::test]
    async fn a_subscriber_name_resolving_to_loopback_is_never_dialled() {
        let server = capture_server().await;
        Mock::given(method("POST"))
            .and(path(HOOK_PATH))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let named = Subscriber::new(
            "named",
            test_url(&format!(
                "http://localhost:{}{HOOK_PATH}",
                server.address().port()
            )),
            None,
            vec!["cider.media.*".to_owned()],
        );

        let outcome = deliver(
            &delivery_client(EgressPolicy::new(true)).expect("client build"),
            &named,
            &event(),
            &fast_schedule(),
            &Semaphore::new(1),
        )
        .await;

        assert_eq!(
            DeliveryOutcome::Rejected,
            outcome,
            "a refused destination is terminal, not retried",
        );
    }
}
