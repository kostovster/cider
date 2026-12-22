//! The Jellyfin media server: the settings Test probe and the library refresh.
//!
//! The API key is sent only in the `Authorization` header and
//! never appears in a [`JellyfinError`].

use std::error::Error as StdError;
use std::time::Duration;

use async_trait::async_trait;
use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_core::MediaType;
use cider_http::client::{Builder, RedirectPolicy};
use cider_http::egress::{EgressGuard, EgressRefused};
use cider_http::error::{self, HttpError};
use cider_http::rate_limit::PerHostBucket;
use cider_http::retry::RetryPolicy;
use cider_http::throttled::Runner;
use futures_util::{StreamExt as _, TryFutureExt as _, stream};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::time;
use url::Url;

use crate::notifier::{LibraryNotifier, RefreshError, RefreshOutcome};

/// How long [`JellyfinClient::check`] may take in all before it fails as
/// [`JellyfinError::Unreachable`].
pub const JELLYFIN_PROBE_DEADLINE: Duration = Duration::from_secs(20);

const PROVIDER: &str = "Jellyfin";
const PRODUCT_NAME: &str = "Jellyfin Server";
// The one `Authorization` scheme Jellyfin 12.2.0 accepts a key under.
const AUTH_SCHEME: &str = "MediaBrowser";
const AUTH_PARAM_TOKEN: &str = "Token";
// Path of the public identity, which needs no key.
const SEGMENTS_IDENTITY: [&str; 3] = ["System", "Info", "Public"];
// Path of the library listing, which needs an admin key.
const SEGMENTS_LISTING: [&str; 2] = ["Library", "VirtualFolders"];
// First path segment of an item refresh (`/Items/{ItemId}/Refresh`).
const SEGMENT_ITEMS: &str = "Items";
const SEGMENT_REFRESH: &str = "Refresh";
// The query of a library refresh: rescan the library's folders for new and removed files, keep existing metadata and images.
const REFRESH_QUERY: [(&str, &str); 5] = [
    ("Recursive", "true"),
    ("ImageRefreshMode", "Default"),
    ("MetadataRefreshMode", "Default"),
    ("ReplaceAllImages", "false"),
    ("ReplaceAllMetadata", "false"),
];
const COLLECTION_MOVIES: &str = "movies";
const COLLECTION_TV: &str = "tvshows";
const COLLECTION_MUSIC: &str = "music";
// Length of a Jellyfin item id: a GUID in its 32-hex-digit form.
const ITEM_ID_LEN: usize = 32;

/// Configuration for one Jellyfin server: where it is and how to authenticate.
#[derive(Debug, Clone)]
pub struct JellyfinConfig {
    /// Base URL of the Jellyfin server, with its base path if it has one (e.g.
    /// `http://127.0.0.1:8096` or `http://host/jellyfin`). Every request goes
    /// under this path.
    pub url: BaseUrl,
    /// A dashboard API key. Redacted in `Debug`.
    pub api_key: SecretString,
    /// The egress guard every request is judged by ([`cider_http::egress`]).
    pub egress: EgressGuard,
}

impl JellyfinConfig {
    #[must_use]
    pub const fn new(url: BaseUrl, api_key: SecretString, egress: EgressGuard) -> Self {
        Self {
            url,
            api_key,
            egress,
        }
    }
}

/// Failure modes of the Jellyfin adapter. No variant's text carries the API
/// key.
#[derive(Debug, Error)]
pub enum JellyfinError {
    /// The API key was refused (`401`), or may not manage libraries (`403`).
    #[error("jellyfin authentication failed: {reason}")]
    AuthFailed {
        /// Human-readable cause.
        reason: String,
    },
    /// The server answered a `3xx`; the redirect was not followed.
    #[error("jellyfin redirected the request")]
    Redirected,
    /// Nothing answers at the requested path (`404`).
    #[error("jellyfin answered not found for `{path}`")]
    NotFound {
        /// The request path that was not found.
        path: String,
    },
    /// The server's public identity is not a Jellyfin server's.
    #[error("the server is not a jellyfin server")]
    NotJellyfin,
    /// The egress guard refused the address; nothing was sent.
    #[error("{source}")]
    EgressRefused {
        /// The guard's refusal.
        #[source]
        source: EgressRefused,
    },
    /// The server could not be reached: transport failure, timeout, `5xx`, or
    /// [`JELLYFIN_PROBE_DEADLINE`] passed.
    #[error("jellyfin server unreachable: {source}")]
    Unreachable {
        /// Underlying HTTP-layer error.
        #[source]
        source: HttpError,
    },
    /// Jellyfin refused the request with another `4xx`.
    #[error("jellyfin rejected request: {reason}")]
    Rejected {
        /// Human-readable cause.
        reason: String,
    },
    /// Jellyfin answered with a body cider cannot use.
    #[error("jellyfin answered an unreadable body: {reason}")]
    Decode {
        /// What could not be read. Never a quoted response value.
        reason: String,
    },
    /// The client could not be built, or the key cannot go in a request
    /// header.
    #[error("jellyfin client error: {source}")]
    Other {
        /// Underlying error.
        #[source]
        source: Box<dyn StdError + Send + Sync>,
    },
}

pub struct JellyfinClient {
    config: JellyfinConfig,
    http: Client,
    runner: Runner,
    probe_deadline: Duration,
}

impl JellyfinClient {
    /// Build a client from config. Every request attempt it sends, a retry
    /// included, takes a token from `limiter` under the server's host; failed
    /// attempts are retried under `retry_policy`.
    ///
    /// # Errors
    /// [`JellyfinError::Other`] if the HTTP client cannot be initialised.
    pub fn create(
        config: JellyfinConfig,
        limiter: PerHostBucket,
        retry_policy: RetryPolicy,
    ) -> Result<Self, JellyfinError> {
        // A followed redirect would replay the key's header to the redirect
        // target; Jellyfin redirects only a request that missed its base path.
        Builder::new()
            .with_redirect_policy(RedirectPolicy::None)
            .with_egress_guard(config.egress.clone())
            .build()
            .map(|http| Self {
                config,
                http,
                runner: Runner::new(limiter, retry_policy),
                probe_deadline: JELLYFIN_PROBE_DEADLINE,
            })
            .map_err(|build_error| JellyfinError::Other {
                source: Box::new(build_error),
            })
    }

