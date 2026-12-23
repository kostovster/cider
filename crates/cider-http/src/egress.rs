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
mod test;
