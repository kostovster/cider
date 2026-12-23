use super::{
    HttpError, MAX_RESPONSE_BODY_BYTES, MAX_RETRY_AFTER, MAX_UPSTREAM_BODY_BYTES,
    is_cloudflare_challenge, map_answer, map_response, read_body_capped, retry_after, send,
    send_ok,
};
use jiff::Timestamp;
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, HeaderValue};
use std::io::{Read as _, Write as _};
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn echo(request: &Request) -> ResponseTemplate {
    ResponseTemplate::new(400).set_body_string(format!(
        "{} {}\n{:?}\n{}",
        request.method,
        request.url,
        request.headers,
        String::from_utf8_lossy(&request.body),
    ))
}

pub(super) async fn echo_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(echo)
        .mount(&server)
        .await;
    server
}

pub(super) fn upstream_body(err: &HttpError) -> &str {
    match err {
        HttpError::Upstream { body, .. } => body,
        other => panic!("expected Upstream, got {other:?}"),
    }
}

pub(super) fn assert_struck(err: &HttpError, secrets: &[&str]) {
    let rendered = [
        upstream_body(err).to_owned(),
        err.to_string(),
        format!("{err:?}"),
    ];
    for secret in secrets {
        for text in &rendered {
            assert!(
                !text.contains(secret),
                "{secret} must be struck from {text}"
            );
        }
    }
}

#[tokio::test]
async fn a_response_not_sent_through_send_withholds_the_error_body() {
    let server = echo_server().await;
    let resp = reqwest::Client::new()
        .post(format!("{}/api?apikey=unsent-key-8", server.uri()))
        .send()
        .await
        .expect("response");
    let err = map_response(resp).await;
    assert_struck(&err, &["unsent-key-8"]);
    assert_eq!("<body withheld>", upstream_body(&err));
}

#[tokio::test]
async fn a_body_that_breaks_off_is_reported_without_the_request_url() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let upstream = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut request = Vec::new();
        let mut chunk = [0_u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut chunk).expect("read request");
            assert_ne!(0, read, "the client closed before sending its request");
            request.extend_from_slice(&chunk[..read]);
        }
        stream
            .write_all(
                b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 100\r\n\r\ncut short",
            )
            .expect("write response");
    });
    let err = map_response(
        send(reqwest::Client::new().get(format!("http://{addr}/api?apikey=read-fail-key-12")))
            .await
            .expect("response head"),
    )
    .await;
    upstream.join().expect("upstream thread");
    assert!(
        upstream_body(&err).starts_with("<body read failed"),
        "the broken-off body is reported as a read failure: {}",
        upstream_body(&err)
    );
    assert_struck(&err, &["read-fail-key-12"]);
}

#[test]
fn debug_renders_no_more_of_the_body_than_display() {
    let err = HttpError::Upstream {
        status: StatusCode::BAD_GATEWAY,
        body: format!("{}beyond-the-excerpt", "a".repeat(1024)),
        retry_after: None,
        challenged: false,
    };
    let debug = format!("{err:?}");
    assert!(
        debug.contains(&err.to_string()),
        "Debug renders the Display text: {debug}"
    );
    assert!(
        !debug.contains("beyond-the-excerpt"),
        "Debug must not render the body past the excerpt: {debug}"
    );
}

#[test]
fn upstream_display_is_one_bounded_line_and_the_body_stays_whole() {
    let body = format!(
        "service down\nfor maintenance\r\n{}",
        "b".repeat(MAX_UPSTREAM_BODY_BYTES)
    );
    let err = HttpError::Upstream {
        status: StatusCode::BAD_GATEWAY,
        body: body.clone(),
        retry_after: None,
        challenged: false,
    };

    let display = err.to_string();

    // The excerpt is 512 rendered characters: 33 of escaped text, then 479
    // of the body, then the cut marker.
    assert_eq!(
        format!(
            r"upstream 502 Bad Gateway: service down\nfor maintenance\r\n{}…",
            "b".repeat(479)
        ),
        display
    );
    assert!(
        matches!(&err, HttpError::Upstream { body: kept, .. } if *kept == body),
        "the full body stays available as a field",
    );
}

