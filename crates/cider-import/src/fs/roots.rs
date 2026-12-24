//! The library roots that resolve, and what lies inside them.

use std::io;
use std::path::{Component, Path, PathBuf};

use super::FileOpError;

pub struct ReachableRoots(Vec<ReachableRoot>);

impl ReachableRoots {
    pub fn resolve_blocking(roots: Vec<PathBuf>) -> Self {
        Self(
            roots
                .into_iter()
                .filter_map(ReachableRoot::resolve_blocking)
                .collect(),
        )
    }

    // The folder is resolved, symlinks and all; the file's own name is not, so a
    // symlinked file is unlinked rather than followed. `None` is a file whose
    // folder is gone.
    pub fn target_blocking(&self, path: &Path) -> Result<Option<PathBuf>, FileOpError> {
        let outside = || FileOpError::OutsideLibrary {
            path: path.display().to_string(),
        };
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(outside());
        };
        match std::fs::canonicalize(folder) {
            Ok(resolved) if self.hold(&resolved) => Ok(Some(resolved.join(name))),
            Ok(_) => Err(outside()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => self
                .0
                .iter()
                .any(|root| root.names(path))
                .then_some(None)
                .ok_or_else(outside),
            Err(err) => Err(FileOpError::from_io(folder, err)),
        }
    }

    // The destination's folder may not exist yet, so its nearest existing ancestor
    // must resolve inside a root and every component below it is a plain name.
    pub fn destination_blocking(&self, path: &Path) -> Result<(), FileOpError> {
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
            Some(Ok(resolved)) if self.hold(&resolved) => Ok(()),
            Some(Err(err)) => Err(err),
            _ => Err(FileOpError::OutsideLibrary {
                path: path.display().to_string(),
            }),
        }
    }

    // A root is never pruned, one nested in another root included.
    pub fn may_prune(&self, resolved: &Path) -> bool {
        self.hold(resolved) && self.0.iter().all(|root| root.canonical != resolved)
    }

    fn hold(&self, resolved: &Path) -> bool {
        self.0
            .iter()
            .any(|root| resolved.starts_with(&root.canonical))
    }
}

struct ReachableRoot {
    configured: PathBuf,
    canonical: PathBuf,
}

impl ReachableRoot {
    fn resolve_blocking(root: PathBuf) -> Option<Self> {
        match std::fs::canonicalize(&root) {
            Ok(canonical) => Some(Self {
                configured: root,
                canonical,
            }),
            Err(err) => {
                tracing::warn!(root = %root.display(), error = %err, "a library root folder cannot be resolved; no file under it can be deleted");
                None
            }
        }
    }

    fn names(&self, path: &Path) -> bool {
        path.starts_with(&self.configured) || path.starts_with(&self.canonical)
    }
}
