//! Internet Archive public-source adapter.
//!
//! The download target is the per-item `_archive.torrent` URL. IA does not
//! gate it behind auth, so the URL is the download and the adapter does not
//! implement [`crate::Grabbable`].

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

const PATH_SEARCH: &str = "advancedsearch.php";
const PARAM_QUERY: &str = "q";
const PARAM_OUTPUT: &str = "output";
const OUTPUT_JSON: &str = "json";
const PARAM_ROWS: &str = "rows";
const PARAM_FIELD: &str = "fl[]";
const PARAM_SORT: &str = "sort";
const RESULT_FIELDS: [&str; 7] = [
    "identifier",
    "title",
    "mediatype",
    "item_size",
    "downloads",
    "btih",
    "publicdate",
];
const DEFAULT_SORT: &str = "-publicdate";
const FORMAT_CLAUSE: &str = "format:(\"Archive BitTorrent\")";
const DEFAULT_ROWS: u32 = 100;
// Health probe keyword — any term that reliably returns items.
const HEALTH_QUERY: &str = "ubuntu";

const RATE_LIMIT: BucketConfig = BucketConfig {
    capacity: match NonZeroU32::new(5) {
        Some(cap) => cap,
        None => unreachable!(),
    },
    refill_period: Duration::from_secs(1),
};

/// A configured Internet Archive indexer instance.
pub struct InternetArchiveIndexer {
    config: TrackerConfig,
    fetcher: Fetcher,
}

impl InternetArchiveIndexer {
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

    // IA's Elasticsearch backend answers `200` with an `{"error": ...}` body for a query carrying an unescaped Lucene special (`'`, `&`, ...), so a raw title like `X-Men '97` silently returned zero results; a quoted phrase neutralises those characters.
    fn query_string(&self, request: &SearchRequest) -> String {
        let mut clauses = Vec::new();
        let keyword = request.query.trim();
        if !keyword.is_empty() {
            clauses.push(format!("title:(\"{}\")", phrase_escape(keyword)));
        }
        clauses.push(FORMAT_CLAUSE.to_owned());
        let mediatypes = request
            .categories
            .iter()
            .filter(|category| self.config.categories.contains(category))
            .filter_map(|category| parse::mediatype_for(*category))
            .collect::<Vec<_>>();
        if !mediatypes.is_empty() {
            clauses.push(format!("mediatype:({})", mediatypes.join(" OR ")));
        }
        clauses.join(" AND ")
    }

    fn search_url(&self, request: &SearchRequest) -> Result<Url, IndexerError> {
        let mut url = trackers::endpoint(&self.config.base_url, PATH_SEARCH)?;
        let rows = request.limit.unwrap_or(DEFAULT_ROWS);
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair(PARAM_QUERY, &self.query_string(request));
            for field in RESULT_FIELDS {
                pairs.append_pair(PARAM_FIELD, field);
            }
            pairs.append_pair(PARAM_SORT, DEFAULT_SORT);
            pairs.append_pair(PARAM_ROWS, &rows.to_string());
            pairs.append_pair(PARAM_OUTPUT, OUTPUT_JSON);
        }
        Ok(url)
    }
}

// Blanket per-character Lucene escaping is deliberately NOT used: IA's parser rejects a backslash-escaped `-` (`\-`) and still errors on `\&`, so the phrase form is the only transformation that survives the real specials.
fn phrase_escape(keyword: &str) -> String {
    // The phrase delimiter; dropped from the keyword since IA rejects it.
    const QUOTE: char = '"';
    const BACKSLASH: char = '\\';
    const BACKSLASH_ESCAPED: &str = "\\\\";
    keyword.chars().fold(
        String::with_capacity(keyword.len()),
        |mut escaped, character| {
            match character {
                QUOTE => {}
                BACKSLASH => escaped.push_str(BACKSLASH_ESCAPED),
                _ => escaped.push(character),
            }
            escaped
        },
    )
}

