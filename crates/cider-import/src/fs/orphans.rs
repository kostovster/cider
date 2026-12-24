//! The sweep of staged files an interrupted import left in a library root.

use std::path::Path;
use std::time::{Duration, SystemTime};

use super::{self as fs, FileOpError, temp_name};

/// Remove orphaned `.tmp` staging files under `library_root` older than
/// `older_than`, returning the count removed.
///
/// Only files whose name matches the exact
/// `temp_path_for` mint suffix (`.tmp.<pid>.<16-hex>`) and
/// whose modification time is older than `older_than` are removed, so an
/// in-progress import (whose `.tmp` files are fresh) is never
/// disturbed.
///
/// # Errors
/// Returns [`FileOpError::Io`] only when `library_root` itself cannot be read;
/// per-entry failures are skipped, not propagated. [`FileOpError::Task`] when the
/// blocking task did not complete.
pub async fn cleanup_orphan_tmps(
    library_root: &Path,
    older_than: Duration,
) -> Result<OrphanSweepReport, FileOpError> {
    let root = library_root.to_path_buf();
    fs::blocking(library_root, move || {
        cleanup_orphan_tmps_blocking(&root, older_than)
    })
    .await
}

/// What one [`cleanup_orphan_tmps`] pass over a library root removed: the file
/// count and the bytes reclaimed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OrphanSweepReport {
    /// Number of orphaned `.tmp` files removed.
    pub removed: usize,
    /// Total bytes reclaimed by removing them.
    pub bytes_reclaimed: u64,
}

// A full recursive walk of the library root, so it never runs anywhere but the blocking pool.
fn cleanup_orphan_tmps_blocking(
    library_root: &Path,
    older_than: Duration,
) -> Result<OrphanSweepReport, FileOpError> {
    let now = SystemTime::now();
    let mut report = OrphanSweepReport::default();
    let mut stack = vec![library_root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if dir == library_root => return Err(FileOpError::from_io(&dir, err)),
            Err(err) => {
                tracing::warn!(path = %dir.display(), error = %err, "orphan sweep: unreadable dir skipped");
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if is_orphan_tmp(&path, &entry, now, older_than) {
                let bytes = entry.metadata().map_or(0, |meta| meta.len());
                match std::fs::remove_file(&path) {
                    Ok(()) => {
                        report.removed += 1;
                        report.bytes_reclaimed += bytes;
                        tracing::debug!(path = %path.display(), bytes, "orphan sweep: removed orphan tmp");
                    }
                    Err(err) => {
                        tracing::warn!(path = %path.display(), error = %err, "orphan sweep: remove failed");
                    }
                }
            }
        }
    }
    Ok(report)
}

fn is_orphan_tmp(
    path: &Path,
    entry: &std::fs::DirEntry,
    now: SystemTime,
    older_than: Duration,
) -> bool {
    let is_tmp = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(temp_name::is_mint_temp_name);
    if !is_tmp {
        return false;
    }
    entry
        .metadata()
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age >= older_than)
}

#[cfg(test)]
mod test;
