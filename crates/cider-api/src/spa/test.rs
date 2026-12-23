#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[cfg(feature = "web-embedded")]
use std::io::Read as _;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderName, Method, Request, Response, StatusCode, Uri, header};
use bytes::Bytes;
use cider_common::error::ErrorBody;
use tower::ServiceExt as _;

use crate::router::test_harness;

use super::{is_reserved, spa_embedded, spa_handler};

const GZIP: Option<&str> = Some("gzip");
#[cfg(feature = "web-embedded")]
const WITHOUT_GZIP: [Option<&str>; 4] = [None, Some("identity"), Some("br"), Some("gzip;q=0")];
#[cfg(feature = "web-embedded")]
const IMMUTABLE: Option<&str> = Some("public, max-age=31536000, immutable");

#[cfg(not(feature = "web-embedded"))]
#[test]
fn spa_not_embedded_without_feature() {
    assert!(
        !spa_embedded(),
        "without the web-embedded feature, no SPA is embedded",
    );
}

#[cfg(feature = "web-embedded")]
#[test]
fn spa_embedded_with_feature_and_bundle() {
    // The all-features build requires web/dist to exist, so the asset set
    // is non-empty and the detector reports the SPA as embedded.
    assert!(
        spa_embedded(),
        "with the web-embedded feature and a built web/dist, the SPA is embedded",
    );
}

#[tokio::test]
async fn unknown_api_path_answers_the_json_not_found_envelope() {
    for path in ["/api/nonexistent", "/api", "/ws/nope", "/health/x"] {
        let uri: Uri = path.parse().expect("uri");
        let resp = spa_handler(uri).await;
        assert_eq!(StatusCode::NOT_FOUND, resp.status(), "{path}");
        assert_eq!(
            Some("application/json"),
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            "{path} answers JSON like every other API error",
        );
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let error: ErrorBody = serde_json::from_slice(&body).expect("JSON error envelope");
        assert_eq!("not_found", error.code, "{path}");
    }
}

#[cfg(not(feature = "web-embedded"))]
#[tokio::test]
async fn unknown_path_returns_404_without_embed_feature() {
    let uri: Uri = "/some/route".parse().expect("uri");
    let resp = spa_handler(uri).await;
    assert_eq!(StatusCode::NOT_FOUND, resp.status());
}

#[cfg(feature = "web-embedded")]
#[tokio::test]
async fn unknown_path_falls_through_to_index_html_with_embed_feature() {
    // SPA fallback: an unmatched route MUST serve index.html so
    // deep links route correctly inside the SPA.
    let uri: Uri = "/admin/movies/12345".parse().expect("uri");
    let resp = spa_handler(uri).await;
    assert_eq!(StatusCode::OK, resp.status());
}

#[cfg(feature = "web-embedded")]
#[tokio::test]
async fn a_missing_asset_answers_404_instead_of_the_spa() {
    // A tab opened before a deploy asks for its old chunk names; an HTML page
    // in their place reads as a broken module, so the client could not tell
    // a stale build from a bug and reload.
    for path in [
        "/assets/command-palette-0ld0ld.js",
        "/assets/gone.css",
        "/assets",
    ] {
        let uri: Uri = path.parse().expect("uri");
        let resp = spa_handler(uri).await;
        assert_eq!(
            StatusCode::NOT_FOUND,
            resp.status(),
            "{path} names no embedded asset, so it 404s",
        );
        assert_ne!(
            Some("text/html"),
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            "{path} never answers the SPA's index.html",
        );
    }
}

#[cfg(feature = "web-embedded")]
#[tokio::test]
async fn a_page_path_sharing_the_assets_prefix_still_serves_the_spa() {
    let uri: Uri = "/assetsmanager".parse().expect("uri");
    let resp = spa_handler(uri).await;
    assert_eq!(
        StatusCode::OK,
        resp.status(),
        "/assetsmanager is not under /assets, so it is a deep link into the SPA",
    );
}

#[cfg(feature = "web-embedded")]
#[tokio::test]
async fn an_embedded_asset_is_served() {
    let asset = <super::embedded::Assets as rust_embed::RustEmbed>::iter()
        .find(|name| name.starts_with("assets/"))
        .expect("the built bundle holds files under assets/");
    let uri: Uri = format!("/{asset}").parse().expect("uri");
    let resp = spa_handler(uri).await;
    assert_eq!(
        StatusCode::OK,
        resp.status(),
        "{asset} is embedded, so it is served"
    );
}

