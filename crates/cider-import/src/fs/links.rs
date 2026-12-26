//! Giving a library file a second name by a hard link, never by a copy.

use std::io;
use std::path::{Path, PathBuf};

use super::roots::ReachableRoots;
use super::{self as fs, FileOpError, names};

/// A name that links the file, and the folders made to hold it, topmost first;
/// `None` when the name linked the file before.
#[derive(Debug, PartialEq, Eq)]
pub struct Linked {
    pub made: Option<Vec<PathBuf>>,
}

/// Why a file got no second name; it and every other file are as they were.
#[derive(Debug, thiserror::Error)]
pub enum LinkRefusal {
    #[error("the file to link is gone")]
    SourceGone,
    #[error("the file to link is no regular file")]
    SourceNotAFile,
    #[error("another file holds the name")]
    NameHeld,
    #[error("the disk refuses the link")]
    Refused(#[from] FileOpError),
}

/// Link the file `from` under the name `to` inside `roots`, making the folders
/// it needs; a second name already linking the file stands.
///
/// # Errors
/// [`LinkRefusal`], with no name and no folder left behind; `to` spelling the
/// name `from` in another way is one the disk refuses.
pub async fn link(roots: Vec<PathBuf>, from: PathBuf, to: PathBuf) -> Result<Linked, LinkRefusal> {
    fs::blocking(&to.clone(), move || link_blocking(roots, &from, &to)).await
}

fn link_blocking(roots: Vec<PathBuf>, from: &Path, to: &Path) -> Result<Linked, LinkRefusal> {
    ReachableRoots::resolve_blocking(roots).destination_blocking(to)?;
    let source = fs::identity_blocking(from)?.ok_or(LinkRefusal::SourceGone)?;
    if !source.is_regular_file() {
        return Err(LinkRefusal::SourceNotAFile);
    }
    match fs::identity_blocking(to)? {
        Some(standing) if standing.same_inode(source) => names::are_two_blocking(from, to)?
            .then_some(Linked { made: None })
            .ok_or_else(|| LinkRefusal::Refused(fs::destination_exists(to))),
        Some(_other) => Err(LinkRefusal::NameHeld),
        None => {
            tracing::info!(from = %from.display(), to = %to.display(), "linking a library file under its new name");
            let made = make_folders_blocking(to)?;
            match std::fs::hard_link(from, to) {
                Ok(()) => Ok(Linked { made: Some(made) }),
                Err(err) => {
                    unmake_blocking(&made);
                    Err(match err.kind() {
                        io::ErrorKind::AlreadyExists => LinkRefusal::NameHeld,
                        _ => LinkRefusal::Refused(FileOpError::from_io(to, err)),
                    })
                }
            }
        }
    }
}

fn make_folders_blocking(file: &Path) -> Result<Vec<PathBuf>, FileOpError> {
    let mut missing: Vec<&Path> = file
        .ancestors()
        .skip(1)
        .take_while(|folder| !folder.exists())
        .collect();
    missing.reverse();
    let mut made = Vec::with_capacity(missing.len());
    for folder in missing {
        if let Err(err) = std::fs::create_dir(folder) {
            unmake_blocking(&made);
            return Err(FileOpError::from_io(folder, err));
        }
        made.push(folder.to_path_buf());
    }
    Ok(made)
}

// `remove_dir` takes no folder that holds anything.
fn unmake_blocking(made: &[PathBuf]) {
    for folder in made.iter().rev() {
        if let Err(err) = std::fs::remove_dir(folder) {
            tracing::warn!(folder = %folder.display(), error = %err, "a folder made for a refused name stays");
            break;
        }
    }
}

/// Bring the names `folder` holds now onto the disk for good, so that a power
/// cut takes none of them back; the name of the folder itself is one of the
/// folder above.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when the disk
/// refuses, [`FileOpError::Task`] when the blocking task did not complete.
pub async fn sync_folder(folder: PathBuf) -> Result<(), FileOpError> {
    fs::blocking(&folder.clone(), move || sync_folder_blocking(&folder)).await
}

fn sync_folder_blocking(folder: &Path) -> Result<(), FileOpError> {
    std::fs::File::open(folder)
        .and_then(|opened| opened.sync_all())
        .map_err(|err| FileOpError::from_io(folder, err))
}

#[cfg(test)]
mod test;
