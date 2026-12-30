//! Startup and periodic sweep of orphaned import `.tmp` files and of the
//! subtitles cider made whose video is gone.
//!
//! An interrupted or SIGKILLed import can strand a staged `.tmp.<pid>.<rand>`
//! file under a library root, and a video deleted or renamed outside cider
//! leaves cider's own subtitles behind.
//!
//! A root that cannot be read (an unmounted separate-filesystem root is a real
//! state here) is logged and skipped, never treated as "everything under it is an
//! orphan" and never allowed to abort startup.

use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_import::cleanup_orphan_tmps;
use cider_storage::{ReconcileSettings, Storage};

/// Aggregate outcome of one sweep across every configured root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OrphanSweepSummary {
    /// Orphaned `.tmp` files removed across all roots.
    pub removed: usize,
    /// Total bytes reclaimed.
    pub bytes_reclaimed: u64,
    /// Subtitles cider made removed across all roots, their video gone.
    pub subtitles_removed: usize,
    /// Roots read and swept.
    pub roots_swept: usize,
    /// Roots skipped because they could not be read (unmounted / permission).
    pub roots_skipped: usize,
}

/// Sweep every configured root folder once, removing orphaned `.tmp` files and
/// cider's own subtitles without a video, each older than `older_than`.
///
/// Never fails: an unreadable root is warned and skipped (fail closed — a missing
/// mount must not be mistaken for "everything here is an orphan"), and a
/// root-listing failure yields an empty summary. The caller — startup or the
/// periodic loop — is never blocked by a missing mount.
pub async fn sweep_all_roots(storage: &Storage, older_than: Duration) -> OrphanSweepSummary {
    let roots = match storage.root_folders().list().await {
        Ok(roots) => roots,
        Err(err) => {
            tracing::warn!(error = %err, "orphan sweep: could not list root folders; skipping this pass");
            return OrphanSweepSummary::default();
        }
    };
    let paths: Vec<PathBuf> = roots.iter().map(|root| PathBuf::from(&root.path)).collect();
    let mut summary = OrphanSweepSummary::default();
    for root in &roots {
        match cleanup_orphan_tmps(Path::new(&root.path), paths.clone(), older_than).await {
            Ok(report) => {
                summary.removed += report.removed;
                summary.bytes_reclaimed += report.bytes_reclaimed;
                summary.subtitles_removed += report.subtitles_removed;
                summary.roots_swept += 1;
                if 0 < report.removed || 0 < report.subtitles_removed {
                    tracing::info!(
                        root = %root.path,
                        removed = report.removed,
                        bytes = report.bytes_reclaimed,
                        subtitles_removed = report.subtitles_removed,
                        "orphan sweep: removed orphaned .tmp files and subtitles cider made of videos that are gone",
                    );
                }
            }
            Err(err) => {
                summary.roots_skipped += 1;
                tracing::warn!(
                    root = %root.path,
                    error = %err,
                    "orphan sweep: root unreadable (unmounted?); skipped, not treated as orphans",
                );
            }
        }
    }
    summary
}

/// Run the orphan sweep forever. The first pass fires immediately — that pass is
/// the startup sweep — after which each cycle re-reads the sweep cadence and the
/// `.tmp` min-age from the `reconcile_settings` row, so a
/// change applies without a restart. Spawning this loop (rather than awaiting a
/// separate startup sweep) keeps a large-library walk from delaying the server's
/// `listening` log.
pub async fn run(storage: Storage) {
    tracing::info!("periodic orphan sweep started");
    let storage = &storage;
    crate::reload::every(
        || crate::reload::reconcile(storage),
        |settings: &ReconcileSettings| settings.orphan_sweep_interval_secs.duration(),
        (),
        move |settings: ReconcileSettings, ()| async move {
            let summary =
                sweep_all_roots(storage, settings.orphan_tmp_min_age_secs.duration()).await;
            tracing::info!(
                removed = summary.removed,
                bytes = summary.bytes_reclaimed,
                subtitles_removed = summary.subtitles_removed,
                roots_swept = summary.roots_swept,
                roots_skipped = summary.roots_skipped,
                "periodic orphan sweep pass complete",
            );
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use std::time::Duration;

    use cider_core::MediaType;
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{NewRootFolder, Storage};
    use tempfile::TempDir;

    use super::{OrphanSweepSummary, sweep_all_roots};

    async fn add_root(storage: &Storage, path: &str) {
        storage
            .root_folders()
            .create(&NewRootFolder {
                path: path.to_owned(),
                media_type: MediaType::Movies,
                created_at: Timestamp::now(),
            })
            .await
            .expect("create root");
    }

    fn write_under(root: &std::path::Path, rel: &str) -> std::path::PathBuf {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, b"orphan-bytes").expect("write");
        path
    }

    // The crux: an unreadable / unmounted root is skipped — never an error,
    // never an abort — and the OTHER roots are still swept. `older_than = 0` so a
    // freshly-created `.tmp` counts as an orphan without backdating its mtime.
    #[tokio::test]
    async fn an_unreadable_root_is_skipped_and_other_roots_still_sweep() {
        let TestStorage { storage, dir: _db } = storage().await;
        let good = TempDir::new().expect("good root");
        let orphan = write_under(good.path(), "Movie/Movie.mkv.tmp.99.deadbeefdeadbeef");
        let keep = write_under(good.path(), "Movie/Movie.mkv");

        add_root(&storage, &good.path().to_string_lossy()).await;
        add_root(&storage, "/no/such/mount/point").await;

        let summary = sweep_all_roots(&storage, Duration::from_secs(0)).await;

        assert_eq!(1, summary.removed, "the readable root's orphan is removed");
        assert_eq!(1, summary.roots_swept, "only the readable root is swept");
        assert_eq!(
            1, summary.roots_skipped,
            "the unreadable root is skipped, not an error",
        );
        assert_eq!(
            u64::try_from(b"orphan-bytes".len()).expect("length fits u64"),
            summary.bytes_reclaimed,
            "reclaimed bytes equal the orphan's size",
        );
        assert!(!orphan.exists(), "the orphan .tmp is gone");
        assert!(keep.exists(), "the real file is untouched");
        storage.close().await;
    }

    // Only cider's own `.tmp.<pid>.<rand>` shape is swept; a real media file that
    // merely lives beside one is never touched.
    #[tokio::test]
    async fn a_real_file_is_never_swept() {
        let TestStorage { storage, dir: _db } = storage().await;
        let root = TempDir::new().expect("root");
        let keep = write_under(root.path(), "Show/Episode.mkv");
        add_root(&storage, &root.path().to_string_lossy()).await;

        let summary = sweep_all_roots(&storage, Duration::from_secs(0)).await;

        assert_eq!(
            0, summary.removed,
            "no orphan-shaped files, nothing removed"
        );
        assert_eq!(1, summary.roots_swept);
        assert!(keep.exists(), "the real file survives");
        storage.close().await;
    }

    #[tokio::test]
    async fn a_sweep_with_no_roots_is_an_empty_summary() {
        let TestStorage { storage, dir: _db } = storage().await;
        let summary = sweep_all_roots(&storage, Duration::from_secs(0)).await;
        assert_eq!(
            OrphanSweepSummary::default(),
            summary,
            "no configured roots means nothing is swept",
        );
        storage.close().await;
    }
}
