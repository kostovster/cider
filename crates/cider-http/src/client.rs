//! Project-wide `reqwest::Client` builder with sensible defaults.
//!
//! Adapter crates use this rather than constructing `reqwest::Client`
//! directly so retry, rate-limit, UA, redirect policy, and timeout are
//! uniform across every external call.
//!
//! Clients that carry a credential in the URL (TMDB's `api_key` query
//! param, Plex's `X-Plex-Token` query param) or that deliver to an
//! operator-supplied destination (webhook delivery) MUST narrow the
//! redirect policy via [`Builder::with_redirect_policy`] — a default
//! cross-host-following client leaks those credentials to whatever host a
//! malicious or misconfigured upstream redirects to, and turns webhook
//! delivery into an SSRF amplifier.
//!
//! Clients that dial an operator- or upstream-supplied destination install the
//! connect-time egress guard via [`Builder::with_egress_guard`].

use std::sync::Arc;
use std::time::Duration;

use reqwest::cookie::{CookieStore, Jar};
use reqwest::header::HeaderValue;
use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder};
use url::Url;

use crate::egress::EgressGuard;

const DEFAULT_TIMEOUT_SECS: u64 = 10;
const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 3;
const MAX_REDIRECTS: usize = 10;
const USER_AGENT: &str = concat!("cider/", env!("CARGO_PKG_VERSION"));

/// Redirect-following policy for a built client.
///
/// The default ([`RedirectPolicy::Limited`] with `MAX_REDIRECTS` hops)
/// matches a normal browser-style fetch and is correct for clients that
/// carry no credential in the request (e.g. The Pirate Bay's search).
/// Clients whose URL carries a secret, or that POST to an operator-supplied
/// URL, must pick a stricter variant so a redirect cannot exfiltrate the
/// secret or be used to reach an internal host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RedirectPolicy {
    /// Follow up to `MAX_REDIRECTS` redirects regardless of host. The
    /// project default; matches `reqwest`'s own default behaviour.
    #[default]
    Limited,
    /// Follow no redirects at all. A 3xx response is returned to the
    /// caller verbatim (and, because it is not a 2xx, fails closed through
    /// the adapters' status check). The safest choice for credential-in-URL
    /// clients that never legitimately redirect (TMDB, Plex).
    None,
    /// Follow up to `MAX_REDIRECTS` redirects while the target stays the same
    /// *origin* — the scheme, host, and port all match the original request.
    /// A cross-origin hop is stopped, so a credential bound to the original
    /// origin is never replayed elsewhere; an https→http downgrade or a
    /// port-shift on the same host changes the origin and is stopped too. The
    /// correct policy for a client whose request URL carries a credential and
    /// may legitimately redirect within its own origin (a tracker's `.torrent`
    /// link to its own file host).
    SameOriginOnly,
}

impl RedirectPolicy {
    // The client dials a literal without resolving it, so the guard's resolver never sees such a hop; a hostname hop is judged when it resolves.
    fn into_guarded_reqwest(self, egress: Option<EgressGuard>) -> Policy {
        let policy = self.into_reqwest();
        match (self, egress) {
            (Self::None, _) | (_, None) => policy,
            (Self::Limited | Self::SameOriginOnly, Some(guard)) => {
                Policy::custom(move |attempt| match guard.literal_refusal(attempt.url()) {
                    Some(refused) => attempt.error(refused),
                    None => policy.redirect(attempt),
                })
            }
        }
    }

    fn into_reqwest(self) -> Policy {
        match self {
            Self::Limited => Policy::limited(MAX_REDIRECTS),
            Self::None => Policy::none(),
            Self::SameOriginOnly => {
                let limited = Policy::limited(MAX_REDIRECTS);
                Policy::custom(move |attempt| {
                    let Some(origin) = attempt.previous().first() else {
                        return attempt.follow();
                    };
                    let target = attempt.url();
                    let same_origin = origin.scheme() == target.scheme()
                        && origin.host_str() == target.host_str()
                        && origin.port_or_known_default() == target.port_or_known_default();
                    if same_origin {
                        limited.redirect(attempt)
                    } else {
                        attempt.stop()
                    }
                })
            }
        }
    }
}

