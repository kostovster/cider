//! Plex Media Server library-refresh adapter behind [`cider-http`].
//!
//! Authentication is the Plex token, passed as the `X-Plex-Token` query
//! parameter on every request. The token is a [`SecretString`]; it is never
//! logged and never appears in a [`PlexError`].

use std::time::Duration;

use async_trait::async_trait;
use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_core::MediaType;
use cider_http::client::RedirectPolicy;
use cider_http::egress::{EgressGuard, EgressRefused};
use cider_http::error::{self, HttpError};
use cider_http::rate_limit::PerHostBucket;
use cider_http::retry::RetryPolicy;
use cider_http::throttled::Runner;
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use thiserror::Error;
use url::Url;

use crate::notifier::{LibraryNotifier, RefreshError, RefreshOutcome};

mod albums;
mod history;
mod link;
mod merge;
#[cfg(test)]
mod mock;
mod music;

pub use self::albums::HeldAlbum;
use self::history::MediaContainer;
pub use self::history::{
    PlexAccount, PlexHistoryEntry, PlexHistoryPage, PlexItemMeta, PlexWatchKind,
};
pub use self::link::{PLEX_LOOKUP_DEADLINE, PlexItemLink, PlexLookup};
pub use self::music::HeldArtist;

const SEGMENT_LIBRARY: &str = "library";
const SEGMENT_SECTIONS: &str = "sections";
const SEGMENT_REFRESH: &str = "refresh";
const QUERY_PLEX_TOKEN: &str = "X-Plex-Token";
const SEGMENT_COLON: &str = ":";
const SEGMENT_PREFS: &str = "prefs";
const SECTION_TYPE_MOVIE: &str = "movie";
const SECTION_TYPE_SHOW: &str = "show";
const SECTION_TYPE_ARTIST: &str = "artist";
const PROVIDER: &str = "Plex";

/// Configuration for one Plex Media Server: where it is, how to authenticate,
/// and which library sections its [`LibraryNotifier::refresh`] rescans.
#[derive(Debug, Clone)]
pub struct PlexConfig {
    /// Base URL of the Plex server (scheme, host, port — e.g.
    /// `http://127.0.0.1:32400`). Paths are joined onto this.
    pub url: BaseUrl,
    /// Plex authentication token, sent as `X-Plex-Token`. Redacted in
    /// `Debug`; never logged.
    pub token: SecretString,
    /// Library section ids cider refreshes after an import, keyed by media
    /// type. An absent id means no refresh is sent for that library.
    pub sections: PlexSections,
    /// The egress guard every request is judged by ([`cider_http::egress`]).
    pub egress: EgressGuard,
}

impl PlexConfig {
    #[must_use]
    pub const fn new(
        url: BaseUrl,
        token: SecretString,
        sections: PlexSections,
        egress: EgressGuard,
    ) -> Self {
        Self {
            url,
            token,
            sections,
            egress,
        }
    }
}

/// Plex library-section ids for the three media types cider manages. Each
/// is optional: an operator who runs cider for movies only configures the
/// movies section and leaves the others unset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlexSections {
    /// Movies library section id.
    pub movies: Option<String>,
    /// TV-series library section id.
    pub series: Option<String>,
    /// Music library section id.
    pub music: Option<String>,
}

impl PlexSections {
    fn section_for(&self, media: MediaType) -> Option<&str> {
        match media {
            MediaType::Movies => self.movies.as_deref(),
            MediaType::Tv => self.series.as_deref(),
            MediaType::Music => self.music.as_deref(),
        }
    }
}

/// A library section on the Plex server that a cider library can refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlexSection {
    /// The section id, as [`PlexSections`] stores it.
    pub key: String,
    /// The library's name on the server.
    pub title: String,
    /// The cider media type this section holds.
    pub kind: MediaType,
}

// Every field is optional so a partial row is dropped rather than failing the listing.
#[derive(Debug, Deserialize)]
struct DirectoryRow {
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default, rename = "type")]
    section_type: Option<String>,
    #[serde(default, rename = "Location")]
    locations: Vec<LocationRow>,
}

