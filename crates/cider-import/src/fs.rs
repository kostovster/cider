//! Filesystem operations for the import pipeline.
//!
//! Three rules, all enforced here:
//!
//! 1. **Hardlink-first, copy-fallback.** The original is never touched.
//! 2. **Atomic, never-overwrite commit.** If the final path
//!    already exists it fails with [`FileOpError::DestinationExists`] rather than
//!    clobbering it.
//! 3. **Two-phase staging.** A file that may be copied is placed whole under a staged name before
//!    it takes its own, a second name by a hard link takes its own at once; a failed operation
//!    removes what it staged or linked.
//!
//! Every operation here blocks a thread — a multi-gigabyte `std::fs::copy` for
//! minutes. `ciderd` runs on a tokio multi-thread runtime, so the whole module's
//! outward surface is **async**: each entry point ships its `std::fs` work to the
//! blocking pool through the `blocking` seam and awaits the result.

use std::fs::Metadata;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use crate::music::tags::RetagError;

pub(crate) mod aside;
pub(crate) mod compare;
pub(crate) mod contents;
#[cfg(test)]
pub(crate) mod cut;
pub(crate) mod delete;
mod leftover;
pub(crate) mod letter_case;
pub(crate) mod links;
pub(crate) mod moves;
pub(crate) mod orphans;
pub(crate) mod probe;
pub(crate) mod prune;
mod roots;
pub(crate) mod staging;
pub(crate) mod subtitles;
pub(crate) mod temp_name;

pub use cider_common::path::sanitise_component;

// The link count of an inode no other name shares.
const SOLE_LINK: u64 = 1;

// Maximum byte length of a whole path (Linux `PATH_MAX`).
const MAX_PATH_BYTES: usize = 4096;

/// Errors raised by the filesystem operations.
#[derive(Debug, thiserror::Error)]
pub enum FileOpError {
    /// The destination already exists; cider never overwrites.
    #[error("destination already exists: {path}")]
    DestinationExists {
        /// The final path that already existed.
        path: String,
    },
    /// A permission error on the source or destination.
    #[error("permission denied: {path}")]
    PermissionDenied {
        /// The path the OS refused access to.
        path: String,
    },
    /// The destination filesystem is full.
    #[error("no space left on device: {path}")]
    NoSpace {
        /// The path the write to which ran out of space.
        path: String,
    },
    /// Any other I/O failure, carrying the offending path and the cause.
    #[error("file operation failed on {path}: {source}")]
    Io {
        /// The path the failed operation targeted.
        path: String,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// A library file to delete does not lie in a reachable library root
    /// folder.
    #[error("not inside a reachable library root folder: {path}")]
    OutsideLibrary {
        /// The recorded path that was refused.
        path: String,
    },
    /// A source changed while it was copied; the copy was removed.
    #[error("the file changed while it was copied: {path}")]
    SourceChanged {
        /// The source that changed.
        path: String,
    },
    /// A copy could not be retagged safely; it was removed and its source kept.
    #[error("the copy of {path} could not be retagged")]
    Retag {
        /// The source whose copy was refused.
        path: String,
        /// Why the retag was refused.
        #[source]
        source: Box<RetagError>,
    },
    // Without a distinct variant one corrupt file would keep the import loop retrying it forever at `WARN`.
    /// The blocking task carrying a filesystem operation panicked (or was
    /// cancelled) and never produced a result.
    #[error("filesystem task did not complete for {path}")]
    Task {
        /// The path the abandoned operation targeted.
        path: String,
    },
}

impl FileOpError {
    /// `source`, raised on `path`, as the variant naming its cause: a
    /// permission or no-space failure by name, any other as [`Self::Io`].
    pub(crate) fn from_io(path: &Path, source: io::Error) -> Self {
        let path_str = path.display().to_string();
        match source.kind() {
            io::ErrorKind::PermissionDenied => Self::PermissionDenied { path: path_str },
            _ if is_no_space(&source) => Self::NoSpace { path: path_str },
            _ => Self::Io {
                path: path_str,
                source,
            },
        }
    }
}

/// A file's or folder's inode on disk and how many names link it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    dev: u64,
    ino: u64,
    nlink: u64,
    regular: bool,
}

impl FileIdentity {
    #[must_use]
    pub const fn same_inode(self, other: Self) -> bool {
        self.dev == other.dev && self.ino == other.ino
    }

    /// Whether another name links the same inode.
    #[must_use]
    pub const fn is_shared(self) -> bool {
        SOLE_LINK < self.nlink
    }

    /// Whether the name is a regular file, not a symlink or a folder.
    #[must_use]
    pub const fn is_regular_file(self) -> bool {
        self.regular
    }

    /// The identity of the file or folder `meta` was read from.
    #[must_use]
    pub fn of(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            nlink: meta.nlink(),
            regular: meta.file_type().is_file(),
        }
    }
}

/// What a file's stat says of it.
#[derive(Debug)]
pub enum Presence {
    /// The stat failed with `NotFound`.
    Missing,
    Present,
    /// The stat failed with another error, so nothing is known of the file.
    Errored(io::Error),
}

