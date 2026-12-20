// Those lines carry caller-controlled text — extractor rejections echo decoded input — so they must stay one line each, and the arrival line must not repeat the raw path or method the request span already carries capped.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use cider_common::api::{AppJson, AppQuery};
use cider_common::error::CiderError;
use cider_common::log_capture::LogCapture;
use cider_common::middleware;
use serde::Deserialize;
use tower::ServiceExt as _;

#[derive(Deserialize)]
struct ProbeBody {
    kind: ProbeKind,
}

#[derive(Deserialize)]
struct SignIn {
    password: String,
}

#[derive(Deserialize)]
struct ProbeQuery {
    kind: ProbeKind,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProbeKind {
    Movie,
}

// serde's `unknown variant` rejection echoes the decoded caller string, so a
// query `%0A` arrives as a real line break; the JSON rejection logs only its kind.
#[tokio::test]
async fn caller_text_in_a_rejection_is_escaped_onto_one_line() {
    let capture = capture();
    let app: Router = Router::new()
        .route(
            "/rejection/json",
            axum::routing::post(|body: AppJson<ProbeBody>| async move {
                accept(body.into_inner().kind)
            }),
        )
        .route(
            "/rejection/query",
            axum::routing::get(|query: AppQuery<ProbeQuery>| async move {
                accept(query.into_inner().kind)
            }),
        )
        .layer(middleware::logging());
    let forged_json = Request::builder()
        .method(Method::POST)
        .uri("/rejection/json")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"kind":"MARK_json_variant\nFORGED_JSON_LINE"}"#,
        ))
        .expect("forged-json request builds");
    let forged_query = request("/rejection/query?kind=MARK_query_variant%0AFORGED_QUERY_LINE");

    let statuses = [
        send(&app, forged_json).await,
        send(&app, forged_query).await,
    ];

    assert_eq!([StatusCode::BAD_REQUEST, StatusCode::BAD_REQUEST], statuses);
    let output = capture.text();
    assert!(
        capture.has_line_with(&[
            "route=/rejection/json}",
            "AppJson rejected request body kind=JsonDataError status=422",
        ]) && !output.contains("MARK_json_variant"),
        "the JSON rejection logs its kind, never the caller's text; captured:\n{output}",
    );
    assert!(
        capture.has_line_with(&[
            "AppQuery rejected query string",
            r"MARK_query_variant\nFORGED_QUERY_LINE"
        ]),
        "the query rejection must keep the caller's line break escaped; captured:\n{output}",
    );
    assert!(
        !output
            .lines()
            .any(|line| line.starts_with("FORGED_JSON_LINE")
                || line.starts_with("FORGED_QUERY_LINE")),
        "no caller text may start a log line of its own; captured:\n{output}",
    );
}

#[tokio::test]
async fn a_json_rejection_never_logs_the_value_a_client_sent() {
    const PASSWORD_SENT_AS_A_NUMBER: &str = "987654321012";
    let capture = capture();
    let app: Router = Router::new()
        .route(
            "/rejection/json-number",
            axum::routing::post(|body: AppJson<SignIn>| async move { body.into_inner().password }),
        )
        .layer(middleware::logging());
    let password_as_a_number = Request::builder()
        .method(Method::POST)
        .uri("/rejection/json-number")
        .header("content-type", "application/json")
        .body(Body::from(format!(
            r#"{{"password":{PASSWORD_SENT_AS_A_NUMBER}}}"#
        )))
        .expect("number-password request builds");

    let status = send(&app, password_as_a_number).await;

    assert_eq!(StatusCode::BAD_REQUEST, status);
    let output = capture.text();
    assert!(
        capture.has_line_with(&[
            "route=/rejection/json-number}",
            "AppJson rejected request body kind=JsonDataError status=422",
        ]) && !output.contains(PASSWORD_SENT_AS_A_NUMBER),
        "a password sent as a number is rejected by kind and never logged; captured:\n{output}",
    );
}

#[tokio::test]
async fn request_received_names_the_request_only_through_its_span() {
    let capture = capture();
    let app: Router = Router::new()
        .route(
            "/arrival/{id}",
            axum::routing::any(|| async { StatusCode::OK }),
        )
        .layer(middleware::logging());
    let oversized_method = Request::builder()
        .method(Method::from_bytes("M".repeat(300).as_bytes()).expect("a long token is a method"))
        .uri("/arrival/42")
        .body(Body::empty())
        .expect("extension-method request builds");

    let statuses = [
        send(&app, request("/arrival/41")).await,
        send(&app, oversized_method).await,
    ];

    assert_eq!([StatusCode::OK, StatusCode::OK], statuses);
    let output = capture.text();
    let arrivals: Vec<&str> = output
        .lines()
        .filter(|line| line.contains("request received") && line.contains("route=/arrival/{id}"))
        .collect();
    assert_eq!(
        2,
        arrivals.len(),
        "one arrival line per request; captured:\n{output}"
    );
    assert!(
        arrivals
            .iter()
            .all(|line| line.ends_with("cider_common::middleware: request received")),
        "an arrival line carries no fields beyond its span; captured:\n{output}",
    );
}

#[tokio::test]
async fn a_configuration_503_logs_at_info_and_never_at_error() {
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
    let route = "route=/configuration-503}";
    assert!(
        capture.has_line_with(&[
            " INFO ",
            route,
            "request rejected",
            "MARK_configuration_sentence"
        ]),
        "the rejection logs at INFO with its sentence; captured:\n{output}",
    );
    assert!(
        capture.has_line_with(&[" INFO ", route, "request completed", "status=503"]),
        "the completion logs at INFO; captured:\n{output}",
    );
    assert!(
        !output
            .lines()
            .any(|line| line.contains(route) && line.contains(" ERROR ")),
        "no line of a configuration 503 logs at ERROR; captured:\n{output}",
    );
}

const fn accept(kind: ProbeKind) -> StatusCode {
    match kind {
        ProbeKind::Movie => StatusCode::OK,
    }
}

fn capture() -> &'static LogCapture {
    LogCapture::global(&cider_common::tracing::default_filter_directives(
        "ciderd",
        &["cider_common=info"],
    ))
}

fn request(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .body(Body::empty())
        .expect("probe request builds")
}

async fn send(app: &Router, request: Request<Body>) -> StatusCode {
    app.clone()
        .oneshot(request)
        .await
        .expect("router answers the request")
        .status()
}
