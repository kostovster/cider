#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_common::log_capture::LogCapture;
use tempfile::TempDir;

#[tokio::test]
async fn each_file_a_title_delete_removes_is_logged_under_the_production_filter() {
    let capture = LogCapture::ciderd();
    let root = TempDir::new().expect("root folder");
    let file = root.path().join("MARK_title_delete_removed.mkv");
    std::fs::write(&file, b"movie").expect("write fixture");

    cider_import::delete_within_roots(vec![root.path().to_path_buf()], vec![file.clone()])
        .await
        .expect("delete");

    assert!(
        !file.exists()
            && capture.has_line_with(&[
                " INFO ",
                "deleting a library file from disk",
                "MARK_title_delete_removed.mkv",
            ]),
        "the removed file's INFO line passes ciderd's default filter; log:\n{}",
        capture.text(),
    );
}
