//! Request extractors for every API handler.

use std::marker::PhantomData;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts, Query, Request};
use axum::http::request::Parts;
use serde::de::DeserializeOwned;

use crate::error::CiderError;
use crate::redact;

const INVALID_BODY: &str = "invalid request body";
const INVALID_QUERY: &str = "invalid query parameters";

/// JSON request-body extractor that returns [`CiderError::BadRequest`]
/// instead of Axum's default plain-text rejection. Use everywhere a
/// handler accepts a JSON body.
#[derive(Debug)]
pub struct AppJson<T>(pub T, PhantomData<T>);

impl<T> AppJson<T> {
    /// Construct directly (mostly for tests).
    pub const fn new(value: T) -> Self {
        Self(value, PhantomData)
    }

    /// Unwrap the inner value, discarding the marker.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<S, T> FromRequest<S> for AppJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
    axum::Json<T>: FromRequest<S, Rejection = JsonRejection>,
{
    type Rejection = CiderError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match axum::Json::<T>::from_request(req, state).await {
            Ok(axum::Json(value)) => Ok(Self(value, PhantomData)),
            Err(rej) => {
                // Only the rejection's kind: serde's text quotes the value it
                // got, which can be a password sent as a number.
                tracing::info!(
                    kind = %json_rejection_kind(&rej),
                    status = rej.status().as_u16(),
                    "AppJson rejected request body"
                );
                Err(CiderError::BadRequest(INVALID_BODY.to_owned()))
            }
        }
    }
}

const fn json_rejection_kind(rejection: &JsonRejection) -> &'static str {
    match rejection {
        JsonRejection::JsonDataError(_) => "JsonDataError",
        JsonRejection::JsonSyntaxError(_) => "JsonSyntaxError",
        JsonRejection::MissingJsonContentType(_) => "MissingJsonContentType",
        JsonRejection::BytesRejection(_) => "BytesRejection",
        // `JsonRejection` is `#[non_exhaustive]`.
        _ => "unknown",
    }
}

/// Query-string extractor that returns [`CiderError::BadRequest`] instead of
/// Axum's default plain-text rejection.
///
/// Use everywhere a handler reads typed query parameters, so a missing or
/// malformed one answers in the same error envelope as every other failure.
#[derive(Debug)]
pub struct AppQuery<T>(pub T, PhantomData<T>);

impl<T> AppQuery<T> {
    /// Construct directly (mostly for tests).
    pub const fn new(value: T) -> Self {
        Self(value, PhantomData)
    }

    /// Unwrap the inner value, discarding the marker.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<S, T> FromRequestParts<S> for AppQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
    Query<T>: FromRequestParts<S, Rejection = QueryRejection>,
{
    type Rejection = CiderError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(Self(value, PhantomData)),
            Err(rej) => {
                // The detailed rejection repeats decoded caller text (a `%0A`
                // arrives as a line break), so it is logged escaped and
                // bounded, at info, rather than echoed to the wire.
                tracing::info!(
                    rejection = %redact::log_excerpt(&rej.body_text()),
                    "AppQuery rejected query string"
                );
                Err(CiderError::BadRequest(INVALID_QUERY.to_owned()))
            }
        }
    }
}

#[cfg(test)]
mod test {
    mod app_json {
        #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
        use crate::api::AppJson;
        use crate::error::CiderError;
        use axum::Router;
        use axum::body::Body;
        use axum::http::{Request, StatusCode, header};
        use axum::routing::post;
        use serde::Deserialize;
        use tower::ServiceExt;

        #[derive(Debug, Deserialize)]
        struct Payload {
            n: u32,
        }

        async fn handler(AppJson(p, _): AppJson<Payload>) -> String {
            p.n.to_string()
        }

        async fn handler_returns_error(_p: AppJson<Payload>) -> Result<String, CiderError> {
            Ok("unreachable".to_owned())
        }

        #[tokio::test]
        async fn valid_json_body_deserialises_and_returns_inner() {
            let app: Router = Router::new().route("/", post(handler));
            let req = Request::builder()
                .method("POST")
                .uri("/")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"n":7}"#))
                .expect("build request");
            let resp = app.oneshot(req).await.expect("response");
            assert_eq!(StatusCode::OK, resp.status());
            let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body");
            assert_eq!("7", std::str::from_utf8(&body).expect("utf-8"));
        }

        #[tokio::test]
        async fn malformed_json_body_yields_bad_request_envelope() {
            let app: Router = Router::new().route("/", post(handler_returns_error));
            let req = Request::builder()
                .method("POST")
                .uri("/")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("not json"))
                .expect("build request");
            let resp = app.oneshot(req).await.expect("response");
            assert_eq!(StatusCode::BAD_REQUEST, resp.status());
            let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body");
            let text = std::str::from_utf8(&body).expect("utf-8");
            assert!(text.contains(r#""code":"bad_request""#));
        }
    }

    mod app_query {
        #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
        use crate::api::AppQuery;
        use crate::error::CiderError;
        use axum::Router;
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use axum::routing::get;
        use serde::Deserialize;
        use tower::ServiceExt;

        #[derive(Debug, Deserialize)]
        struct Params {
            start: String,
        }

        async fn handler(AppQuery(p, _): AppQuery<Params>) -> String {
            p.start
        }

        async fn handler_returns_error(_p: AppQuery<Params>) -> Result<String, CiderError> {
            Ok("unreachable".to_owned())
        }

        async fn status_and_body(uri: &str) -> (StatusCode, String) {
            let app: Router = Router::new().route("/", get(handler_returns_error));
            let req = Request::builder()
                .uri(uri)
                .body(Body::empty())
                .expect("build request");
            let resp = app.oneshot(req).await.expect("response");
            let status = resp.status();
            let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body");
            let text = std::str::from_utf8(&body).expect("utf-8").to_owned();
            (status, text)
        }

        #[tokio::test]
        async fn valid_query_string_deserialises_and_returns_inner() {
            let app: Router = Router::new().route("/", get(handler));
            let req = Request::builder()
                .uri("/?start=2026-07-01T00:00:00Z")
                .body(Body::empty())
                .expect("build request");
            let resp = app.oneshot(req).await.expect("response");
            assert_eq!(StatusCode::OK, resp.status());
            let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body");
            assert_eq!(
                "2026-07-01T00:00:00Z",
                std::str::from_utf8(&body).expect("utf-8")
            );
        }

        #[tokio::test]
        async fn missing_required_parameter_yields_bad_request_envelope() {
            let (status, text) = status_and_body("/").await;
            assert_eq!(StatusCode::BAD_REQUEST, status);
            assert!(text.contains(r#""code":"bad_request""#));
        }

        #[tokio::test]
        async fn rejection_relays_the_generic_message_not_serdes_text() {
            let (_status, text) = status_and_body("/?unexpected=%3Cscript%3E").await;
            assert!(
                text.contains("invalid query parameters"),
                "expected the generic message, got {text}"
            );
            assert!(
                !text.contains("missing field"),
                "serde's rejection text reached the wire: {text}"
            );
        }
    }
}