    /// This client with `deadline` in place of [`JELLYFIN_PROBE_DEADLINE`].
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub const fn with_probe_deadline(mut self, deadline: Duration) -> Self {
        self.probe_deadline = deadline;
        self
    }

    /// Probe the server, sending no refresh: `Ok` when the URL reaches a
    /// Jellyfin server whose library list the key may read. The key is never
    /// sent to a server that is not Jellyfin, and `GET /System/Info` is never
    /// requested.
    ///
    /// # Errors
    /// - [`JellyfinError::Other`] when the key is not a valid header value;
    ///   nothing is sent.
    /// - [`JellyfinError::EgressRefused`] when the egress guard refuses the
    ///   address.
    /// - [`JellyfinError::NotJellyfin`] when the public identity does not
    ///   decode or names another product.
    /// - [`JellyfinError::AuthFailed`] on `401` or `403`.
    /// - [`JellyfinError::Redirected`] on a `3xx`.
    /// - [`JellyfinError::NotFound`] on `404`.
    /// - [`JellyfinError::Rejected`] on another `4xx`.
    /// - [`JellyfinError::Decode`] when the library list does not decode, or
    ///   a body exceeds the response cap.
    /// - [`JellyfinError::Unreachable`] on a transport failure or `5xx`, or
    ///   when [`JELLYFIN_PROBE_DEADLINE`] passes.
    pub async fn check(&self) -> Result<(), JellyfinError> {
        let authorization = self.authorization()?;
        time::timeout(
            self.probe_deadline,
            self.identity()
                .and_then(|()| self.libraries(&authorization))
                .map_ok(drop),
        )
        .await
        .map_err(|_elapsed| JellyfinError::Unreachable {
            source: HttpError::Timeout,
        })
        .and_then(|probed| probed)
    }

    // `Ok` when the server's public identity is a Jellyfin server's. Sends no key.
    async fn identity(&self) -> Result<(), JellyfinError> {
        let url = self.config.url.endpoint(&SEGMENTS_IDENTITY);
        self.get_body(&url, None).await.and_then(|body| {
            serde_json::from_slice::<PublicIdentity>(&body)
                .ok()
                .and_then(|identity| identity.product_name)
                .filter(|product| product == PRODUCT_NAME)
                .map(drop)
                .ok_or(JellyfinError::NotJellyfin)
        })
    }

    async fn libraries(
        &self,
        authorization: &HeaderValue,
    ) -> Result<Vec<VirtualFolder>, JellyfinError> {
        let url = self.config.url.endpoint(&SEGMENTS_LISTING);
        self.get_body(&url, Some(authorization))
            .await
            .and_then(|body| decode(&body))
    }

    async fn refresh_library(
        &self,
        item_id: &ItemId,
        authorization: &HeaderValue,
    ) -> Result<(), JellyfinError> {
        let mut url = self
            .config
            .url
            .endpoint(&[SEGMENT_ITEMS, item_id.as_str(), SEGMENT_REFRESH]);
        url.query_pairs_mut().extend_pairs(REFRESH_QUERY);
        self.run(|| async {
            error::send_ok(with_key(self.http.post(url.clone()), Some(authorization)))
                .await
                .map(drop)
        })
        .await
        .map_err(|err| map_http_error(err, url.path()))
    }

    async fn get_body(
        &self,
        url: &Url,
        authorization: Option<&HeaderValue>,
    ) -> Result<Vec<u8>, JellyfinError> {
        self.run(|| async {
            let resp = error::send_ok(with_key(self.http.get(url.clone()), authorization)).await?;
            error::read_body_capped(resp).await
        })
        .await
        .map_err(|err| map_http_error(err, url.path()))
    }

    async fn run<F, Fut, T>(&self, op: F) -> Result<T, HttpError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, HttpError>>,
    {
        // The client dials an IP literal without resolving it, so the guard's
        // resolver never sees it; judging it here on every request is what lets
        // a live opt-out reach a running client.
        self.runner
            .run_guarded(&self.config.egress, &self.config.url, op)
            .await
    }

    fn authorization(&self) -> Result<HeaderValue, JellyfinError> {
        HeaderValue::from_str(&format!(
            "{AUTH_SCHEME} {AUTH_PARAM_TOKEN}=\"{}\"",
            self.config.api_key.expose()
        ))
        .map(|mut value| {
            value.set_sensitive(true);
            value
        })
        .map_err(|_invalid_value| JellyfinError::Other {
            source: "the jellyfin api key is not a valid header value".into(),
        })
    }
}

#[async_trait]
impl LibraryNotifier for JellyfinClient {
    fn provider(&self) -> &'static str {
        PROVIDER
    }

    /// Posts a recursive refresh to every library whose `CollectionType` maps
    /// to `media`, one after another, each attempted even when an earlier one
    /// failed. A server with no such library is sent no refresh and gives
    /// [`RefreshOutcome::Unmapped`].
    ///
    /// # Errors
    /// [`RefreshError::Jellyfin`] carrying the error of the library listing
    /// (as [`JellyfinClient::check`] maps it), or the first failed library
    /// refresh after every library was attempted, or
    /// [`JellyfinError::Decode`] when a library of the type has an `ItemId`
    /// that is not 32 hex digits, in which case no refresh is posted.
    async fn refresh(&self, media: MediaType) -> Result<RefreshOutcome, RefreshError> {
        let authorization = self.authorization()?;
        let item_ids = item_ids(self.libraries(&authorization).await?, media)?;
        stream::iter(&item_ids)
            .then(|item_id| self.refresh_library(item_id, &authorization))
            .fold(None, |first_error, refreshed| async move {
                first_error.or_else(|| refreshed.err())
            })
            .await
            .map_or_else(
                || {
                    Ok(if item_ids.is_empty() {
                        RefreshOutcome::Unmapped
                    } else {
                        RefreshOutcome::Refreshed
                    })
                },
                |first_error| Err(first_error.into()),
            )
    }
}

// A Jellyfin item id: 32 hex digits.
#[derive(Debug)]
struct ItemId(String);

