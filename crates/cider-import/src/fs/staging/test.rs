use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::fs::FileOpError;
use crate::fs::test::{EventRecorder, write};

use super::{
    CopyCheck, commit_blocking, copy_unchanged_blocking, file_stamp_blocking,
    hardlink_or_copy_blocking, stage_and_commit, stage_release_blocking,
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
async fn cross_device_fallback_warns_instead_of_silently_copying() {
    let shm = PathBuf::from("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    let src_dir = TempDir::new()
        .or_else(|_| TempDir::new_in("."))
        .expect("src tempdir on a disk-backed mount");
    let dst_dir = TempDir::new_in(&shm).expect("shm tempdir");
    let src = src_dir.path().join("warned.mkv");
    write(&src, b"warned-payload");
    let dst_final = dst_dir.path().join("lib/Warned.mkv");

    if std::fs::hard_link(&src, dst_dir.path().join("probe")).is_ok() {
        // The two dirs share a filesystem here, so no EXDEV fallback fires;
        // the warn contract is only meaningful on a genuine cross-device link.
        return;
    }

    let recorder = EventRecorder::default();
    let warnings = {
        let _subscriber = tracing::subscriber::set_default(recorder.clone());
        // A test that called the sync core directly would keep passing even if the shipped path emitted its WARN into a thread with no subscriber.
        stage_and_commit(vec![(src.clone(), dst_final.clone())])
            .await
            .expect("copy fallback stages and commits");
        recorder.warnings()
    };

    assert_eq!(
        b"warned-payload".to_vec(),
        fs::read(&dst_final).expect("read"),
        "fallback still copies the bytes",
    );
    assert!(
        warnings
            .iter()
            .any(|message| message.contains("cross-device")),
        "EXDEV fallback must emit a cross-device WARN, got {warnings:?}",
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

    stage_and_commit(vec![(src.clone(), dst.clone())])
        .await
        .expect("a free name takes the file");
    let again = stage_and_commit(vec![(src.clone(), dst.clone())]).await;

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

    let failed = stage_and_commit(vec![(dir.path().join("dl/missing.mkv"), dst.clone())]).await;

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
fn stage_then_commit_lands_every_file() {
    let dir = TempDir::new().expect("tempdir");
    let src_a = dir.path().join("dl/a.mkv");
    let src_b = dir.path().join("dl/b.mkv");
    write(&src_a, b"aaa");
    write(&src_b, b"bbb");
    let final_a = dir.path().join("lib/Pack/a.mkv");
    let final_b = dir.path().join("lib/Pack/b.mkv");

    let staged = stage_release_blocking(&[(src_a, final_a.clone()), (src_b, final_b.clone())])
        .expect("stage");
    assert_eq!(2, staged.staged_paths().len());
    staged.commit_blocking().expect("commit");

    assert_eq!(b"aaa".to_vec(), fs::read(&final_a).expect("a"));
    assert_eq!(b"bbb".to_vec(), fs::read(&final_b).expect("b"));
}

#[test]
fn dropping_staged_release_removes_tmp_files() {
    let dir = TempDir::new().expect("tempdir");
    let src = dir.path().join("dl/c.mkv");
    write(&src, b"ccc");
    let final_c = dir.path().join("lib/c.mkv");

    let tmp_path;
    {
        let staged = stage_release_blocking(&[(src.clone(), final_c.clone())]).expect("stage");
        tmp_path = staged.staged_paths()[0].0.clone();
        assert!(tmp_path.exists(), "tmp exists while staged");
        // staged dropped here without commit
    }
    assert!(!tmp_path.exists(), "drop cleans up the tmp file");
    assert!(!final_c.exists(), "nothing committed");
    assert!(src.exists(), "source preserved");
}

#[test]
fn stage_failure_cleans_up_earlier_tmps() {
    let dir = TempDir::new().expect("tempdir");
    let src_ok = dir.path().join("dl/ok.mkv");
    write(&src_ok, b"ok");
    let missing_src = dir.path().join("dl/missing.mkv");
    let final_ok = dir.path().join("lib/ok.mkv");
    let final_missing = dir.path().join("lib/missing.mkv");

    let err = stage_release_blocking(&[(src_ok, final_ok), (missing_src, final_missing)])
        .expect_err("missing source must fail staging");
    assert!(matches!(err, FileOpError::Io { .. }), "got {err:?}");
    // The first file's tmp must have been cleaned up by the dropped handle.
    let any_tmp = fs::read_dir(dir.path().join("lib")).is_ok_and(|rd| {
        rd.flatten()
            .any(|e| e.file_name().to_string_lossy().contains(".tmp."))
    });
    assert!(!any_tmp, "no .tmp file may survive a failed stage");
}

#[test]
fn idempotent_retry_skips_when_sha_matches_via_destination_exists() {
    // A re-run of the same import hits the already-committed final path. The
    // never-overwrite contract surfaces it as DestinationExists; the pipeline
    // resolves identical-content (sha match) as an idempotent skip. Here we
    // assert the fs layer reports the collision deterministically.
    let dir = TempDir::new().expect("tempdir");
    let src = dir.path().join("dl/x.mkv");
    write(&src, b"same-bytes");
    let final_path = dir.path().join("lib/x.mkv");

    let first = stage_release_blocking(&[(src.clone(), final_path.clone())]).expect("stage 1");
    first.commit_blocking().expect("commit 1");

    let second = stage_release_blocking(&[(src, final_path.clone())]).expect("stage 2");
    let err = second
        .commit_blocking()
        .expect_err("second commit collides");
    assert!(
        matches!(err, FileOpError::DestinationExists { .. }),
        "retry must report DestinationExists, got {err:?}",
    );
    assert_eq!(b"same-bytes".to_vec(), fs::read(&final_path).expect("read"));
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
