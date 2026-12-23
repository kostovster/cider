//! Whether a downloads folder and a library folder share a hard link.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use super::temp_name::TMP_COUNTER;
use super::{self as fs, FileOpError, staging};

// Deliberately does NOT contain `TMP_MARKER`, so a probe artefact is never mistaken for a staging temp and is never touched by `cleanup_orphan_tmps`.
const PROBE_MARKER: &str = ".cider-hardlink-probe.";

/// Whether the import pipeline can hard-link from a downloads directory into a
/// library root folder, as observed by an actual `hard_link(2)` attempt.
///
/// The split between [`Self::CrossDevice`] and
/// [`Self::Unavailable`] is load-bearing: `CrossDevice` is the actionable
/// "imports will silently copy" finding an operator must fix (co-locate the two
/// paths on one mount), whereas `Unavailable` means the probe could not even be
/// attempted (a missing / read-only path) and is advisory, not a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardlinkProbe {
    /// A real hard-link from the downloads dir into the root folder succeeded:
    /// imports of this root hard-link (free, deduplicated).
    Linked,
    /// The kernel refused the link cross-device (`EXDEV`): the downloads dir and
    /// the root folder sit on different mounts — even different bind mounts of a
    /// single filesystem, which share `st_dev` yet still `EXDEV` because the
    /// kernel compares the vfsmount, not the superblock — so every import of this
    /// root silently copies (2x disk, no hard-link dedup).
    CrossDevice,
    /// The probe could not be attempted for this pair — a missing or read-only
    /// downloads dir or root folder, or another I/O error. Advisory: skip it.
    Unavailable {
        /// Human-readable cause (which path, what failed).
        reason: String,
    },
}

/// Attempt a real hard-link from `downloads_dir` into `root_folder` and report
/// whether the import pipeline can hard-link between them.
///
/// A device-id (`st_dev`) comparison is deliberately NOT used: bind mounts of one
/// filesystem share `st_dev`, yet `link(2)` still returns `EXDEV` because the
/// kernel compares the *vfsmount*, not the superblock — so only an actual
/// `hard_link` attempt tells the truth.
///
/// A hidden, `PROBE_MARKER`-namespaced temp file is created in `downloads_dir`
/// and linked to a second such name in `root_folder`; BOTH are removed on every
/// return path, so the probe never leaves an orphan.
///
/// A blocking task that does not complete reports [`HardlinkProbe::Unavailable`].
#[must_use]
pub async fn probe_hardlink(downloads_dir: &Path, root_folder: &Path) -> HardlinkProbe {
    let (downloads, root) = (downloads_dir.to_path_buf(), root_folder.to_path_buf());
    fs::blocking(downloads_dir, move || {
        Ok(probe_hardlink_blocking(&downloads, &root))
    })
    .await
    .unwrap_or_else(|err: FileOpError| HardlinkProbe::Unavailable {
        reason: err.to_string(),
    })
}

fn probe_temp_name() -> String {
    let pid = std::process::id();
    let counter = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::from(d.subsec_nanos()));
    let rand = counter
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(nanos);
    format!("{PROBE_MARKER}{pid}.{rand:016x}")
}

// A path is registered only *after* the probe has created that file, never before.
struct ProbeCleanup {
    paths: Vec<PathBuf>,
}

impl Drop for ProbeCleanup {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn probe_hardlink_blocking(downloads_dir: &Path, root_folder: &Path) -> HardlinkProbe {
    let src = downloads_dir.join(probe_temp_name());
    // The two sides use distinct names so the probe still succeeds when `downloads_dir == root_folder`.
    let link = root_folder.join(probe_temp_name());
    let mut cleanup = ProbeCleanup { paths: Vec::new() };
    if let Err(err) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&src)
    {
        return HardlinkProbe::Unavailable {
            reason: format!(
                "cannot create probe file under downloads dir {}: {err}",
                downloads_dir.display()
            ),
        };
    }
    cleanup.paths.push(src.clone());
    match std::fs::hard_link(&src, &link) {
        Ok(()) => {
            cleanup.paths.push(link);
            HardlinkProbe::Linked
        }
        Err(err) if staging::is_cross_device(&err) => HardlinkProbe::CrossDevice,
        Err(err) => HardlinkProbe::Unavailable {
            reason: format!(
                "hard-link into root folder {} failed: {err}",
                root_folder.display()
            ),
        },
    }
}

#[cfg(test)]
mod test;
