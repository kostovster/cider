//! Session-cookie parsing and `Set-Cookie` construction.
//!
//! Reads a cookie by name, resolves the request scheme behind the `Secure`
//! attribute, and builds `cider_session` / `cider_csrf` with fixed attributes.

use std::time::Duration;

use axum::http::HeaderMap;
use axum::http::header::{COOKIE, FORWARDED, HeaderValue};
use cider_common::config::CookieSecureMode;

const X_FORWARDED_PROTO: &str = "x-forwarded-proto";
const SCHEME_HTTPS: &str = "https";
const SCHEME_HTTP: &str = "http";

/// The effective request scheme for the `Secure` cookie decision.
///
/// ciderd never terminates TLS itself, so an https origin is only possible
/// behind a trusted fronting proxy: absent an authoritative forwarded scheme
/// from a trusted peer the request is plain http, and cookies must omit `Secure`
/// (a browser silently drops a `Secure` cookie set over a non-TLS origin).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    /// The request reached the origin (or its trusted proxy) over https.
    Https,
    /// The request reached the origin over plain http.
    Http,
}

impl Scheme {
    /// Whether a cookie set under this scheme carries the `Secure` attribute.
    /// https ⇒ `Secure`; http ⇒ not.
    #[must_use]
    pub const fn is_secure(self) -> bool {
        matches!(self, Self::Https)
    }
}

/// Resolve the effective request scheme from the proxy/forwarding headers.
///
/// A forwarded scheme is honoured only when `peer_trusted` is set — i.e. the TCP
/// peer is inside the configured `trusted_proxies` set. Honours
/// `X-Forwarded-Proto` first (the common single-value proxy header), then RFC
/// 7239 `Forwarded: proto=`. An untrusted peer, an absent header, or a header
/// that is present but not a known scheme all resolve to [`Scheme::Http`]:
/// ciderd is not itself a TLS origin, so anything but an authoritative
/// forwarded-https from a trusted proxy is plain http.
#[must_use]
pub fn scheme_from_headers(headers: &HeaderMap, peer_trusted: bool) -> Scheme {
    if !peer_trusted {
        return Scheme::Http;
    }
    if let Some(proto) = headers
        .get(X_FORWARDED_PROTO)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    {
        // `X-Forwarded-Proto` may carry a comma list (proxy chain); the first
        // entry is the original client-facing scheme.
        let first = proto.split(',').next().unwrap_or(proto).trim();
        if first.eq_ignore_ascii_case(SCHEME_HTTPS) {
            return Scheme::Https;
        }
        if first.eq_ignore_ascii_case(SCHEME_HTTP) {
            return Scheme::Http;
        }
    }
    if let Some(scheme) = forwarded_proto(headers) {
        return scheme;
    }
    Scheme::Http
}

/// Apply the operator's [`CookieSecureMode`] over the inferred request scheme.
///
/// `Always` forces [`Scheme::Https`] (cookie carries `Secure`), `Never` forces
/// [`Scheme::Http`] (no `Secure`), and `Auto` defers to the inferred `scheme`.
#[must_use]
pub const fn effective_scheme(mode: CookieSecureMode, scheme: Scheme) -> Scheme {
    match mode {
        CookieSecureMode::Always => Scheme::Https,
        CookieSecureMode::Never => Scheme::Http,
        CookieSecureMode::Auto => scheme,
    }
}

fn forwarded_proto(headers: &HeaderMap) -> Option<Scheme> {
    let raw = headers.get(FORWARDED).and_then(|v| v.to_str().ok())?;
    // Take the first forwarding element (the closest-to-client hop).
    let first = raw.split(',').next().unwrap_or(raw);
    for directive in first.split(';') {
        let mut parts = directive.splitn(2, '=');
        let key = parts.next().map(str::trim).unwrap_or_default();
        if key.eq_ignore_ascii_case("proto") {
            let value = parts.next().map(str::trim).unwrap_or_default();
            // The value may be quoted: `proto="https"`.
            let value = value.trim_matches('"');
            if value.eq_ignore_ascii_case(SCHEME_HTTPS) {
                return Some(Scheme::Https);
            }
            if value.eq_ignore_ascii_case(SCHEME_HTTP) {
                return Some(Scheme::Http);
            }
        }
    }
    None
}

/// Read the value of cookie `name` from the request's `Cookie` header.
///
/// Tolerates multiple `Cookie` headers and the standard `;`-separated cookie
/// list. Returns the first match's value (browsers do not send duplicate names
/// for one path). An empty value is returned as `Some("")` — the caller decides
/// whether empty is acceptable.
#[must_use]
pub fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for header in headers.get_all(COOKIE) {
        let Ok(raw) = header.to_str() else { continue };
        for pair in raw.split(';') {
            let pair = pair.trim();
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            if key.trim() == name {
                return Some(value.trim().to_owned());
            }
        }
    }
    None
}

