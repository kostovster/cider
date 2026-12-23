//! The library roots that resolve, and what lies inside them.

use std::io;
use std::path::{Component, Path, PathBuf};

use super::FileOpError;

pub struct ReachableRoot {
    configured: PathBuf,
    pub canonical: PathBuf,
}

impl ReachableRoot {
    pub fn holds_folder(&self, resolved: &Path) -> bool {
        resolved.starts_with(&self.canonical)
    }

    fn names(&self, path: &Path) -> bool {
        path.starts_with(&self.configured) || path.starts_with(&self.canonical)
    }
}

pub fn reachable_root_blocking(root: PathBuf) -> Option<ReachableRoot> {
    match std::fs::canonicalize(&root) {
        Ok(canonical) => Some(ReachableRoot {
            configured: root,
            canonical,
        }),
        Err(err) => {
            tracing::warn!(root = %root.display(), error = %err, "a library root folder cannot be resolved; no file under it can be deleted");
            None
        }
    }
}

// The folder is resolved, symlinks and all; the file's own name is not, so a
// symlinked file is unlinked rather than followed.
pub fn target_within_blocking(
    roots: &[ReachableRoot],
    path: &Path,
) -> Result<Option<PathBuf>, FileOpError> {
    let outside = || FileOpError::OutsideLibrary {
        path: path.display().to_string(),
    };
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(outside());
    };
    match std::fs::canonicalize(folder) {
        Ok(resolved) if roots.iter().any(|root| root.holds_folder(&resolved)) => {
            Ok(Some(resolved.join(name)))
        }
        Ok(_) => Err(outside()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => roots
            .iter()
            .any(|root| root.names(path))
            .then_some(None)
            .ok_or_else(outside),
        Err(err) => Err(FileOpError::from_io(folder, err)),
    }
}

// The destination's folder may not exist yet, so its nearest existing ancestor
// must resolve inside a root and every component below it is a plain name.
pub fn destination_within_blocking(
    roots: &[ReachableRoot],
    path: &Path,
) -> Result<(), FileOpError> {
    let mut components = path.components();
    let plain = components.next() == Some(Component::RootDir)
        && components.all(|component| matches!(component, Component::Normal(_)));
    let nearest = plain
        .then(|| {
            path.ancestors()
                .skip(1)
                .find_map(|folder| match std::fs::canonicalize(folder) {
                    Ok(resolved) => Some(Ok(resolved)),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                    Err(err) => Some(Err(FileOpError::from_io(folder, err))),
                })
        })
        .flatten();
    match nearest {
        Some(Ok(resolved)) if roots.iter().any(|root| root.holds_folder(&resolved)) => Ok(()),
        Some(Err(err)) => Err(err),
        _ => Err(FileOpError::OutsideLibrary {
            path: path.display().to_string(),
        }),
    }
}
