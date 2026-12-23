//! Generic newznab / torznab indexer adapter.
//!
//! One adapter serves both protocols: they share the RSS/XML response
//! shape, and torznab is newznab plus `<torznab:attr>` elements for
//! torrent metadata (seeders, leechers, size, category). A single
//! [`NewznabIndexer`] therefore covers a torznab tracker and a newznab
//! Usenet indexer alike; the [`parse`] module reads whichever attributes
//! are present.

mod parse;

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::time::Duration;

use async_trait::async_trait;
use cider_common::config::SECRET_DISPLAY;
use cider_common::redact;
use cider_core::{IndexerCategory, ReleaseProtocol};
use cider_http::client::RedirectPolicy;
use cider_http::egress::EgressGuard;
use cider_http::rate_limit::{BucketConfig, PerHostBucket};
use cider_http::retry::DEFAULT_POLICY;
use cider_http::throttled::Runner;
use url::Url;

use crate::error::{IndexerError, ParseErrorKind};
use crate::indexer::{Indexer, IndexerId, SearchAnswer};
use crate::release::Release;
use crate::request::SearchRequest;
use crate::trackers::{self, Fetcher};

const PARAM_OP: &str = "t";
const PARAM_APIKEY: &str = "apikey";
const PARAM_QUERY: &str = "q";
const PARAM_CATEGORIES: &str = "cat";
const PARAM_LIMIT: &str = "limit";
const PARAM_SEASON: &str = "season";
const PARAM_EP: &str = "ep";

const OP_SEARCH: &str = "search";
const OP_TVSEARCH: &str = "tvsearch";
const OP_CAPS: &str = "caps";

const CAPS_ROOT: &[u8] = b"caps";
const ERROR_ROOT: &[u8] = b"error";

const CAPS_PROBE_GOT: &str = "the capabilities probe got";
const DOCUMENT_ROOTED_AT: &str = "a document whose root element is";
const NOT_XML_BODY: &str = "a body that is not XML";
const NOT_CAPS_ADVICE: &str = "not a capabilities document; the URL must be the indexer's API \
                               endpoint, e.g. Prowlarr http://host:9696/<id>/api";
const INDEXER_ANSWERED_ERROR: &str = "the indexer answered error";
const INCOMPLETE_ERROR_REPLY: &str =
    "the indexer answered an error missing its code or description";

const RATE_LIMIT: BucketConfig = BucketConfig {
    capacity: match NonZeroU32::new(5) {
        Some(cap) => cap,
        None => unreachable!(),
    },
    refill_period: Duration::from_secs(1),
};

/// Per-instance configuration for a newznab / torznab indexer.
#[derive(Clone)]
pub struct NewznabConfig {
    /// Stable instance identifier (config-side, persisted).
    pub id: IndexerId,
    /// Operator-chosen display name.
    pub name: String,
    /// Base URL of the indexer's API endpoint (e.g.
    /// `https://tracker.example/api`).
    pub base_url: Url,
    /// API key sent as the `apikey` query parameter, when the indexer
    /// requires one.
    pub api_key: Option<String>,
    /// The protocol every release this instance serves is downloaded over,
    /// except a magnet link, which is always a torrent.
    pub protocol: ReleaseProtocol,
    /// Categories this instance is configured to serve.
    pub categories: BTreeSet<IndexerCategory>,
    /// Per-request HTTP timeout override, or [`None`] for the client default.
    pub timeout: Option<Duration>,
    /// The connect-time egress guard the adapter's client carries.
    pub egress: EgressGuard,
}

/// A configured newznab / torznab indexer instance.
pub struct NewznabIndexer {
    config: NewznabConfig,
    fetcher: Fetcher,
}

impl NewznabIndexer {
    /// Construct an adapter from its config.
    ///
    /// # Errors
    /// Returns [`IndexerError::Other`] if the HTTP client's TLS backend
    /// fails to initialise.
    pub fn create(config: NewznabConfig) -> Result<Self, IndexerError> {
        Self::assemble(config, PerHostBucket::new(RATE_LIMIT))
    }