/// Builder wrapper around `reqwest::ClientBuilder` with project defaults.
pub struct Builder {
    inner: ClientBuilder,
    redirect: RedirectPolicy,
    egress: Option<EgressGuard>,
}

impl Builder {
    /// Start a new builder with the project defaults applied.
    #[must_use]
    pub fn new() -> Self {
        let inner = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(DEFAULT_TIMEOUT_SECS))
            .connect_timeout(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS));
        Self {
            inner,
            redirect: RedirectPolicy::default(),
            egress: None,
        }
    }

    /// Override the redirect-following policy.
    ///
    /// Use [`RedirectPolicy::None`] or [`RedirectPolicy::SameOriginOnly`] for
    /// any client whose request URL carries a credential, or that delivers
    /// to an operator-supplied URL, so a redirect cannot leak the credential
    /// cross-host or be used for SSRF.
    #[must_use]
    pub fn with_redirect_policy(mut self, policy: RedirectPolicy) -> Self {
        self.redirect = policy;
        self
    }

    /// Judge every connection by `guard` ([`crate::egress`]): each hostname the
    /// client resolves — the request's and every redirect hop's — is refused when
    /// any address it resolves to is blocked, the connection goes to exactly the
    /// addresses judged, and an IP-literal redirect hop is judged before it is
    /// followed.
    ///
    /// The client ignores the `HTTP(S)_PROXY` environment: a proxy resolves the
    /// destination itself, out of the guard's sight.
    #[must_use]
    pub fn with_egress_guard(mut self, guard: EgressGuard) -> Self {
        self.egress = Some(guard);
        self
    }

    /// Override the per-request timeout.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.inner = self.inner.timeout(timeout);
        self
    }

    /// Override the per-request timeout only when `timeout` is [`Some`]; a
    /// [`None`] keeps the project default (`DEFAULT_TIMEOUT_SECS`).
    #[must_use]
    pub fn with_optional_timeout(self, timeout: Option<Duration>) -> Self {
        match timeout {
            Some(timeout) => self.with_timeout(timeout),
            None => self,
        }
    }

    /// Override the User-Agent header.
    #[must_use]
    pub fn with_user_agent(mut self, ua: impl Into<String>) -> Self {
        self.inner = self.inner.user_agent(ua.into());
        self
    }

    /// Store the session cookies login responses set in `jar`, for adapters
    /// that authenticate via cookie sessions (e.g. qBittorrent password mode).
    ///
    /// The client never sends them itself: the adapter replays them as an
    /// explicit `Cookie` header read from `jar`. A cookie the client attached
    /// would be added after [`crate::error::send`] records the request's
    /// credentials, so an upstream echoing it into an error body would carry
    /// the session out unredacted; a request that skips the replay goes out
    /// without a session instead and fails its auth visibly.
    #[must_use]
    pub fn with_cookie_jar(mut self, jar: Arc<Jar>) -> Self {
        self.inner = self.inner.cookie_provider(Arc::new(StoreOnly(jar)));
        self
    }

    /// Finalise the builder. Returns a `reqwest::Client` ready for use.
    ///
    /// # Errors
    /// Returns the underlying `reqwest::Error` if the TLS backend fails
    /// to initialise.
    pub fn build(self) -> Result<Client, reqwest::Error> {
        let resolver = self.egress.as_ref().map(EgressGuard::resolver);
        let inner = self
            .inner
            .redirect(self.redirect.into_guarded_reqwest(self.egress));
        match resolver {
            Some(resolver) => inner.dns_resolver(resolver).no_proxy().build(),
            None => inner.build(),
        }
    }
}

