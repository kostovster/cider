//! Outbound ports the movies orchestrator depends on abstractly.
//!
//! [`MovieService`](crate::MovieService) needs to push a chosen release to the
//! download client. That behaviour lives in the sibling orchestrator
//! `cider-search`, which `cider-import` must
//! **not** depend on — the two are peer orchestrators, and the
//! `xtask deps:check` allowlist forbids the edge.

use async_trait::async_trait;
use cider_storage::GrabbedBy;

use crate::error::ImportError;

/// One search result a [`MovieSearchPort`] returns.
///
/// The import-local projection of a ranked, non-disqualified release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    /// Stable content-derived id (the search layer's SHA-256 of the URL).
    pub release_id: String,
    /// Raw release title.
    pub title: String,
    /// Magnet, `.torrent` or `.nzb` URL — the download target.
    pub download_url: String,
    /// Total release size in bytes.
    pub size_bytes: u64,
    /// Seeder count, when the tracker reported it.
    pub seeders: Option<u32>,
    /// Total score against the active profile (higher is better).
    pub score_total: i32,
    /// Resolved quality-tier discriminant for this release.
    pub quality: String,
    /// Publication time as a Unix timestamp in whole seconds; `0` when the
    /// indexer reported no date.
    pub published_at: i64,
    /// Indexer the release was found on, when known.
    pub tracker: Option<String>,
}

/// The actionable payload a grab needs — the import-local projection of the
/// search layer's grab request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrabRequest {
    /// The movie the grab is for.
    pub movie_id: i64,
    /// Content-derived id echoed from the search result, for correlation.
    pub release_id: String,
    /// Release title, recorded on the grab.
    pub title: String,
    /// Magnet, `.torrent` or `.nzb` URL to push to the download client.
    pub download_url: String,
    /// The name of the indexer that served the release, when known: it tells a
    /// Usenet release from a torrent and is recorded on the grab.
    pub indexer: Option<String>,
    /// Who chose the release, recorded on the grab.
    pub by: GrabbedBy,
}

/// The outbound grab the movies orchestrator drives through the
/// `cider-search` layer without depending on it directly.
#[async_trait]
pub trait MovieSearchPort: Send + Sync {
    /// Push `request` to the enabled download client whose kind accepts it and
    /// record its grab for the movie, returning the handle the client reported.
    ///
    /// # Errors
    /// Returns [`ImportError`] when no enabled client accepts the release, the
    /// push fails or the grab cannot be recorded.
    async fn grab(
        &self,
        request: &GrabRequest,
        now_unix: i64,
    ) -> Result<Option<String>, ImportError>;
}
