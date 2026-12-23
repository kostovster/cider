use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;

use crate::fs::test::write;

use super::{HardlinkProbe, PROBE_MARKER, probe_hardlink};

#[tokio::test]
async fn probe_hardlink_same_dir_links_and_leaves_no_orphan() {
    let dir = TempDir::new().expect("tempdir");
    let downloads = dir.path().join("downloads");
    let root = dir.path().join("library/Movies");
    fs::create_dir_all(&downloads).expect("mk downloads");
    fs::create_dir_all(&root).expect("mk root");

    assert_eq!(
        HardlinkProbe::Linked,
        probe_hardlink(&downloads, &root).await,
        "a same-filesystem pair must hard-link",
    );
    assert!(
        !has_probe_leftover(&downloads),
        "no probe temp may survive in the downloads dir",
    );
    assert!(
        !has_probe_leftover(&root),
        "no probe temp may survive in the root folder",
    );
}

#[tokio::test]
async fn probe_hardlink_same_directory_pair_still_links() {
    // A degenerate config where the downloads dir IS a root folder: distinct
    // temp names on each side mean the link still succeeds (linking a file to
    // a second name in one directory is fine), so the probe reports Linked.
    let dir = TempDir::new().expect("tempdir");
    let shared = dir.path().join("shared");
    fs::create_dir_all(&shared).expect("mk shared");
    assert_eq!(
        HardlinkProbe::Linked,
        probe_hardlink(&shared, &shared).await
    );
    assert!(!has_probe_leftover(&shared), "both temps cleaned up");
}

#[tokio::test]
async fn probe_hardlink_missing_downloads_dir_is_unavailable() {
    let dir = TempDir::new().expect("tempdir");
    let missing = dir.path().join("no-downloads");
    let root = dir.path().join("library");
    fs::create_dir_all(&root).expect("mk root");
    assert!(
        matches!(
            probe_hardlink(&missing, &root).await,
            HardlinkProbe::Unavailable { .. }
        ),
        "an absent downloads dir cannot be probed",
    );
}

#[tokio::test]
async fn probe_hardlink_missing_root_folder_is_unavailable_and_cleans_source() {
    let dir = TempDir::new().expect("tempdir");
    let downloads = dir.path().join("downloads");
    fs::create_dir_all(&downloads).expect("mk downloads");
    let missing_root = dir.path().join("does-not-exist");
    assert!(
        matches!(
            probe_hardlink(&downloads, &missing_root).await,
            HardlinkProbe::Unavailable { .. }
        ),
        "an absent root folder cannot be probed",
    );
    assert!(
        !has_probe_leftover(&downloads),
        "the source temp is cleaned up even when the link target is missing",
    );
}

#[tokio::test]
async fn probe_hardlink_cross_device_reports_cross_device() {
    // A genuine cross-device pair: downloads on the default fs, root on
    // /dev/shm (a separate tmpfs). Unavailable on macOS / a CI box without
    // /dev/shm — skip then, matching the EXDEV coverage above.
    let shm = PathBuf::from("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    let downloads_dir = TempDir::new()
        .or_else(|_| TempDir::new_in("."))
        .expect("downloads tempdir on a disk-backed mount");
    let root_dir = TempDir::new_in(&shm).expect("shm tempdir");

    // Confirm the two really are cross-device before asserting; when they
    // happen to share a filesystem the probe correctly links instead.
    let precheck_src = downloads_dir.path().join("probe-precheck");
    write(&precheck_src, b"x");
    let precheck_dst = root_dir.path().join("probe-precheck-link");
    if fs::hard_link(&precheck_src, &precheck_dst).is_ok() {
        let _ = fs::remove_file(&precheck_dst);
        return;
    }

    assert_eq!(
        HardlinkProbe::CrossDevice,
        probe_hardlink(downloads_dir.path(), root_dir.path()).await,
        "a cross-mount pair must report CrossDevice (EXDEV)",
    );
    assert!(
        !has_probe_leftover(downloads_dir.path()),
        "the source temp is cleaned up despite the failed cross-device link",
    );
}

fn has_probe_leftover(dir: &std::path::Path) -> bool {
    fs::read_dir(dir).is_ok_and(|rd| {
        rd.flatten()
            .any(|entry| entry.file_name().to_string_lossy().contains(PROBE_MARKER))
    })
}