#[derive(Debug, Deserialize)]
struct LocationRow {
    #[serde(default)]
    path: Option<String>,
}

impl DirectoryRow {
    fn into_section(self) -> Option<PlexSection> {
        let kind = match self.section_type.as_deref()? {
            SECTION_TYPE_MOVIE => MediaType::Movies,
            SECTION_TYPE_SHOW => MediaType::Tv,
            SECTION_TYPE_ARTIST => MediaType::Music,
            _ => return None,
        };
        Some(PlexSection {
            key: self.key.filter(|key| !key.is_empty())?,
            title: self.title.unwrap_or_default(),
            kind,
        })
    }
}

/// Failure modes of the Plex adapter.
#[derive(Debug, Error)]
pub enum PlexError {
    /// The Plex token was rejected (`401`).
    #[error("plex authentication failed: {reason}")]
    AuthFailed {
        /// Human-readable cause. Never contains the token.
        reason: String,
    },
    /// The server answered a `3xx`; the redirect was not followed.
    #[error("plex redirected the request")]
    Redirected,
    /// Nothing answers at the requested path (`404`).
    #[error("plex answered not found for `{path}`")]
    NotFound {
        /// The request path that was not found.
        path: String,
    },
    /// The egress guard refused the address; nothing was sent.
    #[error("{source}")]
    EgressRefused {
        #[source]
        source: EgressRefused,
    },
    /// The server could not be reached (transport or HTTP-level failure).
    #[error("plex server unreachable: {source}")]
    Unreachable {
        #[source]
        source: cider_http::Error,
    },
    /// Plex refused the request for a reason other than auth / not-found.
    #[error("plex rejected request: {reason}")]
    Rejected {
        /// Human-readable cause.
        reason: String,
    },
    /// Any other failure that does not fit the categories above.
    #[error("plex client error: {source}")]
    Other {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

impl PlexError {
    /// What went wrong, without the server's address, the credential or any
    /// text the server answered.
    #[must_use]
    pub fn plain_cause(&self) -> String {
        match self {
            Self::AuthFailed { .. } => "it refused the token".to_owned(),
            Self::Redirected => "it redirected the request".to_owned(),
            Self::NotFound { .. } => "it answered not found".to_owned(),
            Self::EgressRefused { .. } => "the egress guard refuses its address".to_owned(),
            Self::Rejected { .. } => "it rejected the request".to_owned(),
            Self::Other { .. } => "the request could not be made".to_owned(),
            Self::Unreachable { source } => match source {
                HttpError::Timeout => "it did not answer in time".to_owned(),
                HttpError::Upstream { status, .. } => format!("it answered {status}"),
                HttpError::Decode(_) | HttpError::BodyTooLarge { .. } => {
                    "its answer could not be used".to_owned()
                }
                HttpError::Connect(_) | HttpError::EgressRefused(_) => {
                    "it could not be reached".to_owned()
                }
            },
        }
    }
}

/// Plex Media Server client.
pub struct PlexClient {
    config: PlexConfig,
    pub(crate) http: Client,
    runner: Runner,
    lookup_deadline: Duration,
}

impl PlexClient {
    /// Build a client from config.
    ///
    /// # Errors
    /// Returns [`PlexError::Other`] if the underlying TLS-backed
    /// `reqwest::Client` fails to initialise.
    pub fn create(
        config: PlexConfig,
        limiter: PerHostBucket,
        retry_policy: RetryPolicy,
    ) -> Result<Self, PlexError> {
        // The Plex token rides as the X-Plex-Token query parameter, so a
        // followed redirect would replay it to the redirect target. Plex
        // never legitimately redirects a refresh; refuse to follow so the
        // token can never leak cross-host.
        cider_http::client::Builder::new()
            .with_redirect_policy(RedirectPolicy::None)
            .with_egress_guard(config.egress.clone())
            .build()
            .map(|http| Self {
                config,
                http,
                runner: Runner::new(limiter, retry_policy),
                lookup_deadline: PLEX_LOOKUP_DEADLINE,
            })
            .map_err(|err| PlexError::Other {
                source: Box::new(err),
            })
    }

    /// This client with `deadline` in place of [`PLEX_LOOKUP_DEADLINE`].
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub const fn with_lookup_deadline(mut self, deadline: Duration) -> Self {
        self.lookup_deadline = deadline;
        self
    }

    /// Run `op` under the client's rate limit and retry policy. The terminal
    /// [`HttpError`] is returned unmapped.
    ///
    /// The server URL's IP-literal host is judged by the egress guard first,
    /// on every request.
    /// A hostname is judged by the guard when it resolves, so an opt-out
    /// reaches it at the next new connection: a keep-alive connection already
    /// open is reused until it idles out of the pool.
    pub(crate) async fn run<F, Fut, T>(&self, op: F) -> Result<T, HttpError>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<T, HttpError>>,
    {
        self.runner
            .run_guarded(&self.config.egress, &self.config.url, op)
            .await
    }

    fn refresh_url(&self, section_id: &str) -> Url {
        self.endpoint_url(&[
            SEGMENT_LIBRARY,
            SEGMENT_SECTIONS,
            section_id,
            SEGMENT_REFRESH,
        ])
    }

    /// A request URL: the base with path `segments` appended and the token
    /// query param.
    pub(crate) fn endpoint_url(&self, segments: &[&str]) -> Url {
        let mut url = self.config.url.endpoint(segments);
        url.query_pairs_mut()
            .append_pair(QUERY_PLEX_TOKEN, self.config.token.expose());
        url
    }

    async fn refresh_section(&self, section_id: &str) -> Result<(), PlexError> {
        self.get_ok(self.refresh_url(section_id)).await
    }

    async fn get_ok(&self, url: Url) -> Result<(), PlexError> {
        self.run(|| async { error::send_ok(self.http.get(url.clone())).await.map(drop) })
            .await
            .map_err(|err| map_http_error(err, url.path()))
    }

    /// Validate the configured token against the server with a single
    /// read-only request (`GET /:/prefs`), discarding the body.
    ///
    /// # Errors
    /// - [`PlexError::AuthFailed`] on `401` (bad token).
    /// - [`PlexError::NotFound`] on `404`: no Plex API answers at this URL.
    /// - [`PlexError::Redirected`] on `3xx`, [`PlexError::Rejected`] on other `4xx`.
    /// - [`PlexError::EgressRefused`] when the egress guard refuses the address.
    /// - [`PlexError::Unreachable`] on transport failure or `5xx`.
    pub async fn check_auth(&self) -> Result<(), PlexError> {
        self.get_ok(self.endpoint_url(&[SEGMENT_COLON, SEGMENT_PREFS]))
            .await
    }

    /// List the server's movie, TV and music library sections
    /// (`GET /library/sections`), in server order. Other library types and
    /// rows without a key are dropped.
    ///
    /// # Errors
    /// - [`PlexError::AuthFailed`] on `401` (bad token).
    /// - [`PlexError::NotFound`] on `404`, carrying the listing path.
    /// - [`PlexError::Redirected`] on `3xx`, [`PlexError::Rejected`] on any other `4xx`.
    /// - [`PlexError::EgressRefused`] when the egress guard refuses the address.
    /// - [`PlexError::Unreachable`] on transport failure, `5xx`, or a body that
    ///   is not a JSON section listing; the error quotes no response value.
    pub async fn sections(&self) -> Result<Vec<PlexSection>, PlexError> {
        let url = self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_SECTIONS]);
        let container: MediaContainer<DirectoryRow> = self.fetch_container(&url, &[]).await?;
        Ok(container
            .directories
            .into_iter()
            .filter_map(DirectoryRow::into_section)
            .collect())
    }
}

