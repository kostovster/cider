//! Axum middleware primitives: the request logging layer, applied once at the
//! router root.

use std::fmt;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{MatchedPath, Request};
use axum::http::{Response, StatusCode};
use tower_http::classify::{
    ClassifiedResponse, ClassifyResponse, NeverClassifyEos, ServerErrorsAsFailures,
    ServerErrorsFailureClass, SharedClassifier,
};
use tower_http::trace::{DefaultOnBodyChunk, DefaultOnEos, DefaultOnFailure, TraceLayer};
use tracing::Span;

use crate::error::NotCiderFailure;
use crate::redact;

const MAX_LOGGED_PATH_CHARS: usize = 256;
const MAX_LOGGED_METHOD_CHARS: usize = 16;

type SpanMaker = fn(&Request<Body>) -> Span;
type RequestLogger = fn(&Request<Body>, &Span);
type ResponseLogger = fn(&Response<Body>, Duration, &Span);

/// Configured `tower_http` `TraceLayer` for Axum routers.
pub type LoggingLayer = TraceLayer<
    SharedClassifier<CiderServerErrorsAsFailures>,
    SpanMaker,
    RequestLogger,
    ResponseLogger,
    DefaultOnBodyChunk,
    DefaultOnEos,
    DefaultOnFailure,
>;

/// Logging-trace layer for Axum routers.
///
/// Each request's events sit in a `request{method, route}` span: `route` is the
/// matched template, else the path with its query redacted (the method cut to
/// 16 characters, the path to 256). Completion logs at `error` for a 5xx cider
/// caused, else at `info`. Apply once with `Router::layer` after the routes and
/// the fallback.
pub fn logging() -> LoggingLayer {
    let make_span: SpanMaker = request_span;
    // The arrival line repeats nothing from the request: the enclosing span
    // already names it by capped method and route, and the raw path would add
    // only client-chosen text and ids.
    let on_request: RequestLogger = |_request: &Request<Body>, _span: &Span| {
        tracing::info!("request received");
    };
    let on_response: ResponseLogger = |resp: &Response<Body>, latency: Duration, _span: &Span| {
        let status = resp.status();
        let latency_ms = latency.as_millis();
        log_response(status, latency_ms, is_not_cider_failure(resp));
    };
    TraceLayer::new(SharedClassifier::new(CiderServerErrorsAsFailures))
        .make_span_with(make_span)
        .on_request(on_request)
        .on_response(on_response)
}

// ERROR-level although every request opens one: cider's fmt layer prints no
// span events, so the level only decides whether the span's fields reach the
// lines inside it, and the default filter passes this crate at WARN and above.
// An INFO span would be dropped, and the route with it, from exactly the 5xx
// lines it exists for.
fn request_span(req: &Request<Body>) -> Span {
    let route = req.extensions().get::<MatchedPath>().map_or_else(
        || {
            let path = redact::redact_url_for_display(&req.uri().to_string());
            redact::bounded_log_text(&path, MAX_LOGGED_PATH_CHARS)
        },
        |matched| matched.as_str().to_owned(),
    );
    let method = redact::bounded_log_text(req.method().as_str(), MAX_LOGGED_METHOD_CHARS);
    tracing::error_span!("request", %method, %route)
}

/// [`ServerErrorsAsFailures`], except that a 5xx that is no failure of cider's
/// is a success.
///
/// A [`crate::error::ThirdPartyFailure`]'s `502` and a configuration `503`
/// ([`crate::error::CiderError::Unavailable`]) add no `response failed` line at
/// ERROR.
#[derive(Clone, Copy, Debug, Default)]
pub struct CiderServerErrorsAsFailures;

impl ClassifyResponse for CiderServerErrorsAsFailures {
    type FailureClass = ServerErrorsFailureClass;
    type ClassifyEos = NeverClassifyEos<ServerErrorsFailureClass>;

    fn classify_response<B>(
        self,
        res: &Response<B>,
    ) -> ClassifiedResponse<Self::FailureClass, Self::ClassifyEos> {
        if is_not_cider_failure(res) {
            ClassifiedResponse::Ready(Ok(()))
        } else {
            ServerErrorsAsFailures::new().classify_response(res)
        }
    }

    fn classify_error<E>(self, error: &E) -> Self::FailureClass
    where
        E: fmt::Display + 'static,
    {
        ServerErrorsAsFailures::new().classify_error(error)
    }
}

fn is_not_cider_failure<B>(res: &Response<B>) -> bool {
    res.extensions().get::<NotCiderFailure>().is_some()
}

fn log_response(status: StatusCode, latency_ms: u128, not_cider_failure: bool) {
    if status.is_server_error() && !not_cider_failure {
        tracing::error!(status = %status, latency_ms, "request completed");
    } else {
        tracing::info!(status = %status, latency_ms, "request completed");
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::logging;
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use tower::ServiceExt;

    #[tokio::test]
    async fn logging_layer_does_not_block_or_alter_responses() {
        let app: Router = Router::new()
            .route("/ok", get(|| async { "ok" }))
            .route(
                "/err",
                get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "boom") }),
            )
            .layer(logging());

        let ok = app
            .clone()
            .oneshot(Request::builder().uri("/ok").body(Body::empty()).unwrap())
            .await
            .expect("ok response");
        assert_eq!(StatusCode::OK, ok.status());

        let err = app
            .oneshot(Request::builder().uri("/err").body(Body::empty()).unwrap())
            .await
            .expect("err response");
        assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, err.status());
    }

    #[tokio::test]
    async fn logging_layer_does_not_block_or_alter_4xx_responses() {
        let app: Router = Router::new()
            .route("/bad", get(|| async { (StatusCode::BAD_REQUEST, "nope") }))
            .layer(logging());

        let resp = app
            .oneshot(Request::builder().uri("/bad").body(Body::empty()).unwrap())
            .await
            .expect("bad-request response");
        assert_eq!(StatusCode::BAD_REQUEST, resp.status());
    }
}
