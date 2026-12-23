use std::fs;

use tempfile::TempDir;

use crate::fs::FileOpError;
use crate::fs::test::write;

use super::stage_release_blocking;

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
