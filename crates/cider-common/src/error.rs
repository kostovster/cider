//! `CiderError` — the typed cross-crate error.
//!
//! Returned by every orchestrator and handler. Implements
//! `axum::response::IntoResponse` so handlers can `?`-bubble it
//! directly and the framework renders a uniform JSON error envelope.

use std::error::Error as _;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use thiserror::Error;

use crate::redact;

pub(crate) const CODE_BAD_REQUEST: &str = "bad_request";
pub(crate) const CODE_LOCAL_NETWORK_REFUSED: &str = "local_network_refused";
pub(crate) const CODE_UNAUTHORIZED: &str = "unauthorized";
pub(crate) const CODE_FORBIDDEN: &str = "forbidden";
pub(crate) const CODE_NOT_FOUND: &str = "not_found";
pub(crate) const CODE_METHOD_NOT_ALLOWED: &str = "method_not_allowed";
pub(crate) const CODE_CONFLICT: &str = "conflict";
pub(crate) const CODE_UNPROCESSABLE: &str = "unprocessable";
pub(crate) const CODE_RATE_LIMITED: &str = "rate_limited";
pub(crate) const CODE_UPSTREAM: &str = "upstream";
pub(crate) const CODE_NO_ANSWER: &str = "no_answer";
pub(crate) const CODE_UNAVAILABLE: &str = "unavailable";
pub(crate) const CODE_TIMED_OUT: &str = "timeout";
pub(crate) const CODE_INTERNAL: &str = "internal";

const INTERNAL_PUBLIC_MESSAGE: &str = "internal server error";
const UPSTREAM_PUBLIC_MESSAGE: &str = "an upstream service failed";
const TIMED_OUT_PUBLIC_MESSAGE: &str = "the request took too long and was cut off; what it \
    started may still finish, so reload to see its result";

/// Wire-format error envelope.
#[derive(Debug, Serialize, serde::Deserialize)]
pub struct ErrorBody {
    /// Stable machine-readable error code (e.g. `not_found`, `bad_request`).
    pub code: String,
    /// Human-readable description.
    pub message: String,
}

/// Cross-crate error type. Variants map 1:1 to an HTTP status code via
/// [`CiderError::status`]; downstream sub-errors `From`-convert into one
/// of these variants.
#[derive(Debug, Error)]
pub enum CiderError {
    /// 400 — caller sent malformed input.
    #[error("bad request: {0}")]
    BadRequest(String),

    /// 400 — the address is on this machine or the home network, and only the
    /// operator's local-network switch keeps cider from it.
    #[error("local network refused: {0}")]
    LocalNetworkRefused(String),

    /// 401 — caller is not authenticated.
    #[error("unauthorized")]
    Unauthorized,

    /// 403 — caller is authenticated but not permitted.
    #[error("forbidden")]
    Forbidden,

    /// 404 — target entity does not exist.
    #[error("not found")]
    NotFound,

    /// 405 — the route exists but does not take this method.
    #[error("method not allowed")]
    MethodNotAllowed,

    /// 409 — request conflicts with current state (e.g. duplicate).
    #[error("conflict: {0}")]
    Conflict(String),

    /// 422 — semantically invalid payload (validation failed).
    #[error("unprocessable: {0}")]
    Unprocessable(String),

    /// 429 — caller is being rate limited.
    #[error("rate limited")]
    RateLimited,

    /// 502 — an upstream dependency returned an error or unparseable response.
    #[error("upstream: {0}")]
    Upstream(String),

    /// 504 — a service of the operator's the request needs did not answer in
    /// time. The sentence names it and reaches the wire verbatim.
    #[error("no answer: {0}")]
    NoAnswer(String),

