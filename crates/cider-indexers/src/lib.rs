//! `Indexer` trait + newznab / torznab generic adapter + per-tracker modules.
//!
//! Adapters route all HTTP through `cider-http` so retry, rate-limiting,
//! and error mapping are uniform.

mod adapters;
mod error;
mod indexer;
mod release;
mod request;
mod session;
mod trackers;

pub use adapters::{NewznabConfig, NewznabIndexer, SoulseekConfig, SoulseekIndexer};
pub use cider_core::IndexerCategory;
pub use error::{IndexerError, ParseErrorKind};
pub use indexer::{Grabbable, Indexer, IndexerId, SearchAnswer};
pub use release::Release;
pub use request::{SearchRequest, TvSearch};
pub use session::Session;
pub use trackers::{
    NewznabErrorReply, TrackerConfig, build, build_grabbable, looks_like_torrent, newznab_error,
};
