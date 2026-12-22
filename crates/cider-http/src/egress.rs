//! Connect-time egress guard.
//!
//! A write-time URL check can only judge an IP-literal host: a hostname's
//! addresses are unknown until it resolves, and a check that resolves the name
//! itself races the HTTP client's own resolution (DNS rebinding). An
//! [`EgressGuard`] installed on a client through
//! [`Builder::with_egress_guard`](crate::client::Builder::with_egress_guard)
//! closes both: the client resolves every hostname — the request's and each
//! redirect hop's — through the guard, which refuses the connection when **any**
//! resolved address is blocked, and the connection is made to exactly the
//! addresses the guard judged. An IP-literal redirect hop is never resolved, so
//! the client's redirect policy judges it against the same guard.
//!
//! What the guard cannot see is the request's own IP-literal host: the client
//! dials a literal without resolving it. A caller whose base URL may be a
//! literal checks it with [`EgressGuard::literal_refusal`] per request when
//! it must honour a live policy flip, and at build time otherwise.

use std::error::Error as StdError;
use std::fmt;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;

use cider_common::egress::AddressClass;
use cider_common::settings_validation::EgressPolicy;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use url::{Host, Url};

/// The future a lookup seam returns: every address the name resolves to.
pub type LookupFuture = Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send>>;

type Verdict = dyn Fn(IpAddr) -> Option<String> + Send + Sync;
type Lookup = dyn Fn(&str) -> LookupFuture + Send + Sync;

/// A per-address egress verdict plus the lookup that feeds it. Cheap to clone.
#[derive(Clone)]
pub struct EgressGuard {
    verdict: Arc<Verdict>,
    lookup: Arc<Lookup>,
}

impl EgressGuard {
    /// A guard refusing every address `verdict` returns a reason for, resolving
    /// names through the system resolver.
    #[must_use]
    pub fn new<F>(verdict: F) -> Self
    where
        F: Fn(IpAddr) -> Option<String> + Send + Sync + 'static,
    {
        Self {
            verdict: Arc::new(verdict),
            lookup: Arc::new(system_lookup),
        }
    }

    /// The guard enforcing `policy`, reporting a refusal under `label`. The
    /// policy is a live handle, so every resolution reads the operator's current
    /// opt-in rather than the one in force when the client was built.
    #[must_use]
    pub fn for_policy(policy: EgressPolicy, label: &'static str) -> Self {
        Self::new(move |ip| policy.address_block_reason(ip, label))
    }

    /// Resolve names through `lookup` instead of the system resolver — the seam a
    /// test uses to answer a name with chosen addresses. Whatever `lookup`
    /// answers is still judged by the verdict, so it cannot widen what the guard
    /// permits. Test-only: production always resolves through the system.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn with_lookup<F>(mut self, lookup: F) -> Self
    where
        F: Fn(&str) -> LookupFuture + Send + Sync + 'static,
    {
        self.lookup = Arc::new(lookup);
        self
    }

    /// The reason this guard refuses a connection to `ip`, or `None`.
    #[must_use]
    pub fn address_block_reason(&self, ip: IpAddr) -> Option<String> {
        (self.verdict)(ip)
    }

    /// This guard's refusal of `url` by its IP-literal host, or `None` —
    /// always `None` for a hostname, which is judged when it resolves.
    #[must_use]
    pub fn literal_refusal(&self, url: &Url) -> Option<EgressRefused> {
        let address = match url.host()? {
            Host::Ipv4(v4) => IpAddr::V4(v4),
            Host::Ipv6(v6) => IpAddr::V6(v6),
            Host::Domain(_) => return None,
        };
        self.refusal_of(url.host_str()?, address)
    }

    fn refusal_of(&self, host: &str, address: IpAddr) -> Option<EgressRefused> {
        self.address_block_reason(address)
            .map(|reason| EgressRefused::new(host.to_owned(), address, reason))
    }

    /// The `reqwest` resolver that applies this guard to every resolution.
    pub(crate) fn resolver(&self) -> Arc<GuardedResolver> {
        Arc::new(GuardedResolver(self.clone()))
    }
}

impl fmt::Debug for EgressGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EgressGuard").finish_non_exhaustive()
    }
}

/// The guard's refusal of a resolved address or a redirect hop. Carried as the
/// source of the `reqwest::Error` the request fails with; [`refusal`] finds it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{reason}")]
pub struct EgressRefused {
    host: String,
    address: IpAddr,
    reason: String,
}

impl EgressRefused {
    pub(crate) const fn new(host: String, address: IpAddr, reason: String) -> Self {
        Self {
            host,
            address,
            reason,
        }
    }

    /// The guard's own wording for the refusal.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// Whether the refused address is on this machine or the home network, one
    /// the operator's local-network switch admits.
    #[must_use]
    pub fn is_local(&self) -> bool {
        AddressClass::of(self.address).is_local()
    }