    /// 503 — a configuration refusal: the surface is disabled until the
    /// operator configures it. The message is a constant operator sentence
    /// naming the setting to configure, and it reaches the wire verbatim. It
    /// logs at INFO, like a 4xx, and is no failure of cider's, so it never
    /// stands for an outage: a store, pool or dependency that fails is
    /// [`Self::Internal`] or [`Self::Upstream`].
    #[error("unavailable: {0}")]
    Unavailable(&'static str),

    /// 503 — the request ran past the server's time limit and was cut off;
    /// work it started on a task of its own may still finish.
    #[error("timed out")]
    TimedOut,

    /// 500 — unexpected error. Carries a string for the log; the wire
    /// response uses a fixed generic message to avoid leaking internals.
    #[error("internal: {0}")]
    Internal(String),

    /// 500 — a JSON value cider stores did not decode, or would not encode.
    /// Answers as [`Self::Internal`] does; the log names `what` and the error.
    #[error("internal: {what}")]
    StoredData {
        /// Which value, and what went wrong with it.
        what: &'static str,
        #[source]
        source: serde_json::Error,
    },
}

impl CiderError {
    /// HTTP status code for this error variant.
    #[must_use]
    pub const fn status(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) | Self::LocalNetworkRefused(_) => StatusCode::BAD_REQUEST,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Unprocessable(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::Upstream(_) => StatusCode::BAD_GATEWAY,
            Self::NoAnswer(_) => StatusCode::GATEWAY_TIMEOUT,
            Self::Unavailable(_) | Self::TimedOut => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal(_) | Self::StoredData { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// Stable machine-readable code for the JSON `code` field.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::BadRequest(_) => CODE_BAD_REQUEST,
            Self::LocalNetworkRefused(_) => CODE_LOCAL_NETWORK_REFUSED,
            Self::Unauthorized => CODE_UNAUTHORIZED,
            Self::Forbidden => CODE_FORBIDDEN,
            Self::NotFound => CODE_NOT_FOUND,
            Self::MethodNotAllowed => CODE_METHOD_NOT_ALLOWED,
            Self::Conflict(_) => CODE_CONFLICT,
            Self::Unprocessable(_) => CODE_UNPROCESSABLE,
            Self::RateLimited => CODE_RATE_LIMITED,
            Self::Upstream(_) => CODE_UPSTREAM,
            Self::NoAnswer(_) => CODE_NO_ANSWER,
            Self::Unavailable(_) => CODE_UNAVAILABLE,
            Self::TimedOut => CODE_TIMED_OUT,
            Self::Internal(_) | Self::StoredData { .. } => CODE_INTERNAL,
        }
    }

    /// Wire-safe message for the JSON `message` field: the inner sentence of a
    /// variant that carries one for the caller, the fixed `Display` text of a
    /// bare 4xx variant, and a fixed message for [`Self::Internal`],
    /// [`Self::StoredData`], [`Self::Upstream`] and [`Self::TimedOut`], whose
    /// inner detail never reaches the wire.
    #[must_use]
    pub fn public_message(&self) -> String {
        match self {
            Self::BadRequest(message)
            | Self::LocalNetworkRefused(message)
            | Self::Conflict(message)
            | Self::Unprocessable(message)
            | Self::NoAnswer(message) => message.clone(),
            Self::Unavailable(message) => (*message).to_owned(),
            Self::Internal(_) | Self::StoredData { .. } => INTERNAL_PUBLIC_MESSAGE.to_owned(),
            Self::Upstream(_) => UPSTREAM_PUBLIC_MESSAGE.to_owned(),
            Self::TimedOut => TIMED_OUT_PUBLIC_MESSAGE.to_owned(),
            Self::Unauthorized
            | Self::Forbidden
            | Self::NotFound
            | Self::MethodNotAllowed
            | Self::RateLimited => self.to_string(),
        }
    }

    /// Whether this refuses the request, a `4xx` or a [`Self::Unavailable`],
    /// rather than reports a failure.
    #[must_use]
    pub fn is_refusal(&self) -> bool {
        self.status().is_client_error() || matches!(self, Self::Unavailable(_))
    }

