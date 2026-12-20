//! [`SafeWebhookUrl`]: a webhook destination URL validated against SSRF and
//! cleartext-credential foot-guns at construction.
//!
//! ## What this does and does not defend
//!
//! IP-literal hosts are classified directly. A *hostname* host (e.g.
//! `evil.example`) is accepted at construction — its address is unknown until DNS
//! resolves at connect time, and resolving here would be both async and
//! TOCTOU-racy (DNS rebinding). The connect-time defenses live on the delivery
//! client ([`crate::delivery::delivery_client`]): no redirects, and an egress
//! guard that judges every address a hostname resolves to by
//! [`address_block_reason`], so the connection goes only to addresses judged.
//! The single always-rejected hostname is `localhost` (and `*.localhost`, reserved by
//! RFC 6761 to resolve to loopback), since accepting it would defeat the
//! loopback check for the one name guaranteed to resolve there.

use std::net::IpAddr;

use cider_common::egress::{self, AddressClass};
use cider_common::redact;
use url::{Host, ParseError, Url};

/// The field name every webhook URL rejection opens with.
pub const WEBHOOK_URL_LABEL: &str = "webhook url";

const SCHEME_HTTP: &str = "http";
const SCHEME_HTTPS: &str = "https";

const LOCALHOST: &str = "localhost";
const LOCALHOST_SUFFIX: &str = ".localhost";

/// Why a candidate webhook URL was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WebhookUrlError {
    /// The string did not parse as an absolute URL. Carries the parser's
    /// reason, never the input: a webhook URL holds its credentials in its
    /// userinfo, path and query, and this error is logged.
    #[error("{label} is not a valid absolute URL: {0}", label = WEBHOOK_URL_LABEL)]
    Malformed(ParseError),
    /// The scheme was something other than `http` or `https`.
    #[error("{label} scheme must be http or https, got {0:?}", label = WEBHOOK_URL_LABEL)]
    UnsupportedScheme(String),
    /// The URL had no host component (e.g. `http:///path`).
    #[error("{label} has no host", label = WEBHOOK_URL_LABEL)]
    MissingHost,
    /// The host is a loopback / link-local / cloud-metadata / unspecified /
    /// multicast address, or the reserved `localhost` name. Never permitted,
    /// even with private addresses opted in.
    #[error(
        "{label} host {0} is a forbidden internal/loopback address",
        label = WEBHOOK_URL_LABEL
    )]
    ForbiddenAddress(String),
    /// The host is a private (RFC 1918 / ULA / CGN) address and private targets
    /// were not opted in for this construction.
    #[error(
        "{label} host {0} is a private address; private targets need Allow local-network \
         addresses turned on in Settings → Network",
        label = WEBHOOK_URL_LABEL
    )]
    PrivateAddressNotAllowed(String),
}

/// A webhook destination URL validated against SSRF and cleartext foot-guns.
///
/// The wrapped [`Url`] cannot be mutated, so the validated
/// invariant holds for the value's whole life.
#[derive(Clone, PartialEq, Eq)]
pub struct SafeWebhookUrl(Url);

impl SafeWebhookUrl {
    /// Validate `raw` as a webhook URL, rejecting private addresses.
    ///
    /// This is the default an operator-facing API should use. Rejects any
    /// non-`http(s)` scheme, any host that is a loopback / link-local /
    /// cloud-metadata / unspecified / multicast / private IP literal, and the
    /// reserved `localhost` name.
    ///
    /// # Errors
    /// Returns [`WebhookUrlError`] describing the first failed check.
    pub fn parse(raw: &str) -> Result<Self, WebhookUrlError> {
        Self::parse_inner(raw, false)
    }

    /// Validate `raw`, additionally permitting private (RFC 1918 / ULA / CGN)
    /// IP literals.
    ///
    /// For a single-admin LAN deployment whose webhook target is deliberately an
    /// internal host. Loopback, link-local (incl. `169.254.169.254` cloud
    /// metadata), unspecified and multicast addresses remain rejected.
    ///
    /// # Errors
    /// Returns [`WebhookUrlError`] describing the first failed check.
    pub fn parse_allowing_private(raw: &str) -> Result<Self, WebhookUrlError> {
        Self::parse_inner(raw, true)
    }

