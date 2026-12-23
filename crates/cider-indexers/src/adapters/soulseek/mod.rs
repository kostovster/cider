//! Soulseek search adapter over an external slskd daemon.
//!
//! cider never speaks the Soulseek protocol itself; it drives slskd's REST
//! API.
//!
//! HTTP goes through `cider-http`: a [`cider_http::client::Builder`] client
//! with redirects refused (the API key rides an `X-API-Key` header, and
//! slskd's JSON API never legitimately redirects, so a redirect could only
//! replay the key off-origin). A [`PerHostBucket`] caps the search rate and a
//! [`Semaphore`] caps concurrency. The bucket is
//! per-adapter-instance (per configured row), NOT global per slskd host.
//! Both limits therefore hold
//! only across searches that share one instance: a freshly built adapter starts
//! with a full window and an idle semaphore, which is why the search service
//! takes this adapter from its app-scoped adapter cache instead of building one
//! per search.
//!
//! **Search-budget bound.** A search polls for [`SEARCH_CEILING_SECS`] once it
//! holds a concurrency slot, but never past one ceiling plus
//! [`TURN_WAIT_GRACE_SECS`] from its call, so the whole call, its wait for a rate
//! token and a slot included, ends inside `request_timeout()` with its last poll.
//! One that wait cut short, unsettled by slskd and holding no release, fails as
//! timed out; a settled empty one answers empty. A background fan-out grants the
//! whole `request_timeout()`; an interactive one cuts the leg at 28s.

mod parse;

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use cider_common::base_url::BaseUrl;
use cider_common::slsk::API_KEY_HEADER;
use cider_core::IndexerCategory;
use cider_http::client::RedirectPolicy;
use cider_http::egress::EgressGuard;
use cider_http::error;
use cider_http::rate_limit::{BucketConfig, PerHostBucket};
use reqwest::{Client, Method, RequestBuilder};
use serde::Serialize;
use tokio::sync::Semaphore;
use url::Url;

use crate::error::IndexerError;
use crate::indexer::{Indexer, IndexerId, SearchAnswer};
use crate::release::Release;
use crate::request::SearchRequest;
use crate::trackers;

const PATH_SEARCHES: [&str; 3] = ["api", "v0", "searches"];
const PATH_APPLICATION: [&str; 3] = ["api", "v0", "application"];
const PARAM_INCLUDE_RESPONSES: &str = "includeResponses";
const INCLUDE_RESPONSES: &str = "true";

// Search-rate bucket capacity: at most this many searches per refill window (the ecosystem-safe ~30 searches / 220s ballpark).
const SEARCH_RATE_CAPACITY: NonZeroU32 = match NonZeroU32::new(30) {
    Some(cap) => cap,
    None => unreachable!(),
};
const SEARCH_RATE_PERIOD_SECS: u64 = 220;
// slskd itself lowered its default concurrent-search limit to 2 after ban reports.
const MAX_CONCURRENT_SEARCHES: usize = 2;
const POLL_INTERVAL_SECS: u64 = 1;
// slskd enforces no server-side search timeout (prior art hung 30+ hours), so
// this client-side ceiling on the poll loop is mandatory. It runs from when the
// search holds its slot; real searches settle over about 30-60 s.
const SEARCH_CEILING_SECS: u64 = 60;
// How far past one ceiling from its call a search that waited for its turn at
// slskd (a rate token or a search slot) may still poll: long enough for two
// picker searches ahead of it, each holding its slot until its 28 s cut.
const TURN_WAIT_GRACE_SECS: u64 = 30;
// Left at the end of the request timeout for the last poll interval and the
// final poll and DELETE round-trips.
const WIND_DOWN_SECS: u64 = 3;

// Process-global counter mixed into each generated search id so two searches minted in the same nanosecond still get distinct ids.
static SEARCH_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Per-instance configuration for a Soulseek (slskd) indexer.
#[derive(Clone)]
pub struct SoulseekConfig {
    /// Stable instance identifier (config-side, persisted).
    pub id: IndexerId,
    /// Operator-chosen display name.
    pub name: String,
    /// Base URL of the slskd REST API (e.g. `http://slskd.local:5030`).
    pub base_url: BaseUrl,
    /// slskd API key sent as the `X-API-Key` header, when configured.
    pub api_key: Option<String>,
    /// Categories this instance is configured to serve.
    pub categories: BTreeSet<IndexerCategory>,
    /// Per-request HTTP timeout override, or [`None`] for the client default.
    pub timeout: Option<Duration>,
    /// The connect-time egress guard the adapter's client carries.
    pub egress: EgressGuard,
}

/// A configured Soulseek indexer instance.
pub struct SoulseekIndexer {
    config: SoulseekConfig,
    client: Client,
    search_rate: PerHostBucket,
    concurrency: Arc<Semaphore>,
    timing: SearchTiming,
}

