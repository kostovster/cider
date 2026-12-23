//! Placing library files at their destinations, a batch all or none; a file
//! that replaces another stays staged until its caller commits it.

use std::io;
use std::path::{Path, PathBuf};

use crate::music::tags::{self, RetagError, TitleTags};

use super::roots::{self, ReachableRoot};
use super::staging::{self, CopyCheck, FileStamp};
use super::{self as fs, FileIdentity, FileOpError, temp_name};

/// One file to place at a library path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    from: PathBuf,
    to: PathBuf,
    replaces: Option<FileIdentity>,
    retag: Option<TitleTags>,
}

impl Move {
    /// A move of `from` to `to`, a name no file may hold.
    #[must_use]
    pub const fn new(from: PathBuf, to: PathBuf) -> Self {
        Self {
            from,
            to,
            replaces: None,
            retag: None,
        }
    }

    /// The same move onto the file `replaced` that holds its destination.
    #[must_use]
    pub fn replacing(self, replaced: FileIdentity) -> Self {
        Self {
            replaces: Some(replaced),
            ..self
        }
    }

    /// The same move landing a copy of a FLAC, MPEG or MP4 file tagged with
    /// `tags`, whose audio must stay the source's.
    #[must_use]
    pub fn retagged(self, tags: TitleTags) -> Self {
        Self {
            retag: Some(tags),
            ..self
        }
    }
}

/// A staged copy waiting to take the name of the file it replaces; one neither
/// committed nor discarded is left for the orphan sweep.
#[derive(Debug, PartialEq, Eq)]
pub struct PendingReplacement {
    tmp: PathBuf,
    to: PathBuf,
    size_bytes: u64,
    replaced: FileStamp,
}

impl PendingReplacement {
    /// Whether the staged copy takes the name `path`.
    #[must_use]
    pub fn lands_at(&self, path: &Path) -> bool {
        self.to == path
    }

    #[must_use]
    pub const fn size_bytes(&self) -> u64 {
        self.size_bytes
    }
}

// Like `StagedRelease`, its `Drop` unlinks, so it never leaves the pool closure.
#[derive(Debug)]
struct StagedMoves {
    items: Vec<(PathBuf, PathBuf, Option<FileStamp>)>,
    committed: bool,
}

impl StagedMoves {
    // All or none: a failed rename removes every name this batch already took,
    // whose sources still hold the files.
    fn commit_blocking(mut self) -> Result<Vec<PendingReplacement>, FileOpError> {
        let staged_sizes = self
            .items
            .iter()
            .filter(|(_tmp, _to, replaced)| replaced.is_some())
            .map(|(tmp, _to, _replaced)| staging::file_stamp_blocking(tmp).map(|staged| staged.len))
            .collect::<Result<Vec<u64>, _>>()?;
        self.committed = true;
        let (fresh, replacing): (Vec<_>, Vec<_>) = std::mem::take(&mut self.items)
            .into_iter()
            .partition(|(_tmp, _to, replaced)| replaced.is_none());
        let pending: Vec<PendingReplacement> = replacing
            .into_iter()
            .zip(staged_sizes)
            .filter_map(|((tmp, to, replaced), size_bytes)| {
                replaced.map(|replaced| PendingReplacement {
                    tmp,
                    to,
                    size_bytes,
                    replaced,
                })
            })
            .collect();
        let mut landed = Vec::new();
        let outcome = fresh.iter().try_for_each(|(tmp, to, _replaced)| {
            staging::commit_blocking(tmp, to).map(|()| landed.push(to))
        });
        match outcome {
            Ok(()) => Ok(pending),
            Err(err) => {
                for (tmp, _to, _replaced) in &fresh {
                    staging::remove_staged_blocking(tmp);
                }
                for to in landed {
                    tracing::info!(path = %to.display(), "removing a moved file its failed batch had landed");
                    if let Err(err) = std::fs::remove_file(to) {
                        tracing::warn!(path = %to.display(), error = %err, "a moved file of a failed batch stays, a copy of its source");
                    }
                }
                discard_replacements_blocking(&pending);
                Err(err)
            }
        }
    }
}

impl Drop for StagedMoves {
    fn drop(&mut self) {
        if !self.committed {
            for (tmp, _, _) in &self.items {
                let _ = std::fs::remove_file(tmp);
            }
        }
    }
}

/// Place every move's file at its destination, hardlinked or copied, never over
/// another file, all or none; a move onto the file it replaces comes back
/// staged.
///
/// # Errors
/// `OutsideLibrary` or `DestinationExists` (one repeated in the batch too)
/// before anything is staged; `SourceChanged` or `Retag` for a refused copy;
/// any other first failure. A failed call leaves no copy and no new name.
pub async fn stage_moves(
    roots: Vec<PathBuf>,
    moves: Vec<Move>,
) -> Result<Vec<PendingReplacement>, FileOpError> {
    let Some(context) = moves.first().map(|first| first.to.clone()) else {
        return Ok(Vec::new());
    };
    fs::blocking(&context, move || stage_moves_blocking(roots, &moves)).await
}

