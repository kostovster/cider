//! Trusted-proxy client-IP extraction.
//!
//! Behind a reverse proxy the TCP peer is the proxy, not the client; the real
//! client IP rides in `X-Forwarded-For`. XFF is caller-controlled, so it is
//! trusted only when the connection itself originates from a configured trusted
//! prefix. With no trusted prefixes the header is ignored entirely (secure
//! default — never trust XFF unless explicitly told which hops are proxies).

use std::net::IpAddr;

use axum::http::HeaderMap;
use ipnet::IpNet;

// Lower-case; `HeaderMap` lookup is case-insensitive.
const XFF_HEADER: &str = "x-forwarded-for";

/// Resolve the client IP from `headers`/`conn_ip` given the set of `trusted`
/// proxy prefixes.
///
/// - If `conn_ip` is NOT inside any trusted prefix, the connection is direct
///   (or from an untrusted hop): return `conn_ip` and ignore XFF.
/// - If `conn_ip` IS trusted, walk `X-Forwarded-For` right-to-left and return
///   the first entry that is not itself a trusted prefix — the real client just
///   beyond the trusted proxy chain.
/// - Empty `trusted` ⇒ always return `conn_ip` (secure default).
/// - A malformed, empty, or fully-trusted XFF chain falls back to `conn_ip`.
///
/// Every returned address is canonical ([`IpAddr::to_canonical`]), the XFF-derived
/// one included: callers key state on it (login-throttle buckets, log identity),
/// so `a.b.c.d` and `::ffff:a.b.c.d` must be one client, not two.
#[must_use]
pub fn extract_client_ip(headers: &HeaderMap, trusted: &[IpNet], conn_ip: IpAddr) -> IpAddr {
    let conn_ip = conn_ip.to_canonical();
    if !is_trusted_peer(conn_ip, trusted) {
        return conn_ip;
    }
    headers
        .get(XFF_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| rightmost_untrusted(raw, trusted))
        .map_or(conn_ip, |client_ip| client_ip.to_canonical())
}

/// Whether `peer` falls inside any trusted prefix.
///
/// The comparison is on the canonical form ([`IpAddr::to_canonical`]) so a
/// v4-mapped-v6 peer (`::ffff:a.b.c.d`, how a dual-stack listener reports an
/// IPv4 client) matches a plain IPv4 prefix. Vacuously false for an empty
/// trusted set, which is what makes the empty-set case ignore forwarded headers.
#[must_use]
pub fn is_trusted_peer(peer: IpAddr, trusted: &[IpNet]) -> bool {
    let peer = peer.to_canonical();
    trusted.iter().any(|net| net.contains(&peer))
}

fn rightmost_untrusted(raw: &str, trusted: &[IpNet]) -> Option<IpAddr> {
    raw.split(',')
        .rev()
        .filter_map(parse_forwarded_entry)
        .find(|ip| !is_trusted_peer(*ip, trusted))
}

fn parse_forwarded_entry(entry: &str) -> Option<IpAddr> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .parse::<IpAddr>()
        .ok()
        .or_else(|| parse_bracketed_v6(trimmed))
        .or_else(|| parse_with_port(trimmed))
}

fn parse_bracketed_v6(entry: &str) -> Option<IpAddr> {
    entry
        .strip_prefix('[')
        .and_then(|rest| rest.split(']').next())
        .and_then(|inner| inner.parse::<IpAddr>().ok())
}

