//! Concrete [`crate::Indexer`] implementations, one module per protocol
//! or tracker. The generic newznab / torznab adapter lives here; private
//! per-tracker modules join it.

mod newznab;
mod soulseek;

pub use newznab::{NewznabConfig, NewznabIndexer};
pub use soulseek::{SoulseekConfig, SoulseekIndexer};