#[cfg(feature = "web-embedded")]
#[tokio::test]
async fn the_retired_mcp_path_falls_through_to_index_html() {
    for path in ["/mcp", "/mcp/x"] {
        let uri: Uri = path.parse().expect("uri");
        let resp = spa_handler(uri).await;
        assert_eq!(
            StatusCode::OK,
            resp.status(),
            "{path} is no reserved prefix, so it serves the SPA like any unknown page",
        );
    }
}

#[cfg(feature = "web-embedded")]
#[tokio::test]
async fn unknown_api_path_404s_instead_of_serving_the_spa() {
    // An unmatched /api route must 404 — never the SPA. An API client
    // hitting a typo'd endpoint expects an error, not an HTML page.
    for path in ["/api/does-not-exist", "/ws/nope", "/ready/x", "/health/x"] {
        let uri: Uri = path.parse().expect("uri");
        let resp = spa_handler(uri).await;
        assert_eq!(
            StatusCode::NOT_FOUND,
            resp.status(),
            "{path} must 404, not fall through to the SPA",
        );
    }
}

#[cfg(feature = "web-embedded")]
#[tokio::test]
async fn a_web_file_asked_for_without_gzip_is_its_embedded_bytes() {
    let (app, _storage, _dir) = test_harness::router().await;
    for name in <super::embedded::Assets as rust_embed::RustEmbed>::iter() {
        let cache = if name == super::INDEX_PATH {
            Some("no-cache")
        } else {
            IMMUTABLE
        };
        for accepted in WITHOUT_GZIP {
            let resp = answer(&app, Method::GET, &format!("/{name}"), accepted).await;
            assert_eq!(StatusCode::OK, resp.status(), "{name} for {accepted:?}");
            assert_eq!(
                [
                    None,
                    cache,
                    Some(embedded(&name).len().to_string().as_str())
                ],
                [
                    header_of(&resp, header::CONTENT_ENCODING),
                    header_of(&resp, header::CACHE_CONTROL),
                    header_of(&resp, header::CONTENT_LENGTH),
                ],
                "{name} for {accepted:?} states its cache rule and its whole length",
            );
            assert!(
                embedded(&name) == *resp.body(),
                "{name} for {accepted:?} is the embedded file",
            );
        }
    }
}

#[cfg(feature = "web-embedded")]
#[tokio::test]
async fn a_web_file_asked_for_with_gzip_decodes_to_its_embedded_bytes() {
    let (app, _storage, _dir) = test_harness::router().await;
    let script = asset_ending(".js");
    let stylesheet = asset_ending(".css");
    let icon = asset_ending(".svg");
    for (path, name, content_type, cache) in [
        (
            format!("/{script}"),
            script.as_str(),
            "text/javascript",
            IMMUTABLE,
        ),
        (
            format!("/{stylesheet}"),
            stylesheet.as_str(),
            "text/css",
            IMMUTABLE,
        ),
        (
            format!("/{icon}"),
            icon.as_str(),
            "image/svg+xml",
            IMMUTABLE,
        ),
        (
            "/".to_owned(),
            super::INDEX_PATH,
            "text/html",
            Some("no-cache"),
        ),
        (
            "/admin/movies/12345".to_owned(),
            super::INDEX_PATH,
            "text/html",
            Some("no-cache"),
        ),
    ] {
        let resp = answer(&app, Method::GET, &path, GZIP).await;
        assert_eq!(StatusCode::OK, resp.status(), "{path}");
        assert_eq!(
            [
                GZIP,
                Some("accept-encoding"),
                None,
                Some(content_type),
                cache
            ],
            [
                header_of(&resp, header::CONTENT_ENCODING),
                header_of(&resp, header::VARY),
                header_of(&resp, header::CONTENT_LENGTH),
                header_of(&resp, header::CONTENT_TYPE),
                header_of(&resp, header::CACHE_CONTROL),
            ],
            "{path} is compressed and keeps its type and cache rule",
        );
        assert!(
            resp.body().len() < embedded(name).len(),
            "{path} is smaller on the wire than {name}",
        );
        assert!(
            embedded(name) == gunzipped(resp.body()),
            "{path} decodes to {name}",
        );
    }
}