    fn assemble(config: NewznabConfig, rate_limiter: PerHostBucket) -> Result<Self, IndexerError> {
        // Every request carries the operator's apikey in its query string
        // (`request_url`), so a cross-origin redirect would replay the
        // credential to whatever host the upstream names — same-origin-only,
        // per the reliability convention for credential-bearing URLs (the
        // same policy the rutracker clients set for their session cookie).
        trackers::client(
            RedirectPolicy::SameOriginOnly,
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

    fn request_url(&self, op: &str, params: &[(&str, String)]) -> Url {
        let mut url = self.config.base_url.clone();
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair(PARAM_OP, op);
            if let Some(key) = self.config.api_key.as_deref() {
                pairs.append_pair(PARAM_APIKEY, key);
            }
            for (key, value) in params {
                pairs.append_pair(key, value);
            }
        }
        url
    }
}

fn search_results(
    body: &str,
    protocol: ReleaseProtocol,
    api_key: Option<&str>,
) -> Result<Vec<Release>, IndexerError> {
    match trackers::root_element(body.as_bytes()) {
        Some(root) if root.name().as_ref() == ERROR_ROOT => {
            Err(answered_error(body.as_bytes(), api_key))
        }
        _ => parse::releases(body, protocol).map_err(IndexerError::from),
    }
}

fn capabilities(body: &[u8], api_key: Option<&str>) -> Result<(), IndexerError> {
    match trackers::root_element(body) {
        Some(root) if root.name().as_ref() == CAPS_ROOT => Ok(()),
        Some(root) if root.name().as_ref() == ERROR_ROOT => Err(answered_error(body, api_key)),
        Some(root) => Err(not_caps(
            &root_document(root.name().as_ref()),
            ParseErrorKind::MissingField,
        )),
        None => Err(not_caps(NOT_XML_BODY, ParseErrorKind::MalformedXml)),
    }
}

fn answered_error(body: &[u8], api_key: Option<&str>) -> IndexerError {
    IndexerError::Other {
        source: trackers::newznab_error(body)
            .map_or_else(
                || INCOMPLETE_ERROR_REPLY.to_owned(),
                |reply| {
                    format!(
                        "{INDEXER_ANSWERED_ERROR} {}: {}",
                        redact::log_excerpt(&reply.code),
                        redact::log_excerpt(&strike(&reply.description, api_key)),
                    )
                },
            )
            .into(),
    }
}

fn strike(text: &str, api_key: Option<&str>) -> String {
    match api_key {
        Some(key) if !key.is_empty() => text.replace(key, SECRET_DISPLAY),
        _ => text.to_owned(),
    }
}

fn root_document(name: &[u8]) -> String {
    format!(
        "{DOCUMENT_ROOTED_AT} <{}>",
        redact::log_excerpt(&String::from_utf8_lossy(name))
    )
}

fn not_caps(got: &str, kind: ParseErrorKind) -> IndexerError {
    IndexerError::Parse {
        detail: format!("{CAPS_PROBE_GOT} {got}, {NOT_CAPS_ADVICE}"),
        kind,
    }
}

#[async_trait]
impl Indexer for NewznabIndexer {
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
        let categories = self
            .config
            .categories
            .iter()
            .filter(|supported| {
                request
                    .categories
                    .iter()
                    .any(|requested| requested.matches(**supported))
            })
            .map(|category| category.newznab_code().to_string())
            .collect::<Vec<_>>()
            .join(",");
        // A TV query carries structured season/episode context: issue the
        // Torznab `t=tvsearch` with the clean title as `q=` and discrete
        // `season`/`ep`. A movie / free-text query stays on `t=search` with the
        // composed text as `q=`.
        let (op, mut params): (&str, Vec<(&str, String)>) = match request.tv {
            Some(tv) => {
                let mut params = vec![
                    (PARAM_QUERY, tv.title),
                    (PARAM_SEASON, tv.season.to_string()),
                ];
                if let Some(episode) = tv.episode {
                    params.push((PARAM_EP, episode.to_string()));
                }
                (OP_TVSEARCH, params)
            }
            None => (OP_SEARCH, vec![(PARAM_QUERY, request.query)]),
        };
        if !categories.is_empty() {
            params.push((PARAM_CATEGORIES, categories));
        }
        if let Some(limit) = request.limit {
            params.push((PARAM_LIMIT, limit.to_string()));
        }
        let url = self.request_url(op, &params);
        self.fetcher
            .get(&url, trackers::utf8_lossy)
            .await
            .and_then(|page| {
                search_results(
                    &page.body,
                    self.config.protocol,
                    self.config.api_key.as_deref(),
                )
                .map(|releases| page.answer(releases))
            })
    }

    async fn health(&self) -> Result<(), IndexerError> {
        let url = self.request_url(OP_CAPS, &[]);
        self.fetcher
            .get(&url, trackers::utf8_lossy)
            .await
            .and_then(|page| capabilities(page.body.as_bytes(), self.config.api_key.as_deref()))
    }
}

#[cfg(test)]
mod test;
