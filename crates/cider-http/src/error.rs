//! HTTP-layer error type used by `cider-http` clients.

use std::fmt;
use std::time::Duration;

use jiff::Timestamp;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{RequestBuilder, Response, StatusCode};
use thiserror::Error;

use crate::egress::{self, EgressRefused};

mod credentials;
mod excerpt;

use self::credentials::SentCredentials;

/// Upper bound on retained upstream-error body bytes.
///
/// Anything larger is truncated to keep error logs and memory bounded —
/// a single 50 MB HTML 500-page from an upstream is exactly the kind of
/// foot-gun this exists to defuse.
pub const MAX_UPSTREAM_BODY_BYTES: usize = 8 * 1024;

/// Upper bound on a *success* (2xx) response body that callers read
/// fully into memory via [`read_body_capped`].
///
/// Bounds the resident memory a single upstream response can cost on
/// the success path — a malicious or compromised indexer/download
/// client (a trust boundary) cannot stream a multi-GB 200 OK to
/// exhaust RSS. Legitimate RSS/XML search results and qBittorrent JSON
/// listings are well under this ceiling.
pub const MAX_RESPONSE_BODY_BYTES: usize = 16 * 1024 * 1024;

/// The longest wait a `Retry-After` header is taken to name; a longer one is
/// cut to this.
pub const MAX_RETRY_AFTER: Duration = Duration::from_hours(1);

// Chosen as a starting point well below `MAX_UPSTREAM_BODY_BYTES` so the typical small-body case does not pre-allocate the full 8 KiB cap.
const INITIAL_BODY_BUFFER_BYTES: usize = 1024;

const STATUS_REQUEST_TIMEOUT: u16 = 408;
const STATUS_TOO_MANY_REQUESTS: u16 = 429;
const MIN_SERVER_ERROR: u16 = 500;

// Stands in for an upstream error body whose request `map_response` cannot account for: the response did not come through `send`, or the request body was a stream (a multipart upload) whose credentials cannot be read back.
const WITHHELD_BODY: &str = "<body withheld>";
const CF_MITIGATED: &str = "cf-mitigated";
const CF_CHALLENGE: &[u8] = b"challenge";
const CF_CHALLENGE_PAGE_MARKERS: &[&[u8]] =
    &[b"<title>Just a moment", b"/cdn-cgi/challenge-platform/"];

/// Errors this crate raises for requests on a client built by
/// [`Builder`](crate::client::Builder).
///
/// `Debug` renders the same bounded text as `Display`, so a `{:?}` of an error
/// that wraps this one never carries more of an upstream body than its message.
#[derive(Error)]
pub enum HttpError {
    /// Request timed out (transport-level).
    #[error("timeout")]
    Timeout,

    /// Upstream returned a non-success status.
    ///
    /// `Display` renders the body through [`cider_common::redact::log_excerpt`]
    /// — one escaped line, cut to a bounded length — because that rendering
    /// is what every wrapping error, log line and stored status message
    /// carries, and the body is remote text. The full body stays in `body`.
    #[error("upstream {status}: {}", excerpt::body_excerpt(.body))]
    Upstream {
        /// HTTP status code returned by the upstream.
        status: StatusCode,
        /// First `MAX_UPSTREAM_BODY_BYTES` of the response body, lossy-utf8-decoded,
        /// with the request's own credentials struck out by [`map_response`].
        body: String,
        /// The wait a `429` named in its `Retry-After`, at most
        /// [`MAX_RETRY_AFTER`]; `None` for any other status or no readable header.
        retry_after: Option<Duration>,
        /// Whether a bot challenge answered in the origin's place; never set on
        /// a `429`.
        challenged: bool,
    },

    /// JSON decode failed.
    #[error("decode: {0}")]
    Decode(String),

    /// Transport-layer failure (TCP/TLS/DNS).
    #[error("connect: {0}")]
    Connect(String),

    /// A success-path response body exceeded [`MAX_RESPONSE_BODY_BYTES`].
    #[error("response body exceeds {limit} bytes")]
    BodyTooLarge {
        /// The cap that was exceeded, in bytes.
        limit: usize,
    },

