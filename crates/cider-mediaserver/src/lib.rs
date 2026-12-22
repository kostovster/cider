//! Media-server clients and their types, re-exported at the crate root.
//!
//! [`refresh_all`] asks every [`LibraryNotifier`] to rescan its library, and
//! [`PlexClient::merge_split_albums`] asks Plex to merge an album's split
//! entries, both best-effort. [`PlexClient`] also finds the entry of a title
//! cider holds, checks its token and reads sections, accounts and watch
//! history; [`JellyfinClient`] probes its server.

mod jellyfin;
mod notifier;
mod plex;

pub use jellyfin::{JELLYFIN_PROBE_DEADLINE, JellyfinClient, JellyfinConfig, JellyfinError};
pub use notifier::{
    DEFAULT_REFRESH_TIMEOUT, LibraryNotifier, RefreshError, RefreshOutcome, refresh_all,
};
pub use plex::{
    HeldAlbum, HeldArtist, PLEX_LOOKUP_DEADLINE, PlexAccount, PlexClient, PlexConfig, PlexError,
    PlexHistoryEntry, PlexHistoryPage, PlexItemLink, PlexItemMeta, PlexLookup, PlexSection,
    PlexSections, PlexWatchKind,
};