#[test]
fn is_retryable_classifies_correctly() {
    assert!(HttpError::Timeout.is_retryable());
    assert!(HttpError::Connect("dns".into()).is_retryable());
    assert!(
        HttpError::Upstream {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            body: String::new(),
            retry_after: None,
            challenged: false,
        }
        .is_retryable(),
    );
    assert!(
        HttpError::Upstream {
            status: StatusCode::TOO_MANY_REQUESTS,
            body: String::new(),
            retry_after: None,
            challenged: false,
        }
        .is_retryable(),
    );
    assert!(
        !HttpError::Upstream {
            status: StatusCode::BAD_REQUEST,
            body: String::new(),
            retry_after: None,
            challenged: false,
        }
        .is_retryable(),
    );
    assert!(!HttpError::Decode("malformed json".into()).is_retryable());
}

#[test]
fn status_is_some_only_for_upstream() {
    assert_eq!(None, HttpError::Timeout.status());
    assert_eq!(
        Some(StatusCode::IM_A_TEAPOT),
        HttpError::Upstream {
            status: StatusCode::IM_A_TEAPOT,
            body: String::new(),
            retry_after: None,
            challenged: false,
        }
        .status(),
    );
}

#[tokio::test]
async fn from_reqwest_error_timeout_branch() {
    // Force a real reqwest timeout by pointing at a server that
    // never responds with a sub-tick timeout.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/slow"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(20))
        .build()
        .expect("client build");
    let err = client
        .get(format!("{}/slow", server.uri()))
        .send()
        .await
        .expect_err("expected timeout");
    let mapped: HttpError = err.into();
    assert!(matches!(mapped, HttpError::Timeout), "got {mapped:?}");
}

#[tokio::test]
async fn from_reqwest_error_connect_branch() {
    // 127.0.0.1:1 is reliably refused (no listener); reqwest reports
    // this as a transport-layer connect error with no status.
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(200))
        .build()
        .expect("client build");
    let err = client
        .get("http://127.0.0.1:1/")
        .send()
        .await
        .expect_err("expected connect failure");
    let mapped: HttpError = err.into();
    assert!(matches!(mapped, HttpError::Connect(_)), "got {mapped:?}");
}

#[tokio::test]
async fn from_reqwest_error_scrubs_url_query_secret() {
    // A transport error for a request whose URL carries a query-string
    // secret must not surface that secret in the mapped error's Display
    // or Debug. 127.0.0.1:1 is reliably refused, producing a connect
    // error whose underlying reqwest::Error embeds the full request URL.
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(200))
        .build()
        .expect("client build");
    let err = client
        .get("http://127.0.0.1:1/api?apikey=supersecret")
        .send()
        .await
        .expect_err("expected connect failure");
    let mapped: HttpError = err.into();
    let display = mapped.to_string();
    let debug = format!("{mapped:?}");
    assert!(
        !display.contains("supersecret"),
        "Display leaked the apikey: {display}",
    );
    assert!(
        !debug.contains("supersecret"),
        "Debug leaked the apikey: {debug}",
    );
}

#[tokio::test]
async fn from_reqwest_error_upstream_branch_via_error_for_status() {
    // A reqwest::Error carrying a status code (via error_for_status)
    // must map to Upstream with an empty body.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/boom"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let client = reqwest::Client::new();
    let err = client
        .get(format!("{}/boom", server.uri()))
        .send()
        .await
        .expect("response")
        .error_for_status()
        .expect_err("expected non-success");
    let mapped: HttpError = err.into();
    assert!(
        matches!(
            &mapped,
            HttpError::Upstream { status, body, .. }
                if *status == StatusCode::INTERNAL_SERVER_ERROR && body.is_empty()
        ),
        "got {mapped:?}",
    );
}

#[tokio::test]
async fn map_response_captures_small_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/err"))
        .respond_with(ResponseTemplate::new(500).set_body_string("oops"))
        .mount(&server)
        .await;
    let resp = send(reqwest::Client::new().get(format!("{}/err", server.uri())))
        .await
        .expect("response");
    let err = map_response(resp).await;
    match err {
        HttpError::Upstream { status, body, .. } => {
            assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, status);
            assert_eq!("oops", body);
        }
        other => panic!("expected Upstream, got {other:?}"),
    }
}