    fn parse_inner(raw: &str, allow_private: bool) -> Result<Self, WebhookUrlError> {
        let url = Url::parse(raw).map_err(WebhookUrlError::Malformed)?;

        let scheme = url.scheme();
        if scheme != SCHEME_HTTP && scheme != SCHEME_HTTPS {
            return Err(WebhookUrlError::UnsupportedScheme(scheme.to_owned()));
        }

        match url.host() {
            None => Err(WebhookUrlError::MissingHost),
            Some(Host::Domain(domain)) => {
                // `url::Url` lowercases the host but keeps trailing dot(s), so the
                // loopback FQDN `localhost.` (which the resolver still treats as
                // loopback) arrives as `Domain("localhost.")` and would slip past
                // a bare equality/suffix check. Strip *all* trailing dots so the
                // multi-dot forms (`localhost..`, `localhost...`) can't slip past
                // either, and reject a host that is empty once the dots are gone.
                let lower = domain.to_ascii_lowercase();
                let normalized = lower.trim_end_matches('.');
                if normalized.is_empty()
                    || normalized == LOCALHOST
                    || normalized.ends_with(LOCALHOST_SUFFIX)
                {
                    return Err(WebhookUrlError::ForbiddenAddress(domain.to_owned()));
                }
                Ok(Self(url.clone()))
            }
            Some(Host::Ipv4(addr)) => {
                classify(IpAddr::V4(addr), allow_private)?;
                Ok(Self(url.clone()))
            }
            Some(Host::Ipv6(addr)) => {
                classify(IpAddr::V6(addr), allow_private)?;
                Ok(Self(url.clone()))
            }
        }
    }

    /// Whether the destination is plain `http://` (as opposed to `https://`).
    #[must_use]
    pub fn is_plaintext(&self) -> bool {
        self.0.scheme() == SCHEME_HTTP
    }

    /// Whether the host is a loopback IP literal. Used to decide whether a
    /// plaintext bearer is acceptable (loopback never leaves the host).
    ///
    /// A v6 literal is judged after the same embedded-v4 fold the classifier
    /// applies, so `::ffff:127.0.0.1` and `::7f00:1` read as loopback exactly as
    /// `127.0.0.1` does; bare `::1` is loopback in its own right.
    #[must_use]
    pub fn is_loopback_host(&self) -> bool {
        let ip = match self.0.host() {
            Some(Host::Ipv4(addr)) => Some(IpAddr::V4(addr)),
            Some(Host::Ipv6(addr)) => Some(IpAddr::V6(addr)),
            Some(Host::Domain(_)) | None => None,
        };
        ip.is_some_and(|ip| matches!(AddressClass::of(ip), AddressClass::Loopback))
    }

    /// Borrow the validated [`Url`].
    #[must_use]
    pub fn as_url(&self) -> &Url {
        &self.0
    }

    /// The validated URL as a string slice (the delivery POST target).
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Wrap a `Url` without SSRF validation. **Test-only.**
    ///
    /// Exists solely for fixtures that point at a loopback wiremock server,
    /// which [`Self::parse`] correctly rejects. Gated behind the `test-util`
    /// feature so a production build cannot bypass the SSRF guard.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn from_url_trusted(url: Url) -> Self {
        Self(url)
    }
}

impl TryFrom<&str> for SafeWebhookUrl {
    type Error = WebhookUrlError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl TryFrom<String> for SafeWebhookUrl {
    type Error = WebhookUrlError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

/// `Display` round-trips the whole URL, credentials included, for storage and
/// the outbound request. It must never go into a log field: log
/// `redact::redact_url_to_origin(url.as_str())` or the redacting `Debug`.
impl core::fmt::Display for SafeWebhookUrl {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.0.as_str())
    }
}

