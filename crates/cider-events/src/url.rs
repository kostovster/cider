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
mod test;
