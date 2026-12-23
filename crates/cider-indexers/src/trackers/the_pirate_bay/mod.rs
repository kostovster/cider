//! The Pirate Bay public-index adapter.
//!
//! TPB is served by the apibay JSON API rather than scraping HTML: a GET to
//! `https://apibay.org/q.php?q=<query>&cat=<codes>` returns a JSON array of
//! result objects whose fields are all strings.
//!
//! There is no `.torrent` to fetch — the magnet URI is the download target —
//! so this adapter does not implement [`crate::Grabbable`].

mod parse;

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::time::Duration;

use async_trait::async_trait;
use cider_core::IndexerCategory;
use cider_http::client::RedirectPolicy;
use cider_http::rate_limit::{BucketConfig, PerHostBucket};
use cider_http::retry::DEFAULT_POLICY;
use cider_http::throttled::Runner;
use url::Url;

use crate::error::IndexerError;
use crate::indexer::{Indexer, IndexerId, SearchAnswer};
use crate::request::SearchRequest;
use crate::trackers::{self, Fetcher, TrackerConfig};

const PATH_SEARCH: &str = "q.php";
const PARAM_QUERY: &str = "q";
const PARAM_CATEGORIES: &str = "cat";
const HEALTH_QUERY: &str = "ubuntu";

// The apibay public endpoint is unauthenticated; this is courtesy throttling.
const RATE_LIMIT: BucketConfig = BucketConfig {
    capacity: match NonZeroU32::new(5) {
        Some(cap) => cap,
        None => unreachable!(),
    },
    refill_period: Duration::from_secs(1),
};

/// A configured Pirate Bay indexer instance.
pub struct ThePirateBayIndexer {
    config: TrackerConfig,
    fetcher: Fetcher,
}

impl ThePirateBayIndexer {
    /// Construct an adapter from its config.
    ///
    /// # Errors
    /// Returns [`IndexerError::Other`] if the HTTP client's TLS backend
    /// fails to initialise.
    pub fn create(config: TrackerConfig) -> Result<Self, IndexerError> {
        Self::assemble(config, PerHostBucket::new(RATE_LIMIT))
    }

    fn assemble(config: TrackerConfig, rate_limiter: PerHostBucket) -> Result<Self, IndexerError> {
        trackers::client(
            RedirectPolicy::Limited,
            config.timeout,
            config.egress.clone(),
        )
        .map(|client| {
            let key = trackers::rate_limit_key(&config.base_url, &config.name).to_owned();
            Self {
                config,
                fetcher: Fetcher::new(client, Runner::new(rate_limiter, DEFAULT_POLICY), key),
            }
        })
    }

    fn search_url(&self, query: &str, categories: &str) -> Result<Url, IndexerError> {
        let mut url = trackers::endpoint(&self.config.base_url, PATH_SEARCH)?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair(PARAM_QUERY, query);
            if !categories.is_empty() {
                pairs.append_pair(PARAM_CATEGORIES, categories);
            }
        }
        Ok(url)
    }

    fn category_codes(&self, request: &SearchRequest) -> String {
        request
            .categories
            .iter()
            .filter(|category| self.config.categories.contains(category))
            .filter_map(|category| parse::tpb_code_for(*category))
            .map(|code| code.to_string())
            .collect::<Vec<_>>()
            .join(",")
    }
}

#[async_trait]
impl Indexer for ThePirateBayIndexer {
    fn id(&self) -> IndexerId {
        self.config.id
    }

    fn name(&self) -> &str {
        self.config.name.as_str()
    }

    fn supported_categories(&self) -> &BTreeSet<IndexerCategory> {
        &self.config.categories
    }

    fn request_timeout(&self) -> Option<Duration> {
        self.config.timeout
    }

    async fn search(&self, request: SearchRequest) -> Result<SearchAnswer, IndexerError> {
        let categories = self.category_codes(&request);
        let url = self.search_url(&request.query, &categories)?;
        self.fetcher
            .get(&url, trackers::utf8_lossy)
            .await
            .and_then(|page| {
                parse::releases(&page.body)
                    .map(|releases| page.answer(releases))
                    .map_err(IndexerError::from)
            })
    }

    async fn health(&self) -> Result<(), IndexerError> {
        let url = self.search_url(HEALTH_QUERY, "")?;
        let page = self.fetcher.get(&url, trackers::utf8_lossy).await?;
        match parse::answer(&page.body) {
            // Any answer in apibay's format passes, its no-results sentinel included (its CDN can cache one for hours);
            // result rows the parser drops entirely mean apibay's layout changed.
            Ok(answer) if answer.every_row_unreadable() => Err(IndexerError::Other {
                source: "the pirate bay returned rows for the health query but none could be read"
                    .into(),
            }),
            Ok(_) => Ok(()),
            Err(failure) => Err(IndexerError::Other {
                source: failure.detail.into(),
            }),
        }
    }
}

#[cfg(test)]
mod test;
