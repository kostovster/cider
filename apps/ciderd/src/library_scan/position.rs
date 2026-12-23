//! Where a library scan stands in each root folder: what `scan_run.cursor`
//! holds between ticks and across a restart.

use std::path::{Path, PathBuf};

use cider_api::{MissingSetting, RootWalk, ScanRootProgress, ScanRootView};
use cider_core::{RootFolder, RootFolderKey};
use cider_storage::repo::ScanRun;
use serde::{Deserialize, Serialize};

// One entry per root folder, in root-folder order.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanPosition {
    roots: Vec<RootPosition>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootPosition {
    folder: RootFolderKey,
    // The key of the last unit the walk is past. It compares in the walk's own order, [`PathBuf`]'s by path component, and the empty path, which sorts before every key, starts at the first unit.
    after: PathBuf,
    done: usize,
    total: Option<usize>,
    stand: Stand,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stand {
    Open,
    // Its provider stopped answering; the next tick asks again.
    Unanswered,
    // The setting it waits for, in words; asked for again at the idle cadence.
    Setting(String),
    // Passed over: it owes the run nothing unless a look at the idle cadence finds it open again.
    Closed(ClosedFolder),
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosedFolder {
    NotFound,
    NoAccess,
}

// What v0.70.0 and older saved: root ids, one resume point for the root the walk was in and one for each it had stepped over.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PositionById {
    root_folder_id: Option<i64>,
    after: PathBuf,
    pending: Vec<PendingById>,
    finished: Vec<i64>,
}

#[derive(Debug, Deserialize)]
struct PendingById {
    root_folder_id: i64,
    after: PathBuf,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Saved {
    ByFolder(ScanPosition),
    ById(PositionById),
}

impl Saved {
    fn by(run: &ScanRun) -> Option<Self> {
        run.cursor
            .as_deref()
            .map(serde_json::from_str::<Self>)
            .transpose()
            .unwrap_or_else(|err| {
                tracing::warn!(
                    error = %err,
                    "[scan] unreadable resume cursor; restarting the walk (the resume guard keeps it idempotent)"
                );
                None
            })
    }
}

impl ScanPosition {
    pub fn of(run: &ScanRun, roots: &[RootFolder]) -> Self {
        let roots = match Saved::by(run) {
            None => roots.iter().map(RootPosition::fresh).collect(),
            Some(Saved::ByFolder(position)) => roots
                .iter()
                .map(|root| {
                    position
                        .known(root)
                        .cloned()
                        .unwrap_or_else(|| RootPosition::fresh(root))
                })
                .collect(),
            Some(Saved::ById(position)) => position.by_folder(roots),
        };
        Self { roots }
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut RootPosition> + use<'_> {
        self.roots.iter_mut()
    }

    // `roots` are the ones the position was read for.
    pub fn progress(&self, roots: &[RootFolder]) -> Vec<ScanRootProgress> {
        debug_assert!(
            self.roots.iter().map(|at| &at.folder).eq(roots
                .iter()
                .map(RootFolder::key)
                .collect::<Vec<_>>()
                .iter()),
            "precondition: the position stands for these root folders, in their order",
        );
        self.roots
            .iter()
            .zip(roots)
            .map(|(at, root)| at.progress(root))
            .collect()
    }

    // Of a run that ended: every root it knew, one the walk never reached included. One added since is not in its cursor, and one an older version finished was never counted.
    pub fn result(run: &ScanRun, roots: &[RootFolder]) -> Vec<ScanRootProgress> {
        match Saved::by(run) {
            None | Some(Saved::ById(_)) => Vec::new(),
            Some(Saved::ByFolder(position)) => roots
                .iter()
                .filter_map(|root| {
                    position
                        .known(root)
                        .filter(|at| !at.is_uncounted())
                        .map(|at| at.progress(root))
                })
                .collect(),
        }
    }

    pub fn owes_units(&self) -> bool {
        self.roots
            .iter()
            .any(|at| !matches!(at.stand, Stand::Closed(_) | Stand::Finished))
    }

    pub fn can_go_on(&self) -> bool {
        self.roots
            .iter()
            .any(|at| matches!(at.stand, Stand::Open | Stand::Unanswered))
    }

    pub fn waiting_on(&self) -> Vec<&str> {
        self.settings_awaited()
            .fold(Vec::new(), |mut reasons, reason| {
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
                reasons
            })
    }

    pub fn only_waits(&self) -> bool {
        self.settings_awaited().count() == self.roots.len()
    }

    fn settings_awaited(&self) -> impl Iterator<Item = &str> + use<'_> {
        self.roots.iter().filter_map(|at| match &at.stand {
            Stand::Setting(reason) => Some(reason.as_str()),
            Stand::Open | Stand::Unanswered | Stand::Closed(_) | Stand::Finished => None,
        })
    }

    fn known(&self, root: &RootFolder) -> Option<&RootPosition> {
        let folder = root.key();
        self.roots.iter().find(|at| at.folder == folder)
    }
}

impl RootPosition {
    fn fresh(root: &RootFolder) -> Self {
        Self {
            folder: root.key(),
            after: PathBuf::new(),
            done: 0,
            total: None,
            stand: Stand::Open,
        }
    }

    pub fn after(&self) -> &Path {
        &self.after
    }

    pub const fn is_due(&self, idle_look: bool) -> bool {
        match self.stand {
            Stand::Open | Stand::Unanswered => true,
            Stand::Setting(_) | Stand::Closed(_) => idle_look,
            Stand::Finished => false,
        }
    }

    // Finished under a version that saved no counts.
    pub const fn is_uncounted(&self) -> bool {
        matches!(self.stand, Stand::Finished) && self.total.is_none()
    }

    pub fn held_units(&self) -> bool {
        self.total.is_some_and(|total| 0 < total)
    }

    // `left` of its `total` units come after the resume point.
    pub fn open(&mut self, left: usize, total: usize) {
        debug_assert!(left <= total, "precondition: {left} of {total} units left");
        self.done = total - left;
        self.total = Some(total);
        self.stand = Stand::Open;
    }

    pub const fn count_finished(&mut self, total: usize) {
        self.done = total;
        self.total = Some(total);
    }

    pub fn pass(&mut self, unit: &Path) {
        unit.clone_into(&mut self.after);
        self.done += 1;
    }

    pub fn unanswered(&mut self) {
        self.stand = Stand::Unanswered;
    }

    pub fn wait_for(&mut self, setting: String) {
        self.stand = Stand::Setting(setting);
    }

    pub fn finish(&mut self) {
        self.stand = Stand::Finished;
    }

    // Keeps how far the walk got; answers whether the run did not know yet.
    pub fn close(&mut self, closed: ClosedFolder) -> bool {
        let stand = Stand::Closed(closed);
        let news = self.stand != stand;
        self.stand = stand;
        news
    }

    fn progress(&self, root: &RootFolder) -> ScanRootProgress {
        let view = ScanRootView {
            path: root.path.clone(),
            media_type: root.media_type.into(),
            walk: match self.stand {
                Stand::Open if self.total.is_none() => RootWalk::Queued,
                Stand::Open => RootWalk::Scanning,
                Stand::Unanswered => RootWalk::Waiting { waiting_for: None },
                Stand::Setting(_) => RootWalk::Waiting {
                    waiting_for: Some(MissingSetting::for_media(root.media_type)),
                },
                Stand::Closed(ClosedFolder::NotFound) => RootWalk::NotFound,
                Stand::Closed(ClosedFolder::NoAccess) => RootWalk::NoAccess,
                Stand::Finished => RootWalk::Finished,
            },
            done: self.done,
            total: self.total,
        };
        ScanRootProgress {
            folder: self.folder.clone(),
            view,
        }
    }
}

impl PositionById {
    // The walk went through the roots in order, so one before the root it was in is finished unless it was stepped over. When that root is gone, only what is named for itself counts.
    fn by_folder(&self, roots: &[RootFolder]) -> Vec<RootPosition> {
        let walked = self
            .root_folder_id
            .and_then(|id| roots.iter().position(|root| root.id == id));
        roots
            .iter()
            .enumerate()
            .map(|(idx, root)| {
                let mut at = RootPosition::fresh(root);
                if let Some(pending) = self
                    .pending
                    .iter()
                    .find(|pending| pending.root_folder_id == root.id)
                {
                    at.after.clone_from(&pending.after);
                } else if self.finished.contains(&root.id)
                    || walked.is_some_and(|walked| idx < walked)
                {
                    at.finish();
                } else if walked == Some(idx) {
                    at.after.clone_from(&self.after);
                }
                at
            })
            .collect()
    }
}
