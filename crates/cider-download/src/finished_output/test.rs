#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::{FinishedOutput, ProtectedPaths};
use crate::client::DownloadError;
use crate::path_mapping::{PathMapping, PathMappings};

// The daemon's view of its downloads folder.
const REMOTE: &str = "/downloads";

struct Layout {
    mapped: TempDir,
    library: TempDir,
    data: TempDir,
}

impl Layout {
    fn new() -> Self {
        Self {
            mapped: TempDir::new().expect("mapped"),
            library: TempDir::new().expect("library"),
            data: TempDir::new().expect("data"),
        }
    }

    fn output(&self, raw_downloads: &str, raw_path: &str, others: &[&str]) -> FinishedOutput {
        output_mapped_to(self.mapped.path(), raw_downloads, raw_path, others)
    }

    async fn delete(&self, output: FinishedOutput) -> Result<(), DownloadError> {
        output
            .delete(ProtectedPaths::new(vec![
                self.library.path().to_owned(),
                self.data.path().to_owned(),
            ]))
            .await
    }

    fn job_folder(&self, name: &str) -> PathBuf {
        job_folder(&self.mapped.path().join("cider").join(name))
    }
}

fn mapping_to(local: &Path) -> PathMappings {
    PathMappings::new(vec![PathMapping::new(
        REMOTE.to_owned(),
        local.to_str().expect("utf-8").to_owned(),
    )])
}

fn output_mapped_to(
    local: &Path,
    raw_downloads: &str,
    raw_path: &str,
    others: &[&str],
) -> FinishedOutput {
    let others: Vec<&Path> = others.iter().map(Path::new).collect();
    FinishedOutput::mapped(
        &mapping_to(local),
        Path::new(raw_downloads),
        Path::new(raw_path),
        &others,
    )
    .expect("the mapping translates the job's path")
}

fn job_folder(folder: &Path) -> PathBuf {
    std::fs::create_dir_all(folder.join("Sample")).expect("job folder");
    std::fs::write(folder.join("movie.mkv"), b"movie").expect("job file");
    std::fs::write(folder.join("Sample/sample.mkv"), b"sample").expect("sample file");
    folder.to_owned()
}

fn refused_for(result: &Result<(), DownloadError>, words: &str) -> bool {
    matches!(result, Err(DownloadError::FilesKept { source }) if source.to_string().contains(words))
}

#[tokio::test]
async fn a_finished_job_s_folder_is_deleted_with_everything_in_it() {
    let layout = Layout::new();
    let folder = layout.job_folder("Movie.2024");

    layout
        .delete(layout.output(REMOTE, "/downloads/cider/Movie.2024", &[]))
        .await
        .expect("the folder is inside the mapped downloads folder");

    assert!(!folder.exists(), "the job's folder is gone");
    assert!(
        layout.mapped.path().join("cider").is_dir(),
        "the category folder stays"
    );
}

#[tokio::test]
async fn a_one_file_job_s_file_and_its_emptied_folder_go_and_a_category_folder_stays() {
    let layout = Layout::new();
    let alone = layout.mapped.path().join("cider/Movie.2024");
    let shared = layout.mapped.path().join("cider/Other.2024");
    for folder in [&alone, &shared] {
        std::fs::create_dir_all(folder).expect("job folder");
        std::fs::write(folder.join("movie.mkv"), b"movie").expect("job file");
    }
    std::fs::write(shared.join("movie.nfo"), b"nfo").expect("other file");
    let flat = layout.mapped.path().join("cider/Flat.2024.mkv");
    std::fs::write(&flat, b"movie").expect("flat file");

    for raw in [
        "/downloads/cider/Movie.2024/movie.mkv",
        "/downloads/cider/Other.2024/movie.mkv",
        "/downloads/cider/Flat.2024.mkv",
    ] {
        layout
            .delete(layout.output(REMOTE, raw, &[]))
            .await
            .expect("deleted");
    }

    assert!(!alone.exists(), "the emptied job folder is removed");
    assert!(
        shared.join("movie.nfo").exists(),
        "a folder still holding a file stays"
    );
    assert!(
        !flat.exists(),
        "a file straight in the category folder goes"
    );
    assert!(
        layout.mapped.path().join("cider").is_dir(),
        "the category folder stays"
    );
}

#[tokio::test]
async fn a_library_file_hardlinked_to_the_output_keeps_its_bytes() {
    let layout = Layout::new();
    let folder = layout.job_folder("Movie.2024");
    let twin = layout.library.path().join("Movie (2024).mkv");
    std::fs::hard_link(folder.join("movie.mkv"), &twin).expect("hardlink import");

    layout
        .delete(layout.output(REMOTE, "/downloads/cider/Movie.2024", &[]))
        .await
        .expect("deleted");

    assert!(!folder.exists(), "the download's name is gone");
    assert_eq!(
        b"movie".as_slice(),
        std::fs::read(&twin).expect("the library file reads"),
        "the library's name of the same file keeps its bytes"
    );
}

