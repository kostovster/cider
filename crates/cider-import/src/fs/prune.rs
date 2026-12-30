//! Removing the library folders a move or a delete emptied.

use std::ffi::OsStr;
use std::fs::DirEntry;
use std::io;
use std::path::{Path, PathBuf};

use cider_core::AudioFormat;

use super::leftover::{self, Leftover};
use super::roots::ReachableRoots;
use super::{self as fs, FileOpError, delete};
use crate::subtitles::SubtitleName;

// Plex reads it beside the media it names, so a prune never deletes or moves it.
const PLEXMATCH: &str = ".plexmatch";

// Audio cider does not import still keeps its folder from a prune.
const UNIMPORTED_AUDIO_EXTENSIONS: [&str; 6] = ["ape", "wv", "aif", "aiff", "dsf", "dff"];

const SYSTEM_FILES: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

/// A folder cider emptied, and the topmost folder holding it that a prune may
/// remove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptiedFolder {
    folder: PathBuf,
    top: PathBuf,
}

impl EmptiedFolder {
    /// `folder`, which `top` holds or is.
    #[must_use]
    pub fn new(folder: PathBuf, top: PathBuf) -> Self {
        debug_assert!(folder.starts_with(&top), "precondition: top holds folder");
        Self { folder, top }
    }
}

/// Remove each emptied folder and those above it up to its top.
///
/// One goes while it holds no media file, subfolder or `.plexmatch`: a subtitle
/// cider made goes with it, any other leftover goes when `home` holds its bytes
/// under its name, else moves into a free name there. Any other file, an
/// unreadable entry, a root or `home` keeps it.
///
/// # Errors
/// The first delete, move or folder removal that fails.
pub async fn prune_emptied_folders(
    roots: Vec<PathBuf>,
    home: PathBuf,
    emptied: Vec<EmptiedFolder>,
) -> Result<(), FileOpError> {
    fs::blocking(&home.clone(), move || {
        prune_emptied_folders_blocking(roots, &home, &emptied)
    })
    .await
}

/// Remove each emptied folder and those above it up to its top while it holds
/// nothing at all; a root keeps it.
///
/// # Errors
/// The first folder removal that fails.
pub async fn prune_empty_folders(
    roots: Vec<PathBuf>,
    emptied: Vec<EmptiedFolder>,
) -> Result<(), FileOpError> {
    let Some(context) = emptied.first().map(|each| each.top.clone()) else {
        return Ok(());
    };
    fs::blocking(&context, move || {
        let roots = ReachableRoots::resolve_blocking(roots);
        emptied
            .iter()
            .try_for_each(|each| prune_upwards_blocking(&roots, None, each))
    })
    .await
}

fn prune_emptied_folders_blocking(
    roots: Vec<PathBuf>,
    home: &Path,
    emptied: &[EmptiedFolder],
) -> Result<(), FileOpError> {
    let roots = ReachableRoots::resolve_blocking(roots);
    match std::fs::canonicalize(home) {
        Ok(home) => emptied
            .iter()
            .try_for_each(|each| prune_upwards_blocking(&roots, Some(&home), each)),
        Err(err) => {
            tracing::warn!(home = %home.display(), error = %err, "the title folder cannot be resolved; no emptied folder is pruned");
            Ok(())
        }
    }
}

// From the emptied folder up to its top, until one is kept; with no `home`
// a folder goes only while it holds nothing.
fn prune_upwards_blocking(
    roots: &ReachableRoots,
    home: Option<&Path>,
    emptied: &EmptiedFolder,
) -> Result<(), FileOpError> {
    emptied
        .folder
        .ancestors()
        .take_while(|folder| folder.starts_with(&emptied.top))
        .try_fold(true, |removed, folder| {
            if removed {
                prune_folder_blocking(roots, home, folder)
            } else {
                Ok(false)
            }
        })
        .map(|_removed| ())
}

// `true` when the folder is gone afterwards.
fn prune_folder_blocking(
    roots: &ReachableRoots,
    home: Option<&Path>,
    folder: &Path,
) -> Result<bool, FileOpError> {
    match std::fs::canonicalize(folder) {
        Ok(resolved) => prune_resolved_blocking(roots, home, &resolved),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(err) => {
            tracing::info!(folder = %folder.display(), error = %err, "an emptied library folder cannot be resolved and is kept");
            Ok(false)
        }
    }
}

fn prune_resolved_blocking(
    roots: &ReachableRoots,
    home: Option<&Path>,
    resolved: &Path,
) -> Result<bool, FileOpError> {
    let prunable = roots.may_prune(resolved) && home.is_none_or(|home| !home.starts_with(resolved));
    prunable
        .then(|| leftovers_blocking(resolved, home))
        .flatten()
        .map_or_else(
            || {
                tracing::info!(folder = %resolved.display(), "an emptied library folder is kept");
                Ok(false)
            },
            |leftovers| {
                leftovers
                    .iter()
                    .try_for_each(leftover::settle_leftover_blocking)
                    .and_then(|()| {
                        tracing::info!(folder = %resolved.display(), "removing an emptied library folder");
                        std::fs::remove_dir(resolved)
                            .map_err(|err| FileOpError::from_io(resolved, err))
                    })
                    .map(|()| true)
            },
        )
}