impl Presence {
    #[must_use]
    pub fn of(stat: io::Result<Metadata>) -> Self {
        match stat {
            Ok(_) => Self::Present,
            Err(err) if err.kind() == io::ErrorKind::NotFound => Self::Missing,
            Err(err) => Self::Errored(err),
        }
    }
}

// `io::ErrorKind` has no stable `StorageFull` on this toolchain, so the raw OS error number is checked.
fn is_no_space(source: &io::Error) -> bool {
    const ENOSPC: i32 = 28;
    source.raw_os_error() == Some(ENOSPC)
}

/// Run one unit of blocking filesystem work on tokio's blocking pool and await
/// its result, under the caller's tracing span and subscriber; `context` names
/// the path the work targets.
///
/// # Errors
/// The closure's own error, or [`FileOpError::Task`] when the task did not run
/// to completion (logged at `ERROR`).
pub async fn blocking<T, E, F>(context: &Path, work: F) -> Result<T, E>
where
    F: FnOnce() -> Result<T, E> + Send + 'static,
    T: Send + 'static,
    E: From<FileOpError> + Send + 'static,
{
    #[cfg(test)]
    cut::step().await;
    let span = tracing::Span::current();
    let dispatch = tracing::dispatcher::get_default(tracing::Dispatch::clone);
    let joined = tokio::task::spawn_blocking(move || {
        tracing::dispatcher::with_default(&dispatch, || span.in_scope(work))
    })
    .await;
    // The context path is rendered only on the failure branch: this seam runs once
    // per file, so formatting it eagerly would allocate a string per track on a
    // 12k-track rescan and read it back approximately never.
    joined.unwrap_or_else(|err| {
        let path = context.display().to_string();
        tracing::error!(
            path = %path,
            error = %err,
            "a blocking filesystem task did not complete; abandoning this import step",
        );
        Err(E::from(FileOpError::Task { path }))
    })
}

/// Whether a built path stays within `MAX_PATH_BYTES`.
#[must_use]
pub fn path_within_limit(path: &Path) -> bool {
    path.as_os_str().len() <= MAX_PATH_BYTES
}

/// Whether `a` and `b` are the same on-disk file (same device + inode), i.e. one
/// is a hardlink of the other. A `true` result proves byte-identity without
/// reading either file.
/// A `false` (distinct inodes, or either stat failing) is inconclusive — the
/// caller falls back to the full byte compare.
///
/// # Errors
/// [`FileOpError::Task`] when the blocking task did not complete. The stats
/// themselves are inconclusive-on-failure, never an error.
pub(crate) async fn is_same_file(a: &Path, b: &Path) -> Result<bool, FileOpError> {
    let (left, right) = (a.to_path_buf(), b.to_path_buf());
    blocking(a, move || Ok(is_same_file_blocking(&left, &right))).await
}

fn is_same_file_blocking(a: &Path, b: &Path) -> bool {
    let (Ok(meta_a), Ok(meta_b)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    meta_a.dev() == meta_b.dev() && meta_a.ino() == meta_b.ino()
}

/// Whether `path` exists, resolved on the blocking pool.
///
/// Mirrors `Path::exists` exactly — a stat failure (a permission error, a broken
/// symlink) reads as `false`, never as an error.
///
/// # Errors
/// [`FileOpError::Task`] when the blocking task did not complete.
pub(crate) async fn exists(path: &Path) -> Result<bool, FileOpError> {
    let target = path.to_path_buf();
    blocking(path, move || Ok(target.exists())).await
}

/// The identity of the file named `path`, a symlink's own; `None` when no file
/// has that name.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when the stat
/// fails otherwise, [`FileOpError::Task`] when the blocking task did not
/// complete.
pub async fn identity(path: &Path) -> Result<Option<FileIdentity>, FileOpError> {
    let target = path.to_path_buf();
    blocking(path, move || identity_blocking(&target)).await
}

fn identity_blocking(path: &Path) -> Result<Option<FileIdentity>, FileOpError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(FileIdentity::of(&meta))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(FileOpError::from_io(path, err)),
    }
}

fn destination_exists(path: &Path) -> FileOpError {
    FileOpError::DestinationExists {
        path: path.display().to_string(),
    }
}

/// `root` (followed when a symlink) when it is a file `importable` accepts, else
/// every entry below it that is no folder and that `importable` accepts, sorted;
/// a symlinked folder below `root` is never entered, an unreadable one skipped.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when `root` is not a
/// file and cannot be read as a folder.
pub(crate) fn importable_leaves_blocking<F>(
    root: &Path,
    importable: F,
) -> Result<Vec<PathBuf>, FileOpError>
where
    F: Fn(&Path) -> bool,
{
    let mut found = Vec::new();
    if root.is_file() {
        if importable(root) {
            found.push(root.to_path_buf());
        }
        return Ok(found);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if dir == root => return Err(FileOpError::from_io(&dir, err)),
            Err(_skip) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // `file_type()` is `lstat`-based, so a symlinked folder is not entered.
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(path),
                Ok(_) if importable(&path) => found.push(path),
                _ => {}
            }
        }
    }
    found.sort();
    Ok(found)
}

#[cfg(test)]
mod test;