impl SoulseekIndexer {
    /// Construct an adapter from its config.
    ///
    /// # Errors
    /// Returns [`IndexerError::Other`] if the HTTP client's TLS backend
    /// fails to initialise.
    pub fn create(config: SoulseekConfig) -> Result<Self, IndexerError> {
        Self::new_with_timing(config, SearchTiming::ADR)
    }

    // Tests supply tiny values so the ceiling path is exercised without sleeping real seconds.
    fn new_with_timing(config: SoulseekConfig, timing: SearchTiming) -> Result<Self, IndexerError> {
        let search_rate = PerHostBucket::new(BucketConfig {
            capacity: SEARCH_RATE_CAPACITY,
            refill_period: Duration::from_secs(SEARCH_RATE_PERIOD_SECS),
        });
        let concurrency = Arc::new(Semaphore::new(MAX_CONCURRENT_SEARCHES));
        // The API key travels in the X-API-Key header; slskd's JSON API never
        // legitimately redirects, so refusing all redirects stops a hostile or
        // misconfigured upstream from replaying the key to a redirect target.
        trackers::client(RedirectPolicy::None, config.timeout, config.egress.clone()).map(
            |client| Self {
                config,
                client,
                search_rate,
                concurrency,
                timing,
            },
        )
    }

    fn request(&self, method: Method, url: Url) -> RequestBuilder {
        let mut request = self.client.request(method, url);
        if let Some(key) = self.config.api_key.as_deref() {
            request = request.header(API_KEY_HEADER, key);
        }
        request
    }

    async fn initiate(&self, id: &str, query: &str) -> Result<(), IndexerError> {
        let url = self.config.base_url.endpoint(&PATH_SEARCHES);
        let request = self.request(Method::POST, url).json(&InitiateSearch {
            id,
            search_text: query,
        });
        error::send_ok(request)
            .await
            .map(|_response| ())
            .map_err(IndexerError::from)
    }

    async fn poll_once(&self, id: &str) -> Result<String, IndexerError> {
        let mut url = search_endpoint(&self.config.base_url, id);
        url.query_pairs_mut()
            .append_pair(PARAM_INCLUDE_RESPONSES, INCLUDE_RESPONSES);
        let response = error::send_ok(self.request(Method::GET, url)).await?;
        error::read_body_capped(response)
            .await
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .map_err(IndexerError::from)
    }

    // A ceiling breach still yields whatever `responses` the final poll carried.
    async fn poll_until_settled(
        &self,
        id: &str,
        deadline: Instant,
    ) -> Result<String, IndexerError> {
        loop {
            let body = self.poll_once(id).await?;
            if parse::is_complete(&body) || Instant::now() >= deadline {
                return Ok(body);
            }
            tokio::time::sleep(self.timing.poll_interval).await;
        }
    }

    async fn delete_search(&self, id: &str) {
        delete_search_record(
            &self.client,
            &self.config.base_url,
            self.config.api_key.as_deref(),
            id,
        )
        .await;
    }
}

#[derive(Clone, Copy)]
struct SearchTiming {
    poll_interval: Duration,
    ceiling: Duration,
    turn_wait_grace: Duration,
    wind_down: Duration,
}

impl SearchTiming {
    const ADR: Self = Self {
        poll_interval: Duration::from_secs(POLL_INTERVAL_SECS),
        ceiling: Duration::from_secs(SEARCH_CEILING_SECS),
        turn_wait_grace: Duration::from_secs(TURN_WAIT_GRACE_SECS),
        wind_down: Duration::from_secs(WIND_DOWN_SECS),
    };

    fn request_timeout(self) -> Duration {
        self.ceiling + self.turn_wait_grace + self.wind_down
    }

    // A full ceiling from the slot, but never past one ceiling plus the grace
    // from the call, so the search ends inside its request timeout.
    fn poll_window(self, called: Instant, permitted: Instant) -> PollWindow {
        let full = permitted + self.ceiling;
        let latest = called + self.ceiling + self.turn_wait_grace;
        PollWindow {
            ends: full.min(latest),
            cut_short: latest < full,
        }
    }
}

struct PollWindow {
    ends: Instant,
    cut_short: bool,
}

impl PollWindow {
    // A search its wait for its turn at slskd (a rate token or a search slot) cut
    // short that slskd has not settled and that holds no release was never
    // answered: a timeout, not an empty answer. A settled empty one is an answer.
    fn releases(&self, body: &str) -> Result<Vec<Release>, IndexerError> {
        parse::releases(body)
            .map_err(IndexerError::from)
            .and_then(|releases| {
                if self.cut_short && releases.is_empty() && !parse::is_complete(body) {
                    Err(IndexerError::TurnTimedOut)
                } else {
                    Ok(releases)
                }
            })
    }
}

// Standalone (not a method) so the cancellation-cleanup path can reach it without a `&self` borrow.
fn search_endpoint(base_url: &BaseUrl, id: &str) -> Url {
    base_url.endpoint(&[&PATH_SEARCHES[..], &[id]].concat())
}