impl Default for Builder {
    fn default() -> Self {
        Self::new()
    }
}

// A cookie store that records what responses set in its jar and attaches nothing to a request.
struct StoreOnly(Arc<Jar>);

impl CookieStore for StoreOnly {
    fn set_cookies(&self, cookie_headers: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        self.0.set_cookies(cookie_headers, url);
    }

    fn cookies(&self, _url: &Url) -> Option<HeaderValue> {
        None
    }
}

/// Convenience constructor for the most common case: project defaults,
/// no overrides, panics-free build (via `?`-bubble in the caller).
///
/// # Errors
/// Returns the underlying `reqwest::Error` if the TLS backend fails to
/// initialise.
pub fn default_client() -> Result<Client, reqwest::Error> {
    Builder::new().build()
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{Builder, RedirectPolicy, default_client};
    use reqwest::cookie::{CookieStore as _, Jar};
    use std::sync::Arc;
    use std::time::Duration;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const CROSS_HOST_TARGET: &str = "http://cross-host.invalid/landing";

    #[test]
    fn default_client_constructor_succeeds() {
        let client = default_client().expect("build");
        drop(client);
    }

    #[tokio::test]
    async fn the_default_user_agent_is_cider_and_the_workspace_version() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/op"))
            .and(header(
                "user-agent",
                concat!("cider/", env!("CARGO_PKG_VERSION")),
            ))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let client = Builder::new().build().expect("build");
        let resp = client
            .get(format!("{}/op", server.uri()))
            .send()
            .await
            .expect("response");
        assert_eq!(
            200,
            resp.status().as_u16(),
            "the request carries the user agent cider/<workspace version>",
        );
    }

    #[test]
    fn with_timeout_overrides_default() {
        let client = Builder::new()
            .with_timeout(Duration::from_secs(30))
            .build()
            .expect("build");
        drop(client);
    }

    #[test]
    fn with_optional_timeout_builds_for_some_and_none() {
        let some = Builder::new()
            .with_optional_timeout(Some(Duration::from_secs(25)))
            .build()
            .expect("build with Some timeout");
        drop(some);
        let none = Builder::new()
            .with_optional_timeout(None)
            .build()
            .expect("build with None keeps the default");
        drop(none);
    }

    #[test]
    fn with_user_agent_overrides_default() {
        let client = Builder::new()
            .with_user_agent("custom-ua/1.0")
            .build()
            .expect("build");
        drop(client);
    }

    #[tokio::test]
    async fn a_cookie_jar_client_never_attaches_the_jar_cookies_itself() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/op"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let url = reqwest::Url::parse(&format!("{}/op", server.uri())).expect("url");
        let jar = Arc::new(Jar::default());
        jar.add_cookie_str("SID=stored-session-sid", &url);
        let client = Builder::new().with_cookie_jar(jar).build().expect("build");
        client.get(url).send().await.expect("response");
        let received = server.received_requests().await.expect("recorded requests");
        assert_eq!(
            vec![None],
            received
                .iter()
                .map(|request| request.headers.get("cookie"))
                .collect::<Vec<_>>(),
            "a request with no explicit Cookie header carries no session",
        );
    }

    #[tokio::test]
    async fn a_cookie_jar_client_keeps_the_cookies_a_response_sets() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/login"))
            .respond_with(
                ResponseTemplate::new(200).insert_header("set-cookie", "SID=fresh-session-sid"),
            )
            .mount(&server)
            .await;
        let url = reqwest::Url::parse(&format!("{}/login", server.uri())).expect("url");
        let jar = Arc::new(Jar::default());
        let client = Builder::new()
            .with_cookie_jar(Arc::clone(&jar))
            .build()
            .expect("build");
        client.post(url.clone()).send().await.expect("response");
        assert_eq!(
            Some("SID=fresh-session-sid"),
            jar.cookies(&url)
                .as_ref()
                .and_then(|value| value.to_str().ok()),
            "the jar holds the session the login set",
        );
    }

    #[test]
    fn redirect_policy_default_is_limited() {
        assert_eq!(RedirectPolicy::default(), RedirectPolicy::Limited);
    }

    // A credential-in-URL client (TMDB api_key, Plex token) cannot have its secret replayed to the redirect target.
    #[tokio::test]
    async fn none_policy_does_not_follow_redirect() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", CROSS_HOST_TARGET))
            .expect(1)
            .mount(&server)
            .await;
        let client = Builder::new()
            .with_redirect_policy(RedirectPolicy::None)
            .build()
            .expect("build");
        let resp = client
            .get(format!("{}/start", server.uri()))
            .send()
            .await
            .expect("request completes without following the redirect");
        assert_eq!(302, resp.status().as_u16(), "3xx must surface unfollowed");
        assert_eq!(
            Some(CROSS_HOST_TARGET),
            resp.headers()
                .get("location")
                .and_then(|value| value.to_str().ok()),
            "the location header is preserved for the caller to inspect",
        );
    }

    // The default `Limited` policy DOES follow a same-host redirect, so the stricter policy is demonstrably a behaviour change rather than a no-op.
    #[tokio::test]
    async fn limited_policy_follows_same_host_redirect() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/landing"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/landing"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .expect(1)
            .mount(&server)
            .await;
        let client = Builder::new().build().expect("build");
        let resp = client
            .get(format!("{}/start", server.uri()))
            .send()
            .await
            .expect("request follows the same-host redirect");
        assert_eq!(200, resp.status().as_u16(), "redirect must be followed");
    }

    #[tokio::test]
    async fn same_origin_only_stops_cross_host_redirect() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", CROSS_HOST_TARGET))
            .expect(1)
            .mount(&server)
            .await;
        let client = Builder::new()
            .with_redirect_policy(RedirectPolicy::SameOriginOnly)
            .build()
            .expect("build");
        let resp = client
            .get(format!("{}/start", server.uri()))
            .send()
            .await
            .expect("request completes without following the cross-host redirect");
        assert_eq!(
            302,
            resp.status().as_u16(),
            "cross-host 3xx must surface unfollowed",
        );
    }

    #[tokio::test]
    async fn same_origin_only_gives_up_on_an_endless_redirect() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/start"))
            .mount(&server)
            .await;
        let client = Builder::new()
            .with_redirect_policy(RedirectPolicy::SameOriginOnly)
            .with_timeout(Duration::from_secs(1))
            .build()
            .expect("build");
        let err = client
            .get(format!("{}/start", server.uri()))
            .send()
            .await
            .expect_err("a redirect that leads back to itself never answers");
        let requests = server.received_requests().await.expect("recorded requests");
        assert_eq!(
            (true, 11),
            (err.is_redirect(), requests.len()),
            "the request and ten redirects, then an error: {err:?}",
        );
    }

    // The host matches but the port differs, so the origin differs and a credential would be replayed to a different endpoint.
    #[tokio::test]
    async fn same_origin_only_stops_same_host_port_shift_redirect() {
        let server = MockServer::start().await;
        // Redirect to the same host on a different port (no listener there): the
        // policy must STOP at the 302 rather than attempt the cross-origin hop.
        let host = server
            .uri()
            .replace("http://", "")
            .split(':')
            .next()
            .expect("host")
            .to_owned();
        let port_shift_target = format!("http://{host}:1/landing");
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", port_shift_target))
            .expect(1)
            .mount(&server)
            .await;
        let client = Builder::new()
            .with_redirect_policy(RedirectPolicy::SameOriginOnly)
            .build()
            .expect("build");
        let resp = client
            .get(format!("{}/start", server.uri()))
            .send()
            .await
            .expect("request completes without following the port-shift redirect");
        assert_eq!(
            302,
            resp.status().as_u16(),
            "same-host port-shift 3xx must surface unfollowed (origin changed)",
        );
    }
}
