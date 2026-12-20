//! Webhook subscriber configuration and event-type filtering.
//!
//! The bearer is held in [`BearerToken`], a
//! redacting newtype that never appears in `Debug` output and carries no
//! `Serialize` impl — a subscriber record can never leak its token to a log or
//! a wire response, by construction.
//!
//! A subscriber with no patterns wants nothing — explicit
//! opt-in, never a fail-open match-all default.

use core::fmt;

use cider_common::redact;

use crate::glob;
use crate::url::SafeWebhookUrl;

/// A bearer token for `Authorization: Bearer <token>` on delivery.
///
/// Redacts in `Debug` and carries no `Serialize` so the secret cannot reach a
/// log line or a serialized response. The plaintext is reachable only through
/// [`Self::expose`], called at the single delivery site that sets the header.
#[derive(Clone, PartialEq, Eq)]
pub struct BearerToken(String);

impl BearerToken {
    /// Wrap a plaintext bearer token.
    #[must_use]
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    /// Borrow the plaintext token. Call only at the delivery site that builds
    /// the `Authorization` header; never log the result.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for BearerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BearerToken(REDACTED)")
    }
}

/// One configured webhook subscriber.
///
/// `event_patterns` are minimal `*`-glob patterns over CloudEvents `type`
/// strings (e.g. `cider.media.*`). An empty pattern set matches nothing.
#[derive(Clone)]
pub struct Subscriber {
    /// Operator-facing subscriber name.
    pub name: String,
    /// Validated destination URL the CloudEvent is POSTed to.
    pub url: SafeWebhookUrl,
    /// Optional bearer token for the `Authorization` header.
    pub bearer: Option<BearerToken>,
    /// Event-type glob patterns this subscriber wants.
    pub event_patterns: Vec<String>,
}

impl Subscriber {
    /// Construct a subscriber from an already-validated [`SafeWebhookUrl`].
    ///
    /// Warns (never blocks) when a bearer token is configured on a plain
    /// `http://` non-loopback URL: the token would cross the wire in the clear.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        url: SafeWebhookUrl,
        bearer: Option<BearerToken>,
        event_patterns: Vec<String>,
    ) -> Self {
        let name = name.into();
        if bearer.is_some() && url.is_plaintext() && !url.is_loopback_host() {
            tracing::warn!(
                subscriber = %name,
                url = %redact::redact_url_to_origin(url.as_str()),
                "webhook subscriber sends a bearer token over plaintext http to a \
                 non-loopback host; the token will cross the wire unencrypted",
            );
        }
        Self {
            name,
            url,
            bearer,
            event_patterns,
        }
    }

    /// Whether this subscriber wants an event of `event_type`.
    ///
    /// True when any configured pattern matches under the minimal `*`-glob.
    /// An empty pattern set yields `false` — subscribers opt in explicitly.
    #[must_use]
    pub fn wants(&self, event_type: &str) -> bool {
        self.event_patterns
            .iter()
            .any(|pattern| glob::matches(pattern, event_type))
    }
}

/// `Debug` deliberately omits the bearer entirely (already redacting via
/// [`BearerToken`]) and is implemented by hand so adding a future secret field
/// cannot accidentally derive into the output.
impl fmt::Debug for Subscriber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subscriber")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("has_bearer", &self.bearer.is_some())
            .field("event_patterns", &self.event_patterns)
            .finish()
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{BearerToken, Subscriber};
    use crate::url::SafeWebhookUrl;

    fn url(raw: &str) -> SafeWebhookUrl {
        SafeWebhookUrl::parse(raw).expect("valid test url")
    }

    fn sub(patterns: &[&str]) -> Subscriber {
        Subscriber::new(
            "test",
            url("https://hooks.example.com/hook"),
            None,
            patterns.iter().map(|p| (*p).to_owned()).collect(),
        )
    }

    #[test]
    fn empty_pattern_set_wants_nothing() {
        let s = sub(&[]);
        assert!(!s.wants("cider.media.imported.v1"));
        assert!(!s.wants("anything"));
    }

    #[test]
    fn any_of_multiple_patterns_matches() {
        let s = sub(&["cider.indexer.*", "cider.request.created.v1"]);
        assert!(s.wants("cider.indexer.failed.v1"));
        assert!(s.wants("cider.request.created.v1"));
        assert!(!s.wants("cider.request.approved.v1"));
    }

    #[test]
    fn bearer_token_redacts_in_debug() {
        let token = BearerToken::new("super-secret-value");
        let rendered = format!("{token:?}");
        assert!(
            !rendered.contains("super-secret-value"),
            "token leaked: {rendered}"
        );
        assert_eq!("BearerToken(REDACTED)", rendered);
    }

    #[test]
    fn bearer_token_exposes_plaintext_only_via_expose() {
        let token = BearerToken::new("abc123");
        assert_eq!("abc123", token.expose());
    }

    #[test]
    fn subscriber_debug_does_not_render_bearer_value() {
        let s = Subscriber::new(
            "s",
            url("https://x.example/hook"),
            Some(BearerToken::new("leak-me")),
            vec!["*".to_owned()],
        );
        let rendered = format!("{s:?}");
        assert!(!rendered.contains("leak-me"), "bearer leaked: {rendered}");
        assert!(rendered.contains("has_bearer: true"));
    }

    #[test]
    fn subscriber_debug_renders_only_the_url_origin() {
        let s = Subscriber::new(
            "s",
            url("https://hooks.example.com/webhooks/1/MARK_path_secret?token=MARK_query_secret"),
            None,
            vec!["*".to_owned()],
        );
        let rendered = format!("{s:?}");
        assert_eq!(
            r#"Subscriber { name: "s", url: SafeWebhookUrl("https://hooks.example.com/<redacted>"), has_bearer: false, event_patterns: ["*"] }"#,
            rendered
        );
    }

    #[test]
    fn subscriber_url_is_a_validated_type() {
        // An SSRF/loopback target cannot even be turned into a SafeWebhookUrl,
        // so a Subscriber can never carry one — the field type is the guarantee.
        assert!(SafeWebhookUrl::parse("http://169.254.169.254/hook").is_err());
        assert!(SafeWebhookUrl::parse("http://127.0.0.1/hook").is_err());
        let s = sub(&["cider.media.*"]);
        assert_eq!("https://hooks.example.com/hook", s.url.as_str());
    }
}