    /// The client's egress guard refused the resolved address or a redirect
    /// hop ([`crate::egress`]); nothing was sent.
    #[error("{0}")]
    EgressRefused(#[source] EgressRefused),
}

impl HttpError {
    /// HTTP status code, when carried by the variant.
    #[must_use]
    pub const fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Upstream { status, .. } => Some(*status),
            Self::Timeout
            | Self::Decode(_)
            | Self::Connect(_)
            | Self::BodyTooLarge { .. }
            | Self::EgressRefused(_) => None,
        }
    }

    /// The wait a `429` named in its `Retry-After`, when it named one.
    #[must_use]
    pub const fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Upstream { retry_after, .. } => *retry_after,
            Self::Timeout
            | Self::Decode(_)
            | Self::Connect(_)
            | Self::BodyTooLarge { .. }
            | Self::EgressRefused(_) => None,
        }
    }

    /// Whether the upstream answered `429 Too Many Requests`.
    #[must_use]
    pub const fn is_rate_limit(&self) -> bool {
        matches!(self, Self::Upstream { status, .. } if status.as_u16() == STATUS_TOO_MANY_REQUESTS)
    }

    /// Whether a bot challenge answered in the origin's place.
    #[must_use]
    pub const fn is_challenge(&self) -> bool {
        matches!(
            self,
            Self::Upstream {
                challenged: true,
                ..
            }
        )
    }

    /// Whether this error is plausibly retryable later. Transport failures,
    /// timeouts, 408, 429, and ≥500 are, unless a bot challenge answered;
    /// everything else is not.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::Timeout | Self::Connect(_) => true,
            Self::Upstream {
                status, challenged, ..
            } => {
                let code = status.as_u16();
                !*challenged
                    && (code == STATUS_REQUEST_TIMEOUT
                        || code == STATUS_TOO_MANY_REQUESTS
                        || code >= MIN_SERVER_ERROR)
            }
            // A body that overflowed the cap will not shrink on retry, and a
            // refused destination stays refused.
            Self::Decode(_) | Self::BodyTooLarge { .. } | Self::EgressRefused(_) => false,
        }
    }
}

impl fmt::Debug for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("HttpError")
            .field(&format_args!("{self}"))
            .finish()
    }
}

/// Convert a reqwest error into an [`HttpError`].
///
/// The request URL is stripped via [`reqwest::Error::without_url`] before
/// any formatting, so a credential carried in the query string (e.g.
/// `?apikey=…`) can never reach an error message or log line.
impl From<reqwest::Error> for HttpError {
    fn from(err: reqwest::Error) -> Self {
        let err = err.without_url();
        if let Some(refused) = egress::refusal(&err) {
            return Self::EgressRefused(refused.clone());
        }
        err.status().map_or_else(
            || {
                if err.is_timeout() {
                    Self::Timeout
                } else if err.is_decode() {
                    Self::Decode(err.to_string())
                } else {
                    Self::Connect(err.to_string())
                }
            },
            |status| Self::Upstream {
                status,
                body: String::new(),
                retry_after: None,
                challenged: false,
            },
        )
    }
}

/// Send `request`, recording the credentials it carries so [`map_response`]
/// can strike them from an upstream error body.
///
/// Headers the client adds
/// itself while executing — its default headers, proxy auth — are not
/// recorded, so they must not carry a credential.
///
/// # Errors
/// The `reqwest::Error` from building or sending the request, exactly as
/// `RequestBuilder::send` returns it.
pub async fn send(request: RequestBuilder) -> Result<Response, reqwest::Error> {
    let (client, request) = request.build_split();
    let request = request?;
    let credentials = SentCredentials::of(&request);
    let mut response = client.execute(request).await?;
    response.extensions_mut().insert(credentials);
    Ok(response)
}

/// Convert a non-success `reqwest::Response` into an [`HttpError::Upstream`].
///
/// A hostile upstream that streams
/// gigabytes never causes more than ~8 KiB to land in memory.
///
/// Every credential the request carried (as recorded by [`send`]) is replaced
/// by `<redacted>` wherever the body repeats it, and a body cut at the cap
/// loses the tail a partial credential could sit in. A response that did not
/// come through [`send`], or whose request body was a stream, keeps no body
/// at all (`<body withheld>`): what its request carried cannot be known.
pub async fn map_response(mut resp: Response) -> HttpError {
    let status = resp.status();
    let credentials = resp.extensions_mut().remove::<SentCredentials>();
    let read = read_error_body(&mut resp).await;
    let AnswerVerdict {
        retry_after,
        challenged,
    } = wait_and_challenge(status, resp.headers(), read.as_deref().unwrap_or_default());
    let body = match credentials {
        Some(SentCredentials::Known(needles)) => read.map_or_else(
            |e| format!("<body read failed: {}>", e.without_url()),
            |buf| credentials::strike(&buf, &needles),
        ),
        Some(SentCredentials::Unknown) | None => WITHHELD_BODY.to_owned(),
    };
    HttpError::Upstream {
        status,
        body,
        retry_after,
        challenged,
    }
}

