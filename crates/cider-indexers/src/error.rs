use std::time::Duration;

use cider_http::Error as HttpError;
use reqwest::StatusCode;
use thiserror::Error;

/// What went wrong while turning a tracker response into typed releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseErrorKind {
    /// The response body was not well-formed XML.
    MalformedXml,
    /// A required element or attribute was absent.
    MissingField,
    /// A field was present but its value did not parse (bad integer,
    /// unparseable date, malformed URL).
    InvalidValue,
}

/// A tracker response that did not parse: what failed, and its kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseFailure {
    pub detail: String,
    pub kind: ParseErrorKind,
}

/// Errors raised by an [`crate::Indexer`]. Each variant carries an
/// actionable downstream meaning:
///
/// - [`Self::AuthFailed`] flags the indexer as needing config attention.
/// - [`Self::RateLimited`] triggers backoff.
/// - [`Self::Unreachable`] flips the health flag.
/// - [`Self::Parse`] indicates a tracker response-shape change and
///   surfaces in operator alerts.
#[derive(Debug, Error)]
pub enum IndexerError {
    /// Bad API key or expired session cookie.
    #[error("indexer auth failed: {reason}")]
    AuthFailed {
        /// Why authentication was rejected.
        reason: String,
    },

    /// The tracker asked us to slow down.
    #[error("indexer rate limited")]
    RateLimited {
        /// How long the tracker asked cider to wait, when it said.
        retry_after: Option<Duration>,
    },

    /// The tracker could not be reached (transport / non-success status).
    #[error("indexer unreachable: {source}")]
    Unreachable {
        /// The underlying HTTP-layer error.
        #[source]
        source: cider_http::Error,
    },

    /// A bot challenge answered in the tracker's place; no retry, login or
    /// cookie passes one.
    #[error("indexer behind a bot challenge ({status})")]
    Challenged {
        /// The status the challenge arrived with.
        status: StatusCode,
    },

    /// The response could not be parsed into releases.
    #[error("indexer parse error ({kind:?}): {detail}")]
    Parse {
        // Not `source`: `thiserror` takes a field of that name as the error's
        // cause, which a `String` cannot be.
        /// Human-readable detail of what failed to parse.
        detail: String,
        /// The category of parse failure.
        kind: ParseErrorKind,
    },

    /// A grab named a link off the tracker's own origin; nothing was fetched.
    #[error("indexer refused a grab link off its own site")]
    ForeignGrabLink,

    /// The search waited for its turn at cider's own queue (a rate token or a
    /// search slot) and had no answer in the time left; never the source's
    /// fault.
    #[error(
        "timed out: the search waited for its turn (a rate token or a search slot) and had no \
         answer in the time left"
    )]
    TurnTimedOut,

    /// Any other adapter-specific failure.
    #[error("indexer error: {source}")]
    Other {
        /// The underlying error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

/// A bot challenge is [`IndexerError::Challenged`], a `401` or `403`
/// [`IndexerError::AuthFailed`], a `429` [`IndexerError::RateLimited`] with
/// its wait, and anything else [`IndexerError::Unreachable`].
impl From<HttpError> for IndexerError {
    fn from(err: HttpError) -> Self {
        match err.status() {
            Some(status) if err.is_challenge() => Self::Challenged { status },
            Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => Self::AuthFailed {
                reason: err.to_string(),
            },
            Some(StatusCode::TOO_MANY_REQUESTS) => Self::RateLimited {
                retry_after: err.retry_after(),
            },
            _ => Self::Unreachable { source: err },
        }
    }
}

impl From<ParseFailure> for IndexerError {
    fn from(failure: ParseFailure) -> Self {
        Self::Parse {
            detail: failure.detail,
            kind: failure.kind,
        }
    }
}

#[cfg(test)]
mod test {
    use std::time::Duration;

    use reqwest::StatusCode;

    use super::{HttpError, IndexerError};

    fn upstream(status: StatusCode, challenged: bool) -> HttpError {
        HttpError::Upstream {
            status,
            body: String::new(),
            retry_after: (status == StatusCode::TOO_MANY_REQUESTS)
                .then_some(Duration::from_secs(90)),
            challenged,
        }
    }

    #[test]
    fn a_refused_credential_is_an_auth_failure() {
        for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
            assert!(
                matches!(
                    IndexerError::from(upstream(status, false)),
                    IndexerError::AuthFailed { .. }
                ),
                "a {status} is an auth failure"
            );
        }
    }

    #[test]
    fn a_429_is_a_rate_limit_carrying_its_wait() {
        assert!(
            matches!(
                IndexerError::from(upstream(StatusCode::TOO_MANY_REQUESTS, false)),
                IndexerError::RateLimited { retry_after: Some(wait) } if wait == Duration::from_secs(90)
            ),
            "a 429 is a rate limit carrying its 90 s wait"
        );
    }

    #[test]
    fn a_challenge_is_challenged_whatever_its_status() {
        for status in [StatusCode::FORBIDDEN, StatusCode::SERVICE_UNAVAILABLE] {
            assert!(
                matches!(
                    IndexerError::from(upstream(status, true)),
                    IndexerError::Challenged { status: challenged } if challenged == status
                ),
                "a challenged {status} is Challenged with its status"
            );
        }
    }

    #[test]
    fn a_server_error_or_transport_failure_is_unreachable() {
        for err in [
            upstream(StatusCode::INTERNAL_SERVER_ERROR, false),
            HttpError::Timeout,
        ] {
            let failure = err.to_string();
            assert!(
                matches!(IndexerError::from(err), IndexerError::Unreachable { .. }),
                "{failure} is unreachable"
            );
        }
    }
}
