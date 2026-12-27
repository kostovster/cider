//! Deleting library files, only inside the roots, and a copy only while the
//! file it copies stands.

use std::error::Error as _;
use std::io;
use std::path::{Path, PathBuf};

use super::roots::ReachableRoots;
use super::{self as fs, FileIdentity, FileOpError, compare, names};

/// A library file to delete as a copy, and the file its content stays in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Duplicate {
    pub copy: PathBuf,
    pub kept: PathBuf,
}

/// Delete each library file in `paths`, all of them only when every one lies in
/// one of the library `roots`.
///
/// A file lies in a root when its folder resolves under that root; a symlinked
/// file is unlinked, never followed. A file whose folder is gone counts as
/// deleted when its path names a root that resolves.
///
/// # Errors
/// [`FileOpError::OutsideLibrary`] for the first file not in a root, before any
/// file is removed; [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] for
/// the first removal that fails, the files already removed staying gone.
pub async fn delete_within_roots(
    roots: Vec<PathBuf>,
    paths: Vec<PathBuf>,
) -> Result<(), FileOpError> {
    let Some(context) = paths.first().cloned() else {
        return Ok(());
    };
    fs::blocking(&context, move || {
        delete_within_roots_blocking(roots, &paths)
    })
    .await
}

/// Delete the duplicate's copy inside `roots`; `false`, deleting nothing,
/// unless its kept file is a regular file, non-empty or the copy's own under
/// another name, and the copy another regular file.
///
/// # Errors
/// [`FileOpError::OutsideLibrary`] when the copy lies in no root;
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when removal fails.
pub async fn delete_copy_within_roots(
    roots: Vec<PathBuf>,
    duplicate: Duplicate,
) -> Result<bool, FileOpError> {
    fs::blocking(&duplicate.copy.clone(), move || {
        delete_beside_kept_blocking(roots, &duplicate, Doomed::Copy)
    })
    .await
}

/// Delete the library name `name` inside `roots` while it and `kept` are two
/// names of one regular file; `false`, deleting nothing, otherwise, one name
/// spelled twice included.
///
/// # Errors
/// [`FileOpError::OutsideLibrary`] when `name` lies in no root;
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when a read or the
/// removal fails.
pub async fn delete_second_name(
    roots: Vec<PathBuf>,
    name: PathBuf,
    kept: PathBuf,
) -> Result<bool, FileOpError> {
    fs::blocking(&name.clone(), move || {
        let second = Duplicate { copy: name, kept };
        delete_twin_blocking(roots, &second, |_copy, _kept| Ok(false))
    })
    .await
}

/// Delete the duplicate's copy inside `roots` while it and its kept file are two
/// names of one regular file, or two files holding the same bytes or none;
/// `false`, deleting nothing, otherwise, one name spelled twice included.
///
/// # Errors
/// [`FileOpError::OutsideLibrary`] when the copy lies in no root;
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when a read or the
/// removal fails.
pub async fn delete_equal_copy(
    roots: Vec<PathBuf>,
    duplicate: Duplicate,
) -> Result<bool, FileOpError> {
    fs::blocking(&duplicate.copy.clone(), move || {
        delete_twin_blocking(roots, &duplicate, compare::same_bytes_blocking)
    })
    .await
}

/// Delete the partial download `partial.copy` inside `roots`.
///
/// `false`, deleting nothing, unless `partial.kept` is a non-empty regular
/// file and the partial another regular file.
///
/// # Errors
/// [`FileOpError::OutsideLibrary`] when the partial lies in no root;
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when removal fails.
pub async fn delete_partial_within_roots(
    roots: Vec<PathBuf>,
    partial: Duplicate,
) -> Result<bool, FileOpError> {
    fs::blocking(&partial.copy.clone(), move || {
        delete_beside_kept_blocking(roots, &partial, Doomed::Partial)
    })
    .await
}

fn delete_within_roots_blocking(roots: Vec<PathBuf>, paths: &[PathBuf]) -> Result<(), FileOpError> {
    let roots = ReachableRoots::resolve_blocking(roots);
    let targets = paths
        .iter()
        .map(|path| roots.target_blocking(path))
        .collect::<Result<Vec<_>, _>>()?;
    targets.into_iter().flatten().try_for_each(|target| {
        tracing::info!(path = %target.display(), "deleting a library file from disk");
        delete_blocking(&target)
    })
}

#[derive(Debug, Clone, Copy)]
enum Doomed {
    Copy,
    Partial,
}

impl Doomed {
    fn stays(self, doomed: &Path, kept: &Path, refusal: &CopyRefusal) {
        let cause = refusal.source().map(ToString::to_string);
        match self {
            Self::Copy => {
                tracing::warn!(copy = %doomed.display(), kept = %kept.display(), reason = %refusal, cause = ?cause, "a copy stays");
            }
            Self::Partial => {
                tracing::warn!(partial = %doomed.display(), kept = %kept.display(), reason = %refusal, cause = ?cause, "an unreadable partial download stays");
            }
        }
    }

