//! The composition-root adapter that lets the request
//! approval path push a `/ws` `library.update` frame.
//!
//! `cider-events`'s [`LibraryPublisher`] port is
//! reachable from `cider-requests`; `cider-api`'s `EventHub` (which
//! broadcasts the frame) is not. This is the one place both
//! meet.

use std::collections::BTreeSet;

use cider_api::EventHub;
use cider_api::ws::{LibraryAction, LibraryChange as WsLibraryChange};
use cider_core::MediaType;
use cider_events::{LibraryChange, LibraryChangeAction, LibraryPublisher};

/// Broadcasts a domain [`LibraryChange`] over `cider-api`'s `/ws` hub.
pub struct HubLibraryPublisher {
    hub: EventHub,
}

impl HubLibraryPublisher {
    /// Wrap `hub` so library changes broadcast over its `/ws` channel.
    #[must_use]
    pub const fn new(hub: EventHub) -> Self {
        Self { hub }
    }
}

impl LibraryPublisher for HubLibraryPublisher {
    fn publish_library(&self, change: LibraryChange) {
        let action = match change.action {
            LibraryChangeAction::Added => LibraryAction::Added,
            LibraryChangeAction::Removed => LibraryAction::Removed,
            LibraryChangeAction::Changed => LibraryAction::Changed,
        };
        self.hub
            .publish_library(WsLibraryChange::new(change.media_type, action, change.id));
    }
}

/// Tell open library views that each title in `ids` of `media` changed: one
/// `changed` notice per title, however many of its files an import landed.
pub fn publish_changed(library: &dyn LibraryPublisher, media: MediaType, ids: &BTreeSet<i64>) {
    for &id in ids {
        library.publish_library(LibraryChange::new(media, LibraryChangeAction::Changed, id));
    }
}

#[cfg(test)]
pub mod test {
    use std::sync::{Mutex, PoisonError};

    use cider_events::{LibraryChange, LibraryPublisher};

    #[derive(Default)]
    pub struct RecordingLibrary(Mutex<Vec<LibraryChange>>);

    impl RecordingLibrary {
        pub fn told(&self) -> Vec<LibraryChange> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    impl LibraryPublisher for RecordingLibrary {
        fn publish_library(&self, change: LibraryChange) {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(change);
        }
    }
}