impl ItemId {
    fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for ItemId {
    type Error = JellyfinError;

    fn try_from(item_id: &str) -> Result<Self, Self::Error> {
        (item_id.len() == ITEM_ID_LEN && item_id.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| Self(item_id.to_owned()))
            .ok_or_else(|| JellyfinError::Decode {
                reason: format!("a library ItemId is not {ITEM_ID_LEN} hex digits"),
            })
    }
}

#[derive(Debug, Deserialize)]
struct PublicIdentity {
    #[serde(default, rename = "ProductName", alias = "productName")]
    product_name: Option<String>,
}

// Every field is optional: one partial or odd library must not fail the
// listing for the others.
#[derive(Debug, Deserialize)]
struct VirtualFolder {
    #[serde(default, rename = "CollectionType")]
    collection_type: Option<String>,
    #[serde(default, rename = "ItemId")]
    item_id: Option<String>,
}

impl VirtualFolder {
    // The cider media type this library holds, or `None` for mixed content and every other collection type.
    fn media_type(&self) -> Option<MediaType> {
        self.collection_type.as_deref().and_then(|collection| {
            [
                (COLLECTION_MOVIES, MediaType::Movies),
                (COLLECTION_TV, MediaType::Tv),
                (COLLECTION_MUSIC, MediaType::Music),
            ]
            .into_iter()
            .find_map(|(name, media)| collection.eq_ignore_ascii_case(name).then_some(media))
        })
    }
}

// A library with no id is skipped; one whose id is not an [`ItemId`] fails them all.
fn item_ids(libraries: Vec<VirtualFolder>, media: MediaType) -> Result<Vec<ItemId>, JellyfinError> {
    libraries
        .into_iter()
        .filter(|library| library.media_type() == Some(media))
        .filter_map(|library| library.item_id.filter(|item_id| !item_id.is_empty()))
        .map(|item_id| ItemId::try_from(item_id.as_str()))
        .collect()
}

fn with_key(request: RequestBuilder, authorization: Option<&HeaderValue>) -> RequestBuilder {
    match authorization {
        Some(value) => request.header(AUTHORIZATION, value.clone()),
        None => request,
    }
}

fn decode<T>(body: &[u8]) -> Result<T, JellyfinError>
where
    T: DeserializeOwned,
{
    // serde's own message quotes response values, so only the position is kept.
    serde_json::from_slice(body).map_err(|decode_error| JellyfinError::Decode {
        reason: format!(
            "unexpected JSON at line {} column {}",
            decode_error.line(),
            decode_error.column()
        ),
    })
}

fn map_http_error(err: HttpError, path: &str) -> JellyfinError {
    match err {
        HttpError::EgressRefused(source) => JellyfinError::EgressRefused { source },
        HttpError::Decode(reason) => JellyfinError::Decode { reason },
        HttpError::BodyTooLarge { .. } => JellyfinError::Decode {
            reason: err.to_string(),
        },
        HttpError::Upstream { status, .. } if status.is_redirection() => JellyfinError::Redirected,
        HttpError::Upstream {
            status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN,
            ..
        } => JellyfinError::AuthFailed {
            reason: err.to_string(),
        },
        HttpError::Upstream {
            status: StatusCode::NOT_FOUND,
            ..
        } => JellyfinError::NotFound {
            path: path.to_owned(),
        },
        HttpError::Upstream { status, .. } if status.is_client_error() => JellyfinError::Rejected {
            reason: err.to_string(),
        },
        HttpError::Upstream { .. } | HttpError::Timeout | HttpError::Connect(_) => {
            JellyfinError::Unreachable { source: err }
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::net::IpAddr;
    use std::time::{Duration, Instant};

    use cider_common::base_url::BaseUrl;
    use cider_common::config::SecretString;
    use cider_common::settings_validation::{EgressPolicy, JELLYFIN_URL_LABEL};
    use cider_core::MediaType;
    use cider_http::egress::EgressGuard;
    use cider_http::error::{HttpError, MAX_RESPONSE_BODY_BYTES};
    use cider_http::retry::RetryPolicy;
    use cider_http::test_util;
    use serde_json::{Value, json};
    use wiremock::http::Method;
    use wiremock::matchers::{header, method, path, path_regex, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::{
        JellyfinClient, JellyfinConfig, JellyfinError, LibraryNotifier as _, RefreshError,
        RefreshOutcome,
    };

    const ATTEMPTS: u32 = 3;

    // The five bodies below are 12.2.0's answers, trimmed: fixture 08, the
    // identity a starting server sent the live-proof setup (LocalAddress
    // dropped), fixture 27 (library options cut down), fixture 30 and fixture 31
    // of the recon.
    const SYSTEM_INFO_PUBLIC: &str =
        include_str!("../tests/fixtures/jellyfin/system-info-public.json");
    // The public identity of a Jellyfin server that is still starting, in camelCase.
    const SYSTEM_INFO_PUBLIC_STARTING: &str =
        include_str!("../tests/fixtures/jellyfin/system-info-public-starting.json");
    // A listing of one movies, one tvshows and one music library.
    const VIRTUAL_FOLDERS: &str = include_str!("../tests/fixtures/jellyfin/virtual-folders.json");
    const ITEMS_REFRESH_NOT_FOUND: &str =
        include_str!("../tests/fixtures/jellyfin/items-refresh-not-found.json");
    const ITEMS_REFRESH_BAD_ID: &str =
        include_str!("../tests/fixtures/jellyfin/items-refresh-bad-id.json");

    const API_KEY: &str = "00ff00ff00ff00ff00ff00ff00ff00ff";
    const AUTHORIZATION: &str = r#"MediaBrowser Token="00ff00ff00ff00ff00ff00ff00ff00ff""#;
    // The `ItemId`s of [`VIRTUAL_FOLDERS`].
    const MOVIES_ID: &str = "f137a2dd21bbc1b99aa5c0f6bf02a805";
    const SHOWS_ID: &str = "a656b907eb3a73532e40e44b968d0225";
    const MUSIC_ID: &str = "7e64e319657a9516ec78490da03edccb";
    const SECOND_MOVIES_ID: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
    const IDENTITY: &str = "/System/Info/Public";
    const LISTING: &str = "/Library/VirtualFolders";
    const SYSTEM_INFO: &str = "/System/Info";
    const REFRESH_PATH: &str = r"^/Items/[^/]+/Refresh$";
    const REFRESH_QUERY: [(&str, &str); 5] = [
        ("Recursive", "true"),
        ("ImageRefreshMode", "Default"),
        ("MetadataRefreshMode", "Default"),
        ("ReplaceAllImages", "false"),
        ("ReplaceAllMetadata", "false"),
    ];

    #[tokio::test]
    async fn check_passes_on_jellyfin_with_a_valid_key() {
        let server = exclusive_server().await;
        Mock::given(method("GET"))
            .and(path(IDENTITY))
            .respond_with(json_body(200, SYSTEM_INFO_PUBLIC))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(LISTING))
            .and(header("Authorization", AUTHORIZATION))
            .respond_with(json_body(200, VIRTUAL_FOLDERS))
            .expect(1)
            .mount(&server)
            .await;

        client_for(&server).check().await.expect("the probe passes");
    }

    #[tokio::test]
    async fn check_passes_on_a_starting_jellyfin_that_spells_the_identity_in_camel_case() {
        let server = exclusive_server().await;
        mount_identity(&server, json_body(200, SYSTEM_INFO_PUBLIC_STARTING)).await;
        mount_listing(&server, json_body(200, VIRTUAL_FOLDERS)).await;

        client_for(&server)
            .check()
            .await
            .expect("a starting server's identity is Jellyfin's");
    }

    #[tokio::test]
    async fn check_sends_no_key_to_the_public_identity_endpoint() {
        let server = jellyfin_with(VIRTUAL_FOLDERS).await;

        client_for(&server).check().await.expect("the probe passes");

        let identity: Vec<Request> = received(&server)
            .await
            .into_iter()
            .filter(|request| request.url.path() == IDENTITY)
            .collect();
        assert_eq!(1, identity.len(), "one identity request: {identity:?}");
        assert!(
            !identity[0].headers.contains_key("authorization"),
            "the public identity request carries no key: {:?}",
            identity[0].headers,
        );
    }

    #[tokio::test]
    async fn check_never_calls_system_info() {
        let server = jellyfin_with(VIRTUAL_FOLDERS).await;
        Mock::given(method("GET"))
            .and(path(SYSTEM_INFO))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        client_for(&server).check().await.expect("the probe passes");

        assert_eq!(
            vec![IDENTITY, LISTING],
            received_paths(&server).await,
            "/System/Info is never asked",
        );
    }

    #[tokio::test]
    async fn check_rejects_a_server_that_is_not_jellyfin() {
        let server = exclusive_server().await;
        let mut info: Value =
            serde_json::from_str(SYSTEM_INFO_PUBLIC).expect("fixture 08 decodes as JSON");
        info["ProductName"] = json!("Emby Server");
        mount_identity(&server, json_body(200, &info.to_string())).await;
        mount_listing(&server, json_body(200, VIRTUAL_FOLDERS)).await;

        let err = client_for(&server)
            .check()
            .await
            .expect_err("another product fails");

        assert!(matches!(err, JellyfinError::NotJellyfin), "got {err:?}");
        assert_eq!(
            vec![IDENTITY],
            received_paths(&server).await,
            "no key is sent to a non-Jellyfin server",
        );
    }

    #[tokio::test]
    async fn check_rejects_an_identity_body_that_is_not_jellyfins() {
        let server = exclusive_server().await;
        mount_identity(&server, json_body(200, "\"Jellyfin Server\"")).await;

        let err = client_for(&server)
            .check()
            .await
            .expect_err("a body that is not the identity fails");

        assert!(matches!(err, JellyfinError::NotJellyfin), "got {err:?}");
    }

    #[tokio::test]
    async fn check_maps_a_bad_key_401_with_an_empty_body_to_auth_failed() {
        let server = exclusive_server().await;
        mount_identity(&server, json_body(200, SYSTEM_INFO_PUBLIC)).await;
        // Fixture 15: `401`, `Content-Length: 0`, no `WWW-Authenticate`.
        mount_listing(&server, ResponseTemplate::new(401)).await;

        let err = client_for(&server)
            .check()
            .await
            .expect_err("a bad key fails");

        assert!(
            matches!(err, JellyfinError::AuthFailed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn check_maps_a_non_admin_403_to_auth_failed() {
        let server = exclusive_server().await;
        mount_identity(&server, json_body(200, SYSTEM_INFO_PUBLIC)).await;
        // Fixture 51: a non-admin user's token lists no libraries.
        mount_listing(&server, ResponseTemplate::new(403)).await;

        let err = client_for(&server)
            .check()
            .await
            .expect_err("a non-admin token fails");

        assert!(
            matches!(err, JellyfinError::AuthFailed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn check_maps_a_redirect_to_redirected_and_does_not_follow_it() {
        // Fixture 41's exact `Location`, and a cross-host one a hostile proxy
        // could answer with.
        for location in ["../../jellyfin/web/", "http://attacker.invalid/steal"] {
            let server = exclusive_server().await;
            Mock::given(method("GET"))
                .and(path(IDENTITY))
                .respond_with(ResponseTemplate::new(302).insert_header("Location", location))
                .expect(1)
                .mount(&server)
                .await;

            let err = client_for(&server)
                .check()
                .await
                .expect_err("a redirect fails");

            assert!(
                matches!(err, JellyfinError::Redirected),
                "{location}: got {err:?}"
            );
            assert_eq!(
                1,
                received(&server).await.len(),
                "{location}: the redirect is neither followed nor retried",
            );
        }
    }

    #[tokio::test]
    async fn check_maps_a_404_to_not_found() {
        let server = exclusive_server().await;
        // Fixture 38: a wrong base path answers an empty `404`.
        mount_identity(&server, ResponseTemplate::new(404)).await;

        let err = client_for(&server).check().await.expect_err("a 404 fails");

        assert!(matches!(err, JellyfinError::NotFound { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn check_maps_an_unreadable_listing_to_decode() {
        const MARKER: &str = "leaked-listing-value";
        let server = exclusive_server().await;
        mount_identity(&server, json_body(200, SYSTEM_INFO_PUBLIC)).await;
        // A JSON string where a list belongs: serde's own message quotes it.
        mount_listing(&server, json_body(200, &format!("\"{MARKER}\""))).await;

        let err = client_for(&server)
            .check()
            .await
            .expect_err("an unreadable listing fails");

        let rendered = format!("{err} {err:?}");
        assert!(
            matches!(&err, JellyfinError::Decode { reason }
                if reason.contains("line 1") && reason.contains("column")),
            "got {err:?}",
        );
        assert!(
            !rendered.contains(MARKER),
            "the error keeps the position only: {rendered}"
        );
    }

    #[tokio::test]
    async fn check_maps_an_over_cap_listing_to_decode() {
        let server = exclusive_server().await;
        mount_identity(&server, json_body(200, SYSTEM_INFO_PUBLIC)).await;
        mount_listing(
            &server,
            ResponseTemplate::new(200).set_body_bytes(vec![b' '; MAX_RESPONSE_BODY_BYTES + 1]),
        )
        .await;

        let err = client_for(&server)
            .check()
            .await
            .expect_err("a listing over the response cap fails");

        assert!(
            matches!(&err, JellyfinError::Decode { reason } if reason.contains("exceeds")),
            "got {err:?}",
        );
    }

    #[tokio::test]
    async fn check_passes_with_an_odd_library_in_the_listing() {
        let listing = json!([
            {"Name": "Mixed", "ItemId": "9d0e1f2a3b4c5d6e7f8091a2b3c4d5e6"},
            {"Name": "Nulls", "CollectionType": null, "ItemId": null, "Locations": null},
            {"Name": "Collections", "CollectionType": "boxsets", "ItemId": "not-hex"},
            {"CollectionType": "movies"},
            {},
            {"Name": "Movies", "CollectionType": "movies", "ItemId": MOVIES_ID},
        ]);
        let server = jellyfin_with(&listing.to_string()).await;

        client_for(&server)
            .check()
            .await
            .expect("an odd library does not fail the probe");
    }

    // Real clock by necessity: the deadline is a wall-time bound, and a paused
    // clock would skip ahead through the stall, which lives in the wiremock
    // response.
    #[tokio::test]
    async fn check_gives_up_at_the_probe_deadline() {
        const STALL: Duration = Duration::from_secs(2);
        const DEADLINE: Duration = Duration::from_millis(50);
        let server = exclusive_server().await;
        mount_identity(&server, json_body(200, SYSTEM_INFO_PUBLIC).set_delay(STALL)).await;
        let client = client_for(&server).with_probe_deadline(DEADLINE);

        let started = Instant::now();
        let err = client.check().await.expect_err("a stalled server fails");
        let elapsed = started.elapsed();

        assert!(
            matches!(
                err,
                JellyfinError::Unreachable {
                    source: HttpError::Timeout
                }
            ),
            "got {err:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "the deadline bounded the probe ({elapsed:?}); the server stalls for {STALL:?}",
        );
    }

    #[tokio::test]
    async fn a_key_that_is_not_a_header_value_is_other_before_any_request() {
        let server = jellyfin_with(VIRTUAL_FOLDERS).await;
        let client = client_with_key(&server.uri(), "line\nbreak");

        let probe = client.check().await.expect_err("the key cannot be sent");
        let refresh = refresh_err(&client, MediaType::Movies, "the key cannot be sent").await;

        assert!(
            matches!(probe, JellyfinError::Other { .. }),
            "the probe: {probe:?}"
        );
        assert!(
            matches!(refresh, JellyfinError::Other { .. }),
            "the refresh: {refresh:?}"
        );
        assert!(
            received(&server).await.is_empty(),
            "nothing reached the server"
        );
    }

    #[tokio::test]
    async fn a_dial_time_egress_refusal_is_egress_refused() {
        let server = jellyfin_with(VIRTUAL_FOLDERS).await;
        let url = format!("http://jellyfin.example:{}", server.address().port());
        let client = client_at(
            &url,
            private_refusing_guard_resolving_to_loopback(),
            test_util::fast_retry(ATTEMPTS),
        );

        let probe = client.check().await.expect_err("the dial is refused");
        let refresh = refresh_err(&client, MediaType::Movies, "the dial is refused").await;

        assert!(is_loopback_refusal(&probe), "the probe: {probe:?}");
        assert!(is_loopback_refusal(&refresh), "the refresh: {refresh:?}");
        assert!(
            received(&server).await.is_empty(),
            "nothing reached the server"
        );
    }

    #[tokio::test]
    async fn an_ip_literal_egress_refusal_is_egress_refused() {
        let server = jellyfin_with(VIRTUAL_FOLDERS).await;
        let client = client_at(
            &server.uri(),
            EgressGuard::for_policy(EgressPolicy::new(false), JELLYFIN_URL_LABEL),
            test_util::fast_retry(ATTEMPTS),
        );

        let probe = client.check().await.expect_err("the literal is refused");
        let refresh = refresh_err(&client, MediaType::Movies, "the literal is refused").await;

        assert!(is_loopback_refusal(&probe), "the probe: {probe:?}");
        assert!(is_loopback_refusal(&refresh), "the refresh: {refresh:?}");
        assert!(
            received(&server).await.is_empty(),
            "nothing reached the server"
        );
    }

    // The egress policy is a live handle, so turning private egress off reaches
    // a client built while it was on: the next request is refused without a
    // rebuild, and never reaches the server.
    #[tokio::test]
    async fn a_live_egress_opt_out_reaches_a_running_client() {
        let server = jellyfin_with(VIRTUAL_FOLDERS).await;
        let policy = EgressPolicy::new(true);
        let client = client_at(
            &server.uri(),
            EgressGuard::for_policy(policy.clone(), JELLYFIN_URL_LABEL),
            test_util::fast_retry(ATTEMPTS),
        );
        assert_eq!(
            RefreshOutcome::Refreshed,
            client
                .refresh(MediaType::Movies)
                .await
                .expect("the opt-in permits the loopback server"),
            "the refresh is sent while private egress is allowed",
        );
        let before = received(&server).await.len();

        policy.set_allow_private(false);

        let err = refresh_err(&client, MediaType::Movies, "the opt-out reaches the client").await;
        assert!(is_loopback_refusal(&err), "got {err:?}");
        assert_eq!(
            before,
            received(&server).await.len(),
            "nothing reached the server after the opt-out",
        );
    }

    #[tokio::test]
    async fn a_refused_connect_is_unreachable() {
        // 127.0.0.1:1 is reliably refused (no listener).
        let client = client_at(
            "http://127.0.0.1:1",
            test_util::open_egress(),
            test_util::fast_retry(1),
        );

        let probe = client.check().await.expect_err("nothing listens");
        let refresh = refresh_err(&client, MediaType::Movies, "nothing listens").await;

        assert!(
            matches!(probe, JellyfinError::Unreachable { .. }),
            "the probe: {probe:?}"
        );
        assert!(
            matches!(refresh, JellyfinError::Unreachable { .. }),
            "the refresh: {refresh:?}"
        );
    }

    #[tokio::test]
    async fn refresh_posts_once_to_the_movies_library() {
        let server = jellyfin_with(VIRTUAL_FOLDERS).await;

        let outcome = client_for(&server)
            .refresh(MediaType::Movies)
            .await
            .expect("the refresh is sent");

        assert_eq!(
            RefreshOutcome::Refreshed,
            outcome,
            "the movies library is refreshed"
        );
        assert_eq!(
            vec![refresh_path(MOVIES_ID)],
            refresh_posts(&server).await,
            "one POST to the movies library, none to {SHOWS_ID} or {MUSIC_ID}",
        );
        let post = received(&server)
            .await
            .into_iter()
            .find(|request| request.method == Method::POST)
            .expect("one refresh POST was received");
        let query: Vec<(String, String)> = post
            .url
            .query_pairs()
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        let expected: Vec<(String, String)> = REFRESH_QUERY
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        assert_eq!(expected, query, "the refresh parameters, and nothing else");
    }

    #[tokio::test]
    async fn refresh_posts_to_every_library_of_the_type() {
        let listing = json!([
            {"Name": "Movies", "CollectionType": "movies", "ItemId": MOVIES_ID},
            {"Name": "Shows", "CollectionType": "tvshows", "ItemId": SHOWS_ID},
            {"Name": "Kids movies", "CollectionType": "movies", "ItemId": SECOND_MOVIES_ID},
        ]);
        let server = jellyfin_with(&listing.to_string()).await;

        let outcome = client_for(&server)
            .refresh(MediaType::Movies)
            .await
            .expect("the refresh is sent");

        assert_eq!(
            RefreshOutcome::Refreshed,
            outcome,
            "both movies libraries are refreshed"
        );
        assert_eq!(
            vec![refresh_path(MOVIES_ID), refresh_path(SECOND_MOVIES_ID)],
            refresh_posts(&server).await,
            "one POST to each movies library, in listing order",
        );
    }

    #[tokio::test]
    async fn a_failed_library_refresh_does_not_stop_the_next_one() {
        let listing = json!([
            {"Name": "Movies", "CollectionType": "movies", "ItemId": MOVIES_ID},
            {"Name": "Kids movies", "CollectionType": "movies", "ItemId": SECOND_MOVIES_ID},
        ]);
        let server = exclusive_server().await;
        mount_listing(&server, json_body(200, &listing.to_string())).await;
        Mock::given(method("POST"))
            .and(path(refresh_path(MOVIES_ID)))
            .respond_with(json_body(404, ITEMS_REFRESH_NOT_FOUND))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(refresh_path(SECOND_MOVIES_ID)))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        let err = refresh_err(
            &client_for(&server),
            MediaType::Movies,
            "the first library fails",
        )
        .await;

        assert!(
            matches!(&err, JellyfinError::NotFound { path } if path == &refresh_path(MOVIES_ID)),
            "the first library's error is returned: {err:?}",
        );
        assert_eq!(
            vec![refresh_path(MOVIES_ID), refresh_path(SECOND_MOVIES_ID)],
            refresh_posts(&server).await,
            "the second library still received its POST",
        );
    }

    #[tokio::test]
    async fn refresh_of_an_unmapped_media_type_posts_nothing() {
        let listing = json!([
            {"Name": "Shows", "CollectionType": "tvshows", "ItemId": SHOWS_ID},
        ]);
        let server = jellyfin_with(&listing.to_string()).await;

        let outcome = client_for(&server)
            .refresh(MediaType::Music)
            .await
            .expect("no music library is not an error");

        assert_eq!(
            RefreshOutcome::Unmapped,
            outcome,
            "a server without music is unmapped"
        );
        assert!(refresh_posts(&server).await.is_empty(), "nothing is posted");
        assert_eq!(
            vec![LISTING],
            received_paths(&server).await,
            "only the listing is read"
        );
    }

    #[tokio::test]
    async fn mixed_and_other_collection_types_are_never_refreshed() {
        let listing = json!([
            {"Name": "Mixed", "ItemId": MOVIES_ID},
            {"Name": "Collections", "CollectionType": "boxsets", "ItemId": SHOWS_ID},
            {"Name": "Home videos", "CollectionType": "homevideos", "ItemId": MUSIC_ID},
        ]);
        let server = jellyfin_with(&listing.to_string()).await;
        let client = client_for(&server);

        for media in MediaType::ALL {
            let outcome = client
                .refresh(media)
                .await
                .expect("an unmapped type is not an error");
            assert_eq!(
                RefreshOutcome::Unmapped,
                outcome,
                "{media:?} maps to no library"
            );
        }
        assert!(refresh_posts(&server).await.is_empty(), "nothing is posted");
    }

    #[tokio::test]
    async fn a_mixed_library_does_not_stop_the_movies_refresh() {
        let listing = json!([
            {"Name": "Mixed", "ItemId": SHOWS_ID},
            {"Name": "Nulls", "CollectionType": null, "ItemId": MUSIC_ID},
            {"Name": "Movies", "CollectionType": "movies", "ItemId": MOVIES_ID},
        ]);
        let server = jellyfin_with(&listing.to_string()).await;

        let outcome = client_for(&server)
            .refresh(MediaType::Movies)
            .await
            .expect("the refresh is sent");

        assert_eq!(
            RefreshOutcome::Refreshed,
            outcome,
            "the movies library is refreshed"
        );
        assert_eq!(
            vec![refresh_path(MOVIES_ID)],
            refresh_posts(&server).await,
            "only the movies library is posted",
        );
    }

    #[tokio::test]
    async fn an_unknown_collection_type_is_ignored() {
        let listing = json!([
            {"Name": "Live TV", "CollectionType": "livetv", "ItemId": SHOWS_ID},
            {"Name": "Playlists", "CollectionType": "playlists", "ItemId": MUSIC_ID},
            {"Name": "Films", "CollectionType": "Movies", "ItemId": MOVIES_ID},
        ]);
        let server = jellyfin_with(&listing.to_string()).await;
        let client = client_for(&server);

        let movies = client
            .refresh(MediaType::Movies)
            .await
            .expect("the movies refresh is sent");
        let tv = client
            .refresh(MediaType::Tv)
            .await
            .expect("no TV library is not an error");
        let music = client
            .refresh(MediaType::Music)
            .await
            .expect("no music library is not an error");

        assert_eq!(
            RefreshOutcome::Refreshed,
            movies,
            "`Movies` maps whatever its case"
        );
        assert_eq!(RefreshOutcome::Unmapped, tv, "livetv is not a TV library");
        assert_eq!(RefreshOutcome::Unmapped, music, "playlists are not music");
        assert_eq!(
            vec![refresh_path(MOVIES_ID)],
            refresh_posts(&server).await,
            "only the `Movies` library is posted",
        );
    }

    #[tokio::test]
    async fn a_row_without_an_item_id_is_skipped_when_it_is_not_the_requested_type() {
        let listing = json!([
            {"Name": "Shows", "CollectionType": "tvshows"},
            {"Name": "Movies", "CollectionType": "movies", "ItemId": MOVIES_ID},
        ]);
        let server = jellyfin_with(&listing.to_string()).await;

        let outcome = client_for(&server)
            .refresh(MediaType::Movies)
            .await
            .expect("the refresh is sent");

        assert_eq!(
            RefreshOutcome::Refreshed,
            outcome,
            "the movies library is refreshed"
        );
        assert_eq!(
            vec![refresh_path(MOVIES_ID)],
            refresh_posts(&server).await,
            "only the movies library is posted",
        );
    }

    #[tokio::test]
    async fn a_listing_with_extra_fields_decodes() {
        let mut listing: Value =
            serde_json::from_str(VIRTUAL_FOLDERS).expect("fixture 27 decodes as JSON");
        let rows = listing.as_array_mut().expect("fixture 27 is a list");
        for row in rows.iter_mut() {
            row["FutureRowField"] = json!({"Nested": [1, 2, 3]});
            row["LibraryOptions"]["FutureOption"] = json!("on");
        }
        let server = jellyfin_with(&listing.to_string()).await;

        let outcome = client_for(&server)
            .refresh(MediaType::Music)
            .await
            .expect("unknown keys are ignored");

        assert_eq!(
            RefreshOutcome::Refreshed,
            outcome,
            "the music library is refreshed"
        );
        assert_eq!(
            vec![refresh_path(MUSIC_ID)],
            refresh_posts(&server).await,
            "only the music library is posted",
        );
    }

    #[tokio::test]
    async fn refresh_refuses_an_item_id_that_is_not_32_hex() {
        let listing = json!([
            {"Name": "Movies", "CollectionType": "movies", "ItemId": MOVIES_ID},
            {"Name": "Odd", "CollectionType": "movies", "ItemId": "../../System/Restart"},
        ]);
        let server = jellyfin_with(&listing.to_string()).await;

        let err = refresh_err(
            &client_for(&server),
            MediaType::Movies,
            "a path segment that is no item id fails",
        )
        .await;

        assert!(matches!(err, JellyfinError::Decode { .. }), "got {err:?}");
        assert_eq!(
            vec![LISTING],
            received_paths(&server).await,
            "only the listing GET was sent"
        );
    }

    #[tokio::test]
    async fn refresh_maps_a_404_to_not_found() {
        let server = exclusive_server().await;
        mount_listing(&server, json_body(200, VIRTUAL_FOLDERS)).await;
        mount_refresh(&server, json_body(404, ITEMS_REFRESH_NOT_FOUND)).await;

        let err = refresh_err(&client_for(&server), MediaType::Movies, "a 404 fails").await;

        assert!(
            matches!(&err, JellyfinError::NotFound { path } if path == &refresh_path(MOVIES_ID)),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn refresh_maps_a_401_to_auth_failed() {
        let server = exclusive_server().await;
        mount_listing(&server, ResponseTemplate::new(401)).await;

        let err = refresh_err(&client_for(&server), MediaType::Movies, "a 401 fails").await;

        assert!(
            matches!(err, JellyfinError::AuthFailed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn refresh_maps_a_503_to_unreachable_after_its_retries() {
        let server = exclusive_server().await;
        mount_listing(&server, json_body(200, VIRTUAL_FOLDERS)).await;
        mount_refresh(&server, ResponseTemplate::new(503)).await;

        let err = refresh_err(&client_for(&server), MediaType::Movies, "a 503 fails").await;

        assert!(
            matches!(err, JellyfinError::Unreachable { .. }),
            "got {err:?}"
        );
        assert_eq!(
            usize::try_from(ATTEMPTS).expect("the attempt count fits usize"),
            refresh_posts(&server).await.len(),
            "a 503 is retried up to the policy's attempts",
        );
    }

    #[tokio::test]
    async fn refresh_maps_a_400_to_rejected() {
        let server = exclusive_server().await;
        mount_listing(&server, json_body(200, VIRTUAL_FOLDERS)).await;
        mount_refresh(&server, json_body(400, ITEMS_REFRESH_BAD_ID)).await;

        let err = refresh_err(&client_for(&server), MediaType::Movies, "a 400 fails").await;

        assert!(matches!(err, JellyfinError::Rejected { .. }), "got {err:?}");
        assert_eq!(
            1,
            refresh_posts(&server).await.len(),
            "a 400 is not retried"
        );
    }

    #[tokio::test]
    async fn a_base_path_is_preserved() {
        for base in ["/jellyfin", "/jellyfin/"] {
            let server = exclusive_server().await;
            Mock::given(method("GET"))
                .and(path(format!("/jellyfin{IDENTITY}")))
                .respond_with(json_body(200, SYSTEM_INFO_PUBLIC))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path(format!("/jellyfin{LISTING}")))
                .and(header("Authorization", AUTHORIZATION))
                .respond_with(json_body(200, VIRTUAL_FOLDERS))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path(format!("/jellyfin{}", refresh_path(MOVIES_ID))))
                .respond_with(ResponseTemplate::new(204))
                .mount(&server)
                .await;
            let client = client_at(
                &format!("{}{base}", server.uri()),
                test_util::open_egress(),
                test_util::fast_retry(ATTEMPTS),
            );

            client
                .check()
                .await
                .expect("the probe passes under the base");
            let outcome = client
                .refresh(MediaType::Movies)
                .await
                .expect("the refresh is sent under the base");

            assert_eq!(
                RefreshOutcome::Refreshed,
                outcome,
                "{base}: the movies library is refreshed"
            );
            assert_eq!(
                vec![
                    format!("/jellyfin{IDENTITY}"),
                    format!("/jellyfin{LISTING}"),
                    format!("/jellyfin{LISTING}"),
                    format!("/jellyfin{}", refresh_path(MOVIES_ID)),
                ],
                received_paths(&server).await,
                "{base}: every request keeps the base path",
            );
        }
    }

    #[tokio::test]
    async fn the_api_key_never_appears_in_an_error() {
        for status in [401, 403, 404, 500] {
            let probed = exclusive_server().await;
            mount_identity(&probed, json_body(200, SYSTEM_INFO_PUBLIC)).await;
            Mock::given(method("GET"))
                .and(path(LISTING))
                .respond_with(echo(status))
                .mount(&probed)
                .await;
            let probe = client_for(&probed)
                .check()
                .await
                .expect_err("the echo fails the probe");

            let refreshed = exclusive_server().await;
            mount_listing(&refreshed, json_body(200, VIRTUAL_FOLDERS)).await;
            Mock::given(method("POST"))
                .respond_with(echo(status))
                .mount(&refreshed)
                .await;
            let refresh = refresh_err(
                &client_for(&refreshed),
                MediaType::Movies,
                "the echo fails the refresh",
            )
            .await;

            for err in [probe, refresh] {
                let rendered = format!("{err} {err:?}");
                assert!(
                    !rendered.contains(API_KEY),
                    "{status}: the key is never in an error: {rendered}",
                );
                assert!(
                    status == 404 || rendered.contains("<redacted>"),
                    "{status}: the echo is kept, struck: {rendered}",
                );
            }
        }
    }

    #[test]
    fn config_debug_redacts_the_api_key() {
        let config = JellyfinConfig::new(
            BaseUrl::parse("http://127.0.0.1:8096").expect("the literal URL parses"),
            SecretString::new(API_KEY),
            test_util::open_egress(),
        );

        let rendered = format!("{config:?}");

        assert!(
            !rendered.contains(API_KEY),
            "config Debug must redact the key: {rendered}"
        );
    }

    #[test]
    fn the_provider_is_named_jellyfin() {
        let client = client_at(
            "http://127.0.0.1:8096",
            test_util::open_egress(),
            test_util::fast_retry(ATTEMPTS),
        );

        assert_eq!(
            "Jellyfin",
            client.provider(),
            "refresh logs name the server Jellyfin"
        );
    }

    fn client_at(url: &str, egress: EgressGuard, retry: RetryPolicy) -> JellyfinClient {
        client_built(url, API_KEY, egress, retry)
    }

    fn client_with_key(url: &str, api_key: &str) -> JellyfinClient {
        client_built(
            url,
            api_key,
            test_util::open_egress(),
            test_util::fast_retry(ATTEMPTS),
        )
    }

    fn client_built(
        url: &str,
        api_key: &str,
        egress: EgressGuard,
        retry: RetryPolicy,
    ) -> JellyfinClient {
        JellyfinClient::create(
            JellyfinConfig::new(
                BaseUrl::parse(url).expect("the server URL parses"),
                SecretString::new(api_key),
                egress,
            ),
            test_util::roomy_bucket(),
            retry,
        )
        .expect("the client builds")
    }

    fn client_for(server: &MockServer) -> JellyfinClient {
        client_at(
            &server.uri(),
            test_util::open_egress(),
            test_util::fast_retry(ATTEMPTS),
        )
    }

    // A started server that records every request it receives (not pooled).
    async fn exclusive_server() -> MockServer {
        MockServer::builder().start().await
    }

    fn json_body(status: u16, body: &str) -> ResponseTemplate {
        ResponseTemplate::new(status).set_body_raw(body.to_owned(), "application/json")
    }

    async fn mount_identity(server: &MockServer, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(IDENTITY))
            .respond_with(response)
            .mount(server)
            .await;
    }

    async fn mount_listing(server: &MockServer, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(LISTING))
            .and(header("Authorization", AUTHORIZATION))
            .respond_with(response)
            .mount(server)
            .await;
    }

    // `server` answers a refresh POST carrying the key and every refresh parameter with `response`; any other refresh gets a `404`.
    async fn mount_refresh(server: &MockServer, response: ResponseTemplate) {
        REFRESH_QUERY
            .into_iter()
            .fold(
                Mock::given(method("POST"))
                    .and(path_regex(REFRESH_PATH))
                    .and(header("Authorization", AUTHORIZATION)),
                |mock, (name, value)| mock.and(query_param(name, value)),
            )
            .respond_with(response)
            .mount(server)
            .await;
    }

    // A started server answering the probe and every refresh as 12.2.0 does, listing `listing`.
    async fn jellyfin_with(listing: &str) -> MockServer {
        let server = exclusive_server().await;
        mount_identity(&server, json_body(200, SYSTEM_INFO_PUBLIC)).await;
        mount_listing(&server, json_body(200, listing)).await;
        mount_refresh(&server, ResponseTemplate::new(204)).await;
        server
    }

    async fn received(server: &MockServer) -> Vec<Request> {
        server
            .received_requests()
            .await
            .expect("request recording is on")
    }

    async fn received_paths(server: &MockServer) -> Vec<String> {
        received(server)
            .await
            .iter()
            .map(|request| request.url.path().to_owned())
            .collect()
    }

    async fn refresh_posts(server: &MockServer) -> Vec<String> {
        received(server)
            .await
            .iter()
            .filter(|request| request.method == Method::POST)
            .map(|request| request.url.path().to_owned())
            .collect()
    }

    fn refresh_path(item_id: &str) -> String {
        format!("/Items/{item_id}/Refresh")
    }

    async fn refresh_err(client: &JellyfinClient, media: MediaType, why: &str) -> JellyfinError {
        match client.refresh(media).await {
            Err(RefreshError::Jellyfin(err)) => err,
            Err(other) => panic!("{why}: not a Jellyfin error: {other:?}"),
            Ok(outcome) => panic!("{why}: the refresh succeeded with {outcome:?}"),
        }
    }

    // The guard refusing private addresses under [`JELLYFIN_URL_LABEL`], answering every name with loopback.
    fn private_refusing_guard_resolving_to_loopback() -> EgressGuard {
        EgressGuard::for_policy(EgressPolicy::new(false), JELLYFIN_URL_LABEL)
            .with_lookup(|_name| Box::pin(async { Ok(vec![IpAddr::from([127, 0, 0, 1])]) }))
    }

    fn is_loopback_refusal(err: &JellyfinError) -> bool {
        matches!(err, JellyfinError::EgressRefused { source }
            if source.reason().contains("jellyfin url host must not be a loopback"))
    }

    // A `status` response whose body repeats the bare key and the request's headers.
    fn echo(status: u16) -> impl Fn(&Request) -> ResponseTemplate + use<> {
        move |request: &Request| {
            ResponseTemplate::new(status).set_body_string(format!(
                "{API_KEY}\n{} {}\n{:?}",
                request.method, request.url, request.headers,
            ))
        }
    }
}