#[test]
fn a_path_no_mapping_translates_lists_no_output() {
    let layout = Layout::new();
    for mappings in [PathMappings::default(), mapping_to(layout.mapped.path())] {
        assert!(
            FinishedOutput::mapped(
                &mappings,
                Path::new(REMOTE),
                Path::new("/elsewhere/cider/Movie.2024"),
                &[],
            )
            .is_none(),
            "a client with no mapping for the path deletes nothing"
        );
    }
}

#[tokio::test]
async fn a_daemon_reporting_the_filesystem_root_as_its_downloads_folder_deletes_nothing() {
    let layout = Layout::new();
    let folder = layout.job_folder("Movie.2024");

    let result = layout
        .delete(layout.output("/", "/downloads/cider/Movie.2024", &[]))
        .await;

    assert!(
        refused_for(&result, "lies outside its mapped folder"),
        "{result:?}"
    );
    assert!(folder.join("movie.mkv").exists());
}

#[tokio::test]
async fn a_mapping_onto_the_filesystem_root_deletes_nothing() {
    let layout = Layout::new();

    let result = layout
        .delete(output_mapped_to(
            Path::new("/"),
            REMOTE,
            "/downloads/nonexistent-cider-job",
            &[],
        ))
        .await;

    assert!(refused_for(&result, "filesystem root"), "{result:?}");
}

#[tokio::test]
async fn output_inside_a_library_root_is_never_deleted() {
    // The mapping points the daemon's folder at the library itself.
    let layout = Layout::new();
    let movie = job_folder(&layout.library.path().join("cider/Movie (2024)"));

    let result = layout
        .delete(output_mapped_to(
            layout.library.path(),
            REMOTE,
            "/downloads/cider/Movie (2024)",
            &[],
        ))
        .await;

    assert!(refused_for(&result, "library folder"), "{result:?}");
    assert!(
        movie.join("movie.mkv").exists(),
        "the library keeps its files"
    );
}

#[tokio::test]
async fn a_mapping_root_that_holds_a_library_root_deletes_nothing() {
    let layout = Layout::new();
    let parent = layout
        .library
        .path()
        .parent()
        .expect("temp parent")
        .to_owned();
    let folder = layout.job_folder("Movie.2024");

    let result = layout
        .delete(output_mapped_to(
            &parent,
            REMOTE,
            "/downloads/whatever",
            &[],
        ))
        .await;

    assert!(refused_for(&result, "library folder"), "{result:?}");
    assert!(folder.join("movie.mkv").exists());
}

#[tokio::test]
async fn a_mapping_root_inside_cider_s_data_deletes_nothing() {
    let layout = Layout::new();
    let inside = layout.data.path().join("downloads");
    let folder = job_folder(&inside.join("cider/Movie.2024"));

    let result = layout
        .delete(output_mapped_to(
            &inside,
            REMOTE,
            "/downloads/cider/Movie.2024",
            &[],
        ))
        .await;

    assert!(refused_for(&result, "cider's data"), "{result:?}");
    assert!(folder.join("movie.mkv").exists());
}

#[tokio::test]
async fn a_symlink_in_the_download_folder_pointing_into_the_library_is_never_followed() {
    let layout = Layout::new();
    let movie = job_folder(&layout.library.path().join("Movie (2024)"));
    std::fs::create_dir_all(layout.mapped.path().join("cider")).expect("category");
    std::os::unix::fs::symlink(&movie, layout.mapped.path().join("cider/Movie.2024"))
        .expect("job symlink");
    std::os::unix::fs::symlink(layout.library.path(), layout.mapped.path().join("linked"))
        .expect("folder symlink");

    let job = layout
        .delete(layout.output(REMOTE, "/downloads/cider/Movie.2024", &[]))
        .await;
    let through = layout
        .delete(layout.output(REMOTE, "/downloads/linked/Movie (2024)", &[]))
        .await;

    assert!(refused_for(&job, "symlink"), "{job:?}");
    assert!(
        through.is_err(),
        "a path through a linked folder resolves outside: {through:?}"
    );
    assert!(
        movie.join("movie.mkv").exists(),
        "the library keeps its files"
    );
}

#[tokio::test]
async fn the_downloads_folder_itself_is_never_deleted() {
    let layout = Layout::new();
    let folder = layout.job_folder("Movie.2024");

    let result = layout.delete(layout.output(REMOTE, REMOTE, &[])).await;

    assert!(result.is_err(), "the downloads folder is no job's output");
    assert!(folder.join("movie.mkv").exists());
}

#[tokio::test]
async fn output_holding_or_inside_another_job_s_output_is_kept() {
    let layout = Layout::new();
    let folder = layout.job_folder("Movie.2024");
    for (ours, theirs) in [
        ("/downloads/cider", "/downloads/cider/Movie.2024"),
        ("/downloads/cider/Movie.2024", "/downloads/cider"),
    ] {
        let result = layout.delete(layout.output(REMOTE, ours, &[theirs])).await;

        assert!(refused_for(&result, "another download"), "{result:?}");
        assert!(folder.join("movie.mkv").exists());
    }
}

#[tokio::test]
async fn output_already_gone_is_no_failure() {
    let layout = Layout::new();

    layout
        .delete(layout.output(REMOTE, "/downloads/cider/Gone", &[]))
        .await
        .expect("nothing left to delete");
}
