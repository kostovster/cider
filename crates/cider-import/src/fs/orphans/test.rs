use std::fs;
use std::time::Duration;

use tempfile::TempDir;

use crate::fs::FileOpError;
use crate::fs::test::write;

use super::cleanup_orphan_tmps;

#[tokio::test]
async fn cleanup_keeps_a_file_that_merely_contains_the_tmp_substring() {
    // Over-match guard: a real library file whose name merely CONTAINS
    // ".tmp." — not the `.tmp.<pid>.<16-hex>` mint suffix `temp_path_for`
    // appends — must survive the sweep even when older than the floor.
    // Release-derived committed names can contain ".tmp.", so a substring
    // match would delete cider's own imports ~an hour after committing them.
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    let decoy = root.join("Movies/Film.2024.tmp.1080p.mkv");
    write(&decoy, b"a real movie");
    let old = std::time::SystemTime::now() - Duration::from_hours(1);
    filetime_set(&decoy, old);

    let report = cleanup_orphan_tmps(root, Duration::from_mins(5))
        .await
        .expect("cleanup");
    assert_eq!(
        0, report.removed,
        "a file that only contains the .tmp. substring must never be swept",
    );
    assert!(decoy.exists(), "the decoy library file survives the sweep");
}

#[tokio::test]
async fn cleanup_removes_old_orphans_keeps_fresh_and_non_tmp() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    let old_orphan = root.join("Movie/Movie.mkv.tmp.99.deadbeefdeadbeef");
    let fresh_tmp = root.join("Other/Other.mkv.tmp.99.cafef00dcafef00d");
    let real_file = root.join("Keep/Keep.mkv");
    write(&old_orphan, b"orphan");
    write(&fresh_tmp, b"fresh");
    write(&real_file, b"keep");

    // Backdate the old orphan well past the threshold.
    let old_time = std::time::SystemTime::now() - Duration::from_hours(1);
    filetime_set(&old_orphan, old_time);

    let report = cleanup_orphan_tmps(root, Duration::from_mins(5))
        .await
        .expect("cleanup");
    assert_eq!(1, report.removed, "only the aged orphan is removed");
    assert_eq!(
        u64::try_from(b"orphan".len()).expect("length fits u64"),
        report.bytes_reclaimed,
        "the reclaimed byte total is the aged orphan's size",
    );
    assert!(!old_orphan.exists(), "aged orphan removed");
    assert!(fresh_tmp.exists(), "fresh tmp preserved (in-flight import)");
    assert!(real_file.exists(), "real file preserved");
}

#[tokio::test]
async fn cleanup_on_missing_root_errors() {
    let dir = TempDir::new().expect("tempdir");
    let missing = dir.path().join("does-not-exist");
    let err = cleanup_orphan_tmps(&missing, Duration::from_secs(0))
        .await
        .expect_err("missing root");
    assert!(matches!(err, FileOpError::Io { .. }), "got {err:?}");
}

fn filetime_set(path: &std::path::Path, when: std::time::SystemTime) {
    let f = fs::OpenOptions::new().write(true).open(path).expect("open");
    f.set_modified(when).expect("set mtime");
}
