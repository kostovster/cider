use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use thiserror::Error;
use tokio::task::JoinError;

use crate::client::DownloadError;
use crate::confine::{self, ConfineError, Confined, Entry, path_excerpt};
use crate::path_mapping::PathMappings;

/// Folders no finished download's delete may be, hold or lie inside.
#[derive(Debug, Clone)]
pub struct ProtectedPaths(Vec<PathBuf>);

impl ProtectedPaths {
    #[must_use]
    pub const fn new(paths: Vec<PathBuf>) -> Self {
        Self(paths)
    }

    fn canonical(&self) -> Self {
        Self(
            self.0
                .iter()
                .map(|path| canonical_or_as_given(path))
                .collect(),
        )
    }

    fn overlap(&self, path: &Path) -> bool {
        self.0
            .iter()
            .any(|kept| kept.starts_with(path) || path.starts_with(kept))
    }
}

/// The completed output a daemon lists for one finished job, deleted only
/// inside the local side of the client's own path mapping that translated it.
#[derive(Debug)]
pub struct FinishedOutput {
    root: PathBuf,
    downloads: PathBuf,
    path: PathBuf,
    others: Vec<PathBuf>,
}

impl FinishedOutput {
    /// The output at the daemon-reported `raw_path` of a job finished under
    /// the daemon-reported downloads folder `raw_downloads`, beside the other
    /// listed jobs' `raw_others`; `None` when no mapping translates `raw_path`.
    pub(crate) fn mapped(
        mappings: &PathMappings,
        raw_downloads: &Path,
        raw_path: &Path,
        raw_others: &[&Path],
    ) -> Option<Self> {
        mappings.translate_within(raw_path).map(|mapped| Self {
            root: mapped.local_root.to_owned(),
            downloads: mappings.translate(raw_downloads).into_owned(),
            path: mapped.path,
            others: raw_others
                .iter()
                .map(|other| mappings.translate(other).into_owned())
                .collect(),
        })
    }

    /// Delete the output, file or folder, without following a symlink; a
    /// library file hardlinked to it keeps its bytes.
    ///
    /// # Errors
    /// [`DownloadError::FilesKept`] naming why nothing was deleted: the mapped
    /// folder is `/`, overlaps a protected path or lacks the downloads folder;
    /// the output is outside that folder, a symlink or overlaps another listed
    /// job's output; or it could not be removed.
    pub async fn delete(self, protected: ProtectedPaths) -> Result<(), DownloadError> {
        tokio::task::spawn_blocking(move || self.delete_blocking(&protected.canonical()))
            .await
            .map_err(|source| KeptFiles::DeleteTask { source })
            .and_then(|deleted| deleted)
            .map_err(|source| DownloadError::FilesKept { source })
    }

    fn delete_blocking(&self, protected: &ProtectedPaths) -> Result<(), KeptFiles> {
        self.checked_downloads(protected).and_then(|downloads| {
            confine::within_blocking(&downloads, &self.path, Entry::Any)
                .map_err(KeptFiles::ConfineOutput)
                .and_then(|confined| {
                    confined.map_or(Ok(()), |output| self.remove(&downloads, &output))
                })
        })
    }

    fn checked_downloads(&self, protected: &ProtectedPaths) -> Result<PathBuf, KeptFiles> {
        std::fs::canonicalize(&self.root)
            .map_err(|source| KeptFiles::ResolveRoot {
                path: path_excerpt(&self.root),
                source,
            })
            .and_then(|root| checked_root(root, protected))
            .and_then(|root| {
                std::fs::canonicalize(&self.downloads)
                    .map_err(|source| KeptFiles::ResolveDownloads {
                        path: path_excerpt(&self.downloads),
                        source,
                    })
                    .and_then(|downloads| {
                        if downloads.starts_with(&root) {
                            Ok(downloads)
                        } else {
                            Err(KeptFiles::DownloadsOutsideRoot {
                                path: path_excerpt(&downloads),
                            })
                        }
                    })
            })
    }

