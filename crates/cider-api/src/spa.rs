//! Single-page-app static-asset handler.

#[cfg(feature = "web-embedded")]
use std::borrow::Cow;

use axum::body::Body;
#[cfg(feature = "web-embedded")]
use axum::http::{HeaderValue, header};
use axum::http::{Response, StatusCode, Uri};
use axum::response::IntoResponse;
use cider_common::error::CiderError;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};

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

/// The gzip layer for the SPA fallback: compresses a web file for a client that
/// accepts it, SVG included, and leaves fonts, every other picture and JSON
/// errors as they are.
pub(crate) fn compression() -> CompressionLayer<impl Predicate> {
    const FONTS: NotForContentType = NotForContentType::const_new("font/woff2");
    const JSON_ERRORS: NotForContentType = NotForContentType::const_new("application/json");

    CompressionLayer::new().compress_when(DefaultPredicate::new().and(FONTS).and(JSON_ERRORS))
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
        .map(|file| build_asset_response(path, file.data, false))
        .or_else(|| match miss {
            // Path didn't match — fall back to index.html so the SPA can route.
            Miss::Index => <Assets as rust_embed::RustEmbed>::get(INDEX_PATH)
                .map(|index| build_asset_response(INDEX_PATH, index.data, true)),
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
fn build_asset_response(
    path: &str,
    body: Cow<'static, [u8]>,
    is_spa_fallback: bool,
) -> Response<Body> {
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
mod test;
