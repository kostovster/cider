#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::HashMap;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use cider_common::api::{AppJson, AppQuery};
use cider_common::error::{CiderError, ThirdPartyFailure};
use cider_common::log_capture::LogCapture;
use cider_common::middleware;
use tower::ServiceExt as _;

fn capture() -> &'static LogCapture {
    LogCapture::global(&cider_common::tracing::default_filter_directives(
        "ciderd",
        &["cider_api=warn"],
    ))
}

#[test]
fn crate_target_info_is_enabled_under_the_default_filter() {
    let capture = capture();
    tracing::info!(target: "ciderd", "MARK_ciderd_info_enabled");
    let output = capture.text();
    assert!(
        output.contains("MARK_ciderd_info_enabled"),
        "ciderd=info must enable a ciderd-target INFO event; captured:\n{output}",
    );
}

#[test]
fn extra_directive_enables_cider_api_warn_under_the_default_filter() {
    let capture = capture();
    tracing::warn!(target: "cider_api::router", "MARK_cider_api_warn_enabled");
    let output = capture.text();
    assert!(
        output.contains("MARK_cider_api_warn_enabled"),
        "the cider_api=warn extra directive must make cider_api WARN visible; captured:\n{output}",
    );
}

// The extra directive is `warn`, not `info`: a `cider_api` INFO event stays suppressed, so the noisy cider_api INFO stream is not promoted into the operator's default view.
#[test]
fn extra_directive_keeps_cider_api_info_suppressed() {
    let capture = capture();
    tracing::info!(target: "cider_api::router", "MARK_cider_api_info_suppressed");
    let output = capture.text();
    assert!(
        !output.contains("MARK_cider_api_info_suppressed"),
        "cider_api=warn must NOT enable cider_api INFO; captured:\n{output}",
    );
}

// An `EnvFilter` without a bare-level directive disables every target it names no directive for.
#[test]
fn unlisted_workspace_target_warn_and_error_pass_the_default_filter() {
    let capture = capture();
    tracing::warn!(target: "cider_events::delivery", "MARK_unlisted_warn_enabled");
    tracing::error!(target: "cider_import::pipeline", "MARK_unlisted_error_enabled");
    let output = capture.text();
    assert!(
        output.contains("MARK_unlisted_warn_enabled"),
        "a WARN from an unlisted workspace crate must pass the default filter; captured:\n{output}",
    );
    assert!(
        output.contains("MARK_unlisted_error_enabled"),
        "an ERROR from an unlisted workspace crate must pass the default filter; captured:\n{output}",
    );
}

// The default level for unlisted targets is WARN, not INFO: an unlisted crate's INFO stream stays out of the default view.
#[test]
fn unlisted_workspace_target_info_stays_suppressed() {
    let capture = capture();
    tracing::info!(target: "cider_common::middleware", "MARK_unlisted_info_suppressed");
    let output = capture.text();
    assert!(
        !output.contains("MARK_unlisted_info_suppressed"),
        "the default filter must NOT enable an unlisted crate's INFO; captured:\n{output}",
    );
}

// A 5xx's log lines name the endpoint that failed: the method and the matched route template, never the raw path with its id, and never the query string, which can carry a credential.
#[tokio::test]
async fn server_error_lines_carry_the_method_and_matched_route() {
    let capture = capture();
    let app: Router = Router::new()
        .route(
            "/probe/{id}",
            axum::routing::get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        )
        .layer(middleware::logging());

    let response = app
        .oneshot(request("/probe/41?apikey=MARK_matched_query_secret"))
        .await
        .expect("router answers the probe");

    assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, response.status());
    let output = capture.text();
    assert!(
        capture.has_line_with(&[
            "request completed",
            "status=500",
            "method=GET",
            "route=/probe/{id}"
        ]),
        "the 5xx completion line must carry method=GET and route=/probe/{{id}}; captured:\n{output}",
    );
    assert!(
        capture.has_line_with(&["response failed", "method=GET", "route=/probe/{id}"]),
        "the 5xx failure line must carry method=GET and route=/probe/{{id}}; captured:\n{output}",
    );
    assert!(
        !output.contains("MARK_matched_query_secret") && !output.contains("/probe/41"),
        "neither the query string nor the raw id path may reach the log; captured:\n{output}",
    );
}

#[tokio::test]
async fn unmatched_request_lines_carry_the_path_with_the_query_redacted() {
    let capture = capture();
    let app: Router = Router::new()
        .route("/routed", axum::routing::get(|| async { StatusCode::OK }))
        .fallback(|| async { StatusCode::INTERNAL_SERVER_ERROR })
        .layer(middleware::logging());

    let response = app
        .oneshot(request("/unrouted/7?token=MARK_unmatched_query_secret"))
        .await
        .expect("router answers the unmatched request");

    assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, response.status());
    let output = capture.text();
    assert!(
        capture.has_line_with(&[
            "request completed",
            "status=500",
            "method=GET",
            "route=/unrouted/7?<redacted>"
        ]),
        "an unmatched request's line must carry its path with the query redacted; captured:\n{output}",
    );
    assert!(
        !output.contains("MARK_unmatched_query_secret"),
        "the query string must not reach the log; captured:\n{output}",
    );
}

