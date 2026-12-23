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
mod test;
