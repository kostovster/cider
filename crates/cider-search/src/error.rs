//! Why a search, a grab or a queue action failed, and the API error each reads as.

use cider_download::{ClientEndpoint, DownloadError};
use cider_indexers::IndexerError;
use cider_storage::{DownloadClientRecord, StorageError};
use url::ParseError;

use crate::probe;

/// Failure modes of the storage-backed search / grab / queue service.
///
/// Mapped to the API error envelope by `cider-api` via its `From` impl; the
/// orchestrator never renders HTTP itself.
#[derive(Debug, thiserror::Error)]
pub enum SearchServiceError {
    /// A persistence operation failed.
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    /// A download client operation failed.
    #[error("download client error: {0}")]
    Download(#[source] DownloadError),
    /// Fetching the release's `.torrent` or `.nzb` file before enqueue failed,
    /// so the release was not pushed. Carries what was fetched and why it
    /// failed; a link that carries the indexer's API key appears as its origin
    /// only.
    #[error("release fetch failed: {0}")]
    Fetch(String),
    /// The indexer answered the release's `.torrent` or `.nzb` link with 404
    /// Not Found or 410 Gone: that copy of the release cannot be fetched again.
    #[error("release fetch failed: {0}")]
    ReleaseGone(String),
    /// No enabled download client is configured, so the operation cannot
    /// run.
    #[error("no enabled download client configured")]
    NoDownloadClient,
    /// The request was malformed (bad URL, etc.).
    #[error("invalid request: {0}")]
    Invalid(String),
    /// A stored indexer's adapter could not be built from its record.
    #[error("invalid request: {0}")]
    IndexerBuild(#[source] IndexerError),
    #[error("invalid request: indexer URL: {0}")]
    ParseIndexerUrl(#[source] ParseError),
    #[error("invalid request: download-client URL: {0}")]
    ParseDownloadClientUrl(#[source] ParseError),
    /// A release link does not parse; the refusal never echoes the link, which
    /// can carry an indexer key.
    #[error("invalid request: release URL is not a valid URL: {0}")]
    ParseReleaseUrl(#[source] ParseError),
    /// Download clients are enabled, but none of their kinds accepts the
    /// release's transport, so it was never pushed. Carries
    /// [`unserviceable_release_message`](crate::unserviceable_release_message)'s
    /// text, and renders with the same prefix and status as [`Self::Invalid`].
    #[error("invalid request: {0}")]
    NoCapableClient(String),
    /// A stored download-client URL is not a permitted egress target under the
    /// operator's policy — by its literal before the dial, or by what its
    /// hostname or a redirect hop resolved to at connect time — so the client
    /// was never reached. Carries the egress
    /// guard's own rejection wording — the same text the API write boundary and
    /// the `/test` probe return.
    #[error("{0}")]
    EgressBlocked(String),
    /// A release's `.torrent` URL — indexer-supplied, not operator-configured —
    /// is not a permitted egress target, so it was never fetched. Distinct from
    /// [`Self::EgressBlocked`] because it condemns the release, not the
    /// operator's configuration: a grab of it fails like any unusable release,
    /// so the automatic loops damp it rather than retry it every tick.
    #[error("{0}")]
    ReleaseEgressBlocked(String),
    /// A download was not removed: an open grab still waits on it.
    #[error("an open grab still waits on this download; its files were kept")]
    StillGrabbed,
}

impl SearchServiceError {
    /// Whether this is one indexer's own unusable row or link, which a search
    /// over several indexers sets aside, rather than a fault every search
    /// shares.
    #[must_use]
    pub const fn is_indexer_fault(&self) -> bool {
        match self {
            Self::Invalid(_)
            | Self::IndexerBuild(_)
            | Self::ParseIndexerUrl(_)
            | Self::ParseDownloadClientUrl(_)
            | Self::ParseReleaseUrl(_) => true,
            Self::Storage(_)
            | Self::Download(_)
            | Self::Fetch(_)
            | Self::ReleaseGone(_)
            | Self::NoDownloadClient
            | Self::NoCapableClient(_)
            | Self::EgressBlocked(_)
            | Self::ReleaseEgressBlocked(_)
            | Self::StillGrabbed => false,
        }
    }

    /// Why `client` could not be read, for the operator, in the words a Test
    /// of it uses.
    #[must_use]
    pub fn client_failure(&self, client: &DownloadClientRecord) -> String {
        match self {
            Self::Download(source) => {
                ClientEndpoint::stored(client.kind, &client.url).failure(source)
            }
            other => probe::redacted_reason(other),
        }
    }
}

/// A download client the connect-time egress guard refused — its hostname
/// resolved to, or a redirect named, a blocked address — is the operator's
/// configuration, exactly as a pre-dial refusal of its stored URL is, so it
/// becomes [`SearchServiceError::EgressBlocked`] rather than an upstream
/// failure.
impl From<DownloadError> for SearchServiceError {
    fn from(err: DownloadError) -> Self {
        let refusal = err.egress_refusal().map(str::to_owned);
        refusal.map_or_else(|| Self::Download(err), Self::EgressBlocked)
    }
}

impl From<SearchServiceError> for cider_common::error::CiderError {
    fn from(err: SearchServiceError) -> Self {
        use SearchServiceError as E;
        match err {
            E::Storage(storage) => storage.into(),
            E::Download(silent @ DownloadError::NoAnswer { .. }) => {
                Self::NoAnswer(silent.to_string())
            }
            // A refused request or copy is a caller error carrying an
            // actionable reason, not an upstream outage hidden behind a bare 502.
            E::Download(download) => download
                .refusal_message()
                .map_or_else(|| Self::Upstream(download.to_string()), Self::Unprocessable),
            E::Fetch(_) | E::ReleaseGone(_) => Self::Upstream(err.to_string()),
            E::NoDownloadClient | E::StillGrabbed => Self::Unprocessable(err.to_string()),
            E::IndexerBuild(build) => Self::BadRequest(build.to_string()),
            E::ParseIndexerUrl(source) => Self::BadRequest(format!("indexer URL: {source}")),
            E::ParseDownloadClientUrl(source) => {
                Self::BadRequest(format!("download-client URL: {source}"))
            }
            E::ParseReleaseUrl(source) => {
                Self::BadRequest(format!("release URL is not a valid URL: {source}"))
            }
            // Same 400 the write boundary and `/test` return for the same stored
            // URL, so the operator reads one verdict wherever the dial is
            // attempted.
            E::Invalid(reason)
            | E::NoCapableClient(reason)
            | E::EgressBlocked(reason)
            | E::ReleaseEgressBlocked(reason) => Self::BadRequest(reason),
        }
    }
}

#[cfg(test)]
mod tests;
