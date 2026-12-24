//! What the library scan says of itself while it runs: where it stands in each
//! root folder, and what it waits for.

use cider_core::RootFolderKey;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::library_media::{LibraryMediaView, MissingSetting};

/// Where one root folder's walk stands this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum RootWalk {
    /// The walk has not reached it yet.
    Queued,
    /// It still has units the walk owes.
    Scanning,
    /// It waits before the walk can go on.
    Waiting {
        /// The missing setting it waits for; `None` while it waits on a
        /// provider that stopped answering.
        #[schema(required = true)]
        waiting_for: Option<MissingSetting>,
    },
    /// The walk has been through every unit.
    Finished,
    /// It was not there when the walk came to it, or came back to it.
    NotFound,
    /// It was there, but cider might not list or enter it.
    NoAccess,
}

/// One root folder's scan progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ScanRootView {
    /// The root folder's path.
    pub path: String,
    /// Its library.
    pub media_type: LibraryMediaView,
    /// Where its walk stands.
    pub walk: RootWalk,
    /// Match units the walk is past, those it saw before the folder went away
    /// included.
    pub done: usize,
    /// Match units under it when the walk last read it, or `None` when it never
    /// could.
    #[schema(required = true)]
    pub total: Option<usize>,
}

/// A scan run's progress in the root folder it names, whatever id that has.
#[derive(Debug, Clone)]
pub struct ScanRootProgress {
    /// The root folder.
    pub folder: RootFolderKey,
    /// Its progress as it is served.
    pub view: ScanRootView,
}

/// Live wait state of the running scan: how long it has been waiting, and on
/// what.
///
/// In-memory by design: it describes the CURRENT process's retry loop, and a
/// restart legitimately starts that count over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanDeferral {
    /// Consecutive scan ticks the run has spent on this wait; `0` when it is not
    /// waiting.
    pub deferred: i64,
    /// What the run is waiting on — the provider that went silent, or every
    /// missing setting plus whether the other roots are still scanning, have
    /// nothing left to scan, or are waiting too. `None` when it is not waiting.
    pub waiting_on: Option<String>,
}
