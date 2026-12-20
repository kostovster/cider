//! The search request an orchestrator hands an [`crate::Indexer`].
//!
//! The orchestrator (`cider-search`) builds the free-text `query` string per
//! media type (movies use `{title} {year}`, series use
//! `{title} S{season:02}E{episode:02}`, etc.) — text query construction is not
//! the indexer's concern. A TV episode/season search also
//! carries structured [`TvSearch`] context alongside the text: text-based
//! trackers ignore it and search on `query`, while the newznab/torznab adapter
//! prefers it to issue a spec `t=tvsearch` with discrete `season`/`ep`
//! parameters.

use std::collections::BTreeSet;

use cider_core::IndexerCategory;

/// A search to run against an indexer. Pure data carried across the
/// trait boundary; an orchestrator owns construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchRequest {
    /// The user- or system-supplied search string. For a TV query this is the
    /// composed `{title} S{season:02}E{episode:02}` (or `{title} S{season:02}`
    /// for a season pack) that text-based trackers search on.
    pub query: String,
    /// Categories to search. The adapter intersects this with its own
    /// supported set before querying the tracker.
    pub categories: BTreeSet<IndexerCategory>,
    /// Soft cap on returned results. Indexers may return fewer.
    pub limit: Option<u32>,
    /// Structured TV context for an episode/season search, or `None` for a
    /// movie / free-text search. Present only when the query targets TV: a
    /// newznab/torznab adapter reads it to issue `t=tvsearch` with discrete
    /// `season`/`ep` parameters; text-based trackers ignore it and rely on
    /// [`Self::query`].
    pub tv: Option<TvSearch>,
}

/// Structured TV search context: the clean series title plus the season and,
/// for a per-episode search, the episode number.
///
/// The clean `title` carries no `SxxEyy` suffix — a newznab/torznab
/// `t=tvsearch` takes the bare series title as `q=` and the numbers as discrete
/// `season`/`ep` parameters. `episode` is `None` for a season-pack search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvSearch {
    /// The series title with no season/episode suffix.
    pub title: String,
    pub season: u16,
    /// The episode number, or `None` for a season-pack search.
    pub episode: Option<u16>,
}