/// A `Set-Cookie` value for `name=value` with the fixed attributes.
///
/// `Path=/`, `Max-Age` (`max_age` in whole seconds), `SameSite=Lax`, `HttpOnly`
/// when `http_only`, and `Secure` when `scheme.is_secure()`.
#[must_use]
pub fn build_set_cookie(
    name: &str,
    value: &str,
    max_age: Duration,
    http_only: bool,
    scheme: Scheme,
) -> HeaderValue {
    let max_age = max_age.as_secs();
    let mut cookie = format!("{name}={value}; Path=/; Max-Age={max_age}; SameSite=Lax");
    if http_only {
        cookie.push_str("; HttpOnly");
    }
    if scheme.is_secure() {
        cookie.push_str("; Secure");
    }
    HeaderValue::from_str(&cookie).unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// Build a `Set-Cookie` value that clears `name` (expired, empty value).
/// Mirrors the set attributes so the browser
/// matches and overwrites the live cookie.
#[must_use]
pub fn build_clear_cookie(name: &str, http_only: bool, scheme: Scheme) -> HeaderValue {
    let mut cookie =
        format!("{name}=; Path=/; SameSite=Lax; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT");
    if http_only {
        cookie.push_str("; HttpOnly");
    }
    if scheme.is_secure() {
        cookie.push_str("; Secure");
    }
    HeaderValue::from_str(&cookie).unwrap_or_else(|_| HeaderValue::from_static(""))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{
        Scheme, build_clear_cookie, build_set_cookie, effective_scheme, read_cookie,
        scheme_from_headers,
    };
    use std::time::Duration;

    use axum::http::HeaderMap;
    use axum::http::header::COOKIE;
    use cider_common::config::CookieSecureMode;

    fn cookie_header(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(COOKIE, value.parse().expect("cookie header value"));
        h
    }

    #[test]
    fn reads_a_named_cookie_among_many() {
        let h = cookie_header("a=1; cider_session=sess-xyz; b=2");
        assert_eq!(
            Some("sess-xyz".to_owned()),
            read_cookie(&h, "cider_session")
        );
    }

    #[test]
    fn missing_cookie_is_none() {
        let h = cookie_header("a=1; b=2");
        assert_eq!(None, read_cookie(&h, "cider_session"));
    }

    #[test]
    fn empty_cookie_value_is_some_empty() {
        let h = cookie_header("cider_session=");
        assert_eq!(Some(String::new()), read_cookie(&h, "cider_session"));
    }

    #[test]
    fn set_cookie_carries_httponly_and_secure_on_https() {
        let value = build_set_cookie(
            "cider_session",
            "tok",
            Duration::from_mins(1),
            true,
            Scheme::Https,
        );
        let rendered = value.to_str().expect("ascii");
        assert!(rendered.contains("cider_session=tok"));
        assert!(rendered.contains("HttpOnly"));
        assert!(rendered.contains("Secure"));
        assert!(rendered.contains("SameSite=Lax"));
        assert!(rendered.contains("Max-Age=60"));
    }

    #[test]
    fn set_cookie_omits_secure_on_http_and_httponly_when_readable() {
        let value = build_set_cookie(
            "cider_csrf",
            "tok",
            Duration::from_mins(1),
            false,
            Scheme::Http,
        );
        let rendered = value.to_str().expect("ascii");
        assert!(!rendered.contains("HttpOnly"));
        assert!(!rendered.contains("Secure"));
    }

    #[test]
    fn https_is_secure_http_is_not() {
        assert!(Scheme::Https.is_secure());
        assert!(!Scheme::Http.is_secure());
    }

    #[test]
    fn trusted_peer_honours_x_forwarded_proto() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-proto", "https".parse().expect("hv"));
        assert_eq!(Scheme::Https, scheme_from_headers(&h, true));
    }

    #[test]
    fn untrusted_peer_ignores_x_forwarded_proto() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-proto", "https".parse().expect("hv"));
        assert_eq!(
            Scheme::Http,
            scheme_from_headers(&h, false),
            "a forwarded scheme from an untrusted peer must not upgrade to https",
        );
    }

    #[test]
    fn trusted_peer_honours_rfc7239_forwarded_proto() {
        let mut h = HeaderMap::new();
        h.insert("forwarded", "proto=https".parse().expect("hv"));
        assert_eq!(Scheme::Https, scheme_from_headers(&h, true));
    }

    #[test]
    fn scheme_absent_is_http_even_when_trusted() {
        assert_eq!(Scheme::Http, scheme_from_headers(&HeaderMap::new(), true));
    }

    #[test]
    fn always_mode_forces_secure() {
        assert!(effective_scheme(CookieSecureMode::Always, Scheme::Http).is_secure());
    }

    #[test]
    fn never_mode_forbids_secure() {
        assert!(!effective_scheme(CookieSecureMode::Never, Scheme::Https).is_secure());
    }

    #[test]
    fn auto_mode_follows_https_scheme() {
        assert!(effective_scheme(CookieSecureMode::Auto, Scheme::Https).is_secure());
    }

    #[test]
    fn auto_mode_follows_http_scheme() {
        assert!(!effective_scheme(CookieSecureMode::Auto, Scheme::Http).is_secure());
    }

    #[test]
    fn clear_cookie_expires_immediately() {
        let value = build_clear_cookie("cider_session", true, Scheme::Https);
        let rendered = value.to_str().expect("ascii");
        assert!(rendered.contains("Max-Age=0"));
        assert!(rendered.contains("cider_session=;"));
    }
}