/// Send `request` and return its answer when it is a 2xx.
///
/// # Errors
/// [`HttpError`] for a transport failure or a non-2xx answer, the request's
/// credentials struck from any captured body.
pub async fn send_ok(request: RequestBuilder) -> Result<Response, HttpError> {
    let response = send(request).await?;
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(map_response(response).await)
    }
}

/// Convert an answer whose body the caller has already read into an
/// [`HttpError::Upstream`] that keeps none of that body.
#[must_use]
pub fn map_answer(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> HttpError {
    let AnswerVerdict {
        retry_after,
        challenged,
    } = wait_and_challenge(status, headers, body);
    HttpError::Upstream {
        status,
        body: String::new(),
        retry_after,
        challenged,
    }
}

struct AnswerVerdict {
    retry_after: Option<Duration>,
    challenged: bool,
}

// A 429 is the site's rate limit whatever challenge markers it carries.
fn wait_and_challenge(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> AnswerVerdict {
    if status.as_u16() == STATUS_TOO_MANY_REQUESTS {
        AnswerVerdict {
            retry_after: retry_after(headers, Timestamp::now()),
            challenged: false,
        }
    } else {
        AnswerVerdict {
            retry_after: None,
            challenged: is_cloudflare_challenge(status, headers, body),
        }
    }
}

// Delay-seconds or an HTTP date (RFC 9110 §10.2.3); a date already past is no wait.
fn retry_after(headers: &HeaderMap, now: Timestamp) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let wait = if let Ok(secs) = value.parse::<u64>() {
        Duration::from_secs(secs)
    } else {
        let at = jiff::fmt::rfc2822::parse(value).ok()?.timestamp();
        Duration::try_from(at.duration_since(now)).unwrap_or(Duration::ZERO)
    };
    Some(wait.min(MAX_RETRY_AFTER))
}

async fn read_error_body(resp: &mut Response) -> Result<Vec<u8>, reqwest::Error> {
    let mut buf: Vec<u8> = Vec::with_capacity(INITIAL_BODY_BUFFER_BYTES);
    loop {
        if buf.len() >= MAX_UPSTREAM_BODY_BYTES {
            break Ok(buf);
        }
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                let take = chunk.len().min(MAX_UPSTREAM_BODY_BYTES - buf.len());
                buf.extend_from_slice(&chunk[..take]);
            }
            Ok(None) => break Ok(buf),
            Err(e) => break Err(e),
        }
    }
}

/// Whether a response is a Cloudflare bot challenge rather than the origin's
/// answer.
///
/// The `cf-mitigated: challenge` header decides it; failing that, a 403 or 503
/// whose body carries the challenge page's markers. Retrying, logging in again
/// or replaying a session cookie cannot pass a challenge, so a caller reports
/// it as one rather than as the status it arrived with.
#[must_use]
pub fn is_cloudflare_challenge(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> bool {
    let flagged = headers
        .get_all(CF_MITIGATED)
        .iter()
        .any(|value| value.as_bytes().eq_ignore_ascii_case(CF_CHALLENGE));
    flagged
        || (matches!(
            status,
            StatusCode::FORBIDDEN | StatusCode::SERVICE_UNAVAILABLE
        ) && CF_CHALLENGE_PAGE_MARKERS
            .iter()
            .any(|marker| body.windows(marker.len()).any(|window| window == *marker)))
}

/// Read a success-path response body fully into memory, capped at
/// [`MAX_RESPONSE_BODY_BYTES`].
///
/// # Errors
/// - [`HttpError::BodyTooLarge`] when the body exceeds the cap (by
///   declared `Content-Length` or by observed stream length).
/// - The mapped [`HttpError`] from any transport-level read failure.
pub async fn read_body_capped(mut resp: reqwest::Response) -> Result<Vec<u8>, HttpError> {
    let over_cap = resp
        .content_length()
        .and_then(|len| {
            u64::try_from(MAX_RESPONSE_BODY_BYTES)
                .ok()
                .map(|cap| len > cap)
        })
        .unwrap_or(false);
    let mut buf: Vec<u8> = Vec::with_capacity(INITIAL_BODY_BUFFER_BYTES);
    if over_cap {
        Err(HttpError::BodyTooLarge {
            limit: MAX_RESPONSE_BODY_BYTES,
        })
    } else {
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if buf.len() + chunk.len() > MAX_RESPONSE_BODY_BYTES {
                        break Err(HttpError::BodyTooLarge {
                            limit: MAX_RESPONSE_BODY_BYTES,
                        });
                    }
                    buf.extend_from_slice(&chunk);
                }
                Ok(None) => break Ok(buf),
                Err(e) => break Err(HttpError::from(e)),
            }
        }
    }
}

#[cfg(test)]
mod test;
