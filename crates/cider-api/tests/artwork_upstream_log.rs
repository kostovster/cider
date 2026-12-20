// A third-party host failing (archive.org answering `502`) is not cider's fault: it logs one WARN line naming the host, and nothing at ERROR, so a "0 ERROR" health gate stays green.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use cider_api::artwork::{ArtworkCache, get_artwork};
use cider_common::log_capture::LogCapture;
use cider_common::middleware;
use tempfile::TempDir;
use tower::ServiceExt as _;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn an_upstream_502_logs_one_warn_line_and_no_error() {
    const ROUTE: &str = "/MARK_upstream_502/artwork";
    let capture = capture();
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/cover.jpg"))
        .respond_with(ResponseTemplate::new(502))
        .expect(1)
        .mount(&upstream)
        .await;
    let dir = TempDir::new().expect("tempdir");

    let (status, body) = fetch(
        ArtworkCache::new(dir.path().to_path_buf()),
        ROUTE,
        &format!("{}/cover.jpg", upstream.uri()),
    )
    .await;

    assert_eq!(StatusCode::BAD_GATEWAY, status);
    assert!(
        body.contains(r#""code":"upstream""#),
        "the 502 keeps the upstream envelope; body: {body}",
    );
    let output = capture.text();
    let lines = route_lines(&output, ROUTE);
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
        "one WARN line per failed request; captured:\n{output}",
    );
    assert!(
        warns[0].contains(&upstream.address().to_string()) && warns[0].contains("502"),
        "the WARN line names the upstream host and its status; captured:\n{output}",
    );
}

#[tokio::test]
async fn a_transport_failure_logs_the_upstream_origin_and_not_its_path() {
    const ROUTE: &str = "/MARK_transport_failure/artwork";
    let capture = capture();
    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a free port");
    let address = closed.local_addr().expect("bound address");
    drop(closed);
    let dir = TempDir::new().expect("tempdir");

    let (status, _body) = fetch(
        ArtworkCache::new(dir.path().to_path_buf()),
        ROUTE,
        &format!("http://{address}/MARK_transport_path/cover.jpg?key=MARK_transport_secret"),
    )
    .await;

    assert_eq!(StatusCode::BAD_GATEWAY, status);
    let output = capture.text();
    let lines = route_lines(&output, ROUTE);
    let warns: Vec<&&str> = lines
        .iter()
        .filter(|line| line.contains(" WARN "))
        .collect();
    assert_eq!(
        1,
        warns.len(),
        "one WARN line per failed request; captured:\n{output}",
    );
    assert!(
        warns[0].contains(&address.to_string()),
        "the WARN line names the upstream origin; captured:\n{output}",
    );
    assert!(
        !output.contains("MARK_transport_path") && !output.contains("MARK_transport_secret"),
        "no line carries the upstream path or query; captured:\n{output}",
    );
}

#[tokio::test]
async fn a_cache_failure_still_logs_at_error() {
    const ROUTE: &str = "/MARK_cache_failure/artwork";
    let capture = capture();
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/poster.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"JPEGBYTES".to_vec()))
        .mount(&upstream)
        .await;
    let dir = TempDir::new().expect("tempdir");
    let data_dir = dir.path().join("not-a-directory");
    std::fs::write(&data_dir, b"").expect("a plain file blocks the cache dir");

    let (status, _body) = fetch(
        ArtworkCache::new(data_dir),
        ROUTE,
        &format!("{}/poster.jpg", upstream.uri()),
    )
    .await;

    assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, status);
    let output = capture.text();
    assert!(
        route_lines(&output, ROUTE)
            .iter()
            .any(|line| line.contains(" ERROR ")),
        "a failure inside cider still logs at ERROR; captured:\n{output}",
    );
}

async fn fetch(cache: ArtworkCache, route: &str, source: &str) -> (StatusCode, String) {
    let app: Router = Router::new()
        .route(route, axum::routing::get(get_artwork))
        .with_state(cache.admitting_any_upstream())
        .layer(middleware::logging());
    let mut uri = url::Url::parse("http://cider.test").expect("base url parses");
    uri.set_path(route);
    uri.query_pairs_mut().append_pair("url", source);
    let request = Request::builder()
        .uri(uri.as_str())
        .body(Body::empty())
        .expect("artwork request builds");
    let response = app.oneshot(request).await.expect("router answers");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn route_lines<'a>(output: &'a str, route: &str) -> Vec<&'a str> {
    let marker = format!("route={route}");
    output
        .lines()
        .filter(|line| line.contains(&marker))
        .collect()
}

fn capture() -> &'static LogCapture {
    LogCapture::global(&cider_common::tracing::default_filter_directives(
        "ciderd",
        &[],
    ))
}