// Only applies when exactly one colon is present, so a bare IPv6 literal (many colons) is never mis-split here.
fn parse_with_port(entry: &str) -> Option<IpAddr> {
    let mut parts = entry.split(':');
    parts
        .next()
        .filter(|_host| parts.next().is_some() && parts.next().is_none())
        .and_then(|host| host.parse::<IpAddr>().ok())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{extract_client_ip, is_trusted_peer};
    use crate::auth::ratelimit::{LoginRateLimitConfig, LoginRateLimiter, RetryAfter};
    use axum::http::HeaderMap;
    use ipnet::IpNet;
    use std::net::IpAddr;

    fn ip(s: &str) -> IpAddr {
        s.parse().expect("test ip literal parses")
    }

    fn net(s: &str) -> IpNet {
        s.parse().expect("test ip prefix parses")
    }

    fn headers_with_xff(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", value.parse().expect("header value"));
        h
    }

    #[test]
    fn empty_trusted_always_returns_conn_ip() {
        let h = headers_with_xff("203.0.113.9");
        assert_eq!(
            ip("198.51.100.1"),
            extract_client_ip(&h, &[], ip("198.51.100.1"))
        );
    }

    #[test]
    fn untrusted_conn_ignores_xff() {
        let h = headers_with_xff("203.0.113.9");
        let trusted = [net("10.0.0.0/8")];
        assert_eq!(
            ip("198.51.100.1"),
            extract_client_ip(&h, &trusted, ip("198.51.100.1"))
        );
    }

    #[test]
    fn trusted_conn_returns_rightmost_untrusted_xff() {
        let h = headers_with_xff("203.0.113.9, 10.0.0.5, 10.0.0.6");
        let trusted = [net("10.0.0.0/8")];
        assert_eq!(
            ip("203.0.113.9"),
            extract_client_ip(&h, &trusted, ip("10.0.0.6"))
        );
    }

    #[test]
    fn missing_header_falls_back_to_conn_ip() {
        let trusted = [net("10.0.0.0/8")];
        assert_eq!(
            ip("10.0.0.6"),
            extract_client_ip(&HeaderMap::new(), &trusted, ip("10.0.0.6"))
        );
    }

    #[test]
    fn empty_header_falls_back_to_conn_ip() {
        let h = headers_with_xff("");
        let trusted = [net("10.0.0.0/8")];
        assert_eq!(
            ip("10.0.0.6"),
            extract_client_ip(&h, &trusted, ip("10.0.0.6"))
        );
    }

    #[test]
    fn whitespace_and_trailing_comma_are_tolerated() {
        let h = headers_with_xff("  203.0.113.9 ,  10.0.0.5 , ");
        let trusted = [net("10.0.0.0/8")];
        assert_eq!(
            ip("203.0.113.9"),
            extract_client_ip(&h, &trusted, ip("10.0.0.6"))
        );
    }

    #[test]
    fn ipv4_with_port_is_parsed() {
        let h = headers_with_xff("203.0.113.9:51234, 10.0.0.5");
        let trusted = [net("10.0.0.0/8")];
        assert_eq!(
            ip("203.0.113.9"),
            extract_client_ip(&h, &trusted, ip("10.0.0.6"))
        );
    }

    #[test]
    fn ipv6_literal_is_parsed() {
        let h = headers_with_xff("2001:db8::1, 10.0.0.5");
        let trusted = [net("10.0.0.0/8")];
        assert_eq!(
            ip("2001:db8::1"),
            extract_client_ip(&h, &trusted, ip("10.0.0.6"))
        );
    }

    #[test]
    fn bracketed_ipv6_with_port_is_parsed() {
        let h = headers_with_xff("[2001:db8::1]:443, 10.0.0.5");
        let trusted = [net("10.0.0.0/8")];
        assert_eq!(
            ip("2001:db8::1"),
            extract_client_ip(&h, &trusted, ip("10.0.0.6"))
        );
    }

    #[test]
    fn all_trusted_chain_falls_back_to_conn_ip() {
        let h = headers_with_xff("10.0.0.4, 10.0.0.5, 10.0.0.6");
        let trusted = [net("10.0.0.0/8")];
        assert_eq!(
            ip("10.0.0.6"),
            extract_client_ip(&h, &trusted, ip("10.0.0.6"))
        );
    }

    #[test]
    fn ipv6_trusted_prefix_is_honoured() {
        let h = headers_with_xff("2001:db8::99, fd00::1");
        let trusted = [net("fd00::/8")];
        assert_eq!(
            ip("2001:db8::99"),
            extract_client_ip(&h, &trusted, ip("fd00::1"))
        );
    }

    #[test]
    fn garbage_entries_are_skipped() {
        let h = headers_with_xff("not-an-ip, 203.0.113.9, 10.0.0.5");
        let trusted = [net("10.0.0.0/8")];
        assert_eq!(
            ip("203.0.113.9"),
            extract_client_ip(&h, &trusted, ip("10.0.0.6"))
        );
    }

    #[test]
    fn is_trusted_peer_canonicalises_v4_mapped_v6() {
        assert!(is_trusted_peer(ip("::ffff:10.0.0.1"), &[net("10.0.0.0/8")]));
    }

    #[test]
    fn is_trusted_peer_matches_plain_v4() {
        assert!(is_trusted_peer(ip("10.0.0.1"), &[net("10.0.0.0/8")]));
    }

    #[test]
    fn is_trusted_peer_rejects_out_of_range_canonical_v4() {
        assert!(!is_trusted_peer(
            ip("::ffff:203.0.113.9"),
            &[net("10.0.0.0/8")]
        ));
    }

    #[test]
    fn extract_client_ip_canonicalises_v4_mapped_v6_conn() {
        let h = headers_with_xff("203.0.113.9");
        let trusted = [net("10.0.0.0/8")];
        assert_eq!(
            ip("203.0.113.9"),
            extract_client_ip(&h, &trusted, ip("::ffff:10.0.0.1")),
            "a v4-mapped-v6 conn ip inside a v4 trusted prefix must be treated as trusted",
        );
    }

    #[test]
    fn v4_mapped_v6_and_plain_v4_xff_share_one_rate_limit_bucket() {
        const NOW_SECS: i64 = 0;
        let trusted = [net("10.0.0.0/8")];
        let conn_ip = ip("10.0.0.6");
        let mapped = extract_client_ip(&headers_with_xff("::ffff:203.0.113.9"), &trusted, conn_ip);
        let plain = extract_client_ip(&headers_with_xff("203.0.113.9"), &trusted, conn_ip);
        assert_eq!(
            plain, mapped,
            "both XFF spellings of one client must extract to a single address",
        );

        let config = LoginRateLimitConfig::default();
        let limiter = LoginRateLimiter::new(config);
        for _ in 0..=config.free_attempts {
            limiter.record_failure(mapped, NOW_SECS);
        }
        assert_eq!(
            Err(RetryAfter {
                seconds: config.base_backoff_secs
            }),
            limiter.check(plain, NOW_SECS),
            "failures logged under ::ffff:a.b.c.d must throttle the plain a.b.c.d form",
        );
    }
}
