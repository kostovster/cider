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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{
        HttpError, MAX_RESPONSE_BODY_BYTES, MAX_RETRY_AFTER, MAX_UPSTREAM_BODY_BYTES,
        is_cloudflare_challenge, map_answer, map_response, read_body_capped, retry_after, send,
        send_ok,
    };
    use jiff::Timestamp;
    use reqwest::header::{HeaderMap, HeaderValue};
    use reqwest::{RequestBuilder, StatusCode};
    use std::io::{Read as _, Write as _};
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const MEDIABROWSER_KEY: &str = "0123456789abcdef0123456789abcdef";

    fn echo(request: &Request) -> ResponseTemplate {
        ResponseTemplate::new(400).set_body_string(format!(
            "{} {}\n{:?}\n{}",
            request.method,
            request.url,
            request.headers,
            String::from_utf8_lossy(&request.body),
        ))
    }

    async fn echo_server() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(echo)
            .mount(&server)
            .await;
        server
    }

    async fn echoed_error(request: RequestBuilder) -> HttpError {
        map_response(send(request).await.expect("response")).await
    }

    async fn answering(status: u16, body: &str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status).set_body_string(body))
            .mount(&server)
            .await;
        server
    }

    async fn authorized_error(server: &MockServer, authorization: &str) -> HttpError {
        echoed_error(
            reqwest::Client::new()
                .post(format!("{}/Library/Refresh", server.uri()))
                .header("Authorization", authorization),
        )
        .await
    }

    fn upstream_body(err: &HttpError) -> &str {
        match err {
            HttpError::Upstream { body, .. } => body,
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    fn body_tail(err: &HttpError) -> &str {
        let body = upstream_body(err);
        body.get(body.len().saturating_sub(64)..).unwrap_or(body)
    }

    fn assert_struck(err: &HttpError, secrets: &[&str]) {
        let rendered = [
            upstream_body(err).to_owned(),
            err.to_string(),
            format!("{err:?}"),
        ];
        for secret in secrets {
            for text in &rendered {
                assert!(
                    !text.contains(secret),
                    "{secret} must be struck from {text}"
                );
            }
        }
    }

    #[tokio::test]
    async fn an_echoed_credential_header_is_struck_from_the_error() {
        let server = echo_server().await;
        let err = echoed_error(
            reqwest::Client::new()
                .post(format!("{}/api", server.uri()))
                .header("X-API-Key", "hdr-key-1")
                .bearer_auth("bearer-tok-2")
                .header("Cookie", "theme=dark; bb_session=cookie-sess-3")
                .header("X-Request-Id", "visible-id"),
        )
        .await;
        assert_struck(&err, &["hdr-key-1", "bearer-tok-2", "cookie-sess-3"]);
        let body = upstream_body(&err);
        assert!(
            body.contains("<redacted>"),
            "each struck credential leaves a marker: {body}"
        );
        assert!(
            body.contains("visible-id"),
            "non-credential headers stay: {body}"
        );
    }

    #[tokio::test]
    async fn a_basic_credential_is_struck_decoded_too() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(401)
                    .set_body_string("basic-user-5 may not log in with basic-pass-6"),
            )
            .mount(&server)
            .await;
        let err = echoed_error(
            reqwest::Client::new()
                .post(format!("{}/jsonrpc", server.uri()))
                .basic_auth("basic-user-5", Some("basic-pass-6")),
        )
        .await;
        assert_struck(&err, &["basic-user-5", "basic-pass-6"]);
        assert_eq!(
            "<redacted> may not log in with <redacted>",
            upstream_body(&err)
        );
    }

    #[tokio::test]
    async fn a_basic_credential_that_decodes_to_no_login_is_struck_as_sent() {
        // `nocolon-user` with no `:`, and two bytes that are not UTF-8 before
        // `:pw-9`, each base64-encoded.
        for credential in ["bm9jb2xvbi11c2Vy", "//46cHctOQ=="] {
            let server = echo_server().await;
            let err = echoed_error(
                reqwest::Client::new()
                    .post(format!("{}/api", server.uri()))
                    .header("Authorization", format!("Basic {credential}")),
            )
            .await;
            assert_struck(&err, &[credential]);
            let body = upstream_body(&err);
            assert!(
                body.contains("127.0.0.1"),
                "{credential}: only the credential itself is struck: {body}"
            );
        }
    }

    #[tokio::test]
    async fn a_scheme_credential_that_is_not_basic_is_struck_as_sent() {
        let server = echo_server().await;
        let err = echoed_error(
            reqwest::Client::new()
                .post(format!("{}/api", server.uri()))
                .header("Authorization", "Basic not*base64")
                .header("X-Auth", "Digest ZGlnZXN0OnVzZXI="),
        )
        .await;
        assert_struck(&err, &["not*base64", "ZGlnZXN0OnVzZXI="]);
        let body = upstream_body(&err);
        assert!(
            body.contains("127.0.0.1"),
            "only the credentials themselves are struck: {body}"
        );
    }

    #[tokio::test]
    async fn map_response_strikes_a_bare_token_from_a_mediabrowser_authorization() {
        let server = answering(401, MEDIABROWSER_KEY).await;
        let err = authorized_error(
            &server,
            &format!("MediaBrowser Token=\"{MEDIABROWSER_KEY}\""),
        )
        .await;
        assert_struck(&err, &[MEDIABROWSER_KEY]);
        assert_eq!("<redacted>", upstream_body(&err));
    }

    #[tokio::test]
    async fn map_response_strikes_an_unquoted_auth_param_token() {
        let server = answering(401, MEDIABROWSER_KEY).await;
        let err =
            authorized_error(&server, &format!("MediaBrowser Token={MEDIABROWSER_KEY}")).await;
        assert_struck(&err, &[MEDIABROWSER_KEY]);
        assert_eq!("<redacted>", upstream_body(&err));
    }

    #[tokio::test]
    async fn map_response_strikes_the_token_among_other_auth_params() {
        let server = answering(401, &format!("{MEDIABROWSER_KEY} is not a key of cider")).await;
        let err = authorized_error(
            &server,
            &format!(r#"MediaBrowser Client="cider", Device="d", Token="{MEDIABROWSER_KEY}""#),
        )
        .await;
        assert_struck(&err, &[MEDIABROWSER_KEY]);
        assert_eq!("<redacted> is not a key of cider", upstream_body(&err));
    }

    #[tokio::test]
    async fn an_empty_auth_param_value_is_not_recorded() {
        let body = "the token \"\" was rejected = denied";
        let server = answering(401, body).await;
        let err = authorized_error(&server, r#"MediaBrowser Token="""#).await;
        assert_eq!(body, upstream_body(&err));
    }

    #[tokio::test]
    async fn an_unterminated_quoted_auth_param_is_not_recorded() {
        let body = "the token \" \" was rejected: \"unauthorized\"";
        let server = answering(401, body).await;
        let err = authorized_error(&server, r#"MediaBrowser Token=""#).await;
        assert_eq!(body, upstream_body(&err));
    }

    #[tokio::test]
    async fn a_blank_quoted_auth_param_is_not_recorded() {
        let body = "the token \" \" was rejected: \"unauthorized\"";
        let server = answering(401, body).await;
        let err = authorized_error(&server, r#"MediaBrowser Token=" ""#).await;
        assert_eq!(body, upstream_body(&err));
    }

    #[tokio::test]
    async fn a_padded_basic_credential_records_no_auth_param() {
        // A token68 whose text before the padding carries the `key` marker:
        // split as an auth-param it would yield the needle `=`.
        let credential = "aKeyaKeyaKeyZA==";
        let server = answering(401, &format!("a=b&c=%3D&pad=== {credential} %3D%3D=done")).await;
        let err = authorized_error(&server, &format!("Basic {credential}")).await;
        assert_struck(&err, &[credential]);
        assert_eq!(
            "a=b&c=%3D&pad=== <redacted> %3D%3D=done",
            upstream_body(&err)
        );
    }

    #[tokio::test]
    async fn a_bearer_token68_with_padding_is_unchanged() {
        let token = "abcWebhookTokenxyz==";
        let server = answering(401, &format!("a=b&c=%3D&pad=== {token} %3D%3D=done")).await;
        let err = echoed_error(
            reqwest::Client::new()
                .post(format!("{}/hook", server.uri()))
                .bearer_auth(token),
        )
        .await;
        assert_struck(&err, &[token]);
        assert_eq!(
            "a=b&c=%3D&pad=== <redacted> %3D%3D=done",
            upstream_body(&err)
        );
    }

    #[tokio::test]
    async fn a_short_flag_cookie_leaves_the_rest_of_the_body_readable() {
        let server = echo_server().await;
        let err = echoed_error(
            reqwest::Client::new()
                .post(format!("{}/api", server.uri()))
                .header(
                    "Cookie",
                    "bb_ssl=1; remember_web_59ba=remember-me-10; bb_session=s9",
                ),
        )
        .await;
        assert_struck(&err, &["remember-me-10", "s9"]);
        let body = upstream_body(&err);
        assert!(
            body.contains("127.0.0.1"),
            "a one-character flag cookie value must not strike every `1` in the body: {body}"
        );
    }

    #[tokio::test]
    async fn an_echoed_query_credential_is_struck_as_the_url_carried_it() {
        let server = echo_server().await;
        let err = echoed_error(
            reqwest::Client::new().post(format!("{}/api?apikey=k/y z+1", server.uri())),
        )
        .await;
        assert_struck(&err, &["k/y%20z+1", "y%20z"]);
    }

    #[tokio::test]
    async fn an_echoed_credential_query_parameter_is_struck_in_every_encoding() {
        let server = echo_server().await;
        let err = echoed_error(
            reqwest::Client::new()
                .post(format!("{}/api", server.uri()))
                .query(&[
                    ("t", "search"),
                    ("apikey", "q key/1+2"),
                    ("X-Plex-Token", "plex-tok"),
                ]),
        )
        .await;
        assert_struck(&err, &["q key/1+2", "q+key%2F1%2B2", "plex-tok"]);
        assert!(
            upstream_body(&err).contains("t=search"),
            "non-credential query parameters stay: {}",
            upstream_body(&err)
        );
    }

    #[tokio::test]
    async fn an_echoed_form_credential_is_struck_from_the_error() {
        let server = echo_server().await;
        let err = echoed_error(
            reqwest::Client::new()
                .post(format!("{}/login", server.uri()))
                .form(&[("username", "bob"), ("password", "form-pass-4")]),
        )
        .await;
        assert_struck(&err, &["form-pass-4"]);
        assert!(
            upstream_body(&err).contains("username=bob"),
            "non-credential form fields stay: {}",
            upstream_body(&err)
        );
    }

    #[tokio::test]
    async fn an_echoed_json_credential_is_struck_from_the_error() {
        let server = echo_server().await;
        let err = echoed_error(
            reqwest::Client::new()
                .post(format!("{}/login", server.uri()))
                .json(&serde_json::json!({
                    "apikey": "json-key-5",
                    "nested": [{ "token": "json-tok-6" }],
                    "api_keys": ["json-arr-key-11"],
                    "user_token": 90_817_263,
                    "query": "kept-text",
                })),
        )
        .await;
        assert_struck(
            &err,
            &["json-key-5", "json-tok-6", "json-arr-key-11", "90817263"],
        );
        assert!(
            upstream_body(&err).contains("kept-text"),
            "non-credential JSON fields stay: {}",
            upstream_body(&err)
        );
    }

    #[tokio::test]
    async fn a_streamed_request_body_withholds_the_error_body() {
        let server = echo_server().await;
        let form = reqwest::multipart::Form::new().text(
            "urls",
            "magnet:?xt=urn:btih:abc&tr=https%3A%2F%2Ft.example%2Fannounce%3Fpasskey%3Dmagnet-pk-7",
        );
        let err = echoed_error(
            reqwest::Client::new()
                .post(format!("{}/add", server.uri()))
                .multipart(form),
        )
        .await;
        assert_struck(&err, &["magnet-pk-7"]);
        assert_eq!("<body withheld>", upstream_body(&err));
        assert_eq!(Some(StatusCode::BAD_REQUEST), err.status());
    }

    #[tokio::test]
    async fn a_response_not_sent_through_send_withholds_the_error_body() {
        let server = echo_server().await;
        let resp = reqwest::Client::new()
            .post(format!("{}/api?apikey=unsent-key-8", server.uri()))
            .send()
            .await
            .expect("response");
        let err = map_response(resp).await;
        assert_struck(&err, &["unsent-key-8"]);
        assert_eq!("<body withheld>", upstream_body(&err));
    }

    #[tokio::test]
    async fn a_credential_cut_at_the_body_cap_leaves_no_prefix() {
        let secret = "cut-secret-cut-secret";
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500).set_body_string(format!(
                "{}{secret}",
                "x".repeat(MAX_UPSTREAM_BODY_BYTES - 6)
            )))
            .mount(&server)
            .await;
        let err = map_response(
            send(
                reqwest::Client::new()
                    .get(format!("{}/big", server.uri()))
                    .query(&[("apikey", secret)]),
            )
            .await
            .expect("response"),
        )
        .await;
        assert!(
            !upstream_body(&err).contains(&secret[..6]),
            "no prefix of a credential cut at the cap may survive: …{}",
            body_tail(&err)
        );
    }

    #[tokio::test]
    async fn a_whole_credential_just_inside_the_body_cap_is_struck_not_cut() {
        let secret = "cut-secret-cut-secret";
        let tail = secret.len() - 2;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500).set_body_string(format!(
                "{}{secret}{}",
                "x".repeat(MAX_UPSTREAM_BODY_BYTES - secret.len() - tail),
                "y".repeat(tail + 64)
            )))
            .mount(&server)
            .await;
        let err = map_response(
            send(
                reqwest::Client::new()
                    .get(format!("{}/big", server.uri()))
                    .query(&[("apikey", secret)]),
            )
            .await
            .expect("response"),
        )
        .await;
        assert!(
            !upstream_body(&err).contains(&secret[..6]),
            "a credential that ends inside the cap must be struck whole: …{}",
            body_tail(&err)
        );
    }

    #[tokio::test]
    async fn a_body_that_breaks_off_is_reported_without_the_request_url() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let upstream = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = Vec::new();
            let mut chunk = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = stream.read(&mut chunk).expect("read request");
                assert_ne!(0, read, "the client closed before sending its request");
                request.extend_from_slice(&chunk[..read]);
            }
            stream
                .write_all(
                    b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 100\r\n\r\ncut short",
                )
                .expect("write response");
        });
        let err = map_response(
            send(reqwest::Client::new().get(format!("http://{addr}/api?apikey=read-fail-key-12")))
                .await
                .expect("response head"),
        )
        .await;
        upstream.join().expect("upstream thread");
        assert!(
            upstream_body(&err).starts_with("<body read failed"),
            "the broken-off body is reported as a read failure: {}",
            upstream_body(&err)
        );
        assert_struck(&err, &["read-fail-key-12"]);
    }

    #[test]
    fn debug_renders_no_more_of_the_body_than_display() {
        let err = HttpError::Upstream {
            status: StatusCode::BAD_GATEWAY,
            body: format!("{}beyond-the-excerpt", "a".repeat(1024)),
            retry_after: None,
            challenged: false,
        };
        let debug = format!("{err:?}");
        assert!(
            debug.contains(&err.to_string()),
            "Debug renders the Display text: {debug}"
        );
        assert!(
            !debug.contains("beyond-the-excerpt"),
            "Debug must not render the body past the excerpt: {debug}"
        );
    }

    #[test]
    fn an_html_error_page_renders_as_its_plain_text() {
        let err = HttpError::Upstream {
            status: StatusCode::UNAUTHORIZED,
            body: "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n  <title>Sign in</title>\n  \
                   <style>body { font-family: sans-serif; }</style>\n  \
                   <script>window.login = 1 < 2;</script>\n  <!-- build <b>1234</b> -->\n\
                   </head>\n<body>\n  <h1>Authentication\t  required</h1>\n  \
                   <p>Session <redacted> expired.</p>\n</body>\n</html>\n"
                .to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!(
            "upstream 401 Unauthorized: Sign in Authentication required Session <redacted> expired.",
            err.to_string()
        );
    }

    #[test]
    fn stripping_html_never_joins_text_split_by_a_tag() {
        let err = HttpError::Upstream {
            status: StatusCode::FORBIDDEN,
            body: "<html><p>apikey=se<i></i>cret<!-- x -->value</p></html>".to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!(
            "upstream 403 Forbidden: apikey=se cret value",
            err.to_string()
        );
    }

    #[test]
    fn a_custom_element_named_like_script_or_style_keeps_its_text() {
        let err = HttpError::Upstream {
            status: StatusCode::BAD_GATEWAY,
            body: "<html><body><style-guide>Upstream unreachable</style-guide>\
                   <script-note>retry later</script-note></body></html>"
                .to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!(
            "upstream 502 Bad Gateway: Upstream unreachable retry later",
            err.to_string()
        );
    }

    #[test]
    fn a_redaction_mark_inside_a_tag_drops_the_whole_tag() {
        let err = HttpError::Upstream {
            status: StatusCode::UNAUTHORIZED,
            body: "<html><a href=\"/login?apikey=<redacted>&next=%2Fqueue\">Sign in</a></html>"
                .to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!("upstream 401 Unauthorized: Sign in", err.to_string());
    }

    #[test]
    fn an_html_body_cut_inside_a_tag_ends_its_text() {
        let err = HttpError::Upstream {
            status: StatusCode::UNAUTHORIZED,
            body: "<html><p>Sign in</p><a href=\"/login?next=%2Fqueue".to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!("upstream 401 Unauthorized: Sign in", err.to_string());
    }

    #[test]
    fn an_html_body_cut_inside_a_comment_ends_its_text() {
        let err = HttpError::Upstream {
            status: StatusCode::UNAUTHORIZED,
            body: "<html><p>Sign in</p><!-- build 1234 <b>debug</b>".to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!("upstream 401 Unauthorized: Sign in", err.to_string());
    }

    #[test]
    fn an_html_body_cut_inside_a_script_ends_its_text() {
        let err = HttpError::Upstream {
            status: StatusCode::UNAUTHORIZED,
            body: "<html><p>Sign in</p><script>var next = \"/queue\";".to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!("upstream 401 Unauthorized: Sign in", err.to_string());
    }

    #[test]
    fn an_html_page_with_no_visible_text_says_so() {
        let err = HttpError::Upstream {
            status: StatusCode::FORBIDDEN,
            body: "<!DOCTYPE html><html><head><script>location.href = \"/login\";</script>\
                   </head><body></body></html>"
                .to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!(
            "upstream 403 Forbidden: <web page with no visible text>",
            err.to_string()
        );
    }

    #[test]
    fn an_html_error_page_excerpt_is_bounded() {
        let err = HttpError::Upstream {
            status: StatusCode::BAD_GATEWAY,
            body: format!("<html><body><p>{}</p></body></html>", "word ".repeat(1000)),
            retry_after: None,
            challenged: false,
        };

        assert_eq!(
            format!("upstream 502 Bad Gateway: {}wo…", "word ".repeat(102)),
            err.to_string()
        );
    }

    #[test]
    fn an_xml_error_body_keeps_its_markup() {
        let err = HttpError::Upstream {
            status: StatusCode::BAD_REQUEST,
            body: r#"<error code="100" description="Incorrect user credentials"/>"#.to_owned(),
            retry_after: None,
            challenged: false,
        };

        assert_eq!(
            r#"upstream 400 Bad Request: <error code="100" description="Incorrect user credentials"/>"#,
            err.to_string()
        );
    }

    #[test]
    fn upstream_display_is_one_bounded_line_and_the_body_stays_whole() {
        let body = format!(
            "service down\nfor maintenance\r\n{}",
            "b".repeat(MAX_UPSTREAM_BODY_BYTES)
        );
        let err = HttpError::Upstream {
            status: StatusCode::BAD_GATEWAY,
            body: body.clone(),
            retry_after: None,
            challenged: false,
        };

        let display = err.to_string();

        // The excerpt is 512 rendered characters: 33 of escaped text, then 479
        // of the body, then the cut marker.
        assert_eq!(
            format!(
                r"upstream 502 Bad Gateway: service down\nfor maintenance\r\n{}…",
                "b".repeat(479)
            ),
            display
        );
        assert!(
            matches!(&err, HttpError::Upstream { body: kept, .. } if *kept == body),
            "the full body stays available as a field",
        );
    }

    #[test]
    fn is_retryable_classifies_correctly() {
        assert!(HttpError::Timeout.is_retryable());
        assert!(HttpError::Connect("dns".into()).is_retryable());
        assert!(
            HttpError::Upstream {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                body: String::new(),
                retry_after: None,
                challenged: false,
            }
            .is_retryable(),
        );
        assert!(
            HttpError::Upstream {
                status: StatusCode::TOO_MANY_REQUESTS,
                body: String::new(),
                retry_after: None,
                challenged: false,
            }
            .is_retryable(),
        );
        assert!(
            !HttpError::Upstream {
                status: StatusCode::BAD_REQUEST,
                body: String::new(),
                retry_after: None,
                challenged: false,
            }
            .is_retryable(),
        );
        assert!(!HttpError::Decode("malformed json".into()).is_retryable());
    }

    #[test]
    fn status_is_some_only_for_upstream() {
        assert_eq!(None, HttpError::Timeout.status());
        assert_eq!(
            Some(StatusCode::IM_A_TEAPOT),
            HttpError::Upstream {
                status: StatusCode::IM_A_TEAPOT,
                body: String::new(),
                retry_after: None,
                challenged: false,
            }
            .status(),
        );
    }

    #[tokio::test]
    async fn from_reqwest_error_timeout_branch() {
        // Force a real reqwest timeout by pointing at a server that
        // never responds with a sub-tick timeout.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/slow"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
            .mount(&server)
            .await;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(20))
            .build()
            .expect("client build");
        let err = client
            .get(format!("{}/slow", server.uri()))
            .send()
            .await
            .expect_err("expected timeout");
        let mapped: HttpError = err.into();
        assert!(matches!(mapped, HttpError::Timeout), "got {mapped:?}");
    }

    #[tokio::test]
    async fn from_reqwest_error_connect_branch() {
        // 127.0.0.1:1 is reliably refused (no listener); reqwest reports
        // this as a transport-layer connect error with no status.
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(200))
            .build()
            .expect("client build");
        let err = client
            .get("http://127.0.0.1:1/")
            .send()
            .await
            .expect_err("expected connect failure");
        let mapped: HttpError = err.into();
        assert!(matches!(mapped, HttpError::Connect(_)), "got {mapped:?}");
    }

    #[tokio::test]
    async fn from_reqwest_error_scrubs_url_query_secret() {
        // A transport error for a request whose URL carries a query-string
        // secret must not surface that secret in the mapped error's Display
        // or Debug. 127.0.0.1:1 is reliably refused, producing a connect
        // error whose underlying reqwest::Error embeds the full request URL.
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(200))
            .build()
            .expect("client build");
        let err = client
            .get("http://127.0.0.1:1/api?apikey=supersecret")
            .send()
            .await
            .expect_err("expected connect failure");
        let mapped: HttpError = err.into();
        let display = mapped.to_string();
        let debug = format!("{mapped:?}");
        assert!(
            !display.contains("supersecret"),
            "Display leaked the apikey: {display}",
        );
        assert!(
            !debug.contains("supersecret"),
            "Debug leaked the apikey: {debug}",
        );
    }

    #[tokio::test]
    async fn from_reqwest_error_upstream_branch_via_error_for_status() {
        // A reqwest::Error carrying a status code (via error_for_status)
        // must map to Upstream with an empty body.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/boom"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let client = reqwest::Client::new();
        let err = client
            .get(format!("{}/boom", server.uri()))
            .send()
            .await
            .expect("response")
            .error_for_status()
            .expect_err("expected non-success");
        let mapped: HttpError = err.into();
        assert!(
            matches!(
                &mapped,
                HttpError::Upstream { status, body, .. }
                    if *status == StatusCode::INTERNAL_SERVER_ERROR && body.is_empty()
            ),
            "got {mapped:?}",
        );
    }

    #[tokio::test]
    async fn map_response_captures_small_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/err"))
            .respond_with(ResponseTemplate::new(500).set_body_string("oops"))
            .mount(&server)
            .await;
        let resp = send(reqwest::Client::new().get(format!("{}/err", server.uri())))
            .await
            .expect("response");
        let err = map_response(resp).await;
        match err {
            HttpError::Upstream { status, body, .. } => {
                assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, status);
                assert_eq!("oops", body);
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn send_ok_returns_a_2xx_answer_with_its_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ok"))
            .respond_with(ResponseTemplate::new(200).set_body_string("fine"))
            .mount(&server)
            .await;
        let response = send_ok(reqwest::Client::new().get(format!("{}/ok", server.uri())))
            .await
            .expect("a 2xx is returned");
        assert_eq!(
            (StatusCode::OK, "fine".to_owned()),
            (
                response.status(),
                response.text().await.expect("body reads")
            )
        );
    }

    #[tokio::test]
    async fn send_ok_maps_a_non_2xx_with_the_sent_credentials_struck() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(|request: &Request| {
                ResponseTemplate::new(404).set_body_string(format!("no page {}", request.url))
            })
            .mount(&server)
            .await;
        let err = send_ok(
            reqwest::Client::new()
                .get(format!("{}/api", server.uri()))
                .query(&[("apikey", "send-ok-key-7")]),
        )
        .await
        .expect_err("a 404 is an error");
        assert_struck(&err, &["send-ok-key-7"]);
        assert!(
            matches!(&err, HttpError::Upstream { status, .. } if *status == StatusCode::NOT_FOUND)
                && upstream_body(&err).contains("apikey=<redacted>"),
            "a 404 maps to Upstream 404 with the apikey struck: {err:?}"
        );
    }

    #[tokio::test]
    async fn send_ok_keeps_a_url_secret_out_of_a_transport_error() {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(200))
            .build()
            .expect("client build");
        let err = send_ok(client.get("http://127.0.0.1:1/dl.php?t=1&passkey=send-ok-pass-3"))
            .await
            .expect_err("nothing listens on port 1");
        let rendered = format!("{err} {err:?}");
        assert!(
            matches!(err, HttpError::Connect(_)) && !rendered.contains("send-ok-pass-3"),
            "the passkey must not reach the error: {rendered}"
        );
    }

    #[tokio::test]
    async fn send_ok_strikes_a_url_secret_a_non_2xx_answer_echoes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(|request: &Request| {
                ResponseTemplate::new(403).set_body_string(format!("denied {}", request.url))
            })
            .mount(&server)
            .await;
        let err = send_ok(reqwest::Client::new().get(format!(
            "{}/dl.php?t=1&passkey=send-ok-pass-4",
            server.uri()
        )))
        .await
        .expect_err("a 403 is an error");
        assert_struck(&err, &["send-ok-pass-4"]);
    }

    async fn mapped(template: ResponseTemplate) -> HttpError {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(template)
            .mount(&server)
            .await;
        map_response(
            send(reqwest::Client::new().get(server.uri()))
                .await
                .expect("response"),
        )
        .await
    }

    #[tokio::test]
    async fn a_429_carries_the_seconds_its_retry_after_names() {
        let err = mapped(ResponseTemplate::new(429).insert_header("Retry-After", "120")).await;
        assert!(err.is_rate_limit());
        assert_eq!(Some(Duration::from_mins(2)), err.retry_after());
    }

    #[tokio::test]
    async fn a_retry_after_past_the_maximum_is_cut_to_it() {
        let err = mapped(ResponseTemplate::new(429).insert_header("Retry-After", "86400")).await;
        assert_eq!(Some(MAX_RETRY_AFTER), err.retry_after());
    }

    #[tokio::test]
    async fn only_a_429_reads_a_retry_after() {
        let unavailable =
            mapped(ResponseTemplate::new(503).insert_header("Retry-After", "120")).await;
        assert_eq!(None, unavailable.retry_after());
        assert!(!unavailable.is_rate_limit());
        let unreadable =
            mapped(ResponseTemplate::new(429).insert_header("Retry-After", "soon")).await;
        assert_eq!(None, unreadable.retry_after());
        assert!(unreadable.is_rate_limit());
    }

    const CHALLENGE_PAGE: &str = "<!DOCTYPE html><html><head><title>Just a moment...</title>\
        </head><body><script src=\"/cdn-cgi/challenge-platform/h/g/orchestrate\"></script>\
        </body></html>";

    #[tokio::test]
    async fn a_403_flagged_as_a_challenge_is_one_and_is_not_retried() {
        let err =
            mapped(ResponseTemplate::new(403).insert_header("cf-mitigated", "challenge")).await;
        assert!(
            err.is_challenge(),
            "a 403 flagged cf-mitigated: challenge is a challenge"
        );
        assert!(!err.is_retryable(), "a challenge is never retried");
    }

    #[tokio::test]
    async fn a_503_carrying_the_challenge_page_is_a_challenge_and_is_not_retried() {
        let err = mapped(ResponseTemplate::new(503).set_body_string(CHALLENGE_PAGE)).await;
        assert!(
            err.is_challenge(),
            "a 503 carrying the challenge page is a challenge"
        );
        assert!(!err.is_retryable(), "a challenged 503 is never retried");
    }

    #[tokio::test]
    async fn a_plain_503_is_no_challenge_and_stays_retryable() {
        let err = mapped(ResponseTemplate::new(503).set_body_string("upstream down")).await;
        assert!(!err.is_challenge(), "a 503 without markers is no challenge");
        assert!(err.is_retryable(), "a plain 503 stays retryable");
    }

    #[tokio::test]
    async fn a_403_without_challenge_markers_is_no_challenge() {
        let err = mapped(
            ResponseTemplate::new(403).set_body_string("<html><title>403 Forbidden</title></html>"),
        )
        .await;
        assert!(!err.is_challenge(), "a 403 without markers is no challenge");
    }

    #[tokio::test]
    async fn a_429_carrying_challenge_markers_stays_a_rate_limit() {
        let err = mapped(
            ResponseTemplate::new(429)
                .insert_header("cf-mitigated", "challenge")
                .insert_header("Retry-After", "120")
                .set_body_string(CHALLENGE_PAGE),
        )
        .await;
        assert!(err.is_rate_limit(), "a 429 is a rate limit");
        assert!(
            !err.is_challenge(),
            "a 429 is no challenge whatever markers it carries"
        );
        assert_eq!(
            Some(Duration::from_mins(2)),
            err.retry_after(),
            "a 429 keeps the wait its Retry-After names"
        );
    }

    #[test]
    fn an_answered_429_keeps_its_retry_after_and_is_no_challenge() {
        let mut limited = HeaderMap::new();
        limited.insert("Retry-After", HeaderValue::from_static("120"));
        limited.insert("cf-mitigated", HeaderValue::from_static("challenge"));
        let rate_limit = map_answer(
            StatusCode::TOO_MANY_REQUESTS,
            &limited,
            CHALLENGE_PAGE.as_bytes(),
        );
        assert_eq!(
            (Some(Duration::from_mins(2)), false),
            (rate_limit.retry_after(), rate_limit.is_challenge()),
            "a 429 keeps its Retry-After and is no challenge"
        );
    }

    #[test]
    fn an_answered_challenge_page_is_a_challenge_and_keeps_no_body() {
        let challenge = map_answer(
            StatusCode::SERVICE_UNAVAILABLE,
            &HeaderMap::new(),
            CHALLENGE_PAGE.as_bytes(),
        );
        assert!(
            challenge.is_challenge(),
            "a 503 challenge page is a challenge"
        );
        assert_eq!("", upstream_body(&challenge), "the body read is never kept");
    }

    #[tokio::test]
    async fn a_challenge_page_whose_body_is_withheld_is_still_a_challenge() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503).set_body_string(CHALLENGE_PAGE))
            .mount(&server)
            .await;
        let resp = reqwest::Client::new()
            .post(server.uri())
            .send()
            .await
            .expect("response");
        let err = map_response(resp).await;
        assert!(
            err.is_challenge(),
            "the markers are read even from a withheld body"
        );
        assert_eq!(
            "<body withheld>",
            upstream_body(&err),
            "a response not sent through send keeps no body"
        );
    }

    #[test]
    fn a_retry_after_date_is_the_wait_until_it() {
        let now: Timestamp = "2026-11-22T17:00:00Z".parse().expect("now");
        let mut headers = HeaderMap::new();
        headers.insert(
            "Retry-After",
            HeaderValue::from_static("Sun, 22 Nov 2026 17:05:30 GMT"),
        );
        assert_eq!(Some(Duration::from_secs(330)), retry_after(&headers, now));
        headers.insert(
            "Retry-After",
            HeaderValue::from_static("Sun, 22 Nov 2026 16:59:00 GMT"),
        );
        assert_eq!(
            Some(Duration::ZERO),
            retry_after(&headers, now),
            "a date already past is no wait",
        );
    }

    #[tokio::test]
    async fn map_response_truncates_oversize_body() {
        // Build a body larger than the cap to exercise the truncation arm.
        let oversize = "a".repeat(MAX_UPSTREAM_BODY_BYTES * 3);
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/big"))
            .respond_with(ResponseTemplate::new(502).set_body_string(oversize))
            .mount(&server)
            .await;
        let resp = send(reqwest::Client::new().get(format!("{}/big", server.uri())))
            .await
            .expect("response");
        let err = map_response(resp).await;
        match err {
            HttpError::Upstream { status, body, .. } => {
                assert_eq!(StatusCode::BAD_GATEWAY, status);
                assert_eq!(
                    MAX_UPSTREAM_BODY_BYTES,
                    body.len(),
                    "body must be truncated to exactly the cap",
                );
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn read_body_capped_returns_exact_bytes_under_cap() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ok"))
            .respond_with(ResponseTemplate::new(200).set_body_string("hello body"))
            .mount(&server)
            .await;
        let resp = reqwest::get(format!("{}/ok", server.uri()))
            .await
            .expect("response");
        let bytes = read_body_capped(resp).await.expect("under cap");
        assert_eq!(b"hello body".as_slice(), bytes.as_slice());
    }

    #[tokio::test]
    async fn read_body_capped_fast_rejects_on_content_length() {
        let oversize = "b".repeat(MAX_RESPONSE_BODY_BYTES + 1);
        let server = MockServer::start().await;
        // set_body_string sets a truthful Content-Length, exercising the
        // fast-reject path before any chunk is read.
        Mock::given(method("GET"))
            .and(path("/declared"))
            .respond_with(ResponseTemplate::new(200).set_body_string(oversize))
            .mount(&server)
            .await;
        let resp = reqwest::get(format!("{}/declared", server.uri()))
            .await
            .expect("response");
        assert_eq!(
            Some(MAX_RESPONSE_BODY_BYTES + 1),
            resp.content_length().and_then(|n| usize::try_from(n).ok()),
        );
        let err = read_body_capped(resp)
            .await
            .expect_err("over cap must error");
        assert!(
            matches!(err, HttpError::BodyTooLarge { limit } if limit == MAX_RESPONSE_BODY_BYTES),
            "got {err:?}",
        );
    }

    fn cf_mitigated(value: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("cf-mitigated", HeaderValue::from_static(value));
        headers
    }

    #[test]
    fn the_cf_mitigated_challenge_header_marks_a_challenge_whatever_the_body() {
        assert!(is_cloudflare_challenge(
            StatusCode::FORBIDDEN,
            &cf_mitigated("challenge"),
            b"",
        ));
        assert!(is_cloudflare_challenge(
            StatusCode::SERVICE_UNAVAILABLE,
            &cf_mitigated("Challenge"),
            b"nope",
        ));
    }

    #[test]
    fn a_challenge_page_body_marks_a_challenge_on_403_and_503_only() {
        let title = b"<html><head><title>Just a moment...</title></head></html>";
        let script = b"<script src=\"/cdn-cgi/challenge-platform/h/g/orchestrate\"></script>";
        assert!(is_cloudflare_challenge(
            StatusCode::FORBIDDEN,
            &HeaderMap::new(),
            title
        ));
        assert!(is_cloudflare_challenge(
            StatusCode::SERVICE_UNAVAILABLE,
            &HeaderMap::new(),
            script,
        ));
        assert!(!is_cloudflare_challenge(
            StatusCode::OK,
            &HeaderMap::new(),
            title
        ));
        assert!(!is_cloudflare_challenge(
            StatusCode::NOT_FOUND,
            &HeaderMap::new(),
            script
        ));
    }

    #[test]
    fn an_ordinary_rejection_is_not_a_challenge() {
        assert!(!is_cloudflare_challenge(
            StatusCode::FORBIDDEN,
            &HeaderMap::new(),
            b"<html><title>403 Forbidden</title></html>",
        ));
        assert!(!is_cloudflare_challenge(
            StatusCode::FORBIDDEN,
            &cf_mitigated("block"),
            b"",
        ));
    }
}
