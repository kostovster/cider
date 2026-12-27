//! What the library scan says of itself while it runs: where it stands in each
//! root folder, what it waits for, and how far its writing of names has got.

use std::sync::{Arc, Mutex, PoisonError};

use cider_core::{RootFolder, RootFolderKey};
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

/// How far the scan's step that writes cider's names into the songs has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NamingView {
    /// Songs the step is done with, those it had nothing to write into
    /// included.
    pub done: usize,
    /// Songs the step looks at in all.
    pub total: usize,
}

/// What the library scan last said of itself. Clones share it.
#[derive(Debug, Clone, Default)]
pub struct ScanLive {
    deferral: Arc<Mutex<ScanDeferral>>,
    roots: Arc<Mutex<RunRoots>>,
    naming: Arc<Mutex<Option<NamingView>>>,
}

impl ScanLive {
    /// Record the scan's live deferral state, replacing whatever was there.
    pub fn set_deferral(&self, deferral: ScanDeferral) {
        *self.deferral.lock().unwrap_or_else(PoisonError::into_inner) = deferral;
    }

    /// The scan's live deferral state — default (`0`, `None`) when the scan is
    /// not waiting on a provider.
    #[must_use]
    pub fn deferral(&self) -> ScanDeferral {
        self.deferral
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Record each root folder's progress in the scan run that started at
    /// `run_started_at`, replacing what was there.
    pub fn set_roots(&self, run_started_at: Option<i64>, roots: Vec<ScanRootProgress>) {
        *self.roots.lock().unwrap_or_else(PoisonError::into_inner) = RunRoots {
            run_started_at,
            roots,
        };
    }

    /// The progress the scan run that started at `run_started_at` recorded for
    /// those of `folders` it knew, in their order; empty when the last record
    /// belongs to another run.
    #[must_use]
    pub fn roots(&self, run_started_at: Option<i64>, folders: &[RootFolder]) -> Vec<ScanRootView> {
        let kept = self
            .roots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if kept.run_started_at == run_started_at {
            folders
                .iter()
                .filter_map(|folder| {
                    let named = folder.key();
                    kept.roots
                        .iter()
                        .find(|root| root.folder == named)
                        .map(|root| root.view.clone())
                })
                .collect()
        } else {
            Vec::new()
        }
    }

    /// Record how far the writing of names has got, or `None` once that step
    /// ended, however it did.
    pub fn set_naming(&self, naming: Option<NamingView>) {
        *self.naming.lock().unwrap_or_else(PoisonError::into_inner) = naming;
    }

    /// How far the writing of names has got; `None` while that step is not
    /// running.
    #[must_use]
    pub fn naming(&self) -> Option<NamingView> {
        *self.naming.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug, Clone, Default)]
struct RunRoots {
    run_started_at: Option<i64>,
    roots: Vec<ScanRootProgress>,
}
