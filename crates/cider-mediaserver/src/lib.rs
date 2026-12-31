//! Media-server clients and their types, re-exported at the crate root.
//!
//! [`refresh_all`] asks every [`LibraryNotifier`] to rescan its library, and
//! [`PlexClient::merge_split_albums`] asks Plex to merge an album's split
//! entries, both best-effort. [`PlexClient`] also checks its token, reads
//! sections, accounts and watch history, and reads and writes an album entry's
//! genres, styles and cover; [`JellyfinClient`] probes its server.

mod jellyfin;
mod notifier;
mod picture;
mod plex;

pub use jellyfin::{JELLYFIN_PROBE_DEADLINE, JellyfinClient, JellyfinConfig, JellyfinError};
pub use notifier::{
    DEFAULT_REFRESH_TIMEOUT, LibraryNotifier, RefreshError, RefreshOutcome, refresh_all,
};
pub use picture::{PictureSize, SmallCopy};
pub use plex::{
    AlbumEntry, HeldAlbum, KnownCover, MusicSection, PlexAccount, PlexClient, PlexConfig,
    PlexError, PlexHistoryEntry, PlexHistoryPage, PlexItemMeta, PlexSection, PlexSections,
    PlexWatchKind, TagField, Tags,
};
