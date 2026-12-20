//! Trusted-proxy / cookie-scheme trust surface.
//!
//! One trust surface drives both the `Secure` cookie decision and the login
//! throttle's client-IP resolution: the parsed `trusted_proxies` prefixes decide
//! which TCP peers may speak authoritative forwarded headers, and
//! [`CookieSecureMode`] overrides the inferred scheme.

use std::net::IpAddr;

use cider_common::config::CookieSecureMode;
use ipnet::IpNet;

/// Parsed trusted-proxy prefixes plus the cookie-secure override.
#[derive(Debug, Clone)]
pub struct TrustConfig {
    trusted_proxies: Vec<IpNet>,
    cookie_secure: CookieSecureMode,
}

/// A `trusted_proxies` entry that is neither a CIDR prefix nor a bare IP.
#[derive(Debug, thiserror::Error)]
#[error("invalid trusted_proxies entry '{0}': expected a CIDR prefix or a bare IP address")]
pub struct TrustConfigError(String);

impl TrustConfig {
    /// Parse `trusted_proxies` (each a CIDR prefix like `10.0.0.0/8` or a bare IP
    /// like `127.0.0.1` ⇒ `/32`, `::1` ⇒ `/128`) into prefixes, pairing them with
    /// the cookie-secure override.
    ///
    /// # Errors
    /// Returns [`TrustConfigError`] naming the first entry that parses as neither
    /// a CIDR prefix nor a bare IP.
    pub fn new(
        trusted_proxies: Vec<String>,
        cookie_secure: CookieSecureMode,
    ) -> Result<Self, TrustConfigError> {
        let mut prefixes = Vec::with_capacity(trusted_proxies.len());
        for entry in trusted_proxies {
            prefixes.push(parse_prefix(&entry).ok_or_else(|| TrustConfigError(entry.clone()))?);
        }
        for prefix in &prefixes {
            if prefix.prefix_len() == 0 {
                tracing::warn!(
                    entry = %prefix,
                    "trusted_proxies entry '{prefix}' is a zero-length prefix: it trusts EVERY \
                     peer, re-enabling forwarded-header spoofing from anywhere",
                );
            }
        }
        Ok(Self {
            trusted_proxies: prefixes,
            cookie_secure,
        })
    }

    /// The parsed trusted-proxy prefixes.
    #[must_use]
    pub fn trusted_proxies(&self) -> &[IpNet] {
        &self.trusted_proxies
    }

    /// The cookie-secure override mode.
    #[must_use]
    pub const fn cookie_secure(&self) -> CookieSecureMode {
        self.cookie_secure
    }
}

impl Default for TrustConfig {
    /// The direct-deployment shape: no trusted proxies, `cookie_secure = auto`.
    fn default() -> Self {
        Self {
            trusted_proxies: Vec::new(),
            cookie_secure: CookieSecureMode::Auto,
        }
    }
}

fn parse_prefix(entry: &str) -> Option<IpNet> {
    let entry = entry.trim();
    entry
        .parse::<IpNet>()
        .ok()
        .or_else(|| entry.parse::<IpAddr>().ok().map(IpNet::from))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::TrustConfig;
    use cider_common::config::CookieSecureMode;

    #[test]
    fn parses_cidr_and_bare_ips() {
        let trust = TrustConfig::new(
            vec![
                "10.0.0.0/8".to_owned(),
                "127.0.0.1".to_owned(),
                "::1".to_owned(),
            ],
            CookieSecureMode::Auto,
        )
        .expect("valid entries parse");
        let rendered: Vec<String> = trust
            .trusted_proxies()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            vec!["10.0.0.0/8", "127.0.0.1/32", "::1/128"],
            rendered,
            "a bare IP becomes its host prefix",
        );
    }

    #[test]
    fn zero_length_prefix_is_accepted() {
        let trust = TrustConfig::new(
            vec!["0.0.0.0/0".to_owned(), "::/0".to_owned()],
            CookieSecureMode::Auto,
        )
        .expect("a /0 prefix parses and is accepted (it only earns a loud warning)");
        assert_eq!(2, trust.trusted_proxies().len());
    }

    #[test]
    fn garbage_is_a_hard_error() {
        assert!(
            TrustConfig::new(vec!["not-a-cidr".to_owned()], CookieSecureMode::Auto).is_err(),
            "an unparseable entry must fail visibly, not be silently skipped",
        );
    }
}
