use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::{Duration, SystemTime};

use cider_test_support::plain_user;
use tempfile::TempDir;

use crate::fs::FileOpError;
use crate::fs::test::{roots, write};

use super::{OrphanSweepReport, cleanup_orphan_tmps};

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

    let report = cleanup_orphan_tmps(root, roots(&[&dir]), Duration::from_mins(5))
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

    let report = cleanup_orphan_tmps(root, roots(&[&dir]), Duration::from_mins(5))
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
    let err = cleanup_orphan_tmps(&missing, roots(&[&dir]), Duration::from_secs(0))
        .await
        .expect_err("missing root");
    assert!(matches!(err, FileOpError::Io { .. }), "got {err:?}");
}

#[tokio::test]
async fn an_own_subtitle_without_its_video_goes_with_its_folder() {
    let dir = TempDir::new().expect("tempdir");
    let gone = dir.path().join("Harbor Lights/Harbor Lights.cider.bg.srt");
    let beside_somebody_s = dir.path().join("Northbound/Northbound.cider.en.srt");
    let somebody_s = dir.path().join("Northbound/Northbound.en.srt");
    for path in [&gone, &beside_somebody_s, &somebody_s] {
        write_old(path);
    }

    let report = sweep(&dir, &[&dir]).await;

    assert_eq!(
        (
            OrphanSweepReport {
                subtitles_removed: 2,
                ..OrphanSweepReport::default()
            },
            false,
            false,
            true,
        ),
        (
            report,
            dir.path().join("Harbor Lights").exists(),
            beside_somebody_s.exists(),
            somebody_s.exists(),
        ),
        "only cider's own go, and only the folder that holds nothing else",
    );
}

#[tokio::test]
async fn an_own_subtitle_of_a_standing_video_stays() {
    let dir = TempDir::new().expect("tempdir");
    let own = dir.path().join("Harbor Lights.cider.bg.srt");
    write_old(&own);
    write(&dir.path().join("Harbor Lights.MKV"), b"video");

    let report = sweep(&dir, &[&dir]).await;

    assert_eq!((OrphanSweepReport::default(), true), (report, own.exists()),);
}

#[tokio::test]
async fn a_young_one_stays() {
    let dir = TempDir::new().expect("tempdir");
    let own = dir.path().join("Harbor Lights/Harbor Lights.cider.bg.srt");
    write(&own, b"text");

    let report = sweep(&dir, &[&dir]).await;

    assert_eq!(
        (OrphanSweepReport::default(), true),
        (report, own.exists()),
        "its video may be on its way",
    );
}

#[tokio::test]
async fn a_longer_named_film_s_stays() {
    let dir = TempDir::new().expect("tempdir");
    let theirs = dir.path().join("Harbor Lights.Extended.cider.en.srt");
    let orphaned = dir.path().join("Harbor Lights.cider.en.srt");
    for path in [&theirs, &orphaned] {
        write_old(path);
    }
    write(&dir.path().join("Harbor Lights.Extended.mkv"), b"video");

    sweep(&dir, &[&dir]).await;

    assert_eq!(
        (true, false),
        (theirs.exists(), orphaned.exists()),
        "a subtitle belongs to the video of exactly its stem",
    );
}

#[tokio::test]
async fn a_root_a_subtitle_left_empty_stays() {
    let dir = TempDir::new().expect("tempdir");
    let nested = TempDir::new_in(dir.path()).expect("a root inside the other");
    write_old(&nested.path().join("Harbor Lights.cider.en.srt"));

    let report = sweep(&dir, &[&dir, &nested]).await;

    assert_eq!(
        (1, true),
        (report.subtitles_removed, nested.path().exists()),
    );
}

#[tokio::test]
async fn an_unreadable_folder_keeps_everything() {
    let dir = TempDir::new().expect("tempdir");
    let shut = dir.path().join("Harbor Lights");
    let own = shut.join("Harbor Lights.cider.en.srt");
    write_old(&own);
    let set_mode = |mode| {
        fs::set_permissions(&shut, fs::Permissions::from_mode(mode)).expect("the mode is set");
    };

    set_mode(0o300);
    let report = plain_user::as_plain_user(|| async { sweep(&dir, &[&dir]).await });
    set_mode(0o700);

    assert_eq!((OrphanSweepReport::default(), true), (report, own.exists()),);
}

async fn sweep(library: &TempDir, all: &[&TempDir]) -> OrphanSweepReport {
    cleanup_orphan_tmps(library.path(), roots(all), Duration::from_mins(5))
        .await
        .expect("the library reads")
}

fn write_old(path: &Path) {
    write(path, b"text");
    filetime_set(path, SystemTime::now() - Duration::from_hours(1));
}

fn filetime_set(path: &std::path::Path, when: std::time::SystemTime) {
    let f = fs::OpenOptions::new().write(true).open(path).expect("open");
    f.set_modified(when).expect("set mtime");
}
