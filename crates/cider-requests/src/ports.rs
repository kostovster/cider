//! Outbound ports the requests orchestrator depends on abstractly.
//!
//! `cider-requests` must **not** depend on
//! peer orchestrators.
//!
//! The dependencies are therefore inverted: `cider-requests` defines the traits
//! it needs, and the composition root (`apps/ciderd`) wires a thin adapter
//! over the real movie / series services to each.

use async_trait::async_trait;
use cider_core::{RequestTarget, SeasonPartial, TargetSummary, TmdbId, TvdbId};
use cider_storage::StorageError;

/// Why a metadata-existence lookup could not run.
///
/// A provider that runs cleanly and reports the target absent is **not** an
/// error — [`RequestMetadata::movie_summary`] / [`RequestMetadata::series_summary`]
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

/// Why a library-add could not run.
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
    /// The add failed.
    #[error("library add failed: {reason}")]
    Failed {
        /// Human-readable failure reason.
        reason: String,
    },
}

/// Which seasons of a series an approved series request should monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeasonMonitor {
    /// Every regular season and its episodes, never the Specials; seasons the
    /// series gains later arrive monitored.
    WholeSeries,
    /// Exactly these season numbers (a partial-series request); it changes
    /// nothing about the seasons the series gains later.
    Only {
        /// The requested season numbers (0 for specials).
        season_numbers: std::collections::BTreeSet<u16>,
    },
}

impl SeasonMonitor {
    /// Derive the monitor strategy from a request's optional [`SeasonPartial`]:
    /// a partial request monitors exactly its seasons, a whole-series request
    /// every regular season.
    #[must_use]
    pub fn from_partial(partial: Option<&SeasonPartial>) -> Self {
        partial.map_or(Self::WholeSeries, |partial| Self::Only {
            season_numbers: partial.season_numbers.clone(),
        })
    }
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

    /// The [`TargetSummary`] of the series with `tvdb_id`, or `None` if no such
    /// series exists.
    ///
    /// # Errors
    /// Returns [`MetadataLookupError`] when the provider lookup fails.
    async fn series_summary(
        &self,
        tvdb_id: TvdbId,
    ) -> Result<Option<TargetSummary>, MetadataLookupError>;
}

/// The library row an approved series request resolved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddedSeries {
    pub id: i64,
    /// Whether the add turned the series' new seasons on; `false` when they
    /// already were, and for a request for chosen seasons.
    pub turned_on_new_seasons: bool,
}

/// Adds an approved request's target to the library and starts its search.
#[async_trait]
pub trait RequestLibrary: Send + Sync {
    /// Add a movie to the library, monitored, and return the library row id it
    /// resolves to: a new insert, or the existing row, monitored again when it
    /// holds no file.
    ///
    /// # Errors
    /// Returns [`LibraryError`] when the add fails.
    async fn add_movie(&self, tmdb_id: TmdbId) -> Result<i64, LibraryError>;

    /// Add a series to the library, monitored, with `monitor` selecting which
    /// seasons start monitored, and return the library row it resolves to (a new
    /// insert or the existing row for an idempotent re-add).
    ///
    /// # Errors
    /// Returns [`LibraryError`] when the add fails.
    async fn add_series(
        &self,
        tvdb_id: TvdbId,
        monitor: &SeasonMonitor,
    ) -> Result<AddedSeries, LibraryError>;

    /// Start the search-missing of the `target` title at library row `id`
    /// without waiting for it; a search that fails never fails the approval.
    fn start_search(&self, target: RequestTarget, id: i64);
}