// A client controls an unmatched path, so its lines keep only the first 256 characters and mark the cut.
#[tokio::test]
async fn unmatched_request_path_is_capped_in_the_log() {
    const LOGGED_PATH_CHARS: usize = 256;
    let capture = capture();
    let app: Router = Router::new()
        .route("/routed", axum::routing::get(|| async { StatusCode::OK }))
        .fallback(|| async { StatusCode::INTERNAL_SERVER_ERROR })
        .layer(middleware::logging());
    let path = format!("/oversized/{}", "a".repeat(1000));

    let response = app
        .oneshot(request(&path))
        .await
        .expect("router answers the oversized request");

    assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, response.status());
    let output = capture.text();
    let capped_route = format!("route={}…", &path[..LOGGED_PATH_CHARS]);
    assert!(
        capture.has_line_with(&["request completed", "status=500", capped_route.as_str()]),
        "an oversized unmatched path must be cut to {LOGGED_PATH_CHARS} characters plus a marker; \
         captured:\n{output}",
    );
    assert!(
        !output.contains(&path[..=LOGGED_PATH_CHARS]),
        "nothing past the first {LOGGED_PATH_CHARS} characters may reach the log; captured:\n{output}",
    );
}

// A 4xx is the caller's fault and any client can drive one, so none of its lines reach the default view: a scanner cannot flood the capped log, and a rejection's echo of caller-supplied text stays out of it.
#[tokio::test]
async fn client_error_lines_stay_out_of_the_default_view() {
    let capture = capture();
    let app: Router = Router::new()
        .route(
            "/client-error/status",
            axum::routing::get(|| async { StatusCode::NOT_FOUND }),
        )
        .route(
            "/client-error/rejected",
            axum::routing::get(|| async {
                CiderError::BadRequest("MARK_rejected_detail".to_owned())
            }),
        )
        .route(
            "/client-error/json",
            axum::routing::post(|_body: AppJson<serde_json::Value>| async { StatusCode::OK }),
        )
        .route(
            "/client-error/query",
            axum::routing::get(|_query: AppQuery<HashMap<String, u32>>| async { StatusCode::OK }),
        )
        .layer(middleware::logging());
    let malformed_json = Request::builder()
        .method(Method::POST)
        .uri("/client-error/json")
        .header("content-type", "application/json")
        .body(Body::from("{\"MARK_json_echo\""))
        .expect("malformed-json request builds");

    let statuses = [
        send(&app, request("/client-error/status")).await,
        send(&app, request("/client-error/rejected")).await,
        send(&app, malformed_json).await,
        send(&app, request("/client-error/query?count=MARK_query_echo")).await,
    ];

    assert_eq!(
        [
            StatusCode::NOT_FOUND,
            StatusCode::BAD_REQUEST,
            StatusCode::BAD_REQUEST,
            StatusCode::BAD_REQUEST
        ],
        statuses
    );
    let output = capture.text();
    assert!(
        !output.contains("route=/client-error/") && !output.contains("MARK_rejected_detail"),
        "no 4xx request line may reach the default view; captured:\n{output}",
    );
}

// A 5xx's detail can carry an upstream body — kilobytes of it, line breaks included.
#[tokio::test]
async fn server_error_detail_is_logged_on_one_bounded_line() {
    let capture = capture();
    let app: Router = Router::new()
        .route(
            "/upstream-body",
            axum::routing::get(|| async {
                CiderError::Upstream(format!(
                    "upstream 502 Bad Gateway: <html>\r\n<body>{}</body>\n</html>",
                    "z".repeat(2000)
                ))
            }),
        )
        .layer(middleware::logging());

    let status = send(&app, request("/upstream-body")).await;

    assert_eq!(StatusCode::BAD_GATEWAY, status);
    let output = capture.text();
    assert!(
        capture.has_line_with(&[
            "request failed",
            "route=/upstream-body",
            r"<html>\r\n<body>zzzz",
            "…"
        ]),
        "the 5xx detail must stay on its line, escaped and cut; captured:\n{output}",
    );
    assert!(
        !output.contains(&"z".repeat(600)),
        "the logged excerpt must be bounded; captured:\n{output}",
    );
}

