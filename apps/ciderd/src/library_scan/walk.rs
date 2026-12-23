//! What a library scan finds on disk: the match units under a root folder and
//! the files of each.

use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};

use cider_core::{MediaType, RootFolder};
use cider_import::fs::FileOpError;

/// One match unit the walk enumerated: the unit `key` (movie file
/// / series directory / album directory) plus the leaf files to be adopted
/// under it, every path UTF-8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanUnit {
    /// The media type of the root folder this unit came from.
    pub media_type: MediaType,
    /// The match-unit key — also the `scan_review_item.path` if unmatched.
    pub key: String,
    /// The importable leaf files under the unit, in path order.
    pub files: Vec<String>,
}

impl ScanUnit {
    /// The unit as its key names it, read from no disk: a movie unit's one
    /// file is its key, a folder unit holds no file.
    pub fn named(key: String, media: MediaType) -> Self {
        let files = match media {
            MediaType::Movies => vec![key.clone()],
            MediaType::Tv | MediaType::Music => Vec::new(),
        };
        Self {
            media_type: media,
            key,
            files,
        }
    }

    pub fn key_path(&self) -> &Path {
        Path::new(&self.key)
    }

    pub fn file_paths(&self) -> Vec<PathBuf> {
        self.files.iter().map(PathBuf::from).collect()
    }
}

pub(super) struct WalkedRoot {
    // The keys after the resume point, in the walk's order.
    pub(super) left: Vec<String>,
    pub(super) total: usize,
    pub(super) non_utf8: Vec<PathBuf>,
}

#[must_use]
pub(super) fn walk_root(root: &RootFolder, roots: &[RootFolder], after: &Path) -> WalkedRoot {
    // Walked again on every tick, never cached: it lists and stats every file of the root, but a tick then sees what was added or removed since the last one, after a restart too.
    let UnitKeys { mut keys, non_utf8 } =
        collect_unit_keys(Path::new(&root.path), root.media_type, roots);
    let total = keys.len();
    let start = keys.partition_point(|key| Path::new(key) <= after);
    WalkedRoot {
        left: keys.split_off(start),
        total,
        non_utf8,
    }
}

struct UnitKeys {
    keys: Vec<String>,
    non_utf8: Vec<PathBuf>,
}

fn collect_unit_keys(root: &Path, media: MediaType, roots: &[RootFolder]) -> UnitKeys {
    let mut skipped = Vec::new();
    let mut keys = Vec::new();
    match media {
        MediaType::Movies => {
            collect_leaves(root, media, roots, &mut keys, &mut skipped);
        }
        MediaType::Tv | MediaType::Music => {
            let depth = if matches!(media, MediaType::Tv) { 1 } else { 2 };
            let mut dirs = Vec::new();
            collect_dirs_at_depth(root, depth, media, roots, &mut dirs);
            for dir in dirs {
                let mut files = Vec::new();
                collect_leaves(&dir, media, roots, &mut files, &mut skipped);
                if !files.is_empty()
                    && let Ok(dir) = dir.into_os_string().into_string()
                {
                    keys.push(dir);
                }
            }
        }
    }
    keys.sort_by(|left, right| path_order(left, right));
    UnitKeys {
        keys,
        non_utf8: skipped,
    }
}

// The walk's order: by path component, so `Artist/Album` sorts before `Artist A/Album`, which a string comparison reverses.
fn path_order(left: &str, right: &str) -> Ordering {
    Path::new(left).cmp(Path::new(right))
}

// A root nested in another root of its media is read only as itself, so no walk of a root or of a unit enters one.
fn is_root(roots: &[RootFolder], media: MediaType, dir: &Path) -> bool {
    roots
        .iter()
        .any(|root| root.media_type == media && Path::new(&root.path) == dir)
}

// Only for a key this tick's walk listed: unlike `read_unit`, it never says that the key is gone or cannot be read. A folder that is gone then lists no file; a movie unit always lists its key, there or not.
fn build_unit(key: String, media: MediaType, roots: &[RootFolder]) -> ScanUnit {
    match media {
        MediaType::Movies => ScanUnit::named(key, media),
        MediaType::Tv | MediaType::Music => {
            let files = sorted_leaves(&key, media, roots).files;
            ScanUnit {
                media_type: media,
                key,
                files,
            }
        }
    }
}

pub(super) async fn build_units_on_pool(
    root: &RootFolder,
    keys: Vec<String>,
    roots: &[RootFolder],
) -> Result<Vec<ScanUnit>, FileOpError> {
    let media = root.media_type;
    let roots = roots.to_vec();
    cider_import::fs::blocking(Path::new(&root.path), move || {
        Ok(keys
            .into_iter()
            .map(|key| build_unit(key, media, &roots))
            .collect())
    })
    .await
}

/// What a review row's unit key holds on disk.
pub enum UnitOnDisk {
    /// Nothing is at the key.
    Gone,
    /// The key cannot be stat'd, or the folder at it cannot be listed.
    Unreadable(io::Error),
    /// The files read where a folder or an entry under the key could not be
    /// read, or a file under it has a name that is not UTF-8.
    Partial(ScanUnit),
    /// The unit read whole; its files are empty when it holds no importable
    /// file.
    Present(ScanUnit),
}

