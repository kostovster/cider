//! What the movie, TV and music collaborators are all built over.

use std::sync::Arc;

use cider_events::EventBus;
use cider_import::AdoptionLock;
use cider_import::settle::fingerprint::Program;
use cider_mediaserver::{JellyfinClient, LibraryNotifier, PlexClient};
use cider_search::AdapterCache;
use cider_storage::Storage;

/// The parts every library's collaborators share. A process builds one and
/// hands it to each of them, so all of them meet in the same adapter cache and
/// on the same adoption lock.
pub struct SharedParts {
    pub storage: Storage,
    pub events: Arc<EventBus>,
    pub adapter_cache: AdapterCache,
    pub plex: Option<Arc<PlexClient>>,
    pub jellyfin: Option<Arc<JellyfinClient>>,
    /// The turn taken by every adoption, album rescan and merge, movie or TV
    /// landing and music replacement, and at boot by the episode re-file, the
    /// album folder split, each set of files the re-judge carries out and each
    /// album whose unrecorded files are judged.
    pub adoptions: AdoptionLock,
    /// The binary a video's length and a song's fingerprint are read through.
    /// With none, no movie or episode download whose length must be known lands
    /// and no audio is compared by fingerprint.
    pub program: Option<Program>,
}

impl SharedParts {
    /// The media servers to refresh after an import, Plex first.
    #[must_use]
    pub fn notifiers(&self) -> Vec<Arc<dyn LibraryNotifier>> {
        let plex = self
            .plex
            .clone()
            .map(|client| -> Arc<dyn LibraryNotifier> { client });
        let jellyfin = self
            .jellyfin
            .clone()
            .map(|client| -> Arc<dyn LibraryNotifier> { client });
        plex.into_iter().chain(jellyfin).collect()
    }

    /// Parts of their own over `storage` and `events`, with no media server and
    /// lengths answered by the tests' stand-in.
    #[cfg(test)]
    #[must_use]
    pub fn for_tests(storage: Storage, events: Arc<EventBus>) -> Self {
        Self {
            storage,
            events,
            adapter_cache: AdapterCache::default(),
            plex: None,
            jellyfin: None,
            adoptions: AdoptionLock::default(),
            program: Some(Program::new(
                cider_test_support::media_files::LENGTH_CHILD.into(),
            )),
        }
    }
}
