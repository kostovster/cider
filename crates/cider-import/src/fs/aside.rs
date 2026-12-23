//! A second name beside a library file, which no walk reads as media.

use std::io;
use std::path::{Path, PathBuf};

use super::roots::{self, ReachableRoot};
use super::{self as fs, FileOpError};

// No cider walk or media server reads a file of this ending as audio.
const SET_ASIDE_SUFFIX: &str = ".set-aside";

const SET_ASIDE_COUNTERS: usize = 99;

/// Link the library file `path` inside `roots` under a name aside beside it.
///
/// The name is `<name>.set-aside`, else `<stem> (N).<ext>.set-aside`: the
/// first no other file holds; one that already links the file is its name.
///
/// # Errors
/// [`FileOpError::OutsideLibrary`] when `path` lies in no root;
/// [`FileOpError::DestinationExists`] when every name is taken;
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when the link fails.
pub async fn link_aside(roots: Vec<PathBuf>, path: PathBuf) -> Result<PathBuf, FileOpError> {
    fs::blocking(&path.clone(), move || link_aside_blocking(roots, &path)).await
}

fn link_aside_blocking(roots: Vec<PathBuf>, path: &Path) -> Result<PathBuf, FileOpError> {
    let reachable: Vec<ReachableRoot> = roots
        .into_iter()
        .filter_map(roots::reachable_root_blocking)
        .collect();
    let target =
        roots::target_within_blocking(&reachable, path)?.ok_or_else(|| FileOpError::Io {
            path: path.display().to_string(),
            source: io::Error::from(io::ErrorKind::NotFound),
        })?;
    for counter in 0..=SET_ASIDE_COUNTERS {
        let aside = aside_name(&target, counter);
        match std::fs::hard_link(&target, &aside) {
            Ok(()) => {
                tracing::info!(path = %target.display(), aside = %aside.display(), "linking a library file under a name aside");
                return Ok(aside);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                if links_one_file_blocking(&target, &aside)? {
                    return Ok(aside);
                }
            }
            Err(err) => return Err(FileOpError::from_io(&aside, err)),
        }
    }
    Err(fs::destination_exists(&aside_name(&target, 0)))
}

// Read without following a link: a symlink to the file is no second name of it.
fn links_one_file_blocking(a: &Path, b: &Path) -> Result<bool, FileOpError> {
    let (a, b) = (fs::identity_blocking(a)?, fs::identity_blocking(b)?);
    Ok(a.zip(b).is_some_and(|(a, b)| a.same_inode(b)))
}

fn aside_name(path: &Path, counter: usize) -> PathBuf {
    let name = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let numbered = match (counter, name.rsplit_once('.')) {
        (0, _) => name,
        (_, Some((stem, extension))) => format!("{stem} ({counter}).{extension}"),
        (_, None) => format!("{name} ({counter})"),
    };
    path.with_file_name(format!("{numbered}{SET_ASIDE_SUFFIX}"))
}

#[cfg(test)]
mod test;
