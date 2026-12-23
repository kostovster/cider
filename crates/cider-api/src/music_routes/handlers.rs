//! The music routes' handlers, by resource, and the refusal they share while no music-metadata
//! provider is configured.

use std::sync::Arc;

use cider_common::error::CiderError;

use crate::music_routes::port::ArtistLibrary;

// The module paths are the names openapi.rs and router.rs list the handlers by.
pub mod albums;
pub mod artists;
pub mod metadata_profiles;

/// The reason every music surface refuses while no music-metadata provider is
/// configured, naming the setting that enables it.
pub const MUSIC_DISABLED: &str =
    "music library disabled: set a MusicBrainz contact email in Settings → Media servers";

/// Resolve the optional [`ArtistLibrary`] port, or a `503` when it is unwired.
/// The port is `None` exactly when no music-metadata provider is configured.
pub(crate) fn require(
    library: Option<Arc<dyn ArtistLibrary>>,
) -> Result<Arc<dyn ArtistLibrary>, CiderError> {
    library.ok_or(CiderError::Unavailable(MUSIC_DISABLED))
}
