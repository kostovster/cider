//! Removing the library folders a move or a delete emptied.

use std::ffi::OsStr;
use std::fs::DirEntry;
use std::io;
use std::path::{Path, PathBuf};

use cider_core::AudioFormat;

use super::leftover::{self, Leftover};
use super::roots::{self, ReachableRoot};
use super::{self as fs, FileOpError};

// Plex reads it beside the media it names, so a prune never deletes or moves it.
const PLEXMATCH: &str = ".plexmatch";

// Audio cider does not import still keeps its folder from a prune.
const UNIMPORTED_AUDIO_EXTENSIONS: [&str; 6] = ["ape", "wv", "aif", "aiff", "dsf", "dff"];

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
/// One goes while it holds no media file, subfolder or `.plexmatch`: a leftover
/// goes when `home` holds its bytes under its name, else moves into a free name
/// there. Any other file, an unreadable entry, a root or `home` keeps it.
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
        let reachable: Vec<ReachableRoot> = roots
            .into_iter()
            .filter_map(roots::reachable_root_blocking)
            .collect();
        emptied
            .iter()
            .try_for_each(|each| prune_upwards_blocking(&reachable, None, each))
    })
    .await
}

fn prune_emptied_folders_blocking(
    roots: Vec<PathBuf>,
    home: &Path,
    emptied: &[EmptiedFolder],
) -> Result<(), FileOpError> {
    let reachable: Vec<ReachableRoot> = roots
        .into_iter()
        .filter_map(roots::reachable_root_blocking)
        .collect();
    match std::fs::canonicalize(home) {
        Ok(home) => emptied
            .iter()
            .try_for_each(|each| prune_upwards_blocking(&reachable, Some(&home), each)),
        Err(err) => {
            tracing::warn!(home = %home.display(), error = %err, "the title folder cannot be resolved; no emptied folder is pruned");
            Ok(())
        }
    }
}

// From the emptied folder up to its top, until one is kept; with no `home`
// a folder goes only while it holds nothing.
fn prune_upwards_blocking(
    roots: &[ReachableRoot],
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
    roots: &[ReachableRoot],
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
    roots: &[ReachableRoot],
    home: Option<&Path>,
    resolved: &Path,
) -> Result<bool, FileOpError> {
    let prunable = roots.iter().any(|root| root.holds_folder(resolved))
        && roots.iter().all(|root| root.canonical != resolved)
        && home.is_none_or(|home| !home.starts_with(resolved));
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
    settles
        .then(|| leftover::leftover_blocking(entry.path(), home.join(&name)))
        .flatten()
}

fn is_media_name(name: &str) -> bool {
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