// A failure is logged at debug and swallowed — dropping the record is a courtesy to slskd, never the search's error.
async fn delete_search_record(
    client: &Client,
    base_url: &BaseUrl,
    api_key: Option<&str>,
    id: &str,
) {
    let mut request = client.request(Method::DELETE, search_endpoint(base_url, id));
    if let Some(key) = api_key {
        request = request.header(API_KEY_HEADER, key);
    }
    match request.send().await {
        Ok(response) if response.status().is_success() => {}
        Ok(response) => {
            tracing::debug!(search_id = id, status = %response.status(), "slskd search cleanup DELETE returned non-success");
        }
        Err(err) => {
            tracing::debug!(search_id = id, error = %err, "slskd search cleanup DELETE failed");
        }
    }
}

// slskd enforces no server-side search timeout, so a leaked record is the documented 30-hour-hang failure mode.
struct SearchCleanup {
    client: Client,
    base_url: BaseUrl,
    api_key: Option<String>,
    id: String,
    armed: bool,
}

impl SearchCleanup {
    fn armed(indexer: &SoulseekIndexer, id: String) -> Self {
        Self {
            client: indexer.client.clone(),
            base_url: indexer.config.base_url.clone(),
            api_key: indexer.config.api_key.clone(),
            id,
            armed: true,
        }
    }

    // Disarm after the normal-path awaited DELETE, so [`Drop`] fires no duplicate.
    fn defuse(mut self) {
        self.armed = false;
    }
}

impl Drop for SearchCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Reached only on the cancelled path (normal paths defuse). Detach a
        // best-effort DELETE so a cancelled search still drops its record; if we
        // are somehow outside a runtime, nothing can be done from a sync Drop.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let client = self.client.clone();
        let base_url = self.base_url.clone();
        let api_key = self.api_key.take();
        let id = std::mem::take(&mut self.id);
        handle.spawn(async move {
            delete_search_record(&client, &base_url, api_key.as_deref(), &id).await;
        });
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitiateSearch<'a> {
    id: &'a str,
    search_text: &'a str,
}

// slskd requires the client to supply the id it then polls and deletes; only per-search uniqueness matters, so this mixes wall-clock nanos with a process-global counter rather than pulling a `uuid` dependency.
fn generate_search_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let counter = SEARCH_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let hi = u64::try_from(nanos & u128::from(u64::MAX)).unwrap_or(0);
    let lo = u64::try_from((nanos >> u64::BITS) & u128::from(u64::MAX)).unwrap_or(0) ^ counter;
    let hex = format!("{hi:016x}{lo:016x}");
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32],
    )
}

#[async_trait]
impl Indexer for SoulseekIndexer {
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
        // A search that waited for its turn (a rate token or a slot) stops polling
        // by one ceiling plus the grace from its call, and the wind-down covers its
        // last poll and DELETE, so the whole call ends inside this.
        Some(self.timing.request_timeout())
    }

    async fn search(&self, request: SearchRequest) -> Result<SearchAnswer, IndexerError> {
        let called = Instant::now();
        // Take the rate token BEFORE the concurrency permit so a search never holds
        // one of the two concurrency slots while waiting up to the rate window for a
        // token.
        self.search_rate
            .acquire(trackers::rate_limit_key(
                self.config.base_url.as_url(),
                &self.config.name,
            ))
            .await;
        let _permit = self
            .concurrency
            .acquire()
            .await
            .map_err(|err| IndexerError::Other {
                source: Box::new(err),
            })?;
        let window = self.timing.poll_window(called, Instant::now());
        let id = generate_search_id();
        // Arm cleanup the moment we own an id, before initiate: if this future is
        // cancelled anywhere below, the guard's Drop detaches a best-effort DELETE so
        // the (possibly-created) slskd record is never leaked.
        let cleanup = SearchCleanup::armed(self, id.clone());
        let outcome = async {
            self.initiate(&id, &request.query).await?;
            self.poll_until_settled(&id, window.ends).await
        }
        .await;
        // Every NORMAL exit — success, initiate error, poll error, ceiling — reaches
        // this awaited DELETE, then defuses the guard so Drop fires no duplicate.
        self.delete_search(&id).await;
        cleanup.defuse();
        outcome
            .and_then(|body| window.releases(&body))
            .map(|releases| SearchAnswer {
                releases,
                cache: None,
            })
    }

    async fn health(&self) -> Result<(), IndexerError> {
        let url = self.config.base_url.endpoint(&PATH_APPLICATION);
        let response = error::send_ok(self.request(Method::GET, url)).await?;
        let body = error::read_body_capped(response).await?;
        match parse::offline_reason(&body) {
            Ok(None) => Ok(()),
            Ok(Some(reason)) => Err(IndexerError::Other {
                source: reason.into(),
            }),
            Err(failure) => Err(IndexerError::from(failure)),
        }
    }
}

#[cfg(test)]
mod test;