    /// The text a log line names this error by: its message, then each
    /// source's, joined by `: `, escaped and length-bounded.
    #[must_use]
    pub fn log_text(&self) -> String {
        let text = std::iter::once(self.to_string())
            .chain(
                std::iter::successors(self.source(), |&cause| cause.source())
                    .map(ToString::to_string),
            )
            .collect::<Vec<_>>()
            .join(": ");
        redact::log_excerpt(&text)
    }
}

impl IntoResponse for CiderError {
    fn into_response(self) -> Response {
        let status = self.status();
        let unconfigured = matches!(self, Self::Unavailable(_));
        // A 5xx cider caused logs at error. A 4xx is the caller's doing and a
        // disabled surface waits on the operator; any client can drive either
        // at will, so both log at info, below the production default filter.
        if self.is_refusal() {
            tracing::info!(
                code = self.code(),
                error = %self.log_text(),
                "request rejected"
            );
        } else {
            tracing::error!(
                code = self.code(),
                error = %self.log_text(),
                "request failed"
            );
        }
        let body = ErrorBody {
            code: self.code().to_owned(),
            message: self.public_message(),
        };
        let mut response = (status, Json(body)).into_response();
        if unconfigured {
            response.extensions_mut().insert(NotCiderFailure);
        }
        response
    }
}

/// A `502` a third-party host caused, not cider.
///
/// The host cider fetched from on the caller's behalf failed or answered an
/// error, so nothing in cider is wrong. It answers the same `upstream` envelope
/// as [`CiderError::Upstream`], but logs once at WARN and marks the response so
/// [`crate::middleware::logging`] logs its completion at INFO and does not
/// count it as a failure.
#[derive(Debug)]
pub struct ThirdPartyFailure {
    origin: String,
    error: String,
}

impl ThirdPartyFailure {
    /// The failure of the host `url` names, for the reason `error`. Only the
    /// origin of `url` is kept.
    #[must_use]
    pub fn new(url: &str, error: impl Into<String>) -> Self {
        Self {
            origin: redact::redact_url_to_origin(url),
            error: error.into(),
        }
    }
}

/// Response extension marking a 5xx as no failure of cider's: a
/// [`ThirdPartyFailure`] or a [`CiderError::Unavailable`].
/// [`crate::middleware::logging`] completes it at INFO and adds no `response
/// failed` line.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NotCiderFailure;

impl IntoResponse for ThirdPartyFailure {
    fn into_response(self) -> Response {
        tracing::warn!(
            upstream = %self.origin,
            error = %redact::log_excerpt(&self.error),
            "upstream request failed"
        );
        let body = ErrorBody {
            code: CODE_UPSTREAM.to_owned(),
            message: UPSTREAM_PUBLIC_MESSAGE.to_owned(),
        };
        let mut response = (StatusCode::BAD_GATEWAY, Json(body)).into_response();
        response.extensions_mut().insert(NotCiderFailure);
        response
    }
}

#[cfg(test)]
mod test {
    use super::{
        CODE_BAD_REQUEST, CODE_INTERNAL, CODE_LOCAL_NETWORK_REFUSED, CODE_METHOD_NOT_ALLOWED,
        CODE_NOT_FOUND, CODE_RATE_LIMITED, CODE_UPSTREAM, CiderError, ErrorBody,
        INTERNAL_PUBLIC_MESSAGE, NotCiderFailure, ThirdPartyFailure, UPSTREAM_PUBLIC_MESSAGE,
    };
    use axum::http::StatusCode;
    use axum::response::IntoResponse as _;

    #[test]
    fn status_maps_per_variant() {
        assert_eq!(
            StatusCode::BAD_REQUEST,
            CiderError::BadRequest("x".into()).status()
        );
        assert_eq!(
            StatusCode::BAD_REQUEST,
            CiderError::LocalNetworkRefused("x".into()).status()
        );
        assert_eq!(StatusCode::UNAUTHORIZED, CiderError::Unauthorized.status());
        assert_eq!(StatusCode::FORBIDDEN, CiderError::Forbidden.status());
        assert_eq!(StatusCode::NOT_FOUND, CiderError::NotFound.status());
        assert_eq!(
            StatusCode::METHOD_NOT_ALLOWED,
            CiderError::MethodNotAllowed.status()
        );
        assert_eq!(
            StatusCode::CONFLICT,
            CiderError::Conflict("dup".into()).status()
        );
        assert_eq!(
            StatusCode::UNPROCESSABLE_ENTITY,
            CiderError::Unprocessable("v".into()).status(),
        );
        assert_eq!(
            StatusCode::TOO_MANY_REQUESTS,
            CiderError::RateLimited.status()
        );
        assert_eq!(
            StatusCode::BAD_GATEWAY,
            CiderError::Upstream("u".into()).status()
        );
        assert_eq!(
            StatusCode::GATEWAY_TIMEOUT,
            CiderError::NoAnswer("n".into()).status()
        );
        assert_eq!(
            StatusCode::SERVICE_UNAVAILABLE,
            CiderError::Unavailable("svc").status(),
        );
        assert_eq!(
            StatusCode::SERVICE_UNAVAILABLE,
            CiderError::TimedOut.status(),
        );
        assert_eq!(
            StatusCode::INTERNAL_SERVER_ERROR,
            CiderError::Internal("oops".into()).status(),
        );
    }

    #[test]
    fn a_4xx_and_a_surface_not_set_up_are_refusals_and_a_failure_is_none() {
        for refusal in [
            CiderError::NotFound,
            CiderError::Conflict("dup".into()),
            CiderError::Unavailable("svc"),
        ] {
            assert!(refusal.is_refusal(), "{refusal} refuses the request");
        }
        for failure in [
            CiderError::Upstream("u".into()),
            CiderError::NoAnswer("n".into()),
            CiderError::TimedOut,
            CiderError::Internal("i".into()),
        ] {
            assert!(!failure.is_refusal(), "{failure} is a failure");
        }
    }

