#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_common::log_capture::LogCapture;
use cider_import::TitleLevel;
use tempfile::TempDir;

#[tokio::test]
async fn each_file_a_title_delete_removes_is_logged_under_the_production_filter() {
    let capture = LogCapture::ciderd();
    let root = TempDir::new().expect("root folder");
    let file = root.path().join("MARK_title_delete_removed.mkv");
    std::fs::write(&file, b"movie").expect("write fixture");

    cider_import::delete_from_library(
        TitleLevel::Movie,
        vec![root.path().to_path_buf()],
        vec![file.clone()],
    )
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

#[tokio::test]
async fn a_library_delete_logs_each_folder_it_removes() {
    let capture = LogCapture::ciderd();
    let root = TempDir::new().expect("root folder");
    let folder = root.path().join("MARK_emptied_movie_folder (2021)");
    std::fs::create_dir(&folder).expect("movie folder");
    let file = folder.join("movie.mkv");
    std::fs::write(&file, b"movie").expect("write fixture");

    cider_import::delete_from_library(
        TitleLevel::Movie,
        vec![root.path().to_path_buf()],
        vec![file],
    )
    .await
    .expect("delete");

    assert!(
        !folder.exists()
            && capture.has_line_with(&[
                " INFO ",
                "removing an emptied library folder",
                "MARK_emptied_movie_folder (2021)",
            ]),
        "the removed folder's INFO line passes ciderd's default filter; log:\n{}",
        capture.text(),
    );
}
