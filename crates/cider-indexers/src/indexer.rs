//! The [`Indexer`] trait and its optional [`Grabbable`] sub-trait.

use std::collections::BTreeSet;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use cider_core::IndexerCategory;
use cider_http::cache::CacheStatus;

use crate::error::IndexerError;
use crate::release::Release;
use crate::request::SearchRequest;

/// Stable identifier for a configured indexer instance: the id of its stored
/// indexer row, ordered as the row ids are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IndexerId(i64);

impl IndexerId {
    /// The id of the stored indexer row `row`.
    #[must_use]
    pub const fn new(row: i64) -> Self {
        Self(row)
    }

    /// The stored indexer row this id names.
    #[must_use]
    pub const fn row(self) -> i64 {
        self.0
    }
}

/// What an indexer answered a search with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchAnswer {
    /// The raw releases, unscored and unmatched.
    pub releases: Vec<Release>,
    /// Whether a cache answered in the indexer's place, or `None` when the
    /// answer did not say.
    pub cache: Option<CacheStatus>,
}

/// A source of releases for one configured tracker instance.
///
/// Implementations route HTTP through `cider-http` so
/// retry, rate-limiting, and error mapping are uniform.
#[async_trait]
pub trait Indexer: Send + Sync {
    /// Stable identifier for this indexer instance (config-side,
    /// persisted).
    fn id(&self) -> IndexerId;

    /// Operator-chosen display name.
    fn name(&self) -> &str;

    /// The categories this indexer can serve.
    fn supported_categories(&self) -> &BTreeSet<IndexerCategory>;

    /// The per-request HTTP timeout this instance is configured with, or
    /// [`None`] to use the shared client default. The search fan-out derives
    /// its per-indexer deadline from this so a legitimately-slow upstream
    /// (e.g. apibay's ~24s good-path) is given room instead of being cut off
    /// at the default budget.
    // Deliberately no default body: a new adapter must decide explicitly
    // whether it carries the configurable timeout (project rule: no default
    // trait method bodies).
    fn request_timeout(&self) -> Option<Duration>;

    /// Run a search and return its raw releases with the answer's cache
    /// status — no scoring, no matching.
    ///
    /// # Errors
    /// Returns [`IndexerError`] when the tracker is unreachable, rejects
    /// authentication, rate-limits the request, or returns a body that
    /// cannot be parsed.
    async fn search(&self, request: SearchRequest) -> Result<SearchAnswer, IndexerError>;

    /// Cheap health probe. A non-healthy state surfaces as an `Err`.
    ///
    /// # Errors
    /// Returns [`IndexerError`] when the indexer is unreachable or its
    /// authentication is broken.
    async fn health(&self) -> Result<(), IndexerError>;
}

/// Optional sub-trait for trackers that require an authenticated fetch
/// of the `.torrent` file rather than handing back a magnet or public
/// URL.
///
/// Cookie-auth private trackers that gate the `.torrent` behind a session
/// implement it.
#[async_trait]
pub trait Grabbable: Indexer {
    /// Fetch the raw `.torrent` bytes for a previously returned release.
    ///
    /// # Errors
    /// Returns [`IndexerError`] when the fetch is unauthenticated,
    /// unreachable, or returns a non-torrent body.
    async fn grab(&self, download_url: &url::Url) -> Result<Bytes, IndexerError>;

    /// The adapter's currently cached authenticated session, or [`None`] when
    /// it holds none (never authenticated, or a no-session method).
    ///
    /// The returned [`crate::Session`] redacts its
    /// cookie in [`std::fmt::Debug`], so it is safe to hold but must never be
    /// logged in the clear.
    async fn current_session(&self) -> Option<crate::Session>;
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::IndexerId;

    #[test]
    fn indexer_id_round_trips_through_its_row() {
        let id = IndexerId::new(4);
        assert_eq!(4, id.row());
    }
}
