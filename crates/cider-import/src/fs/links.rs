//! Giving a library file a second name by a hard link, never by a copy.

use std::io;
use std::path::{Path, PathBuf};

use super::roots::ReachableRoots;
use super::{self as fs, FileOpError};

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
/// it needs; a name already linking the file stands.
///
/// # Errors
/// [`LinkRefusal`], with no name and no folder left behind.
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
        Some(standing) if standing.same_inode(source) => Ok(Linked { made: None }),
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

#[cfg(test)]
mod test;