#[tokio::test]
async fn send_ok_returns_a_2xx_answer_with_its_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ok"))
        .respond_with(ResponseTemplate::new(200).set_body_string("fine"))
        .mount(&server)
        .await;
    let response = send_ok(reqwest::Client::new().get(format!("{}/ok", server.uri())))
        .await
        .expect("a 2xx is returned");
    assert_eq!(
        (StatusCode::OK, "fine".to_owned()),
        (
            response.status(),
            response.text().await.expect("body reads")
        )
    );
}

#[tokio::test]
async fn send_ok_maps_a_non_2xx_with_the_sent_credentials_struck() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(|request: &Request| {
            ResponseTemplate::new(404).set_body_string(format!("no page {}", request.url))
        })
        .mount(&server)
        .await;
    let err = send_ok(
        reqwest::Client::new()
            .get(format!("{}/api", server.uri()))
            .query(&[("apikey", "send-ok-key-7")]),
    )
    .await
    .expect_err("a 404 is an error");
    assert_struck(&err, &["send-ok-key-7"]);
    assert!(
        matches!(&err, HttpError::Upstream { status, .. } if *status == StatusCode::NOT_FOUND)
            && upstream_body(&err).contains("apikey=<redacted>"),
        "a 404 maps to Upstream 404 with the apikey struck: {err:?}"
    );
}

#[tokio::test]
async fn send_ok_keeps_a_url_secret_out_of_a_transport_error() {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(200))
        .build()
        .expect("client build");
    let err = send_ok(client.get("http://127.0.0.1:1/dl.php?t=1&passkey=send-ok-pass-3"))
        .await
        .expect_err("nothing listens on port 1");
    let rendered = format!("{err} {err:?}");
    assert!(
        matches!(err, HttpError::Connect(_)) && !rendered.contains("send-ok-pass-3"),
        "the passkey must not reach the error: {rendered}"
    );
}

#[tokio::test]
async fn send_ok_strikes_a_url_secret_a_non_2xx_answer_echoes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(|request: &Request| {
            ResponseTemplate::new(403).set_body_string(format!("denied {}", request.url))
        })
        .mount(&server)
        .await;
    let err = send_ok(reqwest::Client::new().get(format!(
        "{}/dl.php?t=1&passkey=send-ok-pass-4",
        server.uri()
    )))
    .await
    .expect_err("a 403 is an error");
    assert_struck(&err, &["send-ok-pass-4"]);
}

async fn mapped(template: ResponseTemplate) -> HttpError {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(template)
        .mount(&server)
        .await;
    map_response(
        send(reqwest::Client::new().get(server.uri()))
            .await
            .expect("response"),
    )
    .await
}

#[tokio::test]
async fn a_429_carries_the_seconds_its_retry_after_names() {
    let err = mapped(ResponseTemplate::new(429).insert_header("Retry-After", "120")).await;
    assert!(err.is_rate_limit());
    assert_eq!(Some(Duration::from_mins(2)), err.retry_after());
}

#[tokio::test]
async fn a_retry_after_past_the_maximum_is_cut_to_it() {
    let err = mapped(ResponseTemplate::new(429).insert_header("Retry-After", "86400")).await;
    assert_eq!(Some(MAX_RETRY_AFTER), err.retry_after());
}

#[tokio::test]
async fn only_a_429_reads_a_retry_after() {
    let unavailable = mapped(ResponseTemplate::new(503).insert_header("Retry-After", "120")).await;
    assert_eq!(None, unavailable.retry_after());
    assert!(!unavailable.is_rate_limit());
    let unreadable = mapped(ResponseTemplate::new(429).insert_header("Retry-After", "soon")).await;
    assert_eq!(None, unreadable.retry_after());
    assert!(unreadable.is_rate_limit());
}

const CHALLENGE_PAGE: &str = "<!DOCTYPE html><html><head><title>Just a moment...</title>\
        </head><body><script src=\"/cdn-cgi/challenge-platform/h/g/orchestrate\"></script>\
        </body></html>";

#[tokio::test]
async fn a_403_flagged_as_a_challenge_is_one_and_is_not_retried() {
    let err = mapped(ResponseTemplate::new(403).insert_header("cf-mitigated", "challenge")).await;
    assert!(
        err.is_challenge(),
        "a 403 flagged cf-mitigated: challenge is a challenge"
    );
    assert!(!err.is_retryable(), "a challenge is never retried");
}

