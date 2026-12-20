//! Single-page-app static-asset handler.

use axum::body::Body;
#[cfg(feature = "web-embedded")]
use axum::http::{HeaderValue, header};
use axum::http::{Response, StatusCode, Uri};
use axum::response::IntoResponse;
use cider_common::error::CiderError;

#[cfg(feature = "web-embedded")]
mod embedded;

const INDEX_PATH: &str = "index.html";
const PATH_SEP: char = '/';
const NOT_FOUND_BODY: &str = "not found";
// Path prefixes the SPA fallback must never swallow. An unmatched request
// under one of these is a real 404 (a typo'd or removed API/infra route),
// not a deep link into the SPA — serving `index.html` here would hand HTML
// to an API client. The reserved routes themselves (`/api/version`, `/ws`,
// `/health`, `/ready`) are registered before the
// fallback and never reach this handler; only *unmatched* paths under these
// prefixes do, and they must 404.
const RESERVED_PREFIXES: [&str; 4] = ["/api", "/ws", "/health", "/ready"];
// The build's own file directory. A file missing there is a chunk an open tab
// still names after a deploy; an HTML page in its place reads as a broken
// module, so the client could not tell a stale build from a bug.
const ASSETS_PREFIX: &str = "/assets";
#[cfg(feature = "web-embedded")]
const CACHE_CONTROL_IMMUTABLE: &str = "public, max-age=31536000, immutable";
#[cfg(feature = "web-embedded")]
const CACHE_CONTROL_NO_CACHE: &str = "no-cache";

// What answers a path the embedded bundle does not hold.
#[derive(Clone, Copy)]
enum Miss {
    Index,
    NotFound,
}

/// Whether the SPA bundle is actually embedded in this binary.
///
/// `true` only when the `web-embedded` feature is active *and* the rust-embed
/// asset store carries at least one file.
#[must_use]
pub fn spa_embedded() -> bool {
    embedded_assets_present()
}

#[cfg(feature = "web-embedded")]
fn embedded_assets_present() -> bool {
    <self::embedded::Assets as rust_embed::RustEmbed>::iter()
        .next()
        .is_some()
}

#[cfg(not(feature = "web-embedded"))]
const fn embedded_assets_present() -> bool {
    false
}

/// Axum fallback handler: serves the embedded SPA file at the request path.
///
/// An unknown path serves `index.html` (deep links), except under `/api`, `/ws`,
/// `/health` and `/ready`, which answer the JSON `not_found` envelope, and under
/// `/assets`, where a missing file is a plain 404.
// allow-reason: axum handlers must be async even when the body is sync.
#[allow(clippy::unused_async)]
pub async fn spa_handler(uri: Uri) -> Response<Body> {
    let path = uri.path();
    if is_reserved(path) {
        return CiderError::NotFound.into_response();
    }
    let trimmed = path.trim_start_matches(PATH_SEP);
    let resolved = if trimmed.is_empty() {
        INDEX_PATH
    } else {
        trimmed
    };
    let miss = if is_under(path, ASSETS_PREFIX) {
        Miss::NotFound
    } else {
        Miss::Index
    };
    serve(resolved, miss)
}

// Matches the prefix on a path-segment boundary, so `/apixyz` is not under
// `/api` while `/api` and `/api/...` both are.
fn is_under(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(PATH_SEP))
}

fn is_reserved(path: &str) -> bool {
    RESERVED_PREFIXES
        .iter()
        .any(|prefix| is_under(path, prefix))
}

#[cfg(feature = "web-embedded")]
fn serve(path: &str, miss: Miss) -> Response<Body> {
    use self::embedded::Assets;
    <Assets as rust_embed::RustEmbed>::get(path)
        .map(|file| build_asset_response(path, file.data.into_owned(), false))
        .or_else(|| match miss {
            // Path didn't match — fall back to index.html so the SPA can route.
            Miss::Index => <Assets as rust_embed::RustEmbed>::get(INDEX_PATH)
                .map(|index| build_asset_response(INDEX_PATH, index.data.into_owned(), true)),
            Miss::NotFound => None,
        })
        .unwrap_or_else(not_found)
}

#[cfg(not(feature = "web-embedded"))]
fn serve(_path: &str, _miss: Miss) -> Response<Body> {
    // Without the embedded bundle, the dev workflow expects Vite on
    // port 5173 to handle the SPA; the server returns 404 here so
    // accidental production deploys without the feature flag are loud.
    not_found()
}

#[cfg(feature = "web-embedded")]
fn build_asset_response(path: &str, body: Vec<u8>, is_spa_fallback: bool) -> Response<Body> {
    let mime_guess_result = mime_guess::from_path(path).first_or_octet_stream();
    let mime = mime_guess_result.essence_str();
    let cache = if is_spa_fallback || path == INDEX_PATH {
        CACHE_CONTROL_NO_CACHE
    } else {
        CACHE_CONTROL_IMMUTABLE
    };
    let mut resp = Response::new(Body::from(body));
    match HeaderValue::from_str(mime) {
        Ok(v) => {
            resp.headers_mut().insert(header::CONTENT_TYPE, v);
        }
        Err(e) => tracing::warn!(mime, error = %e, "invalid mime as HeaderValue"),
    }
    match HeaderValue::from_str(cache) {
        Ok(v) => {
            resp.headers_mut().insert(header::CACHE_CONTROL, v);
        }
        Err(e) => tracing::warn!(cache, error = %e, "invalid cache directive as HeaderValue"),
    }
    resp
}

fn not_found() -> Response<Body> {
    (StatusCode::NOT_FOUND, NOT_FOUND_BODY).into_response()
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{is_reserved, spa_embedded, spa_handler};
    use axum::http::{StatusCode, Uri, header};
    use cider_common::error::ErrorBody;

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
}