    #[test]
    fn code_is_machine_readable_snake_case() {
        assert_eq!(CODE_BAD_REQUEST, CiderError::BadRequest("x".into()).code());
        assert_eq!(
            CODE_LOCAL_NETWORK_REFUSED,
            CiderError::LocalNetworkRefused("x".into()).code()
        );
        assert_eq!(CODE_NOT_FOUND, CiderError::NotFound.code());
        assert_eq!(CODE_METHOD_NOT_ALLOWED, CiderError::MethodNotAllowed.code());
        assert_eq!(CODE_RATE_LIMITED, CiderError::RateLimited.code());
        assert_eq!(CODE_INTERNAL, CiderError::Internal("x".into()).code());
    }

    #[test]
    fn internal_does_not_leak_inner_message_in_public_form() {
        let err = CiderError::Internal("connection string with password: redacted".into());
        assert_eq!(INTERNAL_PUBLIC_MESSAGE, err.public_message());
    }

    #[test]
    fn upstream_does_not_leak_inner_detail_in_public_form() {
        let err = CiderError::Upstream("secret detail".into());
        let public = err.public_message();
        assert!(!public.contains("secret detail"));
        assert_eq!(UPSTREAM_PUBLIC_MESSAGE, public);
    }

    #[test]
    fn unavailable_public_message_is_the_operator_sentence_and_display_keeps_the_prefix() {
        let sentence = "tv library disabled: set a TMDB API key in Settings → Media servers";
        let err = CiderError::Unavailable(sentence);
        assert_eq!(
            sentence,
            err.public_message(),
            "the operator sentence reaches the wire"
        );
        assert_eq!(
            format!("unavailable: {sentence}"),
            err.to_string(),
            "Display keeps the variant prefix"
        );
    }

    #[tokio::test]
    async fn a_third_party_failure_answers_the_upstream_envelope_and_is_marked() {
        let response = ThirdPartyFailure::new(
            "https://ia800.us.archive.org/item/cover.jpg",
            "artwork upstream status 502 Bad Gateway",
        )
        .into_response();

        assert_eq!(StatusCode::BAD_GATEWAY, response.status());
        assert!(
            response.extensions().get::<NotCiderFailure>().is_some(),
            "the logging layer must be able to tell it from cider's own 5xx",
        );
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let body: ErrorBody = serde_json::from_slice(&bytes).expect("an error envelope");
        assert_eq!(CODE_UPSTREAM, body.code);
        assert_eq!(UPSTREAM_PUBLIC_MESSAGE, body.message);
    }

    #[test]
    fn stored_data_answers_as_internal_and_logs_its_decode_error() {
        let source = serde_json::from_str::<Vec<u8>>("not json").expect_err("not JSON");
        let detail = source.to_string();
        let err = CiderError::StoredData {
            what: "stored candidates are not valid JSON",
            source,
        };
        assert_eq!(
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                CODE_INTERNAL,
                INTERNAL_PUBLIC_MESSAGE.to_owned(),
                format!("internal: stored candidates are not valid JSON: {detail}"),
            ),
            (
                err.status(),
                err.code(),
                err.public_message(),
                err.log_text()
            ),
            "the wire gets the fixed message; the log names the value and its decode error",
        );
    }

    #[test]
    fn non_internal_variants_expose_inner_message() {
        let err = CiderError::BadRequest("missing field 'x'".into());
        assert!(err.public_message().contains("missing field"));
    }

    #[test]
    fn client_error_public_message_is_the_sentence_alone_and_display_keeps_the_prefix() {
        let cases = [
            (
                CiderError::BadRequest("missing field 'x'".into()),
                "bad request: missing field 'x'",
            ),
            (
                CiderError::LocalNetworkRefused("the address is private".into()),
                "local network refused: the address is private",
            ),
            (
                CiderError::Conflict("name already taken".into()),
                "conflict: name already taken",
            ),
            (
                CiderError::Unprocessable("url must be http or https".into()),
                "unprocessable: url must be http or https",
            ),
        ];
        for (err, display) in cases {
            let sentence = display.split_once(": ").map(|(_, s)| s).unwrap();
            assert_eq!(
                sentence,
                err.public_message(),
                "the wire message is the sentence alone for {display}"
            );
            assert_eq!(
                display,
                err.to_string(),
                "Display keeps the variant prefix: {display}"
            );
        }
    }
}