/// Rename each staged replacement over the file it replaces, or onto its
/// destination when that file is gone.
///
/// # Errors
/// [`FileOpError::DestinationExists`] when another file now holds a
/// destination, which is kept; the first failed rename. The replacements not
/// committed are removed.
pub async fn commit_replacements(pending: Vec<PendingReplacement>) -> Result<(), FileOpError> {
    let Some(context) = pending.first().map(|first| first.to.clone()) else {
        return Ok(());
    };
    fs::blocking(&context, move || commit_replacements_blocking(pending)).await
}

/// Remove each staged replacement, keeping the files they would replace.
///
/// # Errors
/// [`FileOpError::Task`] when the blocking task did not complete.
pub async fn discard_replacements(pending: Vec<PendingReplacement>) -> Result<(), FileOpError> {
    let Some(context) = pending.first().map(|first| first.tmp.clone()) else {
        return Ok(());
    };
    fs::blocking(&context, move || {
        discard_replacements_blocking(&pending);
        Ok(())
    })
    .await
}

fn stage_moves_blocking(
    roots: Vec<PathBuf>,
    moves: &[Move],
) -> Result<Vec<PendingReplacement>, FileOpError> {
    let reachable: Vec<ReachableRoot> = roots
        .into_iter()
        .filter_map(roots::reachable_root_blocking)
        .collect();
    let replaced = moves
        .iter()
        .enumerate()
        .map(|(index, each)| {
            let repeated = moves[..index].iter().any(|earlier| earlier.to == each.to);
            (!repeated)
                .then_some(())
                .ok_or_else(|| fs::destination_exists(&each.to))
                .and_then(|()| roots::destination_within_blocking(&reachable, &each.to))
                .and_then(|()| standing_replacement_blocking(each))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut staged = StagedMoves {
        items: Vec::with_capacity(moves.len()),
        committed: false,
    };
    moves
        .iter()
        .zip(replaced)
        .try_for_each(|(each, replaced)| {
            stage_move_blocking(each).map(|tmp| staged.items.push((tmp, each.to.clone(), replaced)))
        })?;
    staged.commit_blocking()
}

// The staged copy's path.
fn stage_move_blocking(each: &Move) -> Result<PathBuf, FileOpError> {
    tracing::info!(from = %each.from.display(), to = %each.to.display(), retagged = each.retag.is_some(), "placing a file in its title folder");
    let tmp = temp_name::temp_path_for(&each.to);
    each.retag
        .as_ref()
        .map_or_else(
            || staging::hardlink_or_copy_blocking(&each.from, &tmp, CopyCheck::SourceUnchanged),
            |tags| {
                stage_retagged_blocking(&each.from, &tmp, |copy| {
                    tags::write_title_tags_blocking(copy, tags)
                })
            },
        )
        .map(|()| tmp)
}

// The stamp of the file a move may replace, when it still holds the
// destination; any other file there refuses the move.
fn standing_replacement_blocking(each: &Move) -> Result<Option<FileStamp>, FileOpError> {
    match (fs::identity_blocking(&each.to)?, each.replaces) {
        (None, _) => Ok(None),
        (Some(standing), Some(replaced)) if standing.same_inode(replaced) => {
            staging::file_stamp_blocking(&each.to).map(Some)
        }
        (Some(_), _) => Err(fs::destination_exists(&each.to)),
    }
}

// Always a copy: the tags are written only into this private inode, never into
// one a download or another library name still links.
fn stage_retagged_blocking<E>(src: &Path, dst_tmp: &Path, edit: E) -> Result<(), FileOpError>
where
    E: FnOnce(&Path) -> Result<bool, RetagError>,
{
    staging::create_parent_blocking(dst_tmp)?;
    staging::file_stamp_blocking(src)
        .and_then(|before| staging::copy_unchanged_blocking(src, dst_tmp, &before))?;
    debug_assert!(
        fs::identity_blocking(dst_tmp).is_ok_and(|copy| copy.is_some_and(|copy| !copy.is_shared())),
        "postcondition: the copy is the only name of its inode",
    );
    edit(dst_tmp)
        .and_then(|_rewritten| tags::verify_audio_blocking(src, dst_tmp))
        .map_err(|source| {
            staging::remove_staged_blocking(dst_tmp);
            FileOpError::Retag {
                path: src.display().to_string(),
                source: Box::new(source),
            }
        })
}

fn commit_replacements_blocking(pending: Vec<PendingReplacement>) -> Result<(), FileOpError> {
    let mut pending = pending.into_iter();
    let outcome = pending.by_ref().try_for_each(|each| {
        commit_replacement_blocking(&each)
            .inspect_err(|_err| staging::remove_staged_blocking(&each.tmp))
    });
    discard_replacements_blocking(&pending.collect::<Vec<_>>());
    outcome
}

fn commit_replacement_blocking(each: &PendingReplacement) -> Result<(), FileOpError> {
    let standing = match staging::file_stamp_blocking(&each.to) {
        Ok(stamp) => Ok(Some(stamp)),
        Err(FileOpError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }?;
    match standing {
        Some(standing) if standing != each.replaced => Err(fs::destination_exists(&each.to)),
        _ => {
            tracing::info!(path = %each.to.display(), "replacing a library file with its staged copy");
            std::fs::rename(&each.tmp, &each.to).map_err(|e| FileOpError::from_io(&each.to, e))
        }
    }
}

fn discard_replacements_blocking(pending: &[PendingReplacement]) {
    for each in pending {
        staging::remove_staged_blocking(&each.tmp);
    }
}

#[cfg(test)]
mod test;
