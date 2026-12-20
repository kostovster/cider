//! Per-instance tracker config and the kind → [`Indexer`] factory.
//!
//! Every private tracker cider supports is a typed Rust module under
//! `src/trackers/<name>/`, not a Cardigann YAML definition.

mod factory;
mod grab;
mod html;
mod markup;

// trackers register here — each `mod <name>;` pairs with a `build` arm.
mod internet_archive;
mod rutracker;
mod the_pirate_bay;

#[cfg(test)]
pub mod test_support;

pub use factory::{TrackerConfig, build, build_grabbable};
pub use grab::{NewznabErrorReply, attribute, looks_like_torrent, newznab_error, root_element};
pub use markup::resolve_references;

use std::time::Duration;

use cider_http::cache::CacheStatus;
use cider_http::client::{Builder, RedirectPolicy};
use cider_http::egress::EgressGuard;
use cider_http::error::{self, HttpError};
use cider_http::throttled::Runner;
use reqwest::{Client, Response};
use url::Url;

use crate::error::IndexerError;
use crate::indexer::SearchAnswer;
use crate::release::Release;

/// A success-path answer's text and whether a cache served it.
pub struct Page {
    pub body: String,
    /// Whether a cache answered in the origin's place, or `None` when the
    /// answer did not say.
    pub cache: Option<CacheStatus>,
}

impl Page {
    /// `response`'s body, decoded by `decode`, with its cache status.
    ///
    /// # Errors
    /// The [`HttpError`] of a body that cannot be read or is too large.
    pub async fn read(response: Response, decode: fn(&[u8]) -> String) -> Result<Self, HttpError> {
        let cache = CacheStatus::of(response.headers());
        error::read_body_capped(response).await.map(|bytes| Self {
            body: decode(&bytes),
            cache,
        })
    }

    pub fn answer(self, releases: Vec<Release>) -> SearchAnswer {
        SearchAnswer {
            releases,
            cache: self.cache,
        }
    }
}

/// An indexer's GETs, each attempt rate-limited under one key and retried.
pub struct Fetcher {
    client: Client,
    runner: Runner,
    key: String,
}

impl Fetcher {
    #[must_use]
    pub const fn new(client: Client, runner: Runner, key: String) -> Self {
        Self {
            client,
            runner,
            key,
        }
    }

    /// The success answer to a GET of `url`, its body decoded by `decode`.
    ///
    /// # Errors
    /// The [`IndexerError`] of the last attempt's failure.
    pub async fn get(&self, url: &Url, decode: fn(&[u8]) -> String) -> Result<Page, IndexerError> {
        self.runner
            .run(&self.key, || async {
                let response = error::send_ok(self.client.get(url.clone())).await?;
                Page::read(response, decode).await
            })
            .await
            .map_err(IndexerError::from)
    }
}

pub fn utf8_lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

// The rate-limit bucket key every request of one indexer shares, its sign-in included.
pub fn rate_limit_key<'config>(base_url: &'config Url, name: &'config str) -> &'config str {
    base_url.host_str().unwrap_or(name)
}

/// An adapter's HTTP client: redirects by `policy`, `timeout` in place of the
/// default request timeout when set, every connection judged by `egress`.
///
/// # Errors
/// [`IndexerError::Other`] if the TLS backend fails to initialise.
pub fn client(
    policy: RedirectPolicy,
    timeout: Option<Duration>,
    egress: EgressGuard,
) -> Result<Client, IndexerError> {
    Builder::new()
        .with_redirect_policy(policy)
        .with_optional_timeout(timeout)
        .with_egress_guard(egress)
        .build()
        .map_err(|err| IndexerError::Other {
            source: Box::new(err),
        })
}

/// `path` resolved against `base`.
///
/// # Errors
/// [`IndexerError::Other`] if the join fails.
pub fn endpoint(base: &Url, path: &str) -> Result<Url, IndexerError> {
    base.join(path).map_err(|err| IndexerError::Other {
        source: Box::new(err),
    })
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use url::Url;

    use super::rate_limit_key;

    #[test]
    fn an_indexer_is_rate_limited_by_its_urls_host() {
        let base_url = Url::parse("https://tracker.example/api").expect("url");
        assert_eq!("tracker.example", rate_limit_key(&base_url, "Tracker"));
    }

    #[test]
    fn an_indexer_whose_url_has_no_host_is_rate_limited_by_its_name() {
        let base_url = Url::parse("file:///srv/tracker").expect("url");
        assert_eq!("Tracker", rate_limit_key(&base_url, "Tracker"));
    }
}
