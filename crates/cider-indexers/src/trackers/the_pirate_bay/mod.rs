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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;
    use std::num::NonZeroU32;
    use std::time::Duration;

    use cider_common::settings_validation::{EgressPolicy, INDEXER_URL_LABEL};
    use cider_core::IndexerCategory;
    use cider_http::cache::CacheStatus;
    use cider_http::egress::EgressGuard;
    use cider_http::error::HttpError;
    use cider_http::test_util;
    use jiff::tz::TimeZone;
    use jiff::{SignedDuration, Timestamp};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    use crate::error::IndexerError;
    use crate::indexer::{Indexer, IndexerId};
    use crate::request::SearchRequest;
    use crate::trackers::TrackerConfig;
    use crate::trackers::test_support::{CLIENT_HEADERS, MockTracker, fixture, received};

    use super::{PATH_SEARCH, ThePirateBayIndexer};

    fn indexer_for(tracker: &MockTracker) -> ThePirateBayIndexer {
        guarded_indexer_for(tracker, test_util::open_egress())
    }

    fn guarded_indexer_for(tracker: &MockTracker, egress: EgressGuard) -> ThePirateBayIndexer {
        ThePirateBayIndexer::create(config_for(tracker, egress)).expect("adapter builds")
    }

    fn config_for(tracker: &MockTracker, egress: EgressGuard) -> TrackerConfig {
        let mut categories = BTreeSet::new();
        categories.insert(IndexerCategory::MoviesHD);
        categories.insert(IndexerCategory::TVHD);
        categories.insert(IndexerCategory::Other(7020));
        let mut config = TrackerConfig::new(
            IndexerId::new(1),
            "TPB".to_owned(),
            tracker.base_url("/"),
            egress,
        );
        config.categories = categories;
        config
    }

    // apibay is a remote upstream: a 302 it issues toward the cloud-metadata
    // address is refused by the client's egress guard even with private egress
    // allowed, so a search can never be steered at the link-local host.
    #[tokio::test]
    async fn a_redirect_to_the_metadata_address_is_refused_even_opted_in() {
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/{PATH_SEARCH}")))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", "http://169.254.169.254/latest/meta-data"),
            )
            .mount(tracker.server())
            .await;
        let guard = EgressGuard::for_policy(EgressPolicy::new(true), INDEXER_URL_LABEL);

        let err = guarded_indexer_for(&tracker, guard)
            .search(movie_request())
            .await
            .expect_err("the metadata hop is refused");

        match err {
            IndexerError::Unreachable {
                source: HttpError::EgressRefused(refused),
            } => assert!(
                refused.reason().contains("link-local"),
                "the refusal names the metadata rule: {refused}"
            ),
            other => panic!("expected an egress refusal, got {other:?}"),
        }
    }

    fn movie_request() -> SearchRequest {
        let mut categories = BTreeSet::new();
        categories.insert(IndexerCategory::MoviesHD);
        SearchRequest {
            query: "ubuntu".to_owned(),
            categories,
            limit: Some(50),
            tv: None,
        }
    }

    #[tokio::test]
    async fn search_parses_apibay_results_into_releases() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get(
                &format!("/{PATH_SEARCH}"),
                fixture("the_pirate_bay", "search_movie.json"),
            )
            .await;
        let indexer = indexer_for(&tracker);
        let releases = indexer
            .search(movie_request())
            .await
            .expect("search succeeds")
            .releases;
        assert_eq!(2, releases.len());
        let first = &releases[0];
        assert_eq!(
            "Clinton D., Negus C. Ubuntu Linux Bible 11ed 2025",
            first.title
        );
        assert_eq!(8_554_738, first.size_bytes);
        assert_eq!(Some(40), first.seeders);
        assert_eq!(Some(0), first.leechers);
        assert!(
            first
                .download_url
                .as_str()
                .starts_with("magnet:?xt=urn:btih:")
        );
        assert!(first.download_url.as_str().contains("tr=udp"));
    }

    #[tokio::test]
    async fn a_search_reports_whether_a_cache_answered_it() {
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/{PATH_SEARCH}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("cf-cache-status", "HIT")
                    .set_body_string(fixture("the_pirate_bay", "search_movie.json")),
            )
            .mount(tracker.server())
            .await;

        let answer = indexer_for(&tracker)
            .search(movie_request())
            .await
            .expect("search succeeds");

        assert_eq!(
            (2, Some(CacheStatus::Hit)),
            (answer.releases.len(), answer.cache),
            "the releases come with the cache status the answer carried",
        );
    }

    #[tokio::test]
    async fn search_maps_tpb_categories_to_canonical() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get(
                &format!("/{PATH_SEARCH}"),
                fixture("the_pirate_bay", "search_tv.json"),
            )
            .await;
        let indexer = indexer_for(&tracker);
        let mut categories = BTreeSet::new();
        categories.insert(IndexerCategory::TVHD);
        let releases = indexer
            .search(SearchRequest {
                query: "ubuntu".to_owned(),
                categories,
                limit: None,
                tv: None,
            })
            .await
            .expect("search succeeds")
            .releases;
        assert_eq!(1, releases.len());
        assert!(releases[0].categories.contains(&IndexerCategory::TVHD));
    }

    #[tokio::test]
    async fn forbidden_maps_to_auth_failed() {
        let tracker = MockTracker::start().await;
        tracker.mount_status(&format!("/{PATH_SEARCH}"), 403).await;
        let indexer = indexer_for(&tracker);
        let err = indexer
            .search(movie_request())
            .await
            .expect_err("403 must error");
        assert!(matches!(err, IndexerError::AuthFailed { .. }));
    }

    #[tokio::test]
    async fn a_429_is_asked_once_and_maps_to_rate_limited() {
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/{PATH_SEARCH}")))
            .respond_with(ResponseTemplate::new(429))
            .mount(tracker.server())
            .await;
        let err = indexer_for(&tracker)
            .search(movie_request())
            .await
            .expect_err("429 must error");
        assert!(
            matches!(err, IndexerError::RateLimited { .. }),
            "got {err:?}"
        );
        assert_eq!(
            1,
            tracker
                .server()
                .received_requests()
                .await
                .expect("requests")
                .len(),
            "a 429 is never retried at once",
        );
    }

    #[tokio::test]
    async fn a_429_passes_its_retry_after_seconds_on() {
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/{PATH_SEARCH}")))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "90"))
            .mount(tracker.server())
            .await;
        let err = indexer_for(&tracker)
            .search(movie_request())
            .await
            .expect_err("429 must error");
        assert!(
            matches!(
                err,
                IndexerError::RateLimited { retry_after: Some(wait) } if wait == Duration::from_secs(90)
            ),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn a_429_passes_its_retry_after_date_on() {
        let tracker = MockTracker::start().await;
        let at = Timestamp::now() + SignedDuration::from_mins(10);
        Mock::given(method("GET"))
            .and(path(format!("/{PATH_SEARCH}")))
            .respond_with(ResponseTemplate::new(429).insert_header(
                "Retry-After",
                jiff::fmt::rfc2822::to_string(&at.to_zoned(TimeZone::UTC)).expect("date"),
            ))
            .mount(tracker.server())
            .await;
        let err = indexer_for(&tracker)
            .search(movie_request())
            .await
            .expect_err("429 must error");
        let IndexerError::RateLimited {
            retry_after: Some(wait),
        } = err
        else {
            panic!("expected a rate limit with its wait, got {err:?}");
        };
        assert!(
            Duration::from_mins(9) < wait && wait <= Duration::from_mins(10),
            "the date names a wait of about ten minutes: {wait:?}"
        );
    }

    #[tokio::test]
    async fn a_retried_search_takes_a_rate_token_per_attempt() {
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/{PATH_SEARCH}")))
            .respond_with(ResponseTemplate::new(500))
            .up_to_n_times(1)
            .expect(1)
            .mount(tracker.server())
            .await;
        tracker
            .mount_get(
                &format!("/{PATH_SEARCH}"),
                fixture("the_pirate_bay", "search_movie.json"),
            )
            .await;
        let bucket = test_util::unrefilled_bucket(
            NonZeroU32::new(2).expect("a bucket holds at least one token"),
        );
        let base_url = tracker.base_url("/");

        ThePirateBayIndexer::assemble(
            config_for(&tracker, test_util::open_egress()),
            bucket.clone(),
        )
        .expect("adapter builds")
        .search(movie_request())
        .await
        .expect("the retry succeeds");

        assert!(
            !test_util::has_a_token_left(&bucket, base_url.host_str().expect("host")).await,
            "the first attempt and its retry each took one of the two tokens"
        );
    }

    #[tokio::test]
    async fn server_error_maps_to_unreachable() {
        let tracker = MockTracker::start().await;
        tracker.mount_status(&format!("/{PATH_SEARCH}"), 500).await;
        let indexer = indexer_for(&tracker);
        let err = indexer
            .search(movie_request())
            .await
            .expect_err("persistent 500 must error");
        assert!(matches!(err, IndexerError::Unreachable { .. }));
    }

    #[tokio::test]
    async fn health_healthy_when_releases_present() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get(
                &format!("/{PATH_SEARCH}"),
                fixture("the_pirate_bay", "search_movie.json"),
            )
            .await;
        let indexer = indexer_for(&tracker);
        indexer.health().await.expect("releases present is healthy");
    }

    #[tokio::test]
    async fn health_passes_on_the_no_results_answer() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get(
                &format!("/{PATH_SEARCH}"),
                fixture("the_pirate_bay", "empty.json"),
            )
            .await;
        indexer_for(&tracker)
            .health()
            .await
            .expect("apibay's no-results answer is an answer");
    }

    #[tokio::test]
    async fn health_fails_when_every_row_is_unreadable() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get(
                &format!("/{PATH_SEARCH}"),
                r#"[{"id":"81462446","name":"Some.Movie.2025.1080p.WEB-GROUP","info_hash":"not-a-hash","leechers":"3","seeders":"40","num_files":"1","size":"8554738","username":"x","added":"1734000128","status":"vip","category":"207","imdb":""}]"#.to_owned(),
            )
            .await;
        let err = indexer_for(&tracker)
            .health()
            .await
            .expect_err("rows the parser drops are a layout change");
        match err {
            IndexerError::Other { source } => assert!(
                source.to_string().contains("none could be read"),
                "the failure names the unreadable rows: {source}"
            ),
            other => panic!("expected IndexerError::Other, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn health_fails_on_a_body_that_is_not_an_apibay_array() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get(&format!("/{PATH_SEARCH}"), "<html>down</html>".to_owned())
            .await;
        let err = indexer_for(&tracker)
            .health()
            .await
            .expect_err("a body that does not parse fails the probe");
        assert!(matches!(err, IndexerError::Other { .. }));
    }

    #[tokio::test]
    async fn a_search_and_the_health_probe_send_their_exact_requests() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get(
                &format!("/{PATH_SEARCH}"),
                fixture("the_pirate_bay", "search_movie.json"),
            )
            .await;
        let indexer = indexer_for(&tracker);

        indexer
            .search(movie_request())
            .await
            .expect("the search answers");
        indexer.health().await.expect("the probe answers");

        assert_eq!(
            vec![
                format!("GET /q.php?q=ubuntu&cat=207 [{CLIENT_HEADERS}] "),
                format!("GET /q.php?q=ubuntu [{CLIENT_HEADERS}] "),
            ],
            received(tracker.server()).await,
        );
    }

    #[tokio::test]
    async fn a_cross_origin_redirect_is_followed() {
        let target = MockTracker::start().await;
        target
            .mount_get(
                &format!("/{PATH_SEARCH}"),
                fixture("the_pirate_bay", "search_movie.json"),
            )
            .await;
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/{PATH_SEARCH}")))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "location",
                target.base_url(&format!("/{PATH_SEARCH}")).as_str(),
            ))
            .mount(tracker.server())
            .await;

        let releases = indexer_for(&tracker)
            .search(movie_request())
            .await
            .expect("the redirect to another origin is followed")
            .releases;

        assert_eq!(2, releases.len(), "the redirect target's rows are read");
    }
}