#[cfg(feature = "web-embedded")]
#[tokio::test]
async fn a_font_or_png_is_never_compressed_again() {
    let (app, _storage, _dir) = test_harness::router().await;
    for name in [asset_ending(".woff2"), asset_ending(".png")] {
        let resp = answer(&app, Method::GET, &format!("/{name}"), GZIP).await;
        assert_eq!(StatusCode::OK, resp.status(), "{name}");
        assert_eq!(
            [None, IMMUTABLE],
            [
                header_of(&resp, header::CONTENT_ENCODING),
                header_of(&resp, header::CACHE_CONTROL),
            ],
            "{name} is compressed by its own format already",
        );
        assert!(
            embedded(&name) == *resp.body(),
            "{name} is the embedded file"
        );
    }
}

#[cfg(feature = "web-embedded")]
#[tokio::test]
async fn a_head_request_answers_as_its_get_without_a_body() {
    let (app, _storage, _dir) = test_harness::router().await;
    let script = format!("/{}", asset_ending(".js"));
    for path in [script.as_str(), "/", "/admin/movies/12345"] {
        for accepted in [None, GZIP] {
            let get = answer(&app, Method::GET, path, accepted).await;
            let head = answer(&app, Method::HEAD, path, accepted).await;
            assert_eq!(
                (get.status(), get.headers()),
                (head.status(), head.headers()),
                "HEAD {path} for {accepted:?} states what its GET states",
            );
            assert!(
                head.body().is_empty(),
                "HEAD {path} for {accepted:?} has no body",
            );
        }
    }
}

#[tokio::test]
async fn an_api_answer_is_never_compressed() {
    let (app, _storage, _dir) = test_harness::router().await;
    for (path, status) in [
        ("/api/openapi.json", StatusCode::OK),
        ("/api/movies", StatusCode::UNAUTHORIZED),
        ("/api/nonexistent", StatusCode::NOT_FOUND),
        ("/ws/nope", StatusCode::NOT_FOUND),
        ("/health", StatusCode::OK),
        ("/ready", StatusCode::OK),
    ] {
        let resp = answer(&app, Method::GET, path, GZIP).await;
        assert_eq!(status, resp.status(), "{path}");
        assert_eq!(
            [None, Some("application/json")],
            [
                header_of(&resp, header::CONTENT_ENCODING),
                header_of(&resp, header::CONTENT_TYPE),
            ],
            "{path} answers plain JSON",
        );
        assert!(
            serde_json::from_slice::<serde_json::Value>(resp.body()).is_ok(),
            "{path} answers JSON as it is on the wire",
        );
    }
}

#[test]
fn reserved_prefix_matching_is_segment_aware() {
    assert!(is_reserved("/api"));
    assert!(is_reserved("/api/movies"));
    assert!(is_reserved("/ws"));
    assert!(is_reserved("/health"));
    assert!(is_reserved("/ready"));
    // A SPA route that merely shares a prefix string is NOT reserved.
    assert!(!is_reserved("/apidocs"));
    assert!(!is_reserved("/mcp"));
    assert!(!is_reserved("/admin/movies"));
    assert!(!is_reserved("/"));
}

async fn answer(
    app: &Router,
    method: Method,
    path: &str,
    accepted: Option<&str>,
) -> Response<Bytes> {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(encoding) = accepted {
        request = request.header(header::ACCEPT_ENCODING, encoding);
    }
    let (parts, body) = app
        .clone()
        .oneshot(request.body(Body::empty()).expect("request"))
        .await
        .expect("the router answers")
        .into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.expect("body");
    Response::from_parts(parts, body)
}

fn header_of(resp: &Response<Bytes>, name: HeaderName) -> Option<&str> {
    resp.headers()
        .get(name)
        .map(|value| value.to_str().expect("a text header"))
}

#[cfg(feature = "web-embedded")]
fn asset_ending(extension: &str) -> String {
    <super::embedded::Assets as rust_embed::RustEmbed>::iter()
        .find(|name| name.ends_with(extension))
        .expect("the built bundle holds a file of this type")
        .into_owned()
}

#[cfg(feature = "web-embedded")]
fn embedded(name: &str) -> Vec<u8> {
    <super::embedded::Assets as rust_embed::RustEmbed>::get(name)
        .expect("the bundle holds the file")
        .data
        .into_owned()
}

#[cfg(feature = "web-embedded")]
fn gunzipped(body: &[u8]) -> Vec<u8> {
    let mut plain = Vec::new();
    flate2::read::GzDecoder::new(body)
        .read_to_end(&mut plain)
        .expect("a whole gzip stream");
    plain
}
