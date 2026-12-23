//! HTTP-layer error type used by `cider-http` clients.

use std::borrow::Cow;
use std::fmt;
use std::time::Duration;

use base64ct::{Base64, Encoding as _};
use cider_common::config::SECRET_DISPLAY;
use jiff::Timestamp;
use reqwest::header::{COOKIE, HeaderMap, RETRY_AFTER};
use reqwest::{Request, RequestBuilder, Response, StatusCode};
use serde_json::Value;
use thiserror::Error;
use url::{Url, form_urlencoded};

use crate::egress::{self, EgressRefused};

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
const HTML_MARKERS: &[&str] = &["<!doctype html", "<html"];
const RAW_TEXT_ELEMENTS: &[&str] = &["script", "style"];
// Stands in for the text of an HTML page that shows none: a script-only page, or one whose head runs past the body cap.
const TEXTLESS_PAGE: &str = "<web page with no visible text>";
const CREDENTIAL_NAME_MARKERS: &[&str] = &[
    "auth", "cookie", "key", "pass", "secret", "session", "token",
];
// A flag or preference (`bb_ssl=1`, `theme=dark`) would otherwise strike every occurrence of its value from the body; an opaque session value under an unmarked name (`PHPSESSID`, `remember_web_…`) runs far longer.
const MIN_UNNAMED_COOKIE_CREDENTIAL_BYTES: usize = 8;
const BASIC_SCHEME: &str = "Basic";
const BASIC_LOGIN_SEPARATOR: char = ':';
const TOKEN68_PUNCTUATION: &[u8] = b"-._~+/";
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
    #[error("upstream {status}: {}", body_excerpt(.body))]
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

// Any other body as received (XML and JSON errors carry their diagnosis in the markup).
fn body_excerpt(body: &str) -> String {
    let is_html = HTML_MARKERS.iter().any(|marker| {
        body.as_bytes()
            .windows(marker.len())
            .any(|window| window.eq_ignore_ascii_case(marker.as_bytes()))
    });
    if is_html {
        let text = html_text(body);
        cider_common::redact::log_excerpt(if text.is_empty() {
            TEXTLESS_PAGE
        } else {
            &text
        })
    } else {
        cider_common::redact::log_excerpt(body)
    }
}

// Each dropped tag leaves a space, so stripping never joins two fragments of an echoed credential that `map_response`'s strike saw apart.
fn html_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut text = String::new();
    let mut at = 0;
    while let Some(open) = lower[at..].find('<').map(|offset| at + offset) {
        text.push_str(&html[at..open]);
        let tag = &lower[open..];
        let resume = if tag.starts_with(SECRET_DISPLAY) {
            text.push_str(SECRET_DISPLAY);
            Some(SECRET_DISPLAY.len())
        } else {
            text.push(' ');
            if tag.starts_with("<!--") {
                tag.find("-->").map(|end| end + "-->".len())
            } else if let Some(element) = RAW_TEXT_ELEMENTS
                .iter()
                .find(|element| opens_element(tag, element))
            {
                tag.find(&format!("</{element}"))
                    .and_then(|close| tag_len(&tag[close..]).map(|len| close + len))
            } else {
                tag_len(tag)
            }
        };
        let Some(len) = resume else {
            at = html.len();
            break;
        };
        at = open + len;
    }
    text.push_str(&html[at..]);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// Whether `tag` opens `element` itself, not a custom element whose name merely starts with it (`<style-guide>`).
fn opens_element(tag: &str, element: &str) -> bool {
    tag[1..].strip_prefix(element).is_some_and(|rest| {
        rest.starts_with(|c: char| c == '>' || c == '/' || c.is_ascii_whitespace())
    })
}

// A `SECRET_DISPLAY` mark the strike left in an attribute does not close the tag.
fn tag_len(tag: &str) -> Option<usize> {
    let mut from = 1;
    loop {
        let end = from + tag[from..].find('>')? + 1;
        if !tag[..end].ends_with(SECRET_DISPLAY) {
            return Some(end);
        }
        from = end;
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

#[derive(Clone)]
enum SentCredentials {
    Known(Vec<String>),
    Unknown,
}

impl SentCredentials {
    fn of(request: &Request) -> Self {
        match request.body().map(reqwest::Body::as_bytes) {
            Some(None) => Self::Unknown,
            body => Self::Known(renderings(
                header_credentials(request.headers())
                    .into_iter()
                    .chain(named_credentials(request.url().query_pairs()))
                    .chain(raw_query_credentials(request.url()))
                    .chain(body.flatten().map(body_credentials).unwrap_or_default())
                    .collect(),
            )),
        }
    }
}

fn is_credential_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    CREDENTIAL_NAME_MARKERS
        .iter()
        .any(|marker| name.contains(marker))
}

fn header_credentials(headers: &HeaderMap) -> Vec<String> {
    headers
        .iter()
        .filter(|(name, value)| value.is_sensitive() || is_credential_name(name.as_str()))
        .flat_map(|(name, value)| {
            let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
            let parts = if *name == COOKIE {
                cookie_credentials(&value)
            } else {
                value
                    .split_once(' ')
                    .map(|(scheme, credential)| {
                        let credential = credential.trim();
                        basic_login(scheme, credential)
                            .into_iter()
                            .chain(auth_param_credentials(credential))
                            .chain([credential.to_owned()])
                            .collect()
                    })
                    .unwrap_or_default()
            };
            parts.into_iter().chain([value])
        })
        .collect()
}

fn auth_param_credentials(credential: &str) -> Vec<String> {
    // A token68's `=` padding is no separator: split there, it yields `=`.
    if is_token68(credential) {
        return Vec::new();
    }
    credential
        .split(',')
        .filter_map(|param| param.split_once('='))
        .filter(|(name, _)| is_credential_name(name.trim()))
        .filter_map(|(_, value)| {
            let value = value.trim();
            let value = if value.starts_with('"') {
                value.strip_prefix('"')?.strip_suffix('"')?.trim()
            } else {
                value
            };
            (!value.is_empty()).then(|| value.to_owned())
        })
        .collect()
}

fn is_token68(credential: &str) -> bool {
    let token = credential.trim_end_matches('=');
    !token.is_empty()
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || TOKEN68_PUNCTUATION.contains(&byte))
}

