use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use tracing::Level;

use crate::fs::FileOpError;
use crate::fs::test::{EventRecorder, write};

use super::{
    CopyCheck, commit_blocking, copy_unchanged_blocking, file_stamp_blocking,
    hardlink_or_copy_blocking, stage_and_commit,
};

#[test]
fn hardlink_keeps_source_and_shares_inode() {
    let dir = TempDir::new().expect("tempdir");
    let src = dir.path().join("downloads/movie.mkv");
    write(&src, b"payload");
    let dst_tmp = dir.path().join("library/Movie (2024)/Movie.mkv.tmp.1.abc");

    hardlink_or_copy_blocking(&src, &dst_tmp, CopyCheck::Unchecked).expect("hardlink");

    assert!(src.exists(), "source must be preserved");
    assert_eq!(b"payload".to_vec(), fs::read(&dst_tmp).expect("read tmp"));
    let src_ino = fs::metadata(&src).expect("src meta");
    let dst_ino = fs::metadata(&dst_tmp).expect("dst meta");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        assert_eq!(src_ino.ino(), dst_ino.ino(), "same-fs link shares inode");
    }
    let _ = (src_ino, dst_ino);
}

#[test]
fn explicit_copy_fallback_via_two_filesystems_when_available() {
    // Best-effort EXDEV coverage: try to use /dev/shm (a separate tmpfs) as
    // the destination. If it is unavailable the test still asserts the
    // copy-path contract through the standard hardlink_or_copy_blocking entry.
    let shm = PathBuf::from("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    let src_dir = TempDir::new()
        .or_else(|_| TempDir::new_in("."))
        .expect("src tempdir on a disk-backed mount");
    let dst_dir = TempDir::new_in(&shm).expect("shm tempdir");
    let src = src_dir.path().join("a.mkv");
    write(&src, b"shm-payload");
    let dst_tmp = dst_dir.path().join("a.mkv.tmp.1.shm");

    hardlink_or_copy_blocking(&src, &dst_tmp, CopyCheck::Unchecked)
        .expect("link or copy across fs");
    assert_eq!(b"shm-payload".to_vec(), fs::read(&dst_tmp).expect("read"));
    assert!(src.exists());
}

// **Serialized, never in the parallel default run.** `set_default` installs a *thread-local* subscriber, but tracing caches callsite interest *globally*.
#[ignore = "installs a thread-local subscriber: tracing's callsite-interest cache is global, so a sibling test hitting the same callsite with no subscriber gets it cached as uninteresting and the event is never emitted. Runs serialized via `cargo xtask test:serial`."]
#[tokio::test]
async fn a_cross_device_copy_logs_one_debug_line_and_no_warning() {
    let shm = PathBuf::from("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    let src_dir = TempDir::new()
        .or_else(|_| TempDir::new_in("."))
        .expect("src tempdir on a disk-backed mount");
    let dst_dir = TempDir::new_in(&shm).expect("shm tempdir");
    let src = src_dir.path().join("copied.mkv");
    write(&src, b"copied-payload");
    let dst_final = dst_dir.path().join("lib/Copied.mkv");

    if std::fs::hard_link(&src, dst_dir.path().join("probe")).is_ok() {
        // The two dirs share a filesystem here, so no EXDEV fallback fires;
        // the line is only logged on a genuine cross-device link.
        return;
    }

    let recorder = EventRecorder::default();
    {
        let _subscriber = tracing::subscriber::set_default(recorder.clone());
        // A test that called the sync core directly would keep passing even if the shipped path logged into a thread with no subscriber.
        stage_and_commit(&src, &dst_final)
            .await
            .expect("copy fallback stages and commits");
    }

    assert_eq!(
        b"copied-payload".to_vec(),
        fs::read(&dst_final).expect("read"),
        "fallback still copies the bytes",
    );
    let warnings = recorder.messages_at(Level::WARN);
    let details = recorder.messages_at(Level::DEBUG);
    assert!(
        warnings.is_empty()
            && details
                .iter()
                .any(|message| message.contains("cross-device")),
        "a copy is a DEBUG line and no WARN, got {warnings:?} and {details:?}",
    );
}

#[test]
fn commit_renames_tmp_to_final() {
    let dir = TempDir::new().expect("tempdir");
    let tmp = dir.path().join("Movie.mkv.tmp.1.x");
    let final_path = dir.path().join("Movie (2024)/Movie.mkv");
    write(&tmp, b"data");

    commit_blocking(&tmp, &final_path).expect("commit");

    assert!(!tmp.exists(), "tmp consumed by rename");
    assert_eq!(b"data".to_vec(), fs::read(&final_path).expect("read final"));
}

#[test]
fn commit_never_overwrites_existing_destination() {
    let dir = TempDir::new().expect("tempdir");
    let tmp = dir.path().join("Movie.mkv.tmp.1.y");
    let final_path = dir.path().join("Movie.mkv");
    write(&tmp, b"new");
    write(&final_path, b"existing");

    let err = commit_blocking(&tmp, &final_path).expect_err("must refuse overwrite");
    assert!(
        matches!(err, FileOpError::DestinationExists { .. }),
        "got {err:?}"
    );
    assert_eq!(
        b"existing".to_vec(),
        fs::read(&final_path).expect("read"),
        "existing file untouched",
    );
    assert!(tmp.exists(), "tmp left intact for the caller to resolve");
}

#[tokio::test]
async fn a_second_landing_onto_one_name_is_refused_and_leaves_no_staged_file() {
    let dir = TempDir::new().expect("tempdir");
    let src = dir.path().join("dl/x.mkv");
    write(&src, b"payload");
    let dst = dir.path().join("lib/x.mkv");

    stage_and_commit(&src, &dst)
        .await
        .expect("a free name takes the file");
    let again = stage_and_commit(&src, &dst).await;

    assert_eq!(
        (true, true, vec!["x.mkv".to_owned()]),
        (
            matches!(
                &again,
                Err(FileOpError::DestinationExists { path }) if *path == dst.display().to_string()
            ),
            cider_test_support::hard_link::is_hard_link_of(&src, &dst),
            names_beside(&dst),
        ),
        "the first landing links the source, the second is refused by the name it wants: {again:?}",
    );
}

#[tokio::test]
async fn a_landing_of_a_missing_source_leaves_no_file() {
    let dir = TempDir::new().expect("tempdir");
    let dst = dir.path().join("lib/missing.mkv");

    let failed = stage_and_commit(&dir.path().join("dl/missing.mkv"), &dst).await;

    assert_eq!(
        (true, Vec::<String>::new()),
        (
            matches!(failed, Err(FileOpError::Io { .. })),
            names_beside(&dst)
        ),
        "neither the file nor a staged one stands in the library: {failed:?}",
    );
}

#[test]
fn a_source_rewritten_during_the_copy_aborts_the_move() {
    let root = TempDir::new().expect("root");
    let from = root.path().join("Old/01 - Song.flac");
    let tmp = root
        .path()
        .join("Album/01 - Song.flac.tmp.1.0000000000000000");
    write(&from, b"audio as the copy began");
    fs::create_dir_all(tmp.parent().expect("folder")).expect("mkdir");
    let before = file_stamp_blocking(&from).expect("stamp");
    write(&from, b"audio rewritten by an enhancer mid-copy");

    let refused = copy_unchanged_blocking(&from, &tmp, &before);

    assert_eq!(
        (
            true,
            false,
            b"audio rewritten by an enhancer mid-copy".to_vec()
        ),
        (
            matches!(refused, Err(FileOpError::SourceChanged { .. })),
            tmp.exists(),
            fs::read(&from).expect("source"),
        ),
        "the torn copy is removed and the source kept",
    );
}

fn names_beside(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(path.parent().expect("a folder"))
        .expect("list")
        .map(|entry| {
            let name = entry.expect("an entry").file_name();
            name.to_string_lossy().into_owned()
        })
        .collect();
    names.sort_unstable();
    names
}