#[async_trait]
impl LibraryNotifier for PlexClient {
    fn provider(&self) -> &'static str {
        PROVIDER
    }

    /// Issues `GET /library/sections/{id}/refresh` for `media`'s configured section;
    /// a media type with no section sends nothing and returns [`RefreshOutcome::Unmapped`].
    ///
    /// # Errors
    /// [`RefreshError::Plex`] carrying:
    /// - [`PlexError::AuthFailed`] on `401` (bad token).
    /// - [`PlexError::NotFound`] on `404` (unknown section), naming the refresh path.
    /// - [`PlexError::Redirected`] on `3xx`, [`PlexError::Rejected`] on other `4xx`.
    /// - [`PlexError::EgressRefused`] when the egress guard refuses the address.
    /// - [`PlexError::Unreachable`] on transport failure or `5xx`.
    async fn refresh(&self, media: MediaType) -> Result<RefreshOutcome, RefreshError> {
        let Some(section_id) = self.config.sections.section_for(media) else {
            return Ok(RefreshOutcome::Unmapped);
        };
        self.refresh_section(section_id)
            .await
            .map(|()| RefreshOutcome::Refreshed)
            .map_err(RefreshError::from)
    }
}

// A `403` stays `Rejected` and an unreadable body `Unreachable`: the Test's sentences depend on both.
fn map_http_error(err: HttpError, path: &str) -> PlexError {
    match err {
        HttpError::EgressRefused(source) => PlexError::EgressRefused { source },
        HttpError::Upstream { status, .. } if status.is_redirection() => PlexError::Redirected,
        HttpError::Upstream {
            status: StatusCode::UNAUTHORIZED,
            ..
        } => PlexError::AuthFailed {
            reason: err.to_string(),
        },
        HttpError::Upstream {
            status: StatusCode::NOT_FOUND,
            ..
        } => PlexError::NotFound {
            path: path.to_owned(),
        },
        HttpError::Upstream { status, .. } if status.is_client_error() => PlexError::Rejected {
            reason: err.to_string(),
        },
        HttpError::Upstream { .. }
        | HttpError::Timeout
        | HttpError::Connect(_)
        | HttpError::Decode(_)
        | HttpError::BodyTooLarge { .. } => PlexError::Unreachable { source: err },
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_common::base_url::BaseUrl;
    use cider_common::config::SecretString;
    use cider_common::settings_validation::{EgressPolicy, PLEX_URL_LABEL};
    use cider_core::MediaType;
    use cider_http::egress::EgressGuard;
    use cider_http::error::HttpError;
    use cider_http::test_util;
    use reqwest::StatusCode;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::{
        LibraryNotifier, PlexClient, PlexConfig, PlexError, PlexSection, PlexSections,
        RefreshError, RefreshOutcome,
    };

    const TEST_TOKEN: &str = "plex-token-xyz";
    const MOVIES_SECTION: &str = "1";

    fn sections() -> PlexSections {
        PlexSections {
            movies: Some(MOVIES_SECTION.to_owned()),
            series: None,
            music: None,
        }
    }

    fn client_for(server: &MockServer) -> PlexClient {
        client_with_sections(server, sections())
    }

    fn client_with_sections(server: &MockServer, sections: PlexSections) -> PlexClient {
        let url = BaseUrl::parse(&server.uri()).expect("server uri");
        PlexClient::create(
            PlexConfig::new(
                url,
                SecretString::new(TEST_TOKEN),
                sections,
                test_util::open_egress(),
            ),
            test_util::roomy_bucket(),
            test_util::fast_retry(3),
        )
        .expect("client build")
    }

    async fn refresh_err(client: &PlexClient, media: MediaType, why: &str) -> PlexError {
        match client.refresh(media).await {
            Err(RefreshError::Plex(err)) => err,
            Err(other) => panic!("{why}: not a Plex error: {other:?}"),
            Ok(outcome) => panic!("{why}: the refresh succeeded with {outcome:?}"),
        }
    }

    #[tokio::test]
    async fn refresh_happy_path() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections/1/refresh"))
            .and(query_param("X-Plex-Token", TEST_TOKEN))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let client = client_for(&server);
        let outcome = client.refresh(MediaType::Movies).await.expect("refresh ok");
        assert_eq!(RefreshOutcome::Refreshed, outcome);
    }

    #[tokio::test]
    async fn refresh_rescans_the_section_configured_for_each_library() {
        // Exclusive, not pooled: the test counts every request it received.
        let server = MockServer::builder().start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let client = client_with_sections(
            &server,
            PlexSections {
                movies: Some("1".to_owned()),
                series: Some("2".to_owned()),
                music: Some("3".to_owned()),
            },
        );
        for media in MediaType::ALL {
            let outcome = client.refresh(media).await.expect("refresh ok");
            assert_eq!(RefreshOutcome::Refreshed, outcome, "{media:?}");
        }
        let paths: Vec<String> = server
            .received_requests()
            .await
            .expect("request recording is on")
            .iter()
            .map(|request| request.url.path().to_owned())
            .collect();
        assert_eq!(
            vec![
                "/library/sections/1/refresh",
                "/library/sections/2/refresh",
                "/library/sections/3/refresh",
            ],
            paths,
            "each media type rescans its own section",
        );
    }

    #[tokio::test]
    async fn refresh_of_a_library_without_a_section_sends_no_request() {
        // Exclusive, not pooled: the test asserts nothing reached the server.
        let server = MockServer::builder().start().await;
        let client = client_for(&server);
        let outcome = client
            .refresh(MediaType::Tv)
            .await
            .expect("an unset section is not an error");
        assert_eq!(RefreshOutcome::Unmapped, outcome);
        let received = server
            .received_requests()
            .await
            .expect("request recording is on");
        assert!(
            received.is_empty(),
            "an unset section sends Plex nothing: {received:?}",
        );
    }

    #[tokio::test]
    async fn check_auth_happy_path_hits_prefs() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/:/prefs"))
            .and(query_param("X-Plex-Token", TEST_TOKEN))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let client = client_for(&server);
        client.check_auth().await.expect("auth ok");
    }

    #[tokio::test]
    async fn check_auth_unauthorized_is_auth_failed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/:/prefs"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let client = client_for(&server);
        let err = client.check_auth().await.expect_err("should fail");
        assert!(matches!(err, PlexError::AuthFailed { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn refresh_unauthorized_is_auth_failed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections/1/refresh"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let client = client_for(&server);
        let err = refresh_err(&client, MediaType::Movies, "should fail").await;
        assert!(matches!(err, PlexError::AuthFailed { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn check_auth_not_found_names_the_prefs_path() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/:/prefs"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let err = client_for(&server)
            .check_auth()
            .await
            .expect_err("a 404 fails");
        match err {
            PlexError::NotFound { path } => assert_eq!("/:/prefs", path),
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn refresh_not_found_names_the_section_refresh_path() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections/1/refresh"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let client = client_for(&server);
        let err = refresh_err(&client, MediaType::Movies, "should fail").await;
        match err {
            PlexError::NotFound { path } => assert_eq!(
                format!("/library/sections/{MOVIES_SECTION}/refresh"),
                path,
                "the path keeps the section id",
            ),
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn refresh_server_error_is_unreachable() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections/1/refresh"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let client = client_for(&server);
        let err = refresh_err(&client, MediaType::Movies, "should fail").await;
        assert!(matches!(err, PlexError::Unreachable { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn refresh_other_4xx_is_rejected() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections/1/refresh"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&server)
            .await;
        let client = client_for(&server);
        let err = refresh_err(&client, MediaType::Movies, "should fail").await;
        assert!(matches!(err, PlexError::Rejected { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn refresh_unreachable_host_maps_to_unreachable() {
        // 127.0.0.1:1 is reliably refused (no listener).
        let client = PlexClient::create(
            PlexConfig::new(
                BaseUrl::parse("http://127.0.0.1:1").expect("url"),
                SecretString::new(TEST_TOKEN),
                sections(),
                test_util::open_egress(),
            ),
            test_util::roomy_bucket(),
            test_util::fast_retry(1),
        )
        .expect("client build");
        let err = refresh_err(&client, MediaType::Movies, "should fail").await;
        assert!(matches!(err, PlexError::Unreachable { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn auth_error_does_not_leak_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections/1/refresh"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Unauthorized"))
            .mount(&server)
            .await;
        let client = client_for(&server);
        let err = refresh_err(&client, MediaType::Movies, "should fail").await;
        assert!(
            !err.to_string().contains(TEST_TOKEN),
            "error must not contain the token: {err}"
        );
    }

    // A reverse-proxy base that carries a path (`http://host/plex`) must route the refresh under that subpath (`/plex/library/sections/1/refresh`), not the proxy root.
    #[tokio::test]
    async fn refresh_preserves_subpath_base() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/plex/library/sections/1/refresh"))
            .and(query_param("X-Plex-Token", TEST_TOKEN))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let url = BaseUrl::parse(&format!("{}/plex", server.uri())).expect("subpath base");
        let client = PlexClient::create(
            PlexConfig::new(
                url,
                SecretString::new(TEST_TOKEN),
                sections(),
                test_util::open_egress(),
            ),
            test_util::roomy_bucket(),
            test_util::fast_retry(3),
        )
        .expect("client build");
        client
            .refresh(MediaType::Movies)
            .await
            .expect("refresh under subpath succeeds");
    }

    #[tokio::test]
    async fn refresh_preserves_subpath_base_with_trailing_slash() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/plex/library/sections/1/refresh"))
            .and(query_param("X-Plex-Token", TEST_TOKEN))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let url = BaseUrl::parse(&format!("{}/plex/", server.uri())).expect("subpath base");
        let client = PlexClient::create(
            PlexConfig::new(
                url,
                SecretString::new(TEST_TOKEN),
                sections(),
                test_util::open_egress(),
            ),
            test_util::roomy_bucket(),
            test_util::fast_retry(3),
        )
        .expect("client build");
        client
            .refresh(MediaType::Movies)
            .await
            .expect("refresh under trailing-slash subpath succeeds");
    }

    // The mock returns a 302 to a cross-host URL; following it would replay the X-Plex-Token query param to that host.
    #[tokio::test]
    async fn refresh_does_not_follow_redirect() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections/1/refresh"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", "http://attacker.invalid/steal"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let client = client_for(&server);
        let err = refresh_err(
            &client,
            MediaType::Movies,
            "a redirect must not be followed; the call fails closed",
        )
        .await;
        assert!(matches!(err, PlexError::Redirected), "got {err:?}");
    }

    // The egress policy is a live handle, so turning private egress off reaches
    // a Plex client built while it was on: the next request is refused without
    // a restart or a rebuild, and never reaches the server.
    #[tokio::test]
    async fn a_live_opt_out_refuses_a_private_server_without_a_rebuild() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections/1/refresh"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let policy = EgressPolicy::new(true);
        let client = PlexClient::create(
            PlexConfig::new(
                BaseUrl::parse(&server.uri()).expect("server uri"),
                SecretString::new(TEST_TOKEN),
                sections(),
                EgressGuard::for_policy(policy.clone(), PLEX_URL_LABEL),
            ),
            test_util::roomy_bucket(),
            test_util::fast_retry(3),
        )
        .expect("client build");
        client
            .refresh(MediaType::Movies)
            .await
            .expect("the opt-in permits the loopback server");

        policy.set_allow_private(false);

        let err = refresh_err(
            &client,
            MediaType::Movies,
            "the opt-out reaches the running client",
        )
        .await;
        assert!(
            matches!(
                &err,
                PlexError::EgressRefused { source }
                    if source.reason().contains("plex url host must not be a loopback")
            ),
            "refused by the egress guard: {err:?}",
        );
    }

    #[test]
    fn config_debug_redacts_token() {
        let config = PlexConfig::new(
            BaseUrl::parse("http://127.0.0.1:32400").expect("url"),
            SecretString::new(TEST_TOKEN),
            sections(),
            test_util::open_egress(),
        );
        let rendered = format!("{config:?}");
        assert!(
            !rendered.contains(TEST_TOKEN),
            "config Debug must redact the token: {rendered}"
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
    async fn sections_lists_the_libraries_cider_can_refresh() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .and(query_param("X-Plex-Token", TEST_TOKEN))
            .and(header("Accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "size": 7,
                    "Directory": [
                        {"key": "1", "title": "Movies", "type": "movie"},
                        {"key": "2", "title": "TV Shows", "type": "show"},
                        {"key": "3", "title": "Music", "type": "artist"},
                        {"key": "4", "title": "Photos", "type": "photo"},
                        {"title": "Keyless", "type": "movie"},
                        {"key": "", "title": "Empty key", "type": "movie"},
                        {"key": "6", "title": "Typeless"},
                    ],
                },
            })))
            .expect(1)
            .mount(&server)
            .await;
        let sections = client_for(&server).sections().await.expect("sections ok");
        assert_eq!(
            vec![
                PlexSection {
                    key: "1".to_owned(),
                    title: "Movies".to_owned(),
                    kind: MediaType::Movies,
                },
                PlexSection {
                    key: "2".to_owned(),
                    title: "TV Shows".to_owned(),
                    kind: MediaType::Tv,
                },
                PlexSection {
                    key: "3".to_owned(),
                    title: "Music".to_owned(),
                    kind: MediaType::Music,
                },
            ],
            sections,
            "photo libraries, typeless rows and keyless rows are dropped",
        );
    }

    #[tokio::test]
    async fn sections_unauthorized_is_auth_failed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let err = client_for(&server)
            .sections()
            .await
            .expect_err("a 401 fails");
        assert!(matches!(err, PlexError::AuthFailed { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn sections_server_error_is_unreachable() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let err = client_for(&server)
            .sections()
            .await
            .expect_err("a 503 fails");
        assert!(matches!(err, PlexError::Unreachable { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn sections_decode_error_never_carries_the_echoed_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {"Directory": format!("X-Plex-Token={TEST_TOKEN}")},
            })))
            .mount(&server)
            .await;
        let err = client_for(&server)
            .sections()
            .await
            .expect_err("a listing that is not a list fails");
        let rendered = format!("{err} {err:?}");
        assert!(
            !rendered.contains(TEST_TOKEN),
            "error must not contain the Plex token: {rendered}"
        );
        assert!(
            matches!(err, PlexError::Unreachable { .. }),
            "a malformed listing maps to Unreachable: {err:?}"
        );
    }

    #[test]
    fn a_plain_cause_never_names_the_server_or_what_it_answered() {
        const SECRET: &str = "http://plex.home:32400 plex-token-xyz";
        let unreachable = |source| PlexError::Unreachable { source };
        let causes = [
            PlexError::AuthFailed {
                reason: SECRET.to_owned(),
            },
            PlexError::Redirected,
            PlexError::NotFound {
                path: SECRET.to_owned(),
            },
            PlexError::EgressRefused {
                source: test_util::egress_refused(SECRET),
            },
            PlexError::Rejected {
                reason: SECRET.to_owned(),
            },
            PlexError::Other {
                source: SECRET.into(),
            },
            unreachable(HttpError::Timeout),
            unreachable(HttpError::Connect(SECRET.to_owned())),
            unreachable(HttpError::Decode(SECRET.to_owned())),
            unreachable(HttpError::Upstream {
                status: StatusCode::BAD_GATEWAY,
                body: SECRET.to_owned(),
                retry_after: None,
                challenged: false,
            }),
        ]
        .map(|err| err.plain_cause());

        assert_eq!(
            [
                "it refused the token",
                "it redirected the request",
                "it answered not found",
                "the egress guard refuses its address",
                "it rejected the request",
                "the request could not be made",
                "it did not answer in time",
                "it could not be reached",
                "its answer could not be used",
                "it answered 502 Bad Gateway",
            ],
            causes.each_ref().map(String::as_str),
        );
    }

    #[tokio::test]
    async fn check_auth_error_never_carries_the_echoed_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(echo(400))
            .mount(&server)
            .await;
        let err = client_for(&server)
            .check_auth()
            .await
            .expect_err("a 400 fails");
        let rendered = format!("{err} {err:?}");
        assert!(
            !rendered.contains(TEST_TOKEN),
            "error must not contain the Plex token: {rendered}"
        );
        assert!(
            rendered.contains("X-Plex-Token=<redacted>"),
            "the echo is kept, struck: {rendered}"
        );
        assert!(
            matches!(err, PlexError::Rejected { .. }),
            "the upstream error maps to Rejected: {err:?}"
        );
    }
}
