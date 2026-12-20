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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;
    use std::num::NonZeroU32;

    use cider_core::{IndexerCategory, ReleaseProtocol};
    use cider_http::test_util;
    use url::Url;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::{NewznabConfig, NewznabIndexer};
    use crate::error::IndexerError;
    use crate::indexer::{Indexer, IndexerId};
    use crate::request::{SearchRequest, TvSearch};
    use crate::trackers::test_support::{CLIENT_HEADERS, fixture, received};

    const SEARCH_BODY: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>Some.Movie.2021.1080p.BluRay.x264-GROUP</title>
      <pubDate>Wed, 12 May 2021 10:00:00 +0000</pubDate>
      <enclosure url="https://tracker.example/dl/1.torrent" length="1500000000"/>
      <torznab:attr name="seeders" value="42"/>
      <torznab:attr name="leechers" value="3"/>
      <torznab:attr name="category" value="2050"/>
    </item>
  </channel>
</rss>"#;

    const CAPS_BODY: &str = r#"<?xml version="1.0"?><caps><server title="Test"/></caps>"#;

    // The web page Prowlarr serves at an indexer URL missing its `/api`.
    const PROWLARR_PAGE_BODY: &str = r#"<!DOCTYPE html>
<html>
  <head>
    <link rel="stylesheet" type="text/css" href="/Content/styles.css">
    <title>Prowlarr</title>
  </head>
  <body></body>