    /// Whether it [is local](Self::is_local) and the host of `url` itself was
    /// refused, rather than a host it redirected to.
    #[must_use]
    pub fn is_local_host_of(&self, url: &str) -> bool {
        self.is_local()
            && Url::parse(url).is_ok_and(|url| url.host_str() == Some(self.host.as_str()))
    }
}

/// The guard refusal anywhere in `err`'s source chain, if the error is one.
#[must_use]
pub fn refusal<'a>(err: &'a (dyn StdError + 'static)) -> Option<&'a EgressRefused> {
    std::iter::successors(Some(err), |&err| err.source())
        .find_map(|err| err.downcast_ref::<EgressRefused>())
}

fn system_lookup(name: &str) -> LookupFuture {
    let name = name.to_owned();
    Box::pin(async move {
        tokio::net::lookup_host((name.as_str(), 0))
            .await
            .map(|addresses| addresses.map(|address| address.ip()).collect())
    })
}

/// A `reqwest` resolver that fails the resolution — and so the connection —
/// when the name resolves to nothing or to any address the guard blocks. One
/// blocked address among public ones is refused: the connector may try any of
/// them.
pub(crate) struct GuardedResolver(EgressGuard);

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let guard = self.0.clone();
        Box::pin(async move {
            let addresses = (guard.lookup)(name.as_str()).await?;
            if addresses.is_empty() {
                return Err(
                    io::Error::other(format!("{} resolved to no address", name.as_str())).into(),
                );
            }
            // A name behind both kinds of address is refused for the one no
            // setting admits: `false` sorts first.
            if let Some(refused) = addresses
                .iter()
                .filter_map(|ip| guard.refusal_of(name.as_str(), *ip))
                .min_by_key(EgressRefused::is_local)
            {
                return Err(refused.into());
            }
            let resolved: Addrs = Box::new(addresses.into_iter().map(|ip| SocketAddr::new(ip, 0)));
            Ok(resolved)
        })
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::net::{IpAddr, Ipv4Addr, TcpListener};

    use cider_common::settings_validation::EgressPolicy;
    use url::Url;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::client::{Builder, RedirectPolicy};
    use crate::error::HttpError;

    use super::{EgressGuard, LookupFuture, refusal};

    const LABEL: &str = "indexer url";
    const PUBLIC_NAME: &str = "tracker.test";
    const HOSTILE_NAME: &str = "hostile.test";

    // A lookup seam answering `name` with `addresses` and failing every other name, so no test ever reaches real DNS.
    fn answering(
        name: &'static str,
        addresses: &[&str],
    ) -> impl Fn(&str) -> LookupFuture + Send + Sync + 'static {
        let resolved: Vec<IpAddr> = addresses
            .iter()
            .map(|address| address.parse().expect("a literal address parses"))
            .collect();
        move |asked| {
            let answer = if asked == name {
                Ok(resolved.clone())
            } else {
                Err(std::io::Error::other(format!(
                    "{asked} is not in the test zone"
                )))
            };
            Box::pin(async move { answer })
        }
    }

    fn policy_guard(allow_private: bool, addresses: &[&str]) -> EgressGuard {
        EgressGuard::for_policy(EgressPolicy::new(allow_private), LABEL)
            .with_lookup(answering(PUBLIC_NAME, addresses))
    }

    // A guard refusing `127.0.0.1` alone, so a server on another loopback address stands in for a permitted public host.
    fn refusing_127_0_0_1() -> EgressGuard {
        EgressGuard::new(|ip| {
            (ip == IpAddr::V4(Ipv4Addr::LOCALHOST)).then(|| "127.0.0.1 is refused".to_owned())
        })
    }

    fn refused_reason(err: &HttpError) -> &str {
        match err {
            HttpError::EgressRefused(refused) => refused.reason(),
            other => panic!("expected an egress refusal, got {other:?}"),
        }
    }

    // What the guard says of a name resolving to `addresses`, found inside the
    // adapters' error.
    async fn refused_name(addresses: &[&str]) -> (HttpError, String) {
        let url = format!("http://{PUBLIC_NAME}/x");
        let err = client(policy_guard(false, addresses), RedirectPolicy::Limited)
            .get(&url)
            .send()
            .await
            .expect_err("a name at a blocked address is refused");
        (HttpError::from(err), url)
    }

    fn client(guard: EgressGuard, redirect: RedirectPolicy) -> reqwest::Client {
        Builder::new()
            .with_redirect_policy(redirect)
            .with_egress_guard(guard)
            .build()
            .expect("a guarded client builds")
    }

    fn named_url(name: &str, server: &MockServer, route: &str) -> String {
        format!("http://{name}:{}{route}", server.address().port())
    }

    // A mock server on `127.0.0.2`, outside what [`refusing_127_0_0_1`] blocks.
    async fn permitted_server() -> MockServer {
        let listener = TcpListener::bind("127.0.0.2:0").expect("bind a second loopback address");
        MockServer::builder().listener(listener).start().await
    }

    // A server whose `/landing` must never be requested.
    async fn untouchable_landing() -> MockServer {
        let server = MockServer::builder().start().await;
        Mock::given(path("/landing"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        server
    }

    async fn redirecting_to(server: &MockServer, location: &str) {
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", location))
            .mount(server)
            .await;
    }

    // A loopback server answering `/x`, verified on drop to have been asked exactly `requests` times.
    async fn loopback_answering_server(requests: u64) -> MockServer {
        let server = MockServer::builder().start().await;
        Mock::given(method("GET"))
            .and(path("/x"))
            .respond_with(ResponseTemplate::new(200))
            .expect(requests)
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_name_resolving_to_loopback_is_refused_without_the_opt_in() {
        let server = loopback_answering_server(0).await;

        let err = client(policy_guard(false, &["127.0.0.1"]), RedirectPolicy::Limited)
            .get(named_url(PUBLIC_NAME, &server, "/x"))
            .send()
            .await
            .expect_err("a name resolving to loopback is refused without the opt-in");

        let refused = refusal(&err).expect("the guard's refusal is the cause");
        assert!(
            refused
                .reason()
                .contains("indexer url host must not be a loopback"),
            "the refusal carries the policy's wording: {refused}",
        );
    }

    #[tokio::test]
    async fn a_refused_request_maps_to_a_non_retryable_egress_refusal() {
        let server = loopback_answering_server(0).await;
        let err = client(policy_guard(false, &["127.0.0.1"]), RedirectPolicy::Limited)
            .get(named_url(PUBLIC_NAME, &server, "/x"))
            .send()
            .await
            .expect_err("a name resolving to loopback is refused without the opt-in");
        let reason = refusal(&err)
            .expect("the guard's refusal is the cause")
            .reason()
            .to_owned();

        let mapped = HttpError::from(err);

        assert_eq!(
            reason,
            refused_reason(&mapped),
            "the adapters' error carries the refusal"
        );
        assert!(
            !mapped.is_retryable(),
            "a refused destination is not retried"
        );
    }

    #[tokio::test]
    async fn a_name_resolving_to_loopback_is_dialled_with_the_opt_in() {
        let server = loopback_answering_server(1).await;

        let response = client(policy_guard(true, &["127.0.0.1"]), RedirectPolicy::Limited)
            .get(named_url(PUBLIC_NAME, &server, "/x"))
            .send()
            .await
            .expect("the opt-in permits it, and the connection uses the guard's answer");

        assert_eq!(
            200,
            response.status().as_u16(),
            "the permitted request reaches the server"
        );
    }

    #[tokio::test]
    async fn one_blocked_address_among_public_ones_refuses_the_name() {
        let err = client(
            policy_guard(false, &["93.184.216.34", "10.1.2.3"]),
            RedirectPolicy::Limited,
        )
        .get(format!("http://{PUBLIC_NAME}/x"))
        .send()
        .await
        .expect_err("the connector may pick any address, so one blocked refuses all");
        assert!(refusal(&err).is_some(), "refused by the guard: {err:?}");
    }

    #[tokio::test]
    async fn a_name_is_local_only_when_every_blocked_address_is() {
        for (addresses, expected) in [
            (&["127.0.0.1"][..], true),
            (&["::1", "192.168.1.20"][..], true),
            (&["93.184.216.34", "10.1.2.3"][..], true),
            (&["::ffff:192.168.1.20"][..], true),
            (&["169.254.169.254"][..], false),
            (&["::ffff:169.254.169.254"][..], false),
            (&["10.1.2.3", "169.254.169.254"][..], false),
            (&["0.0.0.0"][..], false),
        ] {
            let (err, url) = refused_name(addresses).await;
            let refused = refusal(&err).expect("the refusal is found inside the adapters' error");
            assert_eq!(expected, refused.is_local_host_of(&url), "{addresses:?}");
        }
    }

    #[tokio::test]
    async fn a_local_address_a_host_redirects_to_is_not_its_own() {
        let server = permitted_server().await;
        let landing = untouchable_landing().await;
        let start = format!("{}/start", server.uri());
        for location in [
            format!("http://127.0.0.1:{}/landing", landing.address().port()),
            named_url(HOSTILE_NAME, &landing, "/landing"),
        ] {
            server.reset().await;
            redirecting_to(&server, &location).await;
            let guard = refusing_127_0_0_1().with_lookup(answering(HOSTILE_NAME, &["127.0.0.1"]));

            let err = client(guard, RedirectPolicy::Limited)
                .get(&start)
                .send()
                .await
                .expect_err("the hop is refused");

            let refused = refusal(&err).expect("the guard's refusal is the cause");
            assert_eq!(
                (false, true),
                (
                    refused.is_local_host_of(&start),
                    refused.is_local_host_of(&location)
                ),
                "the hop's host is the refused one, not the one asked: {location}",
            );
        }
    }

    #[tokio::test]
    async fn a_name_resolving_to_nothing_is_not_dialled() {
        let err = client(policy_guard(true, &[]), RedirectPolicy::Limited)
            .get(format!("http://{PUBLIC_NAME}/x"))
            .send()
            .await
            .expect_err("an empty answer cannot be judged, so it fails");
        assert!(
            refusal(&err).is_none(),
            "a resolution failure, not a refusal: {err:?}"
        );
        assert!(
            format!("{err:?}").contains(&format!("{PUBLIC_NAME} resolved to no address")),
            "the guard fails the empty answer itself: {err:?}",
        );
    }

    #[tokio::test]
    async fn a_redirect_to_the_metadata_literal_is_refused_even_opted_in() {
        let server = MockServer::builder().start().await;
        redirecting_to(&server, "http://169.254.169.254/latest/meta-data").await;

        let err = client(policy_guard(true, &[]), RedirectPolicy::Limited)
            .get(format!("{}/start", server.uri()))
            .send()
            .await
            .expect_err("the metadata hop is refused");
        assert!(err.is_redirect(), "refused at the redirect: {err:?}");
        let refused = refusal(&err).expect("the guard's refusal is the cause");
        assert!(
            refused.reason().contains("link-local"),
            "the metadata address is refused as link-local: {refused}",
        );
    }

    #[tokio::test]
    async fn a_redirect_to_a_blocked_literal_is_never_followed() {
        let server = permitted_server().await;
        let landing = untouchable_landing().await;
        redirecting_to(
            &server,
            &format!("http://127.0.0.1:{}/landing", landing.address().port()),
        )
        .await;

        for redirect in [RedirectPolicy::Limited, RedirectPolicy::SameOriginOnly] {
            let err = client(refusing_127_0_0_1(), redirect)
                .get(format!("{}/start", server.uri()))
                .send()
                .await
                .expect_err("the blocked literal hop is refused");
            assert!(refusal(&err).is_some(), "{redirect:?}: {err:?}");
        }
    }

    #[tokio::test]
    async fn a_redirect_to_a_name_resolving_to_a_blocked_address_is_refused() {
        let server = permitted_server().await;
        let landing = untouchable_landing().await;
        redirecting_to(&server, &named_url(HOSTILE_NAME, &landing, "/landing")).await;
        let guard = refusing_127_0_0_1().with_lookup(answering(HOSTILE_NAME, &["127.0.0.1"]));

        let err = client(guard, RedirectPolicy::Limited)
            .get(format!("{}/start", server.uri()))
            .send()
            .await
            .expect_err("the hop's name resolves to a blocked address");
        assert!(refusal(&err).is_some(), "refused by the guard: {err:?}");
    }

    #[tokio::test]
    async fn a_no_redirect_client_still_hands_back_the_3xx() {
        let server = MockServer::builder().start().await;
        redirecting_to(&server, "http://169.254.169.254/latest/meta-data").await;

        let response = client(policy_guard(true, &[]), RedirectPolicy::None)
            .get(format!("{}/start", server.uri()))
            .send()
            .await
            .expect("nothing is followed, so nothing is refused");
        assert_eq!(
            302,
            response.status().as_u16(),
            "the unfollowed 3xx reaches the caller"
        );
    }

    #[test]
    fn a_literal_is_judged_and_a_name_is_left_to_resolution() {
        let guard = policy_guard(false, &[]);
        let judged =
            |raw: &str| guard.literal_refusal(&Url::parse(raw).expect("a test URL parses"));
        assert!(
            judged("http://10.0.0.5:32400/").is_some(),
            "an RFC1918 literal is refused without the opt-in"
        );
        assert!(
            judged("http://[::ffff:127.0.0.1]/").is_some(),
            "a v4-mapped loopback literal is refused as loopback"
        );
        assert_eq!(
            None,
            judged("http://93.184.216.34/"),
            "a public literal is permitted"
        );
        assert_eq!(
            None,
            judged("http://plex.example/"),
            "a hostname is left to connect-time resolution"
        );
    }

    #[test]
    fn the_policy_guard_reads_the_live_flag() {
        let policy = EgressPolicy::new(true);
        let guard = EgressGuard::for_policy(policy.clone(), LABEL);
        let lan = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5));
        assert_eq!(
            None,
            guard.address_block_reason(lan),
            "a LAN address is permitted while the opt-in is on"
        );
        policy.set_allow_private(false);
        assert!(
            guard.address_block_reason(lan).is_some(),
            "a flip reaches a guard built before it"
        );
    }
}
