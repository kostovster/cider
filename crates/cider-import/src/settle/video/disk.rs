//! What the settle of a video reads and changes on disk, inside the roots of its
//! media: its copies, their names in the title's folder and what a move leaves
//! behind.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cider_core::{MediaType, QualityTier};

use crate::error::ImportError;
use crate::fs::delete::Duplicate;
use crate::fs::moves::{Move, PendingReplacement};
use crate::fs::{self, FileIdentity};
use crate::landing;
use crate::place::{self, Destination, TitleFolder, TitleLevel};
use crate::settle::{self, Claim, SlotCopy};

pub struct Staged {
    pub target: Target,
    pub pending: Vec<PendingReplacement>,
}

pub struct Target {
    pub path: PathBuf,
    // The replaced file that holds the name, renamed over once its row is gone.
    pub over: Option<FileIdentity>,
}

impl Target {
    pub async fn at(path: PathBuf, replaced: Option<&Path>) -> Result<Option<Self>, ImportError> {
        Ok(match fs::identity(&path).await? {
            None => Some(Self { path, over: None }),
            Some(held) if replaced == Some(path.as_path()) => Some(Self {
                path,
                over: Some(held),
            }),
            Some(_) => None,
        })
    }
}

pub struct Disk {
    pub media: MediaType,
    pub roots: Vec<PathBuf>,
    pub home: Option<TitleFolder>,
}

impl Disk {
    pub fn in_home(&self, path: &Path) -> bool {
        self.home.is_some() && TitleFolder::of(self.media, path, &self.roots) == self.home
    }

    pub async fn copy(
        &self,
        path: &Path,
        recorded: Option<QualityTier>,
    ) -> Result<Option<SlotCopy>, ImportError> {
        if !fs::exists(path).await? {
            return Ok(None);
        }
        let size = landing::file_size(path).await?;
        let length = settle::media_length(path).await.unwrap_or_else(|err| {
            tracing::warn!(path = %path.display(), error = %err, "a video's length could not be read; it is kept as its own content");
            None
        });
        Ok(Some(SlotCopy {
            path: path.to_path_buf(),
            tier: settle::effective_tier(recorded, path),
            length,
            audio: None,
            claim: Claim::Video,
            recording: None,
            in_title_folder: self.in_home(path),
            size,
            at_slot_length: false,
            image_of_slot: false,
            heard: BTreeMap::new(),
        }))
    }

    pub fn destination(&self, scheme_path: &Path, siblings: &[PathBuf]) -> Option<PathBuf> {
        let home = self.home.clone()?;
        match self.media {
            MediaType::Tv => Destination::for_episode(home, siblings, scheme_path),
            MediaType::Movies | MediaType::Music => Destination::in_home(home, scheme_path),
        }
        .inspect_err(|path| {
            tracing::debug!(path = %path.display(), "no destination: the name is too long or names no file");
        })
        .ok()
        .map(|destination| destination.path().to_path_buf())
    }

    pub async fn stage(&self, from: &Path, target: &Target) -> Option<Vec<PendingReplacement>> {
        let staged = Move::new(from.to_path_buf(), target.path.clone());
        let staged = match target.over {
            Some(replaced) => staged.replacing(replaced),
            None => staged,
        };
        fs::moves::stage_moves(self.roots.clone(), vec![staged])
            .await
            .inspect_err(|err| {
                tracing::warn!(path = %from.display(), error = %err, "a kept copy stays where it is: it could not be placed");
            })
            .ok()
    }

    pub async fn delete_copy(&self, copy: &Path, kept: &Path) -> bool {
        let duplicate = Duplicate {
            copy: copy.to_path_buf(),
            kept: kept.to_path_buf(),
        };
        fs::delete::delete_copy_within_roots(self.roots.clone(), duplicate)
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(copy = %copy.display(), error = %err, "a copy stays: it could not be deleted");
                false
            })
    }

    // Disk follows the transaction; a failed clean-up leaves an extra name for
    // the next pass, never a lost file, so it is only logged.
    pub async fn unlink(&self, old: &Path, kept: &Path) -> bool {
        let unlinked = self.delete_copy(old, kept).await;
        if !unlinked {
            tracing::warn!(path = %old.display(), "a settled file's old name stays");
        }
        unlinked
    }

    pub async fn subtitles_follow(&self, from: &Path, to: &Path) -> bool {
        fs::subtitles::move_subtitles(self.roots.clone(), from.to_path_buf(), to.to_path_buf())
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(path = %from.display(), error = %err, "a subtitle of a settled video stays");
                false
            })
    }

    // Before the step that replaces `video` or takes its name, which can still
    // fail: cider makes a text again, a wrong one beside a film stays for good.
    pub async fn drop_own_subtitles(&self, video: &Path) {
        let videos = vec![video.to_path_buf()];
        if let Err(err) = fs::own_subtitles::drop_own_subtitles(self.roots.clone(), videos).await {
            tracing::warn!(path = %video.display(), error = %err, "a subtitle cider made of an earlier video of this name stays");
        }
    }

    pub async fn drop_orphaned_subtitles(&self, video: &Path) {
        let videos = vec![video.to_path_buf()];
        if let Err(err) =
            fs::own_subtitles::drop_orphaned_subtitles(self.roots.clone(), videos).await
        {
            tracing::warn!(path = %video.display(), error = %err, "a subtitle cider made of a deleted copy stays");
        }
    }

    pub async fn finish_move(&self, from: &Path, to: &Path) -> bool {
        self.unlink(from, to).await && self.subtitles_follow(from, to).await
    }

    pub async fn undo(&self, from: &Path, staged: Option<Staged>) {
        let Some(Staged { target, pending }) = staged else {
            return;
        };
        if let Err(err) = fs::moves::discard_replacements(pending).await {
            tracing::warn!(path = %target.path.display(), error = %err, "a staged copy stays for the orphan sweep");
        }
        if target.over.is_none() {
            self.unlink(&target.path, from).await;
        }
    }

    pub async fn prune(&self, gone: &[&Path]) {
        let Some(home) = &self.home else {
            return;
        };
        let emptied = place::emptied_folders(TitleLevel::of_file(self.media), &self.roots, gone);
        if let Err(err) =
            fs::prune::prune_emptied_folders(self.roots.clone(), home.path().to_path_buf(), emptied)
                .await
        {
            tracing::warn!(error = %err, "a folder the settle emptied stays");
        }
    }
}