</html>"#;

    const API_ENDPOINT_HINT: &str = "not a capabilities document; the URL must be the \
                                     indexer's API endpoint, e.g. Prowlarr \
                                     http://host:9696/<id>/api";

    fn indexer_for(server: &MockServer) -> NewznabIndexer {
        NewznabIndexer::create(config_for(server)).expect("adapter builds")
    }

    fn config_for(server: &MockServer) -> NewznabConfig {
        let mut categories = BTreeSet::new();
        categories.insert(IndexerCategory::MoviesBluray);
        NewznabConfig {
            id: IndexerId::new(1),
            name: "test".to_owned(),
            base_url: Url::parse(&format!("{}/api", server.uri())).expect("base url"),
            api_key: Some("secret".to_owned()),
            protocol: ReleaseProtocol::Torrent,
            categories,
            timeout: None,
            egress: test_util::open_egress(),
        }
    }

    fn search_request() -> SearchRequest {
        let mut categories = BTreeSet::new();
        categories.insert(IndexerCategory::MoviesBluray);
        SearchRequest {
            query: "some movie".to_owned(),
            categories,
            limit: Some(50),
            tv: None,
        }
    }

    #[tokio::test]
    async fn free_text_search_issues_t_search_carrying_the_query() {
        // Regression guard: a free-text (non-TV) search must emit
        // `t=search` with the caller's term as `q=`. The mock REQUIRES both, so
        // a dropped term or wrong op fails the request (mock 404 -> parse error)
        // rather than passing silently.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .and(query_param("q", "some movie"))
            .respond_with(ResponseTemplate::new(200).set_body_string(SEARCH_BODY))
            .expect(1)
            .mount(&server)
            .await;
        let indexer = indexer_for(&server);
        indexer
            .search(search_request())
            .await
            .expect("free-text search succeeds");
        server.verify().await;
    }

    #[tokio::test]
    async fn cross_origin_redirect_is_not_followed_and_never_replays_the_apikey() {
        // Every request carries the operator's apikey in its query string, so a
        // cross-origin 302 must NOT be followed: the SameOriginOnly client stops
        // at the redirect (a different port on the same host is a different
        // origin), the adapter surfaces the unfollowed 3xx as an error, and the
        // redirect target receives zero requests — the credential is never
        // replayed off-origin.
        let target = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(SEARCH_BODY))
            .expect(0)
            .mount(&target)
            .await;
        let server = MockServer::start().await;
        let redirect_to = format!("{}/api", target.uri());
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("location", redirect_to.as_str()),
            )
            .mount(&server)
            .await;
        let indexer = indexer_for(&server);
        let err = indexer
            .search(search_request())
            .await
            .expect_err("an unfollowed cross-origin redirect must surface as an error");
        assert!(matches!(err, IndexerError::Unreachable { .. }));
        target.verify().await;
    }

    #[tokio::test]
    async fn tv_search_issues_tvsearch_with_clean_title_season_and_episode() {
        // A TV episode query issues `t=tvsearch` with the CLEAN title as `q=`
        // (no SxxEyy suffix) and discrete `season`/`ep` — the Torznab TV path.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "tvsearch"))
            .and(query_param("q", "Some Show"))
            .and(query_param("season", "2"))
            .and(query_param("ep", "8"))
            .respond_with(ResponseTemplate::new(200).set_body_string(SEARCH_BODY))
            .expect(1)
            .mount(&server)
            .await;
        let indexer = indexer_for(&server);
        let mut request = search_request();
        request.tv = Some(TvSearch {
            title: "Some Show".to_owned(),
            season: 2,
            episode: Some(8),
        });
        indexer.search(request).await.expect("tvsearch succeeds");
        server.verify().await;
    }

    #[tokio::test]
    async fn tv_season_pack_search_issues_tvsearch_with_season_and_no_episode() {
        // A season-pack query (episode = None) issues `t=tvsearch` with `season`
        // but no `ep`, so the tracker returns full-season packs.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "tvsearch"))
            .and(query_param("q", "Some Show"))
            .and(query_param("season", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_string(SEARCH_BODY))
            .expect(1)
            .mount(&server)
            .await;
        let indexer = indexer_for(&server);
        let mut request = search_request();
        request.tv = Some(TvSearch {
            title: "Some Show".to_owned(),
            season: 2,
            episode: None,
        });
        indexer
            .search(request)
            .await
            .expect("season-pack tvsearch succeeds");
        server.verify().await;
    }

    #[tokio::test]
    async fn search_parses_releases_from_torznab_xml() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .and(query_param("apikey", "secret"))
            .respond_with(ResponseTemplate::new(200).set_body_string(SEARCH_BODY))
            .mount(&server)
            .await;
        let indexer = indexer_for(&server);
        let releases = indexer
            .search(search_request())
            .await
            .expect("search succeeds")
            .releases;
        assert_eq!(1, releases.len());
        assert_eq!(Some(42), releases[0].seeders);
        assert!(
            releases[0]
                .categories
                .contains(&IndexerCategory::MoviesBluray)
        );
    }

    #[tokio::test]
    async fn health_succeeds_on_caps_probe() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "caps"))
            .respond_with(ResponseTemplate::new(200).set_body_string(CAPS_BODY))
            .mount(&server)
            .await;
        let indexer = indexer_for(&server);
        indexer.health().await.expect("caps probe healthy");
    }

    #[tokio::test]
    async fn health_fails_on_an_html_page_naming_the_api_endpoint() {
        assert_eq!(
            format!(
                "indexer parse error (MissingField): the capabilities probe got a document \
                 whose root element is <html>, {API_ENDPOINT_HINT}"
            ),
            caps_probe_error(PROWLARR_PAGE_BODY).await.to_string(),
            "a web page fails as a missing caps root naming the API endpoint"
        );
    }

    #[tokio::test]
    async fn health_fails_on_other_xml_naming_its_root_element() {
        assert_eq!(
            format!(
                "indexer parse error (MissingField): the capabilities probe got a document \
                 whose root element is <rss>, {API_ENDPOINT_HINT}"
            ),
            caps_probe_error(SEARCH_BODY).await.to_string(),
            "a search feed fails as a missing caps root naming its root element"
        );
    }

    #[tokio::test]
    async fn health_fails_on_a_body_that_is_not_xml_as_malformed_xml() {
        for body in ["Not Found", ""] {
            assert_eq!(
                format!(
                    "indexer parse error (MalformedXml): the capabilities probe got a body \
                     that is not XML, {API_ENDPOINT_HINT}"
                ),
                caps_probe_error(body).await.to_string(),
                "a caps reply of {body:?} fails as malformed XML"
            );
        }
    }

    #[tokio::test]
    async fn health_fails_on_a_newznab_error_with_its_code_and_description() {
        let body = r#"<?xml version="1.0" encoding="UTF-8"?>
<error code="100" description="Incorrect user credentials"/>"#;
        assert_eq!(
            "indexer error: the indexer answered error 100: Incorrect user credentials",
            caps_probe_error(body).await.to_string(),
            "a newznab error reply fails with the indexer's own code and description"
        );
    }

    #[tokio::test]
    async fn health_fails_on_a_newznab_error_missing_its_description_without_the_url_advice() {
        assert_eq!(
            "indexer error: the indexer answered an error missing its code or description",
            caps_probe_error(r#"<error code="100"/>"#).await.to_string(),
            "an incomplete error reply is the indexer's error, not a wrong URL"
        );
    }

    #[tokio::test]
    async fn search_fails_on_a_newznab_error_with_its_code_and_description() {
        for (code, description) in [
            ("100", "Incorrect user credentials"),
            ("500", "Request limit reached"),
        ] {
            let body = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<error code="{code}" description="{description}"/>"#
            );
            assert_eq!(
                format!("indexer error: the indexer answered error {code}: {description}"),
                search_error(&body).await.to_string(),
                "a newznab error {code} reply fails the search with the indexer's own code and \
                 description, never as a rate limit"
            );
        }
    }

    // An error reply may echo the apikey the request carried; the search and
    // the health probe both report the reply with the key struck.
    #[tokio::test]
    async fn an_error_reply_echoing_the_apikey_fails_with_the_key_struck() {
        let body = r#"<?xml version="1.0" encoding="UTF-8"?>
<error code="100" description="Invalid API key secret"/>"#;
        let struck = "indexer error: the indexer answered error 100: Invalid API key <redacted>";
        assert_eq!(
            (struck.to_owned(), struck.to_owned()),
            (
                search_error(body).await.to_string(),
                caps_probe_error(body).await.to_string(),
            ),
            "the search and the probe keep the reply and strike the apikey it echoes",
        );
    }

    #[tokio::test]
    async fn search_fails_on_a_newznab_error_missing_its_code_or_description() {
        for body in [
            r#"<error code="100"></error>"#,
            r#"<error description="Incorrect user credentials"/>"#,
        ] {
            assert_eq!(
                "indexer error: the indexer answered an error missing its code or description",
                search_error(body).await.to_string(),
                "the incomplete error reply {body} fails the search with the probe's wording"
            );
        }
    }

    #[tokio::test]
    async fn forbidden_maps_to_auth_failed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(ResponseTemplate::new(403).set_body_string("bad key"))
            .mount(&server)
            .await;
        let indexer = indexer_for(&server);
        let err = indexer
            .search(search_request())
            .await
            .expect_err("403 must error");
        assert!(matches!(err, IndexerError::AuthFailed { .. }));
    }

    #[tokio::test]
    async fn server_error_retries_then_fails_unreachable() {
        let server = MockServer::start().await;
        // Always 500: with_backoff exhausts its budget and the final
        // error surfaces as Unreachable.
        let mock = Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"));
        server.register(mock).await;
        let indexer = indexer_for(&server);
        let err = indexer
            .search(search_request())
            .await
            .expect_err("persistent 500 must error");
        assert!(matches!(err, IndexerError::Unreachable { .. }));
        // DEFAULT_POLICY allows 3 attempts; assert the upstream saw all 3.
        let requests = server.received_requests().await.expect("recorded requests");
        assert_eq!(3, requests.len());
    }

    #[tokio::test]
    async fn a_retried_search_takes_a_rate_token_per_attempt() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(ResponseTemplate::new(500))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(ResponseTemplate::new(200).set_body_string(SEARCH_BODY))
            .mount(&server)
            .await;
        let bucket = test_util::unrefilled_bucket(
            NonZeroU32::new(2).expect("a bucket holds at least one token"),
        );
        let config = config_for(&server);
        let host = config.base_url.host_str().expect("host").to_owned();

        NewznabIndexer::assemble(config, bucket.clone())
            .expect("adapter builds")
            .search(search_request())
            .await
            .expect("the retry succeeds");

        assert!(
            !test_util::has_a_token_left(&bucket, &host).await,
            "the first attempt and its retry each took one of the two tokens"
        );
    }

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
    async fn search_error_never_carries_the_echoed_apikey() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(echo(401))
            .mount(&server)
            .await;
        let err = indexer_for(&server)
            .search(search_request())
            .await
            .expect_err("a 401 fails");
        let rendered = format!("{err} {err:?}");
        assert!(
            !rendered.contains("secret"),
            "error must not contain the api key: {rendered}"
        );
        assert!(
            rendered.contains("apikey=<redacted>"),
            "the echo is kept, struck: {rendered}"
        );
        assert!(
            matches!(err, IndexerError::AuthFailed { .. }),
            "the upstream error maps to AuthFailed: {err:?}"
        );
    }

    async fn caps_probe_error(body: &str) -> IndexerError {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "caps"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        indexer_for(&server)
            .health()
            .await
            .expect_err("a caps reply that is not a capabilities document fails the probe")
    }

    async fn search_error(body: &str) -> IndexerError {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        indexer_for(&server)
            .search(search_request())
            .await
            .expect_err("a search reply that is a newznab error fails the search")
    }

    #[tokio::test]
    async fn each_search_and_the_caps_probe_send_their_exact_url() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "caps"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(fixture("newznab", "caps.xml")),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(ResponseTemplate::new(200).set_body_string(SEARCH_BODY))
            .mount(&server)
            .await;
        let indexer = indexer_for(&server);
        let mut tv_request = search_request();
        tv_request.tv = Some(TvSearch {
            title: "Some Show".to_owned(),
            season: 2,
            episode: Some(8),
        });

        indexer
            .search(search_request())
            .await
            .expect("the search answers");
        indexer
            .search(tv_request)
            .await
            .expect("the TV search answers");
        indexer.health().await.expect("the caps probe answers");

        let headers = format!("[{CLIENT_HEADERS}]");
        assert_eq!(
            vec![
                format!(
                    "GET /api?t=search&apikey=secret&q=some+movie&cat=2050&limit=50 {headers} "
                ),
                format!(
                    "GET /api?t=tvsearch&apikey=secret&q=Some+Show&season=2&ep=8&cat=2050&limit=50 {headers} "
                ),
                format!("GET /api?t=caps&apikey=secret {headers} "),
            ],
            received(&server).await,
        );
    }

    #[tokio::test]
    async fn a_same_origin_redirect_is_followed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/moved", server.uri()).as_str()),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/moved"))
            .respond_with(ResponseTemplate::new(200).set_body_string(SEARCH_BODY))
            .mount(&server)
            .await;

        let releases = indexer_for(&server)
            .search(search_request())
            .await
            .expect("a redirect within the indexer's own origin is followed")
            .releases;

        assert!(!releases.is_empty(), "the redirect target's items are read");
    }
}
