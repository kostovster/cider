//! Plex Media Server library-refresh adapter behind [`cider-http`].
//!
//! Authentication is the Plex token, passed as the `X-Plex-Token` query
//! parameter on every request. The token is a [`SecretString`]; it is never
//! logged and never appears in a [`PlexError`].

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

mod history;
mod looks;
mod merge;

use self::history::MediaContainer;
pub use self::history::{
    PlexAccount, PlexHistoryEntry, PlexHistoryPage, PlexItemMeta, PlexWatchKind,
};
pub use self::looks::{AlbumEntry, KnownCover, MusicSection, TagField, Tags};
pub use self::merge::HeldAlbum;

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
    /// Whether the server would fail any request this way now: it does not
    /// answer, turns the token down, redirects, or its address is refused.
    #[must_use]
    pub const fn holds_for_every_request(&self) -> bool {
        match self {
            Self::AuthFailed { .. } | Self::Redirected | Self::EgressRefused { .. } => true,
            Self::Unreachable { source } => {
                matches!(source, HttpError::Timeout | HttpError::Connect(_))
            }
            Self::NotFound { .. } | Self::Rejected { .. } | Self::Other { .. } => false,
        }
    }
}

/// Plex Media Server client.
pub struct PlexClient {
    config: PlexConfig,
    pub(crate) http: Client,
    runner: Runner,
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
            })
            .map_err(|err| PlexError::Other {
                source: Box::new(err),
            })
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
mod test;