// A client picks the request method, and an extension method is any token of any length, so the logged method is capped like the path.
#[tokio::test]
async fn extension_method_is_capped_in_the_log() {
    const LOGGED_METHOD_CHARS: usize = 16;
    let capture = capture();
    let app: Router = Router::new()
        .route(
            "/any-method",
            axum::routing::any(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        )
        .layer(middleware::logging());
    let method = "M".repeat(300);
    let oversized = Request::builder()
        .method(Method::from_bytes(method.as_bytes()).expect("a long token is a valid method"))
        .uri("/any-method")
        .body(Body::empty())
        .expect("extension-method request builds");

    let status = send(&app, oversized).await;

    assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, status);
    let output = capture.text();
    let capped_method = format!("method={}…", &method[..LOGGED_METHOD_CHARS]);
    assert!(
        capture.has_line_with(&[
            "request completed",
            "route=/any-method",
            capped_method.as_str()
        ]),
        "an oversized method must be cut to {LOGGED_METHOD_CHARS} characters plus a marker; \
         captured:\n{output}",
    );
    assert!(
        !output.contains(&method[..=LOGGED_METHOD_CHARS]),
        "nothing past the first {LOGGED_METHOD_CHARS} method characters may reach the log; \
         captured:\n{output}",
    );
}

// A third-party host's `502` is not cider's failure: one WARN line names the host by origin only, and no line of the request logs at ERROR.
#[tokio::test]
async fn a_third_party_failure_logs_one_warn_line_and_no_error() {
    let capture = capture();
    let app: Router = Router::new()
        .route(
            "/third-party",
            axum::routing::get(|| async {
                ThirdPartyFailure::new(
                    "https://upstream.test/MARK_third_party_path?key=MARK_third_party_secret",
                    "upstream status 502 Bad Gateway",
                )
            }),
        )
        .layer(middleware::logging());

    let status = send(&app, request("/third-party")).await;

    assert_eq!(StatusCode::BAD_GATEWAY, status);
    let output = capture.text();
    let lines: Vec<&str> = output
        .lines()
        .filter(|line| line.contains("route=/third-party}"))
        .collect();
    assert!(
        !lines.iter().any(|line| line.contains(" ERROR ")),
        "a third-party failure logs nothing at ERROR; captured:\n{output}",
    );
    let warns: Vec<&&str> = lines
        .iter()
        .filter(|line| line.contains(" WARN "))
        .collect();
    assert_eq!(
        1,
        warns.len(),
        "one WARN line per third-party failure; captured:\n{output}",
    );
    assert!(
        warns[0].contains("upstream=https://upstream.test/<redacted>")
            && warns[0].contains("upstream status 502 Bad Gateway"),
        "the WARN line names the host by origin and the error; captured:\n{output}",
    );
    assert!(
        !output.contains("MARK_third_party_path") && !output.contains("MARK_third_party_secret"),
        "the upstream path and query never reach the log; captured:\n{output}",
    );
}

#[tokio::test]
async fn an_operator_s_own_server_is_logged_by_its_name() {
    let capture = capture();
    let app: Router = Router::new()
        .route(
            "/own-server",
            axum::routing::get(|| async {
                ThirdPartyFailure::of_service("Plex", "MARK_own_server did not answer")
            }),
        )
        .layer(middleware::logging());

    let status = send(&app, request("/own-server")).await;

    assert_eq!(StatusCode::BAD_GATEWAY, status);
    assert!(
        capture.has_line_with(&[
            "WARN",
            "upstream=Plex",
            "error=MARK_own_server did not answer",
        ]),
        "captured:\n{}",
        capture.text(),
    );
}

#[tokio::test]
async fn a_configuration_503_stays_out_of_the_default_view() {
    let capture = capture();
    let app: Router = Router::new()
        .route(
            "/configuration-503",
            axum::routing::get(|| async { CiderError::Unavailable("MARK_configuration_sentence") }),
        )
        .layer(middleware::logging());

    let status = send(&app, request("/configuration-503")).await;

    assert_eq!(StatusCode::SERVICE_UNAVAILABLE, status);
    let output = capture.text();
    assert!(
        !output.contains("route=/configuration-503"),
        "no line of a configuration 503 may reach the default view; captured:\n{output}",
    );
}

#[tokio::test]
async fn a_cider_5xx_logs_its_three_lines_at_error() {
    let capture = capture();
    let app: Router = Router::new()
        .route(
            "/cider-5xx",
            axum::routing::get(|| async {
                CiderError::Internal("MARK_internal_detail".to_owned())
            }),
        )
        .layer(middleware::logging());

    let status = send(&app, request("/cider-5xx")).await;

    assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, status);
    let output = capture.text();
    for message in ["request failed", "request completed", "response failed"] {
        assert!(
            capture.has_line_with(&[" ERROR ", "route=/cider-5xx}", message]),
            "a cider 5xx logs `{message}` at ERROR; captured:\n{output}",
        );
    }
}

async fn send(app: &Router, request: Request<Body>) -> StatusCode {
    app.clone()
        .oneshot(request)
        .await
        .expect("router answers the request")
        .status()
}

fn request(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .body(Body::empty())
        .expect("probe request builds")
}
