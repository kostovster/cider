use std::fs::Metadata;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use cider_common::redact;
use thiserror::Error;

/// What the confined entry must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Directory,
    /// A directory or a file.
    Any,
}

/// An entry resolved strictly inside the downloads folder.
#[derive(Debug)]
pub struct Confined {
    /// The entry's canonical path.
    pub path: PathBuf,
    /// The metadata of the entry itself, never of a link's target.
    pub metadata: Metadata,
}

/// Why an entry was not confined; each names the entry for a log line.
#[derive(Debug, Error)]
pub enum ConfineError {
    #[error("`{path}`: {source}")]
    ReadEntry {
        path: String,
        #[source]
        source: io::Error,
    },
    #[error("`{path}` is a symlink; refusing to follow it")]
    Symlink { path: String },
    #[error("`{path}` is not a directory")]
    NotDirectory { path: String },
    #[error("`{path}`: {source}")]
    Resolve {
        path: String,
        #[source]
        source: io::Error,
    },
    #[error("`{path}` resolves outside the downloads directory")]
    Outside { path: String },
}

/// `path` resolved strictly inside `canonical_root`; `None` when nothing is
/// there.
///
/// # Errors
/// [`ConfineError`] for a symlinked entry, an entry `entry` does not admit, one
/// resolving onto or outside `canonical_root`, and a failed stat.
pub fn within_blocking(
    canonical_root: &Path,
    path: &Path,
    entry: Entry,
) -> Result<Option<Confined>, ConfineError> {
    match std::fs::symlink_metadata(path) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ConfineError::ReadEntry {
            path: path_excerpt(path),
            source,
        }),
        Ok(metadata) => admitted(path, metadata, entry)
            .and_then(|metadata| inside(canonical_root, path, metadata))
            .map(Some),
    }
}

/// `path` cut for a log line or an error.
pub fn path_excerpt(path: &Path) -> String {
    // A path carries peer- and daemon-authored names, text from outside cider.
    redact::log_excerpt(&path.display().to_string())
}

fn admitted(path: &Path, metadata: Metadata, entry: Entry) -> Result<Metadata, ConfineError> {
    if metadata.file_type().is_symlink() {
        Err(ConfineError::Symlink {
            path: path_excerpt(path),
        })
    } else if entry == Entry::Directory && !metadata.is_dir() {
        Err(ConfineError::NotDirectory {
            path: path_excerpt(path),
        })
    } else {
        Ok(metadata)
    }
}

fn inside(
    canonical_root: &Path,
    path: &Path,
    metadata: Metadata,
) -> Result<Confined, ConfineError> {
    std::fs::canonicalize(path)
        .map_err(|source| ConfineError::Resolve {
            path: path_excerpt(path),
            source,
        })
        .and_then(|canonical| {
            if canonical != canonical_root && canonical.starts_with(canonical_root) {
                Ok(Confined {
                    path: canonical,
                    metadata,
                })
            } else {
                Err(ConfineError::Outside {
                    path: path_excerpt(path),
                })
            }
        })
}
