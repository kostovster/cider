//! Landing one file: linked or copied to a staged name beside its final one,
//! which a rename then gives it.

use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{self as fs, FileOpError, temp_name};

// A file's stamp: a copy's source stamped before and after the copy, a replaced
// file at staging and at its commit; any change means a writer came between.
// The size and time catch an inode number reused by a newer file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileStamp {
    pub(super) len: u64,
    modified: Option<SystemTime>,
    dev: u64,
    ino: u64,
}

// Whether a cross-device copy must find its source unchanged once it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CopyCheck {
    Unchecked,
    SourceUnchanged,
}

// Private to this module: the cleanup in its `Drop` is blocking `unlink(2)` work, so the handle must never be visible to async code that could drop it on a tokio worker thread.
#[derive(Debug)]
struct StagedRelease {
    items: Vec<(PathBuf, PathBuf)>,
    committed: bool,
}

impl StagedRelease {
    #[cfg(test)]
    fn staged_paths(&self) -> &[(PathBuf, PathBuf)] {
        &self.items
    }

    // Each `rename` is per-file atomic, but the set is not transactional.
    fn commit_blocking(mut self) -> Result<(), FileOpError> {
        self.committed = true;
        for index in 0..self.items.len() {
            let (tmp, dst_final) = &self.items[index];
            if let Err(err) = commit_blocking(tmp, dst_final) {
                // The current and all later `.tmp` files are still un-renamed;
                // remove them so the failed commit leaves no orphans behind.
                for (orphan_tmp, _) in &self.items[index..] {
                    let _ = std::fs::remove_file(orphan_tmp);
                }
                return Err(err);
            }
        }
        Ok(())
    }
}

impl Drop for StagedRelease {
    fn drop(&mut self) {
        if !self.committed {
            for (tmp, _) in &self.items {
                let _ = std::fs::remove_file(tmp);
            }
        }
    }
}

/// Stage every `(source, final)` pair in a release to its `.tmp` path and, once
/// all of them are staged, atomically commit each to its final path — the whole
/// two-phase release landing as ONE blocking task.
///
/// It is not split into an async
/// `stage_release_blocking` + an async `commit` because [`StagedRelease`]'s `Drop` guard
/// unlinks the `.tmp` files it created: handing that handle back to async code
/// would let an early return (a `?`, a cancelled future) run the cleanup on a
/// tokio worker thread.
///
/// A [`FileOpError::DestinationExists`] is returned rather than resolved.
///
/// # Errors
/// - [`FileOpError::DestinationExists`] when a final path is already occupied.
/// - the first [`FileOpError`] from staging or committing any file; `.tmp` files
///   for the un-landed remainder are removed before the error propagates.
/// - [`FileOpError::Task`] when the blocking task did not complete.
pub async fn stage_and_commit(items: Vec<(PathBuf, PathBuf)>) -> Result<(), FileOpError> {
    let context = items
        .first()
        .map_or_else(PathBuf::new, |(_src, dst_final)| dst_final.clone());
    fs::blocking(&context, move || {
        stage_release_blocking(&items).and_then(StagedRelease::commit_blocking)
    })
    .await
}

fn stage_release_blocking(items: &[(PathBuf, PathBuf)]) -> Result<StagedRelease, FileOpError> {
    let mut staged = StagedRelease {
        items: Vec::with_capacity(items.len()),
        committed: false,
    };
    for (src, dst_final) in items {
        let dst_tmp = temp_name::temp_path_for(dst_final);
        hardlink_or_copy_blocking(src, &dst_tmp, CopyCheck::Unchecked)?;
        staged.items.push((dst_tmp, dst_final.clone()));
    }
    Ok(staged)
}