// `None` when anything in the folder keeps it.
fn leftovers_blocking(folder: &Path, home: Option<&Path>) -> Option<Vec<Leftover>> {
    let unreadable = |err: &io::Error| {
        tracing::info!(folder = %folder.display(), error = %err, "an entry of an emptied folder cannot be read");
    };
    std::fs::read_dir(folder)
        .inspect_err(unreadable)
        .ok()?
        .map(|entry| {
            entry
                .inspect_err(unreadable)
                .ok()
                .and_then(|entry| entry_leftover_blocking(&entry, home, unreadable))
        })
        .collect()
}

// With no `home`, every entry keeps the folder.
fn entry_leftover_blocking<F>(
    entry: &DirEntry,
    home: Option<&Path>,
    unreadable: F,
) -> Option<Leftover>
where
    F: Fn(&io::Error),
{
    let home = home?;
    let name = entry.file_name();
    let settles = entry.file_type().inspect_err(unreadable).ok()?.is_file()
        && name != PLEXMATCH
        && name.to_str().is_some_and(|name| !is_media_name(name));
    // Beside a video of `home` it could pass for that one's.
    let is_own = name.to_str().and_then(SubtitleName::parse).is_some();
    settles
        .then(|| {
            if is_own {
                Some(Leftover::Orphaned(entry.path()))
            } else {
                leftover::leftover_blocking(entry.path(), home.join(&name))
            }
        })
        .flatten()
}

/// Remove `folder` inside `roots`, never a root itself, when nothing is left
/// below it but folders and the files a desktop system leaves behind; `true`
/// when it is gone afterwards. A symbolic link stays, whatever it leads to.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when a read or a
/// removal fails, [`FileOpError::Task`] when the blocking task did not complete.
pub async fn remove_left_folder(roots: Vec<PathBuf>, folder: PathBuf) -> Result<bool, FileOpError> {
    fs::blocking(&folder.clone(), move || {
        remove_left_folder_blocking(&ReachableRoots::resolve_blocking(roots), &folder)
    })
    .await
}

fn remove_left_folder_blocking(roots: &ReachableRoots, folder: &Path) -> Result<bool, FileOpError> {
    let unread = |err| FileOpError::from_io(folder, err);
    match std::fs::symlink_metadata(folder) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(err) => return Err(unread(err)),
        Ok(meta) if !meta.is_dir() => return Ok(false),
        Ok(_folder) => {}
    }
    let mut left = Left::default();
    let hollow = left.fill_blocking(roots, &std::fs::canonicalize(folder).map_err(unread)?)?;
    if hollow {
        tracing::info!(folder = %folder.display(), "removing an emptied library folder");
        left.remove_blocking()?;
    }
    Ok(hollow)
}

#[derive(Default)]
struct Left {
    system_files: Vec<PathBuf>,
    // Each before the folders below it.
    folders: Vec<PathBuf>,
}

impl Left {
    // `false` once anything else is found, a library folder included.
    fn fill_blocking(
        &mut self,
        roots: &ReachableRoots,
        resolved: &Path,
    ) -> Result<bool, FileOpError> {
        if !roots.may_prune(resolved) {
            return Ok(false);
        }
        self.folders.push(resolved.to_path_buf());
        let unread = |err| FileOpError::from_io(resolved, err);
        for entry in std::fs::read_dir(resolved).map_err(unread)? {
            let entry = entry.map_err(unread)?;
            let kind = entry.file_type().map_err(unread)?;
            if kind.is_file() && is_system_file(&entry.file_name()) {
                self.system_files.push(entry.path());
            } else if !(kind.is_dir() && self.fill_blocking(roots, &entry.path())?) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn remove_blocking(self) -> Result<(), FileOpError> {
        for file in self.system_files {
            tracing::info!(path = %file.display(), "removing a system file of an emptied library folder");
            delete::delete_blocking(&file)?;
        }
        self.folders.iter().rev().try_for_each(|folder| {
            std::fs::remove_dir(folder).map_err(|err| FileOpError::from_io(folder, err))
        })
    }
}

/// Whether `name` is a file a desktop system leaves in every folder it shows.
#[must_use]
pub fn is_system_file(name: &OsStr) -> bool {
    SYSTEM_FILES
        .iter()
        .any(|system| name.eq_ignore_ascii_case(system))
}

/// Whether `name` ends as an audio or video file does, one of a format cider
/// does not import included.
#[must_use]
pub fn is_media_name(name: &str) -> bool {
    let extension = Path::new(name)
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    AudioFormat::of_extension(extension).is_some()
        || cider_core::is_video_extension(extension)
        || UNIMPORTED_AUDIO_EXTENSIONS
            .iter()
            .any(|unimported| unimported.eq_ignore_ascii_case(extension))
}

#[cfg(test)]
mod test;
