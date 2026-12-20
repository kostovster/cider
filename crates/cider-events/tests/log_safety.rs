// Webhook destinations carry their credentials in the URL — `?token=` query strings, userinfo, and path segments (`/webhooks/<id>/<token>`) — and a failed delivery carries whatever body the subscriber answered with. Neither may reach a log line raw.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_common::log_capture::LogCapture;
use cider_common::settings_validation::EgressPolicy;
use cider_core::{QualityTier, TmdbId};
use cider_events::{
    BearerToken, CloudEvent, DeliveryOutcome, Event, FilePayload, MediaImported, SafeWebhookUrl,
    Subscriber,
};
use cider_http::client::Builder;
use jiff::Timestamp;
use reqwest::Client;
use tokio::sync::Semaphore;
use url::Url;
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn plaintext_bearer_warning_logs_only_the_webhook_origin() {
    let capture = LogCapture::ciderd();
    let url = SafeWebhookUrl::parse(
        "http://hookuser:MARK_userinfo_secret@hooks.example.com/webhooks/123/MARK_path_secret\
         ?token=MARK_query_secret",
    )
    .expect("a public http webhook url parses");

    let _subscriber = Subscriber::new(
        "plaintext-hook",
        url,
        Some(BearerToken::new("MARK_bearer_secret")),
        vec!["cider.*".to_owned()],
    );

    let output = capture.text();
    assert!(
        capture.has_line_with(&[
            "plaintext http",
            "url=http://<redacted>@hooks.example.com/<redacted>"
        ]),
        "the plaintext-bearer warning must name the destination by origin; captured:\n{output}",
    );
    for secret in [
        "MARK_userinfo_secret",
        "MARK_path_secret",
        "MARK_query_secret",
        "MARK_bearer_secret",
    ] {
        assert!(
            !output.contains(secret),
            "{secret} must not reach the log; captured:\n{output}",
        );
    }
}

// A failed delivery's error carries the subscriber's answer, which is remote text of any shape.
#[tokio::test]
async fn failed_delivery_logs_the_response_body_on_one_bounded_line() {
    let capture = LogCapture::ciderd();
    let server = MockServer::builder().start().await;
    Mock::given(wiremock::matchers::method("POST"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_string(format!("MARK_delivery_title\r\n{}\n", "q".repeat(3000))),
        )
        .mount(&server)
        .await;
    let subscriber = Subscriber::new(
        "failing-hook",
        SafeWebhookUrl::from_url_trusted(Url::parse(&server.uri()).expect("wiremock uri parses")),
        None,
        vec!["cider.*".to_owned()],
    );

    let outcome =
        cider_events::deliver(&client(), &subscriber, &event(), &[], &Semaphore::new(1)).await;

    assert_eq!(DeliveryOutcome::Exhausted, outcome);
    let output = capture.text();
    assert!(
        capture.has_line_with(&[
            "webhook delivery exhausted all retries",
            r"MARK_delivery_title\r\nqqqq",
            "…"
        ]),
        "the delivery error must stay on its line, escaped and cut; captured:\n{output}",
    );
    assert!(
        !output.contains(&"q".repeat(600)),
        "the logged excerpt must be bounded; captured:\n{output}",
    );
}

// A destination cider's own egress guard refused was never contacted, so its log line names the guard, not the subscriber, as the one that said no.
#[tokio::test]
async fn a_locally_refused_delivery_is_logged_as_the_egress_guards_refusal() {
    let capture = LogCapture::ciderd();
    let subscriber = Subscriber::new(
        "MARK_refused_hook",
        SafeWebhookUrl::from_url_trusted(
            Url::parse("http://localhost:9/hook").expect("a loopback-named url parses"),
        ),
        None,
        vec!["cider.*".to_owned()],
    );
    let client = cider_events::delivery_client(EgressPolicy::new(true)).expect("client builds");

    let outcome =
        cider_events::deliver(&client, &subscriber, &event(), &[], &Semaphore::new(1)).await;

    assert_eq!(
        DeliveryOutcome::Rejected,
        outcome,
        "a guard-refused delivery is rejected, never retried"
    );
    let output = capture.text();
    assert!(
        capture.has_line_with(&["refused by cider's egress policy", "MARK_refused_hook"]),
        "the refusal must be attributed to the egress guard; captured:\n{output}",
    );
    assert!(
        !capture.has_line_with(&["rejected by subscriber", "MARK_refused_hook"]),
        "a destination never contacted cannot have rejected anything; captured:\n{output}",
    );
}

fn event() -> CloudEvent {
    let domain = Event::MediaImported(MediaImported {
        movie_id: 42,
        tmdb_id: TmdbId::try_from(550_i64).expect("tmdb id"),
        title: "Fight Club".to_owned(),
        year: Some(1999),
        file: FilePayload::new("/lib/x.mkv".to_owned(), 1024, QualityTier::BluRay1080p),
    });
    let time = Timestamp::from_second(1_700_000_000).expect("fixed timestamp");
    domain.as_cloudevents_at(time).expect("envelope builds")
}

fn client() -> Client {
    Builder::new().build().expect("client builds")
}