fn basic_login(scheme: &str, credential: &str) -> Vec<String> {
    if scheme.eq_ignore_ascii_case(BASIC_SCHEME) {
        Base64::decode_vec(credential)
            .ok()
            .and_then(|login| String::from_utf8(login).ok())
            .and_then(|login| {
                login
                    .split_once(BASIC_LOGIN_SEPARATOR)
                    .map(|(username, password)| vec![username.to_owned(), password.to_owned()])
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    }
}

fn cookie_credentials(cookies: &str) -> Vec<String> {
    cookies
        .split(';')
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (name.trim(), value.trim()))
        .filter(|(name, value)| {
            is_credential_name(name) || value.len() >= MIN_UNNAMED_COOKIE_CREDENTIAL_BYTES
        })
        .map(|(_, value)| value.to_owned())
        .collect()
}

fn named_credentials<'a, I>(pairs: I) -> impl Iterator<Item = String> + use<'a, I>
where
    I: Iterator<Item = (Cow<'a, str>, Cow<'a, str>)>,
{
    pairs
        .filter(|(name, _)| is_credential_name(name))
        .map(|(_, value)| value.into_owned())
}

// Credential query values exactly as the URL carries them, which an echo of the request line repeats undecoded.
fn raw_query_credentials(url: &Url) -> impl Iterator<Item = String> + use<'_> {
    url.query()
        .into_iter()
        .flat_map(|query| query.split('&'))
        .filter_map(|pair| pair.split_once('='))
        .filter(|(name, _)| is_credential_name(name))
        .map(|(_, value)| value.to_owned())
}

fn body_credentials(bytes: &[u8]) -> Vec<String> {
    serde_json::from_slice::<Value>(bytes).map_or_else(
        |_| named_credentials(form_urlencoded::parse(bytes)).collect(),
        |json| json_credentials(json, false),
    )
}

fn json_credentials(json: Value, under_credential: bool) -> Vec<String> {
    match json {
        Value::Object(fields) => fields
            .into_iter()
            .flat_map(|(name, field)| {
                json_credentials(field, under_credential || is_credential_name(&name))
            })
            .collect(),
        Value::Array(items) => items
            .into_iter()
            .flat_map(|item| json_credentials(item, under_credential))
            .collect(),
        Value::String(value) if under_credential => vec![value],
        Value::Number(value) if under_credential => vec![value.to_string()],
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Vec::new(),
    }
}

fn renderings(values: Vec<String>) -> Vec<String> {
    let mut needles: Vec<String> = values
        .into_iter()
        .filter(|value| !value.is_empty())
        .flat_map(|value| {
            let form: String = form_urlencoded::byte_serialize(value.as_bytes()).collect();
            let percent = form.replace('+', "%20");
            let json = serde_json::to_string(value.as_str()).ok().and_then(|json| {
                json.strip_prefix('"')
                    .and_then(|quoted| quoted.strip_suffix('"'))
                    .map(str::to_owned)
            });
            [Some(value), Some(form), Some(percent), json]
        })
        .flatten()
        .collect();
    needles.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    needles.dedup();
    needles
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
            |buf| strike(&buf, &needles),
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

// A buffer that reached the cap also drops what no whole needle covers of its last (longest needle − 1) bytes: a needle the cap cut can only sit there.
fn strike(buf: &[u8], needles: &[String]) -> String {
    let mut covered = vec![false; buf.len()];
    for needle in needles.iter().map(String::as_bytes) {
        for start in 0..buf.len().saturating_sub(needle.len().saturating_sub(1)) {
            if buf[start..].starts_with(needle) {
                covered[start..start + needle.len()].fill(true);
            }
        }
    }
    let kept = if buf.len() >= MAX_UPSTREAM_BODY_BYTES {
        let longest = needles.first().map_or(0, String::len);
        buf.len().saturating_sub(longest.saturating_sub(1))
    } else {
        buf.len()
    };
    let mut out = Vec::with_capacity(buf.len());
    for (at, &byte) in buf.iter().enumerate() {
        if covered[at] {
            if at == 0 || !covered[at - 1] {
                out.extend_from_slice(SECRET_DISPLAY.as_bytes());
            }
        } else if at < kept {
            out.push(byte);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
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
