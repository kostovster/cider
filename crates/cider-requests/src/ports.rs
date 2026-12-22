//! Outbound ports the requests orchestrator depends on abstractly.
//!
//! `cider-requests` must **not** depend on
//! peer orchestrators.
//!
//! The dependencies are therefore inverted: `cider-requests` defines the traits
//! it needs, and the composition root (`apps/ciderd`) wires a thin adapter
//! over the real movie / series services to each.

use std::collections::BTreeSet;

use async_trait::async_trait;
use cider_core::{RequestTarget, SeasonPartial, TargetSummary, TmdbId, TvdbId};
use cider_storage::StorageError;
use cider_storage::repo::ApprovedTitle;

/// Why a metadata-existence lookup could not run.
///
/// A provider that runs cleanly and reports the target absent is **not** an
/// error — [`RequestMetadata::movie_summary`] / [`RequestMetadata::series_listing`]
/// return `Ok(None)` for that, which the service turns into
/// [`RequestError::UnknownTarget`](crate::RequestError::UnknownTarget).
#[derive(Debug, thiserror::Error)]
pub enum MetadataLookupError {
    /// The target's library has no metadata provider configured; carries the
    /// constant operator sentence naming the setting to configure.
    #[error("{0}")]
    Unconfigured(&'static str),
    /// The provider failed.
    #[error("metadata provider failed: {reason}")]
    Failed {
        /// Human-readable failure reason.
        reason: String,
    },
}

/// Why a library add, or a hold on a title, could not run.
#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    /// The target's library is not set up for an add (no metadata provider,
    /// root folder or quality profile); carries the constant operator sentence
    /// naming the setting to configure.
    #[error("{0}")]
    Unconfigured(&'static str),
    /// A store read the add depends on failed.
    #[error("storage: {0}")]
    Storage(#[from] StorageError),
    /// The series was read from its metadata provider, which lists no such
    /// season.
    #[error("the metadata provider lists no season {number} of this series")]
    SeasonNotListed {
        /// The requested season number.
        number: u16,
    },
    /// The title is being grabbed or imported.
    #[error("This is just being added to the library. Try again in a moment.")]
    TitleBusy,
    /// The add failed.
    #[error("library add failed: {reason}")]
    Failed {
        /// Human-readable failure reason.
        reason: String,
    },
}

/// Existence validation for a request target against the metadata provider.
///
/// The service calls this before writing a request row so an unknown id is
/// rejected up front rather than failing later at approval. Each method returns
/// `Some(summary)` when the target exists (the [`TargetSummary`] is snapshotted
/// onto the request row and carried onto the lifecycle events the service
/// emits, so existence and display metadata come from one lookup), `None` when
/// the target cleanly does not exist, and `Err` when the lookup itself failed.
#[async_trait]
pub trait RequestMetadata: Send + Sync {
    /// The [`TargetSummary`] of the movie with `tmdb_id`, or `None` if no such
    /// movie exists.
    ///
    /// # Errors
    /// Returns [`MetadataLookupError`] when the provider lookup fails.
    async fn movie_summary(
        &self,
        tmdb_id: TmdbId,
    ) -> Result<Option<TargetSummary>, MetadataLookupError>;

    /// The [`SeriesListing`] of the series with `tvdb_id`, or `None` if no such
    /// series exists.
    ///
    /// # Errors
    /// Returns [`MetadataLookupError`] when the provider lookup fails.
    async fn series_listing(
        &self,
        tvdb_id: TvdbId,
    ) -> Result<Option<SeriesListing>, MetadataLookupError>;
}

/// A series as its metadata provider lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesListing {
    pub summary: TargetSummary,
    /// The seasons it lists an episode of.
    pub seasons: BTreeSet<u16>,
}

/// Keeps a title as it is for the library's own work: while it lives, no
/// automatic grab of the title starts and no download of it is imported.
pub trait TitleHold: Send {}

/// Adds an approved request's target to the library and starts its search.
#[async_trait]
pub trait RequestLibrary: Send + Sync {
    /// The library row of a movie, added unmonitored when the library holds
    /// none. A held one stays as it is.
    ///
    /// # Errors
    /// Returns [`LibraryError`] when the add fails.
    async fn add_movie(&self, tmdb_id: TmdbId) -> Result<ApprovedTitle, LibraryError>;

    /// The library row of a series, added with nothing of it monitored when the
    /// library holds none. A held one keeps its flags, and lists every season
    /// `partial` names, or, for the whole series when `None`, all it has once
    /// it ended.
    ///
    /// # Errors
    /// Returns [`LibraryError`] when the add or a read of its seasons fails.
    async fn add_series(
        &self,
        tvdb_id: TvdbId,
        partial: Option<&SeasonPartial>,
    ) -> Result<ApprovedTitle, LibraryError>;

    /// Hold the `target` title once no automatic grab and no import of it is
    /// under way.
    ///
    /// # Errors
    /// [`LibraryError::TitleBusy`] when one is still under way after a short
    /// wait, or [`LibraryError::Storage`] on a failed read.
    async fn hold(&self, target: RequestTarget) -> Result<Box<dyn TitleHold + '_>, LibraryError>;

    /// Start the search-missing of the `target` title at library row `id`
    /// without waiting for it; a search that fails never fails the approval.
    fn start_search(&self, target: RequestTarget, id: i64);
}
