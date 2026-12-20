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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::{BTreeSet, HashMap};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use cider_common::base_url::BaseUrl;
    use cider_core::IndexerCategory;
    use cider_http::rate_limit::{BucketConfig, PerHostBucket};
    use cider_http::test_util;
    use serde_json::Value;
    use wiremock::http::Method;
    use wiremock::matchers::{method, path, path_regex, query_param};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    use super::{
        PollWindow, SEARCH_RATE_CAPACITY, SearchTiming, SoulseekConfig, SoulseekIndexer, parse,
    };
    use crate::error::IndexerError;
    use crate::indexer::{Indexer, IndexerId};
    use crate::release::Release;
    use crate::request::SearchRequest;
    use crate::trackers::test_support::{CLIENT_HEADERS, received};

    const SEARCH_CREATED: &str =
        r#"{"id":"11111111-2222-3333-4444-555555555555","isComplete":false,"responses":[]}"#;
    const INCOMPLETE_BODY: &str = r#"{"id":"x","isComplete":false,"responses":[]}"#;
    const COMPLETE_BODY: &str = r#"{"id":"x","isComplete":true,"responses":[{"username":"peer","hasFreeUploadSlot":true,"uploadSpeed":500000,"queueLength":2,"files":[{"filename":"a\\b\\01.flac","size":1000},{"filename":"a\\b\\02.mp3","size":2000}]}]}"#;
    const SETTLED_EMPTY_BODY: &str = r#"{"id":"x","isComplete":true,"responses":[]}"#;
    const ONE_FILE_INCOMPLETE_BODY: &str = r#"{"id":"x","isComplete":false,"responses":[{"username":"peer","hasFreeUploadSlot":true,"uploadSpeed":500000,"queueLength":2,"files":[{"filename":"a\\b\\01.flac","size":1000}]}]}"#;

    const POLL_PATH: &str = r"^/api/v0/searches/.+$";

    fn indexer_for(server: &MockServer, poll: Duration, ceiling: Duration) -> SoulseekIndexer {
        timed_indexer(
            server,
            SearchTiming {
                poll_interval: poll,
                ceiling,
                ..SearchTiming::ADR
            },
        )
    }

    // A search queued behind two busy ones waits about one ceiling for its
    // slot, far past the grace, so its poll window is cut short.
    fn clamped_timing() -> SearchTiming {
        SearchTiming {
            poll_interval: Duration::from_millis(5),
            ceiling: Duration::from_millis(300),
            turn_wait_grace: Duration::from_millis(50),
            wind_down: Duration::from_millis(50),
        }
    }

    // What a poll of `body` parses to, stamped with the ingest time the answer
    // carries, since `published_at` is the time of the parse.
    fn parsed(body: &str, answered: &[Release]) -> Vec<Release> {
        let ingested = answered
            .first()
            .map(|release| release.published_at)
            .expect("the answer holds a release");
        parse::releases(body)
            .expect("the fixture body parses")
            .into_iter()
            .map(|release| Release {
                published_at: ingested,
                ..release
            })
            .collect()
    }

    fn timed_indexer(server: &MockServer, timing: SearchTiming) -> SoulseekIndexer {
        indexer_under(BaseUrl::parse(&server.uri()).expect("base url"), timing)
    }

    fn indexer_under(base_url: BaseUrl, timing: SearchTiming) -> SoulseekIndexer {
        let mut categories = BTreeSet::new();
        categories.insert(IndexerCategory::MusicLossless);
        categories.insert(IndexerCategory::MusicMP3);
        let config = SoulseekConfig {
            id: IndexerId::new(1),
            name: "slskd".to_owned(),
            base_url,
            api_key: Some("secret".to_owned()),
            categories,
            timeout: None,
            egress: test_util::open_egress(),
        };
        SoulseekIndexer::new_with_timing(config, timing).expect("adapter builds")
    }

    fn search_request() -> SearchRequest {
        let mut categories = BTreeSet::new();
        categories.insert(IndexerCategory::MusicLossless);
        SearchRequest {
            query: "artist album".to_owned(),
            categories,
            limit: None,
            tv: None,
        }
    }

    fn busy_request() -> SearchRequest {
        SearchRequest {
            query: "busy".to_owned(),
            ..search_request()
        }
    }

    // slskd as two busy searches and a third queued behind them see it: the
    // busy ones never settle and answer each poll slowly, the queued one reads
    // `queued_polls` in turn, its last answer repeating.
    #[derive(Clone)]
    struct BusySlskd {
        queued_polls: &'static [&'static str],
        queries: Arc<Mutex<HashMap<String, String>>>,
        polls: Arc<Mutex<HashMap<String, usize>>>,
    }

    impl BusySlskd {
        fn answering(queued_polls: &'static [&'static str]) -> Self {
            Self {
                queued_polls,
                queries: Arc::default(),
                polls: Arc::default(),
            }
        }
    }

    impl Respond for BusySlskd {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            if request.method == Method::POST {
                let body: Value =
                    serde_json::from_slice(&request.body).expect("the initiate body is JSON");
                self.queries
                    .lock()
                    .expect("the queries lock is not poisoned")
                    .insert(
                        body["id"]
                            .as_str()
                            .expect("the initiate body names its search id")
                            .to_owned(),
                        body["searchText"]
                            .as_str()
                            .expect("the initiate body carries its search text")
                            .to_owned(),
                    );
                return ResponseTemplate::new(201).set_body_string(SEARCH_CREATED);
            }
            let id = request
                .url
                .path_segments()
                .and_then(Iterator::last)
                .expect("the request path ends in the search id")
                .to_owned();
            if request.method == Method::DELETE {
                return ResponseTemplate::new(200);
            }
            let busy = self
                .queries
                .lock()
                .expect("the queries lock is not poisoned")
                .get(&id)
                .map(String::as_str)
                == Some("busy");
            let poll = *self
                .polls
                .lock()
                .expect("the polls lock is not poisoned")
                .entry(id)
                .and_modify(|count| *count += 1)
                .or_insert(1);
            if busy {
                ResponseTemplate::new(200)
                    .set_body_string(INCOMPLETE_BODY)
                    .set_delay(Duration::from_millis(100))
            } else {
                let answer = self
                    .queued_polls
                    .get(poll - 1)
                    .or_else(|| self.queued_polls.last())
                    .expect("the queued search has an answer to read");
                ResponseTemplate::new(200).set_body_string(*answer)
            }
        }
    }

    #[tokio::test]
    async fn search_runs_initiate_poll_delete_lifecycle() {
        // POST initiate → first poll (incomplete) → second poll (complete) →
        // DELETE cleanup. The DELETE `.expect(1)` (verified on drop) fails the
        // test if cleanup is skipped.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201).set_body_string(SEARCH_CREATED))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(POLL_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_string(INCOMPLETE_BODY))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(POLL_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_string(COMPLETE_BODY))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path_regex(POLL_PATH))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_secs(5));
        let releases = indexer
            .search(search_request())
            .await
            .expect("search succeeds")
            .releases;
        assert_eq!(2, releases.len());
        server.verify().await;
    }

    #[tokio::test]
    async fn every_call_joins_under_the_base_urls_sub_path() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/slskd/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201).set_body_string(SEARCH_CREATED))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/slskd/api/v0/searches/[0-9a-f-]+$"))
            .and(query_param("includeResponses", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_string(COMPLETE_BODY))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path_regex(r"^/slskd/api/v0/searches/[0-9a-f-]+$"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/slskd/api/v0/application"))
            .respond_with(ResponseTemplate::new(200).set_body_json(application(
                "Connected, LoggedIn",
                true,
                true,
            )))
            .expect(1)
            .mount(&server)
            .await;
        let indexer = indexer_under(
            BaseUrl::parse(&format!("{}/slskd", server.uri())).expect("base url"),
            SearchTiming {
                poll_interval: Duration::from_millis(5),
                ceiling: Duration::from_secs(5),
                ..SearchTiming::ADR
            },
        );

        let answer = indexer.search(search_request()).await.expect("search");
        indexer.health().await.expect("health");

        assert_eq!(2, answer.releases.len(), "the sub-path search answered");
        server.verify().await;
    }

    #[tokio::test]
    async fn every_slskd_call_carries_its_exact_url_and_the_api_key_header() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201).set_body_string(SEARCH_CREATED))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(POLL_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_string(COMPLETE_BODY))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path_regex(POLL_PATH))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(200).set_body_json(application(
                "Connected, LoggedIn",
                true,
                true,
            )))
            .mount(&server)
            .await;
        let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_secs(5));

        indexer
            .search(search_request())
            .await
            .expect("the search answers");
        indexer.health().await.expect("the probe answers");

        let sent = received(&server).await;
        let id = sent
            .get(1)
            .and_then(|poll| poll.split('/').nth(4))
            .and_then(|segment| segment.split('?').next())
            .expect("the poll names the search id")
            .to_owned();
        let body = format!(r#"{{"id":"{id}","searchText":"artist album"}}"#);
        let headers = format!("x-api-key: secret; {CLIENT_HEADERS}");
        assert_eq!(
            vec![
                format!(
                    "POST /api/v0/searches [x-api-key: secret; content-type: application/json; {CLIENT_HEADERS}; content-length: {}] {body}",
                    body.len()
                ),
                format!("GET /api/v0/searches/{id}?includeResponses=true [{headers}] "),
                format!("DELETE /api/v0/searches/{id} [{headers}] "),
                format!("GET /api/v0/application [{headers}] "),
            ],
            sent,
        );
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/api/v0/moved"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v0/moved"))
            .respond_with(ResponseTemplate::new(200).set_body_json(application(
                "Connected, LoggedIn",
                true,
                true,
            )))
            .expect(0)
            .mount(&server)
            .await;

        let err = indexer_for(&server, Duration::from_millis(5), Duration::from_millis(50))
            .health()
            .await
            .expect_err("a redirect, even within slskd's origin, is not followed");

        assert!(
            matches!(err, IndexerError::Unreachable { .. }),
            "got {err:?}"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn search_stops_at_ceiling_and_still_deletes() {
        // slskd never reports the search complete. The client-side ceiling must
        // end the poll loop (the outer timeout would trip and fail the test if
        // the ceiling were missing), and the DELETE must still fire.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201).set_body_string(SEARCH_CREATED))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(POLL_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_string(INCOMPLETE_BODY))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path_regex(POLL_PATH))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_millis(50));
        let releases =
            tokio::time::timeout(Duration::from_secs(5), indexer.search(search_request()))
                .await
                .expect("search must not hang past the ceiling")
                .expect("search returns Ok on ceiling breach")
                .releases;
        assert!(
            releases.is_empty(),
            "no responses were ever returned, so no releases"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn a_search_queued_behind_two_others_still_polls_until_it_settles() {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(BusySlskd::answering(&[INCOMPLETE_BODY, COMPLETE_BODY]))
            .mount(&server)
            .await;
        let indexer = indexer_for(
            &server,
            Duration::from_millis(5),
            Duration::from_millis(300),
        );

        let (first, second, queued) = tokio::join!(
            indexer.search(busy_request()),
            indexer.search(busy_request()),
            indexer.search(search_request()),
        );

        assert_eq!(
            (0, 0, 2),
            (
                first.expect("first busy search").releases.len(),
                second.expect("second busy search").releases.len(),
                queued.expect("queued search").releases.len(),
            ),
            "the search that waited for a slot still polls until slskd settles it",
        );
    }

    #[tokio::test]
    async fn a_search_that_waited_for_its_slot_returns_its_last_poll() {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(BusySlskd::answering(&[ONE_FILE_INCOMPLETE_BODY]))
            .mount(&server)
            .await;
        let indexer = timed_indexer(&server, clamped_timing());

        let (_first, _second, queued) = tokio::join!(
            indexer.search(busy_request()),
            indexer.search(busy_request()),
            indexer.search(search_request()),
        );

        let answered = queued.expect("the queued search answers").releases;
        assert_eq!(
            parsed(ONE_FILE_INCOMPLETE_BODY, &answered),
            answered,
            "the peer file the queued search's last poll held is returned",
        );
    }

    #[tokio::test]
    async fn a_search_its_slot_wait_left_unanswered_times_out_instead_of_answering_empty() {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(BusySlskd::answering(&[INCOMPLETE_BODY]))
            .mount(&server)
            .await;
        let indexer = timed_indexer(&server, clamped_timing());

        let (_first, _second, queued) = tokio::join!(
            indexer.search(busy_request()),
            indexer.search(busy_request()),
            indexer.search(search_request()),
        );

        let err = queued.expect_err("an unanswered search is a failure, not an empty answer");
        assert!(
            matches!(&err, IndexerError::TurnTimedOut),
            "the search waited out its turn, got {err}",
        );
    }

    #[tokio::test]
    async fn a_settled_empty_search_its_slot_wait_cut_short_answers_empty() {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(BusySlskd::answering(&[SETTLED_EMPTY_BODY]))
            .mount(&server)
            .await;
        let indexer = timed_indexer(&server, clamped_timing());

        let (_first, _second, queued) = tokio::join!(
            indexer.search(busy_request()),
            indexer.search(busy_request()),
            indexer.search(search_request()),
        );

        assert_eq!(
            Vec::<Release>::new(),
            queued.expect("a search slskd settled answers").releases,
            "slskd finished the search and found nothing, so the answer is empty",
        );
    }

    #[test]
    fn a_search_that_did_not_wait_polls_a_full_ceiling() {
        let called = Instant::now();
        let window = SearchTiming::ADR.poll_window(called, called);
        assert_eq!(
            (called + Duration::from_mins(1), false),
            (window.ends, window.cut_short),
        );
    }

    #[test]
    fn a_wait_inside_the_grace_still_polls_a_full_ceiling() {
        let called = Instant::now();
        let permitted = called + Duration::from_secs(5);
        let window = SearchTiming::ADR.poll_window(called, permitted);
        assert_eq!(
            (permitted + Duration::from_mins(1), false),
            (window.ends, window.cut_short),
        );
    }

    // A picker search holds a slot until its 28 s cut, so a loop search queued
    // behind two of them still polls a whole ceiling from its turn.
    #[test]
    fn a_search_queued_behind_two_picker_searches_polls_a_full_ceiling() {
        let called = Instant::now();
        let permitted = called + Duration::from_secs(28);
        let window = SearchTiming::ADR.poll_window(called, permitted);
        assert_eq!(
            (permitted + Duration::from_mins(1), false),
            (window.ends, window.cut_short),
        );
    }

    #[test]
    fn a_wait_past_the_grace_cuts_the_window_to_end_inside_the_request_timeout() {
        let called = Instant::now();
        let window = SearchTiming::ADR.poll_window(called, called + Duration::from_secs(40));
        assert_eq!(
            (called + Duration::from_secs(90), true),
            (window.ends, window.cut_short),
        );
        assert_eq!(
            called + SearchTiming::ADR.request_timeout(),
            window.ends + SearchTiming::ADR.wind_down,
            "the window leaves the wind-down inside the request timeout",
        );
    }

    #[test]
    fn an_unsettled_empty_poll_after_a_cut_short_wait_is_a_timeout() {
        let window = PollWindow {
            ends: Instant::now(),
            cut_short: true,
        };
        let err = window
            .releases(INCOMPLETE_BODY)
            .expect_err("an unanswered search is a failure");
        assert!(
            matches!(&err, IndexerError::TurnTimedOut),
            "the search waited out its turn, got {err}",
        );
    }

    #[test]
    fn a_settled_empty_poll_after_a_cut_short_wait_answers_empty() {
        let window = PollWindow {
            ends: Instant::now(),
            cut_short: true,
        };
        assert_eq!(
            Vec::<Release>::new(),
            window
                .releases(SETTLED_EMPTY_BODY)
                .expect("a settled search answers"),
        );
    }

    #[test]
    fn releases_polled_after_a_cut_short_wait_are_the_answer() {
        let window = PollWindow {
            ends: Instant::now(),
            cut_short: true,
        };
        let answered = window
            .releases(ONE_FILE_INCOMPLETE_BODY)
            .expect("a poll holding releases answers");
        assert_eq!(parsed(ONE_FILE_INCOMPLETE_BODY, &answered), answered);
    }

    #[test]
    fn an_unsettled_empty_poll_after_a_full_ceiling_answers_empty() {
        let window = PollWindow {
            ends: Instant::now(),
            cut_short: false,
        };
        assert_eq!(
            Vec::<Release>::new(),
            window
                .releases(INCOMPLETE_BODY)
                .expect("a search that polled its full ceiling answers"),
        );
    }

    #[tokio::test]
    async fn concurrency_semaphore_caps_in_flight_searches_at_two() {
        // The Semaphore is the concurrency cap (= 2). Two permits
        // acquire; the third must fail while both are held.
        let server = MockServer::start().await;
        let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_millis(50));
        let first = indexer
            .concurrency
            .clone()
            .try_acquire_owned()
            .expect("permit 1");
        let second = indexer
            .concurrency
            .clone()
            .try_acquire_owned()
            .expect("permit 2");
        assert!(
            indexer.concurrency.try_acquire().is_err(),
            "a third concurrent search must be refused",
        );
        drop(first);
        drop(second);
    }

    #[tokio::test]
    async fn search_rate_bucket_blocks_beyond_capacity() {
        // Proves the 30-searches/220s cap: draining a full
        // window of tokens leaves the next acquire blocking until the window
        // closes (220s away, so a 20ms probe cannot pass).
        let limiter = PerHostBucket::new(BucketConfig {
            capacity: SEARCH_RATE_CAPACITY,
            refill_period: Duration::from_secs(super::SEARCH_RATE_PERIOD_SECS),
        });
        for _ in 0..SEARCH_RATE_CAPACITY.get() {
            limiter.acquire("slskd.example").await;
        }
        let blocked =
            tokio::time::timeout(Duration::from_millis(20), limiter.acquire("slskd.example")).await;
        assert!(
            blocked.is_err(),
            "acquire beyond the search-rate capacity should block",
        );
    }

    // slskd 0.26's application state, cut to its `version` and `server` objects.
    fn application(state: &str, connected: bool, logged_in: bool) -> Value {
        serde_json::json!({
            "version": {"full": "0.26.2.0"},
            "server": {
                "address": "vps.slsknet.org",
                "ipEndPoint": "208.76.170.59:2271",
                "state": state,
                "isConnected": connected,
                "isConnecting": false,
                "isLoggedIn": logged_in,
                "isLoggingIn": false,
                "isTransitioning": !logged_in,
            },
        })
    }

    async fn health_answering(body: Value) -> Result<(), IndexerError> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        indexer_for(&server, Duration::from_millis(5), Duration::from_millis(50))
            .health()
            .await
    }

    #[tokio::test]
    async fn health_passes_while_slskd_is_logged_in_to_soulseek() {
        health_answering(application("Connected, LoggedIn", true, true))
            .await
            .expect("a logged-in slskd is healthy");
    }

    #[tokio::test]
    async fn health_fails_naming_the_state_while_slskd_is_off_the_soulseek_network() {
        for (state, connected) in [("Disconnecting", false), ("Connected", true)] {
            let err = health_answering(application(state, connected, false))
                .await
                .expect_err("an slskd not logged in to Soulseek is unhealthy");

            assert!(
                matches!(err, IndexerError::Other { .. }),
                "not an auth failure, so the re-probe keeps its cadence: {err:?}"
            );
            assert_eq!(
                format!(
                    "indexer error: slskd is not logged in to the Soulseek network \
                     (its server state is {state})"
                ),
                err.to_string(),
            );
        }
    }

    #[tokio::test]
    async fn health_never_repeats_an_application_state_it_cannot_read() {
        const MARK: &str = "MARK_SLSKD_ANSWER";
        for body in [
            serde_json::json!({"version": {"full": MARK}}),
            application(MARK, false, false),
        ] {
            let err = health_answering(body)
                .await
                .expect_err("an unreadable application state is unhealthy");

            assert!(
                matches!(err, IndexerError::Parse { .. }) && !err.to_string().contains(MARK),
                "an unreadable state is a parse failure in cider's words: {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn health_maps_forbidden_to_auth_failed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(403).set_body_string("bad key"))
            .mount(&server)
            .await;
        let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_millis(50));
        let err = indexer
            .health()
            .await
            .expect_err("403 must surface an error");
        assert!(matches!(err, crate::error::IndexerError::AuthFailed { .. }));
    }

    #[tokio::test]
    async fn delete_fires_when_initiate_fails() {
        // A failed POST still gets a best-effort DELETE (the POST may have created
        // a record before erroring) and search() surfaces the error.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path_regex(POLL_PATH))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_secs(5));
        let result = indexer.search(search_request()).await;
        assert!(result.is_err(), "an initiate failure surfaces as an error");
        server.verify().await;
    }

    #[tokio::test]
    async fn delete_fires_when_poll_fails() {
        // A poll failure after a successful initiate must still DELETE the record.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201).set_body_string(SEARCH_CREATED))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(POLL_PATH))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path_regex(POLL_PATH))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_secs(5));
        let result = indexer.search(search_request()).await;
        assert!(result.is_err(), "a poll failure surfaces as an error");
        server.verify().await;
    }

    #[tokio::test]
    async fn a_cancelled_search_still_deletes_the_record() {
        // The fan-out wraps search() in timeout(); when it drops the future
        // mid-poll, the SearchCleanup guard must still DELETE the slskd record.
        // (Against a linear-await cleanup, cancellation skipped the DELETE and
        // leaked the record — slskd's 30-hour-hang failure mode.)
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201).set_body_string(SEARCH_CREATED))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(POLL_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_string(INCOMPLETE_BODY))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path_regex(POLL_PATH))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        // A long ceiling keeps the search in the poll loop until we cancel it.
        let indexer = std::sync::Arc::new(indexer_for(
            &server,
            Duration::from_millis(5),
            Duration::from_secs(30),
        ));
        let task = {
            let ix = std::sync::Arc::clone(&indexer);
            tokio::spawn(async move { ix.search(search_request()).await })
        };
        tokio::time::sleep(Duration::from_millis(60)).await;
        task.abort();
        assert!(
            wait_for_delete(&server, Duration::from_secs(3)).await,
            "a cancelled search must still DELETE its slskd record",
        );
    }

    // The cancelled-path DELETE is detached onto the runtime, so it lands slightly after the abort — this bounds the wait rather than sleeping fixed.
    async fn wait_for_delete(server: &MockServer, within: Duration) -> bool {
        let deadline = std::time::Instant::now() + within;
        while std::time::Instant::now() < deadline {
            let seen = server
                .received_requests()
                .await
                .unwrap_or_default()
                .iter()
                .any(|req| req.method.as_str() == "DELETE");
            if seen {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[tokio::test]
    async fn generated_search_ids_are_unique_under_concurrency() {
        // The client owns the search id it polls and deletes; concurrent mints
        // (two searches in the same nanosecond) must never collide.
        let mut handles = Vec::new();
        for _ in 0..64 {
            handles.push(tokio::spawn(async { super::generate_search_id() }));
        }
        let mut ids = std::collections::HashSet::new();
        for handle in handles {
            let id = handle.await.expect("task joins");
            assert!(ids.insert(id), "a duplicate search id was generated");
        }
        assert_eq!(64, ids.len(), "all 64 concurrent ids are distinct");
    }

    // A `status` response whose body repeats the request — body, line and headers — as an echoing upstream or proxy would.
    fn echo(status: u16) -> impl Fn(&Request) -> ResponseTemplate {
        move |request: &Request| {
            ResponseTemplate::new(status).set_body_string(format!(
                "{}\n{} {}\n{:?}",
                String::from_utf8_lossy(&request.body),
                request.method,
                request.url,
                request.headers,
            ))
        }
    }

    #[tokio::test]
    async fn search_error_never_carries_the_echoed_api_key() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(echo(401))
            .mount(&server)
            .await;
        let err = indexer_for(&server, Duration::from_millis(1), Duration::from_millis(50))
            .search(search_request())
            .await
            .expect_err("a 401 fails");
        let rendered = format!("{err} {err:?}");
        assert!(
            !rendered.contains("secret"),
            "error must not contain the api key: {rendered}"
        );
        assert!(
            rendered.contains("<redacted>"),
            "the echo is kept, struck: {rendered}"
        );
        assert!(
            matches!(err, IndexerError::AuthFailed { .. }),
            "the upstream error maps to AuthFailed: {err:?}"
        );
    }
}