#[async_trait]
impl Indexer for InternetArchiveIndexer {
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
        let url = self.search_url(&request)?;
        let page = self.fetcher.get(&url, trackers::utf8_lossy).await?;
        parse::releases(&page.body, &self.config.base_url)
            .map(|releases| page.answer(releases))
            .map_err(IndexerError::from)
    }

    async fn health(&self) -> Result<(), IndexerError> {
        let request = SearchRequest {
            query: HEALTH_QUERY.to_owned(),
            categories: BTreeSet::new(),
            limit: Some(1),
            tv: None,
        };
        let url = self.search_url(&request)?;
        let page = self.fetcher.get(&url, trackers::utf8_lossy).await?;
        match parse::releases(&page.body, &self.config.base_url) {
            // A reachable advancedsearch that yields zero docs for a common
            // term is an API / query regression, not a clean steady state, so
            // it fails the probe like a parse failure does.
            Ok(releases) if releases.is_empty() => Err(IndexerError::Other {
                source: "internet archive returned no releases for the health query".into(),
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

    use cider_core::IndexerCategory;
    use cider_http::test_util;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, ResponseTemplate};

    use crate::error::IndexerError;
    use crate::indexer::{Indexer, IndexerId};
    use crate::request::{SearchRequest, TvSearch};
    use crate::trackers::TrackerConfig;
    use crate::trackers::test_support::{CLIENT_HEADERS, MockTracker, fixture, received};

    use super::{InternetArchiveIndexer, PATH_SEARCH, phrase_escape};

    fn indexer_for(tracker: &MockTracker) -> InternetArchiveIndexer {
        InternetArchiveIndexer::create(config_for(tracker)).expect("adapter builds")
    }

    fn config_for(tracker: &MockTracker) -> TrackerConfig {
        let mut categories = BTreeSet::new();
        categories.insert(IndexerCategory::MoviesHD);
        categories.insert(IndexerCategory::MusicMP3);
        let mut config = TrackerConfig::new(
            IndexerId::new(1),
            "Internet Archive".to_owned(),
            tracker.base_url("/"),
            test_util::open_egress(),
        );
        config.categories = categories;
        config
    }

    fn request() -> SearchRequest {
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
    async fn tv_context_does_not_change_the_query_string() {
        // A text-based tracker ignores the structured TV context and keeps
        // searching on the composed free-text `query`, byte-identical whether
        // `tv` is present or not (only the newznab/torznab adapter reads `tv`).
        let tracker = MockTracker::start().await;
        let indexer = indexer_for(&tracker);
        let mut without_tv = request();
        without_tv.query = "Some Show S02E08".to_owned();
        let mut with_tv = without_tv.clone();
        with_tv.tv = Some(TvSearch {
            title: "Some Show".to_owned(),
            season: 2,
            episode: Some(8),
        });
        assert_eq!(
            indexer.query_string(&without_tv),
            indexer.query_string(&with_tv),
            "TV context must not alter a text tracker's query string",
        );
    }

    #[tokio::test]
    async fn search_parses_advancedsearch_docs() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get(
                &format!("/{PATH_SEARCH}"),
                fixture("internet_archive", "search_movie.json"),
            )
            .await;
        let indexer = indexer_for(&tracker);
        let releases = indexer
            .search(request())
            .await
            .expect("search succeeds")
            .releases;
        assert_eq!(2, releases.len());
        let first = &releases[0];
        assert_eq!("Ubuntu 20.04 Desktop", first.title);
        assert_eq!(2_888_490_240, first.size_bytes);
        assert_eq!(Some(1), first.seeders);
        assert!(first.download_url.as_str().ends_with("_archive.torrent"));
    }

    #[tokio::test]
    async fn special_chars_escape_into_a_quoted_phrase_and_results_parse() {
        // The apostrophe + ampersand that broke IA in production (`X-Men '97`)
        // must leave as a quoted phrase. The mounted mock answers ONLY when the
        // outgoing `q` is exactly that phrase form, so a regression to the raw
        // term group misses the mock and the search errors instead of parsing.
        let tracker = MockTracker::start().await;
        let expected_q = "title:(\"X-Men '97 & Friends\") AND format:(\"Archive BitTorrent\") AND mediatype:(movies)";
        Mock::given(method("GET"))
            .and(path(format!("/{PATH_SEARCH}")))
            .and(query_param("q", expected_q))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(fixture("internet_archive", "search_movie.json")),
            )
            .mount(tracker.server())
            .await;
        let indexer = indexer_for(&tracker);
        let mut request = request();
        request.query = "X-Men '97 & Friends".to_owned();
        let releases = indexer
            .search(request)
            .await
            .expect("escaped phrase query matches the mock and parses")
            .releases;
        assert_eq!(2, releases.len());
    }

    #[test]
    fn phrase_escape_passes_lucene_specials_through_untouched() {
        assert_eq!("X-Men '97 & Friends", phrase_escape("X-Men '97 & Friends"));
    }

    #[test]
    fn phrase_escape_drops_quotes_and_doubles_backslashes() {
        assert_eq!("say hello", phrase_escape("say \"hello\""));
        assert_eq!("AC\\\\DC", phrase_escape("AC\\DC"));
    }

    #[tokio::test]
    async fn empty_docs_yields_no_releases() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get(
                &format!("/{PATH_SEARCH}"),
                fixture("internet_archive", "empty.json"),
            )
            .await;
        let indexer = indexer_for(&tracker);
        let releases = indexer
            .search(request())
            .await
            .expect("search succeeds")
            .releases;
        assert!(releases.is_empty());
    }

    #[tokio::test]
    async fn forbidden_maps_to_auth_failed() {
        let tracker = MockTracker::start().await;
        tracker.mount_status(&format!("/{PATH_SEARCH}"), 403).await;
        let indexer = indexer_for(&tracker);
        let err = indexer.search(request()).await.expect_err("403 must error");
        assert!(matches!(err, IndexerError::AuthFailed { .. }));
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
                fixture("internet_archive", "search_movie.json"),
            )
            .await;
        let bucket = test_util::unrefilled_bucket(
            NonZeroU32::new(2).expect("a bucket holds at least one token"),
        );
        let base_url = tracker.base_url("/");

        InternetArchiveIndexer::assemble(config_for(&tracker), bucket.clone())
            .expect("adapter builds")
            .search(request())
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
            .search(request())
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
                fixture("internet_archive", "search_movie.json"),
            )
            .await;
        let indexer = indexer_for(&tracker);
        indexer.health().await.expect("releases present is healthy");
    }

    #[tokio::test]
    async fn health_degraded_when_zero_releases() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get(
                &format!("/{PATH_SEARCH}"),
                fixture("internet_archive", "empty.json"),
            )
            .await;
        let indexer = indexer_for(&tracker);
        let err = indexer
            .health()
            .await
            .expect_err("zero releases on a common term is degraded");
        assert!(matches!(err, IndexerError::Other { .. }));
    }

    #[tokio::test]
    async fn a_search_and_the_health_probe_send_their_exact_requests() {
        const FIELDS: &str = "fl%5B%5D=identifier&fl%5B%5D=title&fl%5B%5D=mediatype&fl%5B%5D=item_size&fl%5B%5D=downloads&fl%5B%5D=btih&fl%5B%5D=publicdate";
        let tracker = MockTracker::start().await;
        tracker
            .mount_get(
                &format!("/{PATH_SEARCH}"),
                fixture("internet_archive", "search_movie.json"),
            )
            .await;
        let indexer = indexer_for(&tracker);

        indexer.search(request()).await.expect("the search answers");
        indexer.health().await.expect("the probe answers");

        assert_eq!(
            vec![
                format!(
                    "GET /advancedsearch.php?q=title%3A%28%22ubuntu%22%29+AND+format%3A%28%22Archive+BitTorrent%22%29+AND+mediatype%3A%28movies%29&{FIELDS}&sort=-publicdate&rows=50&output=json [{CLIENT_HEADERS}] "
                ),
                format!(
                    "GET /advancedsearch.php?q=title%3A%28%22ubuntu%22%29+AND+format%3A%28%22Archive+BitTorrent%22%29&{FIELDS}&sort=-publicdate&rows=1&output=json [{CLIENT_HEADERS}] "
                ),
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
                fixture("internet_archive", "search_movie.json"),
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
            .search(request())
            .await
            .expect("the redirect to another origin is followed")
            .releases;

        assert!(!releases.is_empty(), "the redirect target's rows are read");
    }
}
