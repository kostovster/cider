//! The sweep of what a library root holds of cider's with nothing left to
//! belong to: files an interrupted import staged, and the subtitles cider made
//! of a video that went.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::DirEntry;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::prune::EmptiedFolder;
use super::{self as fs, FileOpError, delete, own_subtitles, temp_name};
use crate::subtitles::SubtitleName;

/// Remove what is orphaned under `library_root`, one of the library `roots`,
/// and older than `older_than`.
///
/// That is a staging file, by the exact name cider gives one, and a subtitle
/// cider made in whose folder no video of its stem stands; the folder goes with
/// its last one when it then holds nothing, never a root. A folder with an
/// entry that does not read keeps its subtitles.
///
/// # Errors
/// Returns [`FileOpError::Io`] only when `library_root` itself cannot be read;
/// per-entry failures are skipped, not propagated. [`FileOpError::Task`] when the
/// blocking task did not complete.
pub async fn cleanup_orphan_tmps(
    library_root: &Path,
    roots: Vec<PathBuf>,
    older_than: Duration,
) -> Result<OrphanSweepReport, FileOpError> {
    let root = library_root.to_path_buf();
    let Swept { report, emptied } = fs::blocking(library_root, move || {
        cleanup_orphan_tmps_blocking(&root, older_than)
    })
    .await?;
    if let Err(err) = fs::prune::prune_empty_folders(roots, emptied).await {
        tracing::warn!(root = %library_root.display(), error = %err, "orphan sweep: a folder its last subtitles left stays");
    }
    Ok(report)
}

/// What one [`cleanup_orphan_tmps`] pass over a library root removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OrphanSweepReport {
    /// Number of orphaned `.tmp` files removed.
    pub removed: usize,
    /// Total bytes reclaimed by removing them.
    pub bytes_reclaimed: u64,
    /// Number of cider's own subtitles removed, their video gone.
    pub subtitles_removed: usize,
}

#[derive(Default)]
struct Swept {
    report: OrphanSweepReport,
    // Each folder a subtitle went from, whatever else it holds.
    emptied: Vec<EmptiedFolder>,
}

// A full recursive walk of the library root, so it never runs anywhere but the blocking pool.
fn cleanup_orphan_tmps_blocking(
    library_root: &Path,
    older_than: Duration,
) -> Result<Swept, FileOpError> {
    let floor = AgeFloor {
        now: SystemTime::now(),
        older_than,
    };
    let mut swept = Swept::default();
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
        let mut seen = Seen::default();
        for entry in entries {
            let Ok((entry, file_type)) =
                entry.and_then(|entry| entry.file_type().map(|file_type| (entry, file_type)))
            else {
                seen.has_unread = true;
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            let name = entry.file_name();
            if let Some(stem) = own_subtitles::video_stem(&name) {
                seen.videos.insert(stem.to_owned());
            } else if let Some(own) = name.to_str().and_then(SubtitleName::parse) {
                if file_type.is_file() && floor.is_passed_blocking(&entry) {
                    seen.old_subtitles.push((path, own));
                }
            } else if is_mint_temp_name(&name) && floor.is_passed_blocking(&entry) {
                let bytes = entry.metadata().map_or(0, |meta| meta.len());
                match std::fs::remove_file(&path) {
                    Ok(()) => {
                        swept.report.removed += 1;
                        swept.report.bytes_reclaimed += bytes;
                        tracing::debug!(path = %path.display(), bytes, "orphan sweep: removed orphan tmp");
                    }
                    Err(err) => {
                        tracing::warn!(path = %path.display(), error = %err, "orphan sweep: remove failed");
                    }
                }
            }
        }
        let removed = seen.remove_orphaned_blocking();
        if 0 < removed {
            swept.report.subtitles_removed += removed;
            swept.emptied.push(EmptiedFolder::new(dir.clone(), dir));
        }
    }
    Ok(swept)
}

// What one folder shows of the subtitles cider made and the videos they are of.
#[derive(Default)]
struct Seen {
    videos: BTreeSet<String>,
    old_subtitles: Vec<(PathBuf, SubtitleName)>,
    has_unread: bool,
}

impl Seen {
    // How many went: none of a folder whose videos are not all known.
    fn remove_orphaned_blocking(self) -> usize {
        if self.has_unread {
            return 0;
        }
        self.old_subtitles
            .iter()
            .filter(|(_path, own)| !self.videos.contains(own.stem()))
            .filter(|(path, _own)| {
                tracing::info!(path = %path.display(), "orphan sweep: removing a subtitle cider made: no video of its name stands beside it");
                delete::delete_blocking(path)
                    .inspect_err(|err| {
                        tracing::warn!(path = %path.display(), error = %err, "orphan sweep: remove failed");
                    })
                    .is_ok()
            })
            .count()
    }
}

struct AgeFloor {
    now: SystemTime,
    older_than: Duration,
}

impl AgeFloor {
    fn is_passed_blocking(&self, entry: &DirEntry) -> bool {
        entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| self.now.duration_since(modified).ok())
            .is_some_and(|age| self.older_than <= age)
    }
}

fn is_mint_temp_name(name: &OsStr) -> bool {
    name.to_str().is_some_and(temp_name::is_mint_temp_name)
}

#[cfg(test)]
mod test;