#[tokio::test]
async fn a_503_carrying_the_challenge_page_is_a_challenge_and_is_not_retried() {
    let err = mapped(ResponseTemplate::new(503).set_body_string(CHALLENGE_PAGE)).await;
    assert!(
        err.is_challenge(),
        "a 503 carrying the challenge page is a challenge"
    );
    assert!(!err.is_retryable(), "a challenged 503 is never retried");
}

#[tokio::test]
async fn a_plain_503_is_no_challenge_and_stays_retryable() {
    let err = mapped(ResponseTemplate::new(503).set_body_string("upstream down")).await;
    assert!(!err.is_challenge(), "a 503 without markers is no challenge");
    assert!(err.is_retryable(), "a plain 503 stays retryable");
}

#[tokio::test]
async fn a_403_without_challenge_markers_is_no_challenge() {
    let err = mapped(
        ResponseTemplate::new(403).set_body_string("<html><title>403 Forbidden</title></html>"),
    )
    .await;
    assert!(!err.is_challenge(), "a 403 without markers is no challenge");
}

#[tokio::test]
async fn a_429_carrying_challenge_markers_stays_a_rate_limit() {
    let err = mapped(
        ResponseTemplate::new(429)
            .insert_header("cf-mitigated", "challenge")
            .insert_header("Retry-After", "120")
            .set_body_string(CHALLENGE_PAGE),
    )
    .await;
    assert!(err.is_rate_limit(), "a 429 is a rate limit");
    assert!(
        !err.is_challenge(),
        "a 429 is no challenge whatever markers it carries"
    );
    assert_eq!(
        Some(Duration::from_mins(2)),
        err.retry_after(),
        "a 429 keeps the wait its Retry-After names"
    );
}

#[test]
fn an_answered_429_keeps_its_retry_after_and_is_no_challenge() {
    let mut limited = HeaderMap::new();
    limited.insert("Retry-After", HeaderValue::from_static("120"));
    limited.insert("cf-mitigated", HeaderValue::from_static("challenge"));
    let rate_limit = map_answer(
        StatusCode::TOO_MANY_REQUESTS,
        &limited,
        CHALLENGE_PAGE.as_bytes(),
    );
    assert_eq!(
        (Some(Duration::from_mins(2)), false),
        (rate_limit.retry_after(), rate_limit.is_challenge()),
        "a 429 keeps its Retry-After and is no challenge"
    );
}

#[test]
fn an_answered_challenge_page_is_a_challenge_and_keeps_no_body() {
    let challenge = map_answer(
        StatusCode::SERVICE_UNAVAILABLE,
        &HeaderMap::new(),
        CHALLENGE_PAGE.as_bytes(),
    );
    assert!(
        challenge.is_challenge(),
        "a 503 challenge page is a challenge"
    );
    assert_eq!("", upstream_body(&challenge), "the body read is never kept");
}

#[tokio::test]
async fn a_challenge_page_whose_body_is_withheld_is_still_a_challenge() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).set_body_string(CHALLENGE_PAGE))
        .mount(&server)
        .await;
    let resp = reqwest::Client::new()
        .post(server.uri())
        .send()
        .await
        .expect("response");
    let err = map_response(resp).await;
    assert!(
        err.is_challenge(),
        "the markers are read even from a withheld body"
    );
    assert_eq!(
        "<body withheld>",
        upstream_body(&err),
        "a response not sent through send keeps no body"
    );
}

#[test]
fn a_retry_after_date_is_the_wait_until_it() {
    let now: Timestamp = "2026-11-22T17:00:00Z".parse().expect("now");
    let mut headers = HeaderMap::new();
    headers.insert(
        "Retry-After",
        HeaderValue::from_static("Sun, 22 Nov 2026 17:05:30 GMT"),
    );
    assert_eq!(Some(Duration::from_secs(330)), retry_after(&headers, now));
    headers.insert(
        "Retry-After",
        HeaderValue::from_static("Sun, 22 Nov 2026 16:59:00 GMT"),
    );
    assert_eq!(
        Some(Duration::ZERO),
        retry_after(&headers, now),
        "a date already past is no wait",
    );
}