/// The `media` unit at `key` as it is on disk, the key stat'd through a
/// symbolic link, less the files of a `media` root of `roots` nested in it.
pub fn read_unit(key: String, media: MediaType, roots: &[RootFolder]) -> UnitOnDisk {
    let found = match std::fs::metadata(&key) {
        Ok(found) => found,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return UnitOnDisk::Gone,
        Err(err) => return UnitOnDisk::Unreadable(err),
    };
    let mut files = Vec::new();
    let listing = match media {
        MediaType::Movies => {
            if found.is_file() {
                match importable_leaf(Path::new(&key), media) {
                    Ok(true) => {
                        files.push(key.clone());
                        Listing::Whole
                    }
                    Ok(false) => Listing::Whole,
                    Err(err) => Listing::Unlisted(err),
                }
            } else {
                Listing::Whole
            }
        }
        MediaType::Tv | MediaType::Music => {
            if found.is_dir() {
                let leaves = sorted_leaves(&key, media, roots);
                files = leaves.files;
                leaves.listing
            } else {
                Listing::Whole
            }
        }
    };
    let unit = ScanUnit {
        media_type: media,
        key,
        files,
    };
    match listing {
        Listing::Unlisted(err) => UnitOnDisk::Unreadable(err),
        Listing::Partial => UnitOnDisk::Partial(unit),
        Listing::Whole => UnitOnDisk::Present(unit),
    }
}

/// The `media` unit at `path` as it is on disk, the path stat'd through a
/// symbolic link, less the files of a `media` root of `roots` nested in it.
///
/// # Errors
/// [`FileOpError::Task`] when the read did not run to completion.
pub async fn read_unit_on_pool(
    path: &str,
    media: MediaType,
    roots: Vec<RootFolder>,
) -> Result<UnitOnDisk, FileOpError> {
    let key = path.to_owned();
    cider_import::fs::blocking(Path::new(path), move || Ok(read_unit(key, media, &roots))).await
}

// The importable check reads a file it cannot stat as not importable, so a failed stat is asked for again to tell the two apart.
fn importable_leaf(path: &Path, media: MediaType) -> io::Result<bool> {
    if cider_import::is_importable_leaf_blocking(path, media) {
        Ok(true)
    } else {
        std::fs::symlink_metadata(path).map(|_| false)
    }
}

enum Listing {
    Whole,
    Partial,
    Unlisted(io::Error),
}

struct Leaves {
    files: Vec<String>,
    listing: Listing,
}

fn sorted_leaves(key: &str, media: MediaType, roots: &[RootFolder]) -> Leaves {
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    let listing = collect_leaves(Path::new(key), media, roots, &mut files, &mut skipped);
    files.sort_by(|left, right| path_order(left, right));
    Leaves {
        files,
        listing: match listing {
            Listing::Whole if !skipped.is_empty() => Listing::Partial,
            listing => listing,
        },
    }
}

// Explicit stack — a pathologically deep directory chain must never overflow the thread stack; recursion here is a stack-exhaustion DoS that would crash-loop the daemon on restart.
fn collect_leaves(
    dir: &Path,
    media: MediaType,
    roots: &[RootFolder],
    out: &mut Vec<String>,
    skipped: &mut Vec<PathBuf>,
) -> Listing {
    let mut stack = vec![dir.to_path_buf()];
    let mut at_root = true;
    let mut listing = Listing::Whole;
    while let Some(current) = stack.pop() {
        match std::fs::read_dir(&current) {
            Ok(entries) => {
                for entry in entries {
                    let Ok(entry) = entry else {
                        listing = Listing::Partial;
                        continue;
                    };
                    let path = entry.path();
                    match entry.file_type() {
                        Ok(ft) if ft.is_dir() => {
                            if !is_root(roots, media, &path) {
                                stack.push(path);
                            }
                        }
                        Ok(ft) if ft.is_file() => match importable_leaf(&path, media) {
                            // An importable leaf whose path is not valid UTF-8 is collected into `skipped`, never into `out` — the `TEXT` path columns cannot store it losslessly.
                            Ok(true) => match path.into_os_string().into_string() {
                                Ok(path) => out.push(path),
                                Err(path) => skipped.push(PathBuf::from(path)),
                            },
                            Ok(false) => {}
                            Err(_) => listing = Listing::Partial,
                        },
                        Ok(_) => {}
                        Err(_) => listing = Listing::Partial,
                    }
                }
            }
            // The root is the stack's only entry, so the loop ends right after it.
            Err(err) if at_root => {
                tracing::warn!(dir = %current.display(), error = %err, "[scan] cannot read library directory; skipping");
                listing = Listing::Unlisted(err);
            }
            Err(_) => listing = Listing::Partial,
        }
        at_root = false;
    }
    listing
}

// Explicit stack — no recursion.
fn collect_dirs_at_depth(
    root: &Path,
    depth: usize,
    media: MediaType,
    roots: &[RootFolder],
    out: &mut Vec<PathBuf>,
) {
    let mut stack = vec![(root.to_path_buf(), depth)];
    let mut at_root = true;
    while let Some((current, remaining)) = stack.pop() {
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(err) => {
                if at_root {
                    tracing::warn!(dir = %current.display(), error = %err, "[scan] cannot read library root; skipping");
                }
                at_root = false;
                continue;
            }
        };
        at_root = false;
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) && !is_root(roots, media, &path) {
                if remaining <= 1 {
                    out.push(path);
                } else {
                    stack.push((path, remaining - 1));
                }
            }
        }
    }
}

#[cfg(test)]
pub mod tests;
