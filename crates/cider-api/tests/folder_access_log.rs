//! Why cider cannot use a library folder reaches the log once per change.

#![allow(clippy::expect_used)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use cider_api::folder::{FolderAccess, FolderJudge};
use cider_common::log_capture::LogCapture;
use cider_test_support::as_plain_user;
use tempfile::TempDir;

#[test]
fn a_folder_that_stays_closed_is_logged_once_with_its_error() {
    let capture = LogCapture::ciderd();

    let judged = as_plain_user(|| async {
        let library = TempDir::new().expect("tempdir");
        let judge = FolderJudge::default();
        let judged = [0o000, 0o000, 0o755, 0o000, 0o555, 0o755].map(|mode| {
            set_mode(library.path(), mode);
            judge.clone().judge(library.path(), false)
        });
        (judged, library.path().to_string_lossy().into_owned())
    });

    let (access, folder) = judged;
    let output = capture.text();
    let warns: Vec<&str> = output
        .lines()
        .filter(|line| line.contains(" WARN ") && line.contains(&folder))
        .collect();
    assert_eq!(
        [
            FolderAccess::Closed,
            FolderAccess::Closed,
            FolderAccess::Ready,
            FolderAccess::Closed,
            FolderAccess::ReadOnly,
            FolderAccess::Ready,
        ],
        access,
    );
    assert_eq!(
        (3, true),
        (
            warns.len(),
            warns.iter().all(|line| line.contains("Permission denied")),
        ),
        "closed, closed again after it opened, then read-only; captured:\n{output}",
    );
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .expect("set the folder's mode");
}