#[tokio::test]
async fn map_response_truncates_oversize_body() {
    // Build a body larger than the cap to exercise the truncation arm.
    let oversize = "a".repeat(MAX_UPSTREAM_BODY_BYTES * 3);
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/big"))
        .respond_with(ResponseTemplate::new(502).set_body_string(oversize))
        .mount(&server)
        .await;
    let resp = send(reqwest::Client::new().get(format!("{}/big", server.uri())))
        .await
        .expect("response");
    let err = map_response(resp).await;
    match err {
        HttpError::Upstream { status, body, .. } => {
            assert_eq!(StatusCode::BAD_GATEWAY, status);
            assert_eq!(
                MAX_UPSTREAM_BODY_BYTES,
                body.len(),
                "body must be truncated to exactly the cap",
            );
        }
        other => panic!("expected Upstream, got {other:?}"),
    }
}

#[tokio::test]
async fn read_body_capped_returns_exact_bytes_under_cap() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ok"))
        .respond_with(ResponseTemplate::new(200).set_body_string("hello body"))
        .mount(&server)
        .await;
    let resp = reqwest::get(format!("{}/ok", server.uri()))
        .await
        .expect("response");
    let bytes = read_body_capped(resp).await.expect("under cap");
    assert_eq!(b"hello body".as_slice(), bytes.as_slice());
}

#[tokio::test]
async fn read_body_capped_fast_rejects_on_content_length() {
    let oversize = "b".repeat(MAX_RESPONSE_BODY_BYTES + 1);
    let server = MockServer::start().await;
    // set_body_string sets a truthful Content-Length, exercising the
    // fast-reject path before any chunk is read.
    Mock::given(method("GET"))
        .and(path("/declared"))
        .respond_with(ResponseTemplate::new(200).set_body_string(oversize))
        .mount(&server)
        .await;
    let resp = reqwest::get(format!("{}/declared", server.uri()))
        .await
        .expect("response");
    assert_eq!(
        Some(MAX_RESPONSE_BODY_BYTES + 1),
        resp.content_length().and_then(|n| usize::try_from(n).ok()),
    );
    let err = read_body_capped(resp)
        .await
        .expect_err("over cap must error");
    assert!(
        matches!(err, HttpError::BodyTooLarge { limit } if limit == MAX_RESPONSE_BODY_BYTES),
        "got {err:?}",
    );
}

fn cf_mitigated(value: &'static str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("cf-mitigated", HeaderValue::from_static(value));
    headers
}

#[test]
fn the_cf_mitigated_challenge_header_marks_a_challenge_whatever_the_body() {
    assert!(is_cloudflare_challenge(
        StatusCode::FORBIDDEN,
        &cf_mitigated("challenge"),
        b"",
    ));
    assert!(is_cloudflare_challenge(
        StatusCode::SERVICE_UNAVAILABLE,
        &cf_mitigated("Challenge"),
        b"nope",
    ));
}

#[test]
fn a_challenge_page_body_marks_a_challenge_on_403_and_503_only() {
    let title = b"<html><head><title>Just a moment...</title></head></html>";
    let script = b"<script src=\"/cdn-cgi/challenge-platform/h/g/orchestrate\"></script>";
    assert!(is_cloudflare_challenge(
        StatusCode::FORBIDDEN,
        &HeaderMap::new(),
        title
    ));
    assert!(is_cloudflare_challenge(
        StatusCode::SERVICE_UNAVAILABLE,
        &HeaderMap::new(),
        script,
    ));
    assert!(!is_cloudflare_challenge(
        StatusCode::OK,
        &HeaderMap::new(),
        title
    ));
    assert!(!is_cloudflare_challenge(
        StatusCode::NOT_FOUND,
        &HeaderMap::new(),
        script
    ));
}

#[test]
fn an_ordinary_rejection_is_not_a_challenge() {
    assert!(!is_cloudflare_challenge(
        StatusCode::FORBIDDEN,
        &HeaderMap::new(),
        b"<html><title>403 Forbidden</title></html>",
    ));
    assert!(!is_cloudflare_challenge(
        StatusCode::FORBIDDEN,
        &cf_mitigated("block"),
        b"",
    ));
}
