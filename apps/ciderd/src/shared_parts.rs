//! What the movie, TV and music collaborators are all built over.

use std::sync::Arc;

use cider_api::folder::FolderJudge;
use cider_events::EventBus;
use cider_import::AdoptionLock;
use cider_import::settle::fingerprint::Program;
use cider_mediaserver::{JellyfinClient, LibraryNotifier, PlexClient};
use cider_search::AdapterCache;
use cider_storage::Storage;

use crate::stopping::StopSignal;

/// The parts every library's collaborators share. A process builds one and
/// hands it to each of them, so all of them meet in the same adapter cache and
/// on the same adoption lock.
pub struct SharedParts {
    pub storage: Storage,
    pub events: Arc<EventBus>,
    pub adapter_cache: AdapterCache,
    pub plex: Option<Arc<PlexClient>>,
    pub jellyfin: Option<Arc<JellyfinClient>>,
    /// The process's one adoption lock. A second one would let two settles judge
    /// the same copies at once.
    pub adoptions: AdoptionLock,
    /// The process's one judge of the library folders, which logs a closed one
    /// once, whoever asks.
    pub folder_judge: FolderJudge,
    /// The binary a video's length and a song's fingerprint are read through.
    /// With none, no movie or episode download whose length must be known lands
    /// and no audio is compared by fingerprint.
    pub program: Option<Program>,
    /// The word that cider stops, for what goes on without the request or the
    /// loop that started it.
    pub stop: StopSignal,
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
            folder_judge: FolderJudge::default(),
            program: Some(Program::new(
                cider_test_support::media_files::LENGTH_CHILD.into(),
            )),
            stop: StopSignal::default(),
        }
    }
}