/// `Debug` shows the origin alone: a webhook URL carries its credentials in its
/// userinfo, path and query, and `Debug` is what `{:?}` and a tracing `?field`
/// render — including through a [`crate::Subscriber`]. `Display` still
/// round-trips the whole URL.
impl core::fmt::Debug for SafeWebhookUrl {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("SafeWebhookUrl")
            .field(&redact::redact_url_to_origin(self.0.as_str()))
            .finish()
    }
}

/// The reason webhook delivery must not connect to `ip`, or `None` when it may.
///
/// The verdict [`SafeWebhookUrl`] gives a URL whose host is that literal
/// address, for the delivery client's connect-time egress guard. Loopback,
/// link-local (incl. cloud metadata), unspecified and multicast are always
/// refused; private ranges unless `allow_private`.
#[must_use]
pub fn address_block_reason(ip: IpAddr, allow_private: bool) -> Option<String> {
    classify(ip, allow_private).err().map(|err| err.to_string())
}

// Loopback is always forbidden, never gated on `allow_private`, because a webhook POST is fire-and-forget egress rather than an operator-configured service dial. The refusal names the address judged, the embedded v4 one for a v6 literal wrapping it.
fn classify(ip: IpAddr, allow_private: bool) -> Result<(), WebhookUrlError> {
    let judged = egress::judged_address(ip);
    match AddressClass::of(ip) {
        AddressClass::LinkLocal | AddressClass::Unroutable | AddressClass::Loopback => {
            Err(WebhookUrlError::ForbiddenAddress(judged.to_string()))
        }
        AddressClass::Private if !allow_private => Err(WebhookUrlError::PrivateAddressNotAllowed(
            judged.to_string(),
        )),
        AddressClass::Private | AddressClass::Public => Ok(()),
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use url::Url;

    use super::{SafeWebhookUrl, WebhookUrlError};

    fn err(raw: &str) -> WebhookUrlError {
        SafeWebhookUrl::parse(raw).expect_err("must reject")
    }

    #[test]
    fn accepts_public_https_domain() {
        let url =
            SafeWebhookUrl::parse("https://hooks.example.com/cider").expect("public https ok");
        assert_eq!("https://hooks.example.com/cider", url.as_str());
        assert!(!url.is_plaintext());
        assert!(!url.is_loopback_host());
    }

    #[test]
    fn accepts_public_http_domain() {
        let url = SafeWebhookUrl::parse("http://hooks.example.com/cider").expect("public http ok");
        assert!(url.is_plaintext());
    }

    #[test]
    fn rejects_non_http_scheme() {
        assert_eq!(
            WebhookUrlError::UnsupportedScheme("ftp".to_owned()),
            err("ftp://example.com/x")
        );
        assert_eq!(
            WebhookUrlError::UnsupportedScheme("file".to_owned()),
            err("file:///etc/passwd")
        );
        assert!(matches!(
            err("gopher://example.com"),
            WebhookUrlError::UnsupportedScheme(_)
        ));
    }

    #[test]
    fn rejects_malformed() {
        assert!(matches!(err("not a url"), WebhookUrlError::Malformed(_)));
        assert!(matches!(err(""), WebhookUrlError::Malformed(_)));
    }

    #[test]
    fn rejects_localhost_name_and_subdomain() {
        assert_eq!(
            WebhookUrlError::ForbiddenAddress("localhost".to_owned()),
            err("http://localhost:9000/hook")
        );
        // url::Url lowercases the host, so a mixed-case `LocalHost` arrives as
        // `localhost` and is rejected just the same.
        assert_eq!(
            WebhookUrlError::ForbiddenAddress("localhost".to_owned()),
            err("http://LocalHost/hook")
        );
        assert_eq!(
            WebhookUrlError::ForbiddenAddress("api.localhost".to_owned()),
            err("http://api.localhost/hook")
        );
    }

    #[test]
    fn rejects_trailing_dot_localhost_fqdn() {
        // A trailing-dot FQDN still resolves to loopback, so the absolute forms
        // `localhost.` and `*.localhost.` must be rejected exactly like their
        // dotless counterparts. `url::Url` keeps the trailing dot on a domain
        // host, so these would slip past a bare equality/suffix check.
        assert_eq!(
            WebhookUrlError::ForbiddenAddress("localhost.".to_owned()),
            err("http://localhost./hook")
        );
        assert_eq!(
            WebhookUrlError::ForbiddenAddress("api.localhost.".to_owned()),
            err("http://api.localhost./hook")
        );
        // Mixed case + trailing dot: url lowercases the host but keeps the dot,
        // so `LOCALHOST.` arrives as `localhost.` and is rejected.
        assert_eq!(
            WebhookUrlError::ForbiddenAddress("localhost.".to_owned()),
            err("http://LOCALHOST./hook")
        );
    }

    #[test]
    fn rejects_multi_trailing_dot_localhost_fqdn() {
        // A one-dot strip left the `localhost..` / `localhost...` forms reachable;
        // `url` keeps every trailing dot, so the host arrives as e.g.
        // `Domain("localhost..")`. All multi-dot forms must be rejected under both
        // the default-deny and the allow-private policies.
        for raw in [
            "http://localhost../hook",
            "http://localhost.../hook",
            "http://api.localhost../hook",
        ] {
            assert!(
                matches!(
                    SafeWebhookUrl::parse(raw),
                    Err(WebhookUrlError::ForbiddenAddress(_))
                ),
                "parse must reject {raw}"
            );
            assert!(
                matches!(
                    SafeWebhookUrl::parse_allowing_private(raw),
                    Err(WebhookUrlError::ForbiddenAddress(_))
                ),
                "parse_allowing_private must reject {raw}"
            );
        }
    }

    #[test]
    fn rejects_trailing_dot_on_blocked_ip_literal() {
        // url parses a trailing-dot IPv4 literal directly as an `Ipv4Addr` (the
        // dot is stripped before classification), so a dotted form of any blocked
        // literal is rejected by the IP path, not the domain path.
        assert!(matches!(
            err("http://127.0.0.1./x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
        assert!(matches!(
            err("http://169.254.169.254./latest/meta-data/"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
        assert!(matches!(
            err("http://0.0.0.0./x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
    }

    #[test]
    fn rejects_ipv4_loopback() {
        assert_eq!(
            WebhookUrlError::ForbiddenAddress("127.0.0.1".to_owned()),
            err("http://127.0.0.1:8080/hook")
        );
        assert!(matches!(
            err("http://127.5.6.7/x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
    }

    #[test]
    fn rejects_cloud_metadata_address() {
        assert_eq!(
            WebhookUrlError::ForbiddenAddress("169.254.169.254".to_owned()),
            err("http://169.254.169.254/latest/meta-data/")
        );
    }

    #[test]
    fn rejects_ipv4_link_local() {
        assert!(matches!(
            err("http://169.254.1.1/x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
    }

    #[test]
    fn rejects_ipv4_unspecified_and_this_host() {
        assert!(matches!(
            err("http://0.0.0.0/x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
        assert!(matches!(
            err("http://0.1.2.3/x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
    }

    #[test]
    fn rejects_ipv4_multicast_and_broadcast() {
        assert!(matches!(
            err("http://224.0.0.1/x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
        assert!(matches!(
            err("http://255.255.255.255/x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
    }

    #[test]
    fn rejects_private_ipv4_by_default() {
        for raw in [
            "http://10.0.0.5/hook",
            "http://192.168.1.10/hook",
            "http://172.16.0.1/hook",
            "http://100.64.0.1/hook",
        ] {
            assert!(
                matches!(
                    SafeWebhookUrl::parse(raw),
                    Err(WebhookUrlError::PrivateAddressNotAllowed(_))
                ),
                "expected private rejection for {raw}",
            );
        }
    }

    #[test]
    fn allows_private_ipv4_when_opted_in() {
        let url = SafeWebhookUrl::parse_allowing_private("http://192.168.1.10/hook")
            .expect("private opt-in ok");
        assert_eq!("http://192.168.1.10/hook", url.as_str());
    }

    #[test]
    fn opt_in_still_rejects_loopback_and_metadata() {
        assert!(matches!(
            SafeWebhookUrl::parse_allowing_private("http://127.0.0.1/x"),
            Err(WebhookUrlError::ForbiddenAddress(_))
        ));
        assert!(matches!(
            SafeWebhookUrl::parse_allowing_private("http://169.254.169.254/x"),
            Err(WebhookUrlError::ForbiddenAddress(_))
        ));
    }

    #[test]
    fn rejects_ipv6_loopback_and_unspecified() {
        assert!(matches!(
            err("http://[::1]:9000/x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
        assert!(matches!(
            err("http://[::]/x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
    }

    #[test]
    fn rejects_ipv6_link_local() {
        assert!(matches!(
            err("http://[fe80::1]/x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
    }

    #[test]
    fn rejects_ipv6_unique_local_by_default_allows_opt_in() {
        assert!(matches!(
            err("http://[fd00::1]/x"),
            WebhookUrlError::PrivateAddressNotAllowed(_)
        ));
        let url =
            SafeWebhookUrl::parse_allowing_private("http://[fd00::1]/x").expect("ula opt-in ok");
        assert_eq!("http://[fd00::1]/x", url.as_str());
    }

    #[test]
    fn a_private_refusal_names_the_local_network_switch() {
        assert_eq!(
            "webhook url host 192.168.1.10 is a private address; private targets need \
             Allow local-network addresses turned on in Settings → Network",
            err("http://192.168.1.10/x").to_string(),
        );
    }

    #[test]
    fn a_loopback_refusal_never_suggests_the_local_network_switch() {
        // Loopback stays refused for webhooks whatever the switch says, so
        // pointing the operator at it would be a dead end.
        let message = err("http://127.0.0.1/x").to_string();
        assert!(
            !message.contains("Allow local-network addresses"),
            "the loopback refusal must not offer the switch: {message}",
        );
    }

    #[test]
    fn rejects_ipv4_mapped_ipv6_loopback() {
        // ::ffff:127.0.0.1 must be folded to its v4 form and rejected as
        // loopback, not slipped through the v6 path.
        assert!(matches!(
            err("http://[::ffff:127.0.0.1]/x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
    }

    #[test]
    fn rejects_ipv4_mapped_ipv6_private_by_default() {
        assert!(matches!(
            err("http://[::ffff:10.0.0.1]/x"),
            WebhookUrlError::PrivateAddressNotAllowed(_)
        ));
    }

    #[test]
    fn rejects_ipv4_compatible_ipv6_loopback() {
        // `::7f00:1` is 127.0.0.1 in the deprecated compatible form (RFC 4291
        // §2.5.5.1); reading it as a plain v6 host would let the v4 loopback
        // rule be bypassed by rewriting the literal.
        assert!(matches!(
            err("http://[::7f00:1]/x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
        assert!(matches!(
            SafeWebhookUrl::parse_allowing_private("http://[::7f00:1]/x"),
            Err(WebhookUrlError::ForbiddenAddress(_))
        ));
    }

    #[test]
    fn rejects_ipv4_compatible_ipv6_private_by_default() {
        // 10.0.0.5 and the CGNAT 100.64.0.1, both in compatible form.
        for raw in ["http://[::a00:5]/x", "http://[::6440:1]/x"] {
            assert!(
                matches!(
                    SafeWebhookUrl::parse(raw),
                    Err(WebhookUrlError::PrivateAddressNotAllowed(_))
                ),
                "must gate {raw}"
            );
            assert!(
                SafeWebhookUrl::parse_allowing_private(raw).is_ok(),
                "must allow {raw} opted-in"
            );
        }
    }

    #[test]
    fn rejects_ipv4_compatible_ipv6_metadata_even_opted_in() {
        // `::a9fe:a9fe` is the 169.254.169.254 cloud-metadata address; the
        // opt-in widens private ranges, never this one.
        assert!(matches!(
            err("http://[::a9fe:a9fe]/x"),
            WebhookUrlError::ForbiddenAddress(_)
        ));
        assert!(matches!(
            SafeWebhookUrl::parse_allowing_private("http://[::a9fe:a9fe]/x"),
            Err(WebhookUrlError::ForbiddenAddress(_))
        ));
    }

    #[test]
    fn accepts_public_ipv6_literal() {
        let url =
            SafeWebhookUrl::parse("http://[2606:4700:4700::1111]/x").expect("public v6 literal ok");
        assert!(!url.is_loopback_host());
    }

    #[test]
    fn loopback_host_flag_true_only_for_loopback_literal() {
        // parse rejects loopback, so is_loopback_host is exercised through the
        // forbidden path indirectly; assert the public-literal negative here and
        // the positive on the IpAddr helper below.
        let url = SafeWebhookUrl::parse("https://example.com/x").expect("ok");
        assert!(!url.is_loopback_host());
    }

    #[test]
    fn loopback_host_flag_covers_the_embedded_v4_forms() {
        // `parse` rejects every loopback spelling, so the flag is exercised
        // through the trusted-construction seam the delivery fixtures use.
        for raw in [
            "http://127.0.0.1/x",
            "http://[::1]/x",
            "http://[::ffff:127.0.0.1]/x",
            "http://[::7f00:1]/x",
        ] {
            let url = SafeWebhookUrl::from_url_trusted(Url::parse(raw).expect("valid test url"));
            assert!(url.is_loopback_host(), "{raw} must read as loopback");
        }
    }

    #[test]
    fn try_from_str_and_string() {
        let from_str = SafeWebhookUrl::try_from("https://a.example/x").expect("str ok");
        let from_string =
            SafeWebhookUrl::try_from("https://a.example/x".to_owned()).expect("string ok");
        assert_eq!(from_str, from_string);
    }

    #[test]
    fn malformed_url_error_never_repeats_the_input() {
        let rendered = err("not a url MARK_path_secret/webhooks/1/MARK_token").to_string();

        assert_eq!(
            "webhook url is not a valid absolute URL: relative URL without a base",
            rendered
        );
    }

    #[test]
    fn debug_shows_only_the_origin() {
        let url = SafeWebhookUrl::parse(
            "https://hookuser:MARK_userinfo@hooks.example.com/webhooks/1/MARK_path?token=MARK_query",
        )
        .expect("public https ok");

        let rendered = format!("{url:?}");

        assert_eq!(
            r#"SafeWebhookUrl("https://<redacted>@hooks.example.com/<redacted>")"#,
            rendered
        );
    }

    #[test]
    fn display_round_trips_the_url() {
        let url = SafeWebhookUrl::parse("https://a.example/x").expect("ok");
        assert_eq!("https://a.example/x", url.to_string());
    }

    #[test]
    fn an_address_is_judged_exactly_as_a_url_with_that_literal_host() {
        use std::net::IpAddr;

        use super::address_block_reason;

        for (address, url) in [
            ("127.0.0.1", "http://127.0.0.1/hook"),
            ("169.254.169.254", "http://169.254.169.254/hook"),
            ("10.0.0.5", "http://10.0.0.5/hook"),
            ("100.64.0.1", "http://100.64.0.1/hook"),
            ("::1", "http://[::1]/hook"),
            ("::ffff:127.0.0.1", "http://[::ffff:127.0.0.1]/hook"),
            ("fd00::1", "http://[fd00::1]/hook"),
            ("93.184.216.34", "http://93.184.216.34/hook"),
        ] {
            let ip: IpAddr = address.parse().expect("a literal address parses");
            for allow_private in [false, true] {
                let parsed = if allow_private {
                    SafeWebhookUrl::parse_allowing_private(url)
                } else {
                    SafeWebhookUrl::parse(url)
                };
                assert_eq!(
                    parsed.err().map(|err| err.to_string()),
                    address_block_reason(ip, allow_private),
                    "{address} with allow_private={allow_private} gets the literal URL's verdict",
                );
            }
        }
    }
}