    fn remove(&self, downloads: &Path, output: &Confined) -> Result<(), KeptFiles> {
        self.apart_from_others(&output.path).and_then(|()| {
            // `remove_dir_all` unlinks a symlink inside the folder, never its target.
            let removed = if output.metadata.is_dir() {
                std::fs::remove_dir_all(&output.path)
            } else {
                std::fs::remove_file(&output.path)
                    .and_then(|()| prune_job_folder(downloads, &output.path))
            };
            removed
                .or_else(|err| {
                    if err.kind() == ErrorKind::NotFound {
                        Ok(())
                    } else {
                        Err(err)
                    }
                })
                .map_err(|source| KeptFiles::Remove {
                    path: path_excerpt(&output.path),
                    source,
                })
        })
    }

    fn apart_from_others(&self, output: &Path) -> Result<(), KeptFiles> {
        if self
            .others
            .iter()
            .map(|other| canonical_or_as_given(other))
            .any(|other| other.starts_with(output) || output.starts_with(&other))
        {
            Err(KeptFiles::SharedWithAnotherJob {
                path: path_excerpt(output),
            })
        } else {
            Ok(())
        }
    }
}

/// Why cider kept a finished download's files; each names the path for a log
/// line.
#[derive(Debug, Error)]
pub enum KeptFiles {
    #[error("`{path}`: {source}")]
    ResolveRoot {
        path: String,
        #[source]
        source: io::Error,
    },
    #[error("the client's mapped folder is the filesystem root")]
    FilesystemRoot,
    #[error(
        "the client's mapped folder `{path}` holds or lies inside a library folder or cider's data"
    )]
    ProtectedRoot { path: String },
    #[error("`{path}`: {source}")]
    ResolveDownloads {
        path: String,
        #[source]
        source: io::Error,
    },
    #[error("the downloads folder `{path}` the client reports lies outside its mapped folder")]
    DownloadsOutsideRoot { path: String },
    #[error(transparent)]
    ConfineOutput(ConfineError),
    #[error("`{path}` also holds another download's files")]
    SharedWithAnotherJob { path: String },
    #[error("`{path}`: {source}")]
    Remove {
        path: String,
        #[source]
        source: io::Error,
    },
    #[error("the delete did not finish: {source}")]
    DeleteTask {
        #[source]
        source: JoinError,
    },
}

/// Logs once per client that a finished job's output lay under none of its
/// path mappings, so cider deleted none of it.
#[derive(Debug, Default)]
pub struct UnmappedNotice(AtomicBool);

impl UnmappedNotice {
    /// `output` as it is, logging the first time it is `None`.
    pub fn note(&self, client: &str, output: Option<FinishedOutput>) -> Option<FinishedOutput> {
        if output.is_none() && !self.0.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                client,
                "a finished download lies under none of the client's path mappings, so cider deletes none of its files; map the client's downloads folder to delete them"
            );
        }
        output
    }
}

fn checked_root(root: PathBuf, protected: &ProtectedPaths) -> Result<PathBuf, KeptFiles> {
    if root.parent().is_none() {
        Err(KeptFiles::FilesystemRoot)
    } else if protected.overlap(&root) {
        Err(KeptFiles::ProtectedRoot {
            path: path_excerpt(&root),
        })
    } else {
        Ok(root)
    }
}

// A path that does not resolve (an unmounted library root, another job's
// output already gone) is compared as it was given.
fn canonical_or_as_given(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|err| {
        tracing::debug!(
            path = %path_excerpt(path),
            error = %err,
            "a path the finished-output delete compares does not resolve; comparing it as given",
        );
        path.to_owned()
    })
}

// SABnzbd names a one-file job by its file inside the job's own folder, which
// the delete leaves empty; a folder still holding anything stays, and so does
// a folder directly under the downloads folder, a category's.
fn prune_job_folder(downloads: &Path, file: &Path) -> std::io::Result<()> {
    match file.parent() {
        Some(folder)
            if folder
                .parent()
                .is_some_and(|parent| parent != downloads && parent.starts_with(downloads)) =>
        {
            match std::fs::remove_dir(folder) {
                Err(err) if err.kind() == ErrorKind::DirectoryNotEmpty => Ok(()),
                pruned => pruned,
            }
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod test {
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
}