// A cross-device fallback logs a `WARN` (it doubles disk usage and loses hardlink dedup) so the degradation is observable rather than silent.
pub(super) fn hardlink_or_copy_blocking(
    src: &Path,
    dst_tmp: &Path,
    check: CopyCheck,
) -> Result<(), FileOpError> {
    create_parent_blocking(dst_tmp)?;
    match std::fs::hard_link(src, dst_tmp) {
        Ok(()) => Ok(()),
        Err(err) if is_cross_device(&err) => {
            tracing::warn!(
                src = %src.display(),
                dst = %dst_tmp.display(),
                "cross-device link (EXDEV): source and library live on different filesystems, falling back to a full byte copy (2x disk, no hardlink dedup) — co-locate downloads and library on one mount to restore hardlinks",
            );
            match check {
                CopyCheck::Unchecked => copy_fallback_blocking(src, dst_tmp),
                CopyCheck::SourceUnchanged => file_stamp_blocking(src)
                    .and_then(|before| copy_unchanged_blocking(src, dst_tmp, &before)),
            }
        }
        Err(err) => Err(FileOpError::from_io(dst_tmp, err)),
    }
}

pub(super) fn create_parent_blocking(path: &Path) -> Result<(), FileOpError> {
    path.parent().map_or(Ok(()), |parent| {
        std::fs::create_dir_all(parent).map_err(|e| FileOpError::from_io(parent, e))
    })
}

pub(super) fn is_cross_device(err: &io::Error) -> bool {
    const EXDEV: i32 = 18;
    err.raw_os_error() == Some(EXDEV)
}

// A partial copy left by a mid-write failure is removed so a retry sees a clean slate.
fn copy_fallback_blocking(src: &Path, dst_tmp: &Path) -> Result<(), FileOpError> {
    match std::fs::copy(src, dst_tmp) {
        Ok(_bytes) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(dst_tmp);
            Err(FileOpError::from_io(dst_tmp, err))
        }
    }
}

// On the same filesystem the rename is atomic, so an observer (Plex) never sees a partial file.
pub(super) fn commit_blocking(dst_tmp: &Path, dst_final: &Path) -> Result<(), FileOpError> {
    if dst_final.exists() {
        return Err(FileOpError::DestinationExists {
            path: dst_final.display().to_string(),
        });
    }
    if let Some(parent) = dst_final.parent() {
        std::fs::create_dir_all(parent).map_err(|e| FileOpError::from_io(parent, e))?;
    }
    // Re-check after the directory create: a concurrent stager may have raced us
    // to the same final path. `rename` itself is not exclusive, so the explicit
    // existence guard above is the never-overwrite contract.
    if dst_final.exists() {
        return Err(FileOpError::DestinationExists {
            path: dst_final.display().to_string(),
        });
    }
    std::fs::rename(dst_tmp, dst_final).map_err(|e| FileOpError::from_io(dst_final, e))
}

// A staged file a failed step leaves; one already gone is fine.
pub(super) fn remove_staged_blocking(path: &Path) {
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != io::ErrorKind::NotFound
    {
        tracing::debug!(path = %path.display(), error = %err, "a staged file could not be removed; the orphan sweep reclaims it");
    }
}

pub(super) fn file_stamp_blocking(path: &Path) -> Result<FileStamp, FileOpError> {
    std::fs::metadata(path)
        .map(|meta| FileStamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            dev: meta.dev(),
            ino: meta.ino(),
        })
        .map_err(|err| FileOpError::from_io(path, err))
}

// `before` is the stamp taken right before the copy started.
pub(super) fn copy_unchanged_blocking(
    src: &Path,
    dst_tmp: &Path,
    before: &FileStamp,
) -> Result<(), FileOpError> {
    copy_fallback_blocking(src, dst_tmp)?;
    let unchanged = file_stamp_blocking(src).is_ok_and(|after| after == *before)
        && std::fs::metadata(dst_tmp).is_ok_and(|copy| copy.len() == before.len);
    if unchanged {
        Ok(())
    } else {
        remove_staged_blocking(dst_tmp);
        Err(FileOpError::SourceChanged {
            path: src.display().to_string(),
        })
    }
}

#[cfg(test)]
mod test;