    fn deleting(self, target: &Path, kept: &Path) {
        match self {
            Self::Copy => {
                tracing::info!(copy = %target.display(), kept = %kept.display(), "deleting a copy of a library file from disk");
            }
            Self::Partial => {
                tracing::info!(partial = %target.display(), kept = %kept.display(), "deleting an unreadable partial download from disk");
            }
        }
    }
}

// Both files are probed right before the unlink, so an unmounted or emptied
// library never loses the copy that is left.
fn delete_beside_kept_blocking(
    roots: Vec<PathBuf>,
    duplicate: &Duplicate,
    doomed: Doomed,
) -> Result<bool, FileOpError> {
    let Duplicate { copy, kept } = duplicate;
    if let Err(refusal) = copy_stands_apart_blocking(copy, kept) {
        doomed.stays(copy, kept, &refusal);
        return Ok(false);
    }
    ReachableRoots::resolve_blocking(roots)
        .target_blocking(copy)
        .and_then(|target| {
            target.map_or(Ok(false), |target| {
                doomed.deleting(&target, kept);
                delete_blocking(&target).map(|()| true)
            })
        })
}

#[derive(Debug, thiserror::Error)]
enum CopyRefusal {
    #[error("the kept file does not stat")]
    KeptUnreadable(#[source] io::Error),
    #[error("the kept file is not a regular file holding bytes")]
    KeptNotStanding,
    #[error("the file to delete does not stat")]
    CopyUnreadable(#[source] io::Error),
    #[error("the file to delete is not a regular file")]
    CopyNotAFile,
    #[error("the file to delete is the kept file's only name")]
    SoleName,
    #[error("the two names do not read")]
    NamesUnreadable(#[source] FileOpError),
    #[error("the file to delete is the kept file itself")]
    Itself,
}

fn copy_stands_apart_blocking(copy: &Path, kept: &Path) -> Result<(), CopyRefusal> {
    let kept_meta = std::fs::metadata(kept).map_err(CopyRefusal::KeptUnreadable)?;
    let copy_meta = std::fs::symlink_metadata(copy).map_err(CopyRefusal::CopyUnreadable)?;
    let (kept_id, copy_id) = (FileIdentity::of(&kept_meta), FileIdentity::of(&copy_meta));
    let one_file = kept_id.same_inode(copy_id);
    // An empty file says nothing of another one, only of itself.
    if !kept_meta.is_file() || (kept_meta.len() == 0 && !one_file) {
        return Err(CopyRefusal::KeptNotStanding);
    }
    if !copy_meta.is_file() {
        return Err(CopyRefusal::CopyNotAFile);
    }
    if one_file && !kept_id.is_shared() {
        return Err(CopyRefusal::SoleName);
    }
    if one_file && !names::are_two_blocking(copy, kept).map_err(CopyRefusal::NamesUnreadable)? {
        return Err(CopyRefusal::Itself);
    }
    Ok(())
}

// `equal` is asked of two files, never of two names of one.
fn delete_twin_blocking<E>(
    roots: Vec<PathBuf>,
    Duplicate { copy, kept }: &Duplicate,
    equal: E,
) -> Result<bool, FileOpError>
where
    E: FnOnce(&Path, &Path) -> Result<bool, FileOpError>,
{
    let (Some(copy_id), Some(kept_id)) =
        (fs::identity_blocking(copy)?, fs::identity_blocking(kept)?)
    else {
        return Ok(false);
    };
    let twins = copy_id.is_regular_file()
        && kept_id.is_regular_file()
        && if copy_id.same_inode(kept_id) {
            copy_id.is_shared() && names::are_two_blocking(copy, kept)?
        } else {
            equal(copy, kept)?
        };
    if !twins {
        return Ok(false);
    }
    let Some(target) = ReachableRoots::resolve_blocking(roots).target_blocking(copy)? else {
        return Ok(false);
    };
    // Whoever wrote a name anew while the two were judged keeps that file.
    let still = |name: &Path, judged: FileIdentity| {
        fs::identity_blocking(name)
            .map(|now| now.is_some_and(|standing| standing.same_inode(judged)))
    };
    if !(still(kept, kept_id)? && still(&target, copy_id)?) {
        return Ok(false);
    }
    Doomed::Copy.deleting(&target, kept);
    delete_blocking(&target).map(|()| true)
}

pub(super) fn delete_blocking(path: &Path) -> Result<(), FileOpError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(FileOpError::from_io(path, err)),
    }
}

#[cfg(test)]
mod test;
