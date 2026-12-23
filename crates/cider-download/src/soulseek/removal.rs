//! The deletion of a removed batch's files: which files on disk its transfers
//! wrote, and what is deleted, left or refused.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use cider_common::path::sanitise_component;
use cider_common::redact;
use cider_common::slsk::SEPARATORS;
use jiff::Timestamp;
use reqwest::Method;

use crate::client::DownloadError;
use crate::confine::{self, Entry, path_excerpt};

use super::address::AlbumFolder;
use super::call::SlskdCall;
use super::wire::{SlskdDirectoryDownloads, SlskdEvent, SlskdFile, SlskdFileComplete, TimeField};
use super::{BatchId, SoulseekClient};

const EVENTS_SEGMENTS: [&str; 3] = ["api", "v0", "events"];
const QUERY_OFFSET: &str = "offset";
const QUERY_LIMIT: &str = "limit";
// A page of slskd's largest events stays far under the response-body cap.
const EVENTS_PAGE: usize = 1000;
const DOWNLOAD_FILE_COMPLETE: &str = "DownloadFileComplete";

impl SoulseekClient {
    pub(super) async fn delete_batch_files(
        &self,
        batch: &BatchId,
        directories: &[&SlskdDirectoryDownloads],
    ) -> Result<(), DiskFailure> {
        if directories.is_empty() {
            if let Some(folder) =
                self.reconstruct_content_path(AlbumFolder::whole(&batch.remote_dir))
            {
                tracing::warn!(
                    client = self.name,
                    folder = %path_excerpt(&folder),
                    "the removed Soulseek batch has no transfer records left to list its files; left its folder on disk"
                );
            } else {
                tracing::warn!(
                    client = self.name,
                    "the removed Soulseek batch has no transfer records left to list its files, and the client has no downloads directory; left any folder it had on disk"
                );
            }
            return Ok(());
        }
        let Some(root) = self.host_downloads_dir() else {
            return Err(DiskFailure::NoDownloadsDir);
        };
        let completions = self
            .batch_completions(directories)
            .await
            .map_err(DiskFailure::Events)?;
        let folders = self.written_folders(directories, &completions);
        let report =
            tokio::task::spawn_blocking(move || delete_batch_files_blocking(&root, &folders))
                .await
                .map_err(|err| DiskFailure::Task(err.to_string()))?;
        for outcome in &report.files {
            if let FileOutcome::Left { path, reason } = outcome {
                self.log_left_file(path, reason);
            }
        }
        report.into_result()
    }

    async fn batch_completions(
        &self,
        directories: &[&SlskdDirectoryDownloads],
    ) -> Result<Completions, DownloadError> {
        let succeeded: Vec<&SlskdFile> = directories
            .iter()
            .flat_map(|directory| &directory.files)
            .filter(|file| file.succeeded())
            .collect();
        if succeeded.is_empty() {
            Ok(Completions::default())
        } else {
            self.fetch_completions(earliest_end(&succeeded)).await
        }
    }

    // slskd lists its events newest first and stamps a completion with its
    // transfer's end, so a page past the batch's earliest end holds neither a
    // completion of the batch nor a later one naming the same path.
    async fn fetch_completions(
        &self,
        earliest_end: Option<Timestamp>,
    ) -> Result<Completions, DownloadError> {
        let mut newest_first = Vec::new();
        let mut offset = 0;
        loop {
            let page = self.fetch_events(offset).await?;
            let last_page = page.len() < EVENTS_PAGE
                || earliest_end.is_some_and(|end| {
                    page.last()
                        .and_then(SlskdEvent::time)
                        .is_some_and(|oldest| oldest < end)
                });
            newest_first.extend(
                page.iter()
                    .filter(|event| event.kind == DOWNLOAD_FILE_COMPLETE)
                    .map(SlskdEvent::completion)
                    .collect::<Result<Vec<_>, _>>()?,
            );
            if last_page {
                break Ok(Completions { newest_first });
            }
            offset += EVENTS_PAGE;
        }
    }

    async fn fetch_events(&self, offset: usize) -> Result<Vec<SlskdEvent>, DownloadError> {
        let mut url = self.base_url.endpoint(&EVENTS_SEGMENTS);
        url.query_pairs_mut()
            .append_pair(QUERY_OFFSET, &offset.to_string())
            .append_pair(QUERY_LIMIT, &EVENTS_PAGE.to_string());
        SlskdCall::Events
            .answer(self.request(Method::GET, url))
            .await
    }

    fn written_folders(
        &self,
        directories: &[&SlskdDirectoryDownloads],
        completions: &Completions,
    ) -> Vec<BatchFolder> {
        let batch_ids: Vec<&str> = directories
            .iter()
            .flat_map(|directory| &directory.files)
            .filter(|file| file.succeeded())
            .map(|file| file.id.as_str())
            .collect();
        directories
            .iter()
            .filter_map(|directory| {
                let album_folder = AlbumFolder::of(&directory.directory);
                self.reconstruct_content_path(album_folder).map(|folder| {
                    let destination = album_folder.destination();
                    let files = directory
                        .files
                        .iter()
                        .filter(|file| file.succeeded())
                        .filter_map(|file| {
                            self.written_file(completions, &batch_ids, &folder, &destination, file)
                        })
                        .collect();
                    BatchFolder { folder, files }
                })
            })
            .collect()
    }

    fn written_file(
        &self,
        completions: &Completions,
        batch_ids: &[&str],
        folder: &Path,
        destination: &str,
        file: &SlskdFile,
    ) -> Option<BatchFile> {
        match completions.written_by(&file.id, destination, batch_ids) {
            Written::File(name) => Some(BatchFile {
                name: name.to_owned(),
                size: file.size_or_zero(),
            }),
            Written::Unnamed => {
                tracing::warn!(
                    client = self.name,
                    folder = %path_excerpt(folder),
                    record = %redact::log_excerpt(&file.filename),
                    "left the file of a removed Soulseek batch's transfer record on disk: slskd's events name no file its transfer completed in the batch's folder, so the file it wrote cannot be named"
                );
                None
            }
            Written::Rewritten(name) => {
                self.log_left_file(&folder.join(name), &LeftReason::Rewritten);
                None
            }
            Written::ByAnotherRecord => None,
        }
    }

    fn log_left_file(&self, path: &Path, reason: &LeftReason) {
        match reason {
            LeftReason::Rewritten => tracing::warn!(
                client = self.name,
                path = %path_excerpt(path),
                "left a file of a removed Soulseek batch: another transfer completed the same path after it, so the file there is that transfer's download"
            ),
            LeftReason::SizeMismatch {
                on_disk_bytes,
                record_bytes,
            } => tracing::warn!(
                client = self.name,
                path = %path_excerpt(path),
                on_disk_bytes,
                record_bytes,
                "left a file under a removed Soulseek batch's name: its size differs from the batch's transfer record, so it cannot be proven this batch's download"
            ),
        }
    }
}

struct BatchFile {
    name: String,
    size: u64,
}

struct BatchFolder {
    folder: PathBuf,
    files: Vec<BatchFile>,
}

#[derive(Default)]
struct Completions {
    newest_first: Vec<SlskdFileComplete>,
}

impl Completions {
    fn written_by<'events>(
        &'events self,
        id: &str,
        destination: &str,
        batch_ids: &[&str],
    ) -> Written<'events> {
        self.newest_first
            .iter()
            .position(|completion| completion.is_by(id))
            .and_then(|at| self.newest_first.split_at_checked(at))
            .and_then(|(newer, rest)| rest.first().map(|own| (newer, own)))
            .and_then(|(newer, own)| own.name_in(destination).map(|name| (newer, own, name)))
            .map_or(Written::Unnamed, |(newer, own, name)| {
                match newer
                    .iter()
                    .find(|later| later.local_filename == own.local_filename)
                {
                    None => Written::File(name),
                    Some(later) if batch_ids.iter().any(|batch_id| later.is_by(batch_id)) => {
                        Written::ByAnotherRecord
                    }
                    Some(_later) => Written::Rewritten(name),
                }
            })
    }
}

enum Written<'events> {
    File(&'events str),
    Unnamed,
    Rewritten(&'events str),
    // A newer record of the same batch completed the path, and deletes it.
    ByAnotherRecord,
}

impl SlskdFileComplete {
    // slskd writes transfer ids in either case.
    fn is_by(&self, id: &str) -> bool {
        self.transfer.id.eq_ignore_ascii_case(id)
    }

    // Only a bare last component in a folder ending in the record's
    // destination is taken: the delete joins it to the folder cider
    // reconstructs, never to slskd's path.
    fn name_in(&self, destination: &str) -> Option<&str> {
        self.local_filename
            .rsplit_once(SEPARATORS)
            .filter(|(parent, name)| {
                parent
                    .strip_suffix(destination)
                    .is_some_and(|above| above.ends_with(SEPARATORS))
                    && sanitise_component(name) == *name
            })
            .map(|(_parent, name)| name)
    }
}

enum FileOutcome {
    Gone,
    Left { path: PathBuf, reason: LeftReason },
    Failed(String),
}

enum LeftReason {
    Rewritten,
    SizeMismatch {
        on_disk_bytes: u64,
        record_bytes: u64,
    },
}

#[derive(Default)]
struct DiskReport {
    files: Vec<FileOutcome>,
    prune_failures: Vec<String>,
}

impl DiskReport {
    fn refusing(files: &[BatchFile], refusal: &str) -> Self {
        Self {
            files: files
                .iter()
                .map(|_file| FileOutcome::Failed(refusal.to_owned()))
                .collect(),
            prune_failures: Vec::new(),
        }
    }

    fn merged(mut self, other: Self) -> Self {
        self.files.extend(other.files);
        self.prune_failures.extend(other.prune_failures);
        self
    }

    fn into_result(self) -> Result<(), DiskFailure> {
        let files = summarise_deletes(
            "Soulseek file delete(s)",
            self.files
                .into_iter()
                .map(|outcome| match outcome {
                    FileOutcome::Gone | FileOutcome::Left { .. } => Ok(()),
                    FileOutcome::Failed(reason) => Err(reason),
                })
                .collect(),
        )
        .err();
        let prunes = self.prune_failures.last().map(|last| {
            format!(
                "{} batch folder(s) could not be removed; last: {last}",
                self.prune_failures.len()
            )
        });
        match (files, prunes) {
            (None, None) => Ok(()),
            (Some(files), prunes) => Err(DiskFailure::Files { files, prunes }),
            (None, Some(prunes)) => Err(DiskFailure::Prunes(prunes)),
        }
    }
}

pub(super) enum DiskFailure {
    NoDownloadsDir,
    Task(String),
    Files {
        files: String,
        prunes: Option<String>,
    },
    Prunes(String),
    Events(DownloadError),
}

impl DiskFailure {
    pub(super) fn describe(&self) -> String {
        match self {
            Self::NoDownloadsDir => {
                "the Soulseek client has no configured downloads directory, so the batch's files cannot be located"
                    .to_owned()
            }
            Self::Task(reason) => format!("the Soulseek file-delete task failed: {reason}"),
            Self::Files { files, prunes } => prunes
                .as_ref()
                .map_or_else(|| files.clone(), |prunes| format!("{files}; {prunes}")),
            Self::Prunes(prunes) => {
                format!("every batch file is deleted or deliberately left, but {prunes}")
            }
            Self::Events(err) => {
                format!("slskd's completion events could not be read to name the batch's files: {err}")
            }
        }
    }

    pub(super) const fn records_kept(&self) -> &'static str {
        match self {
            Self::NoDownloadsDir => "its transfer records were kept",
            Self::Task(_) | Self::Events(_) => {
                "kept the batch's transfer records so a retry can find its files"
            }
            Self::Files { .. } => {
                "kept the batch's transfer records so a retry can find the files left"
            }
            Self::Prunes(_) => "kept the batch's transfer records so a retry can remove the folder",
        }
    }
}

pub(super) fn summarise_deletes(
    what: &str,
    outcomes: Vec<Result<(), String>>,
) -> Result<(), String> {
    let total = outcomes.len();
    let failures: Vec<String> = outcomes.into_iter().filter_map(Result::err).collect();
    failures.last().map_or(Ok(()), |last| {
        Err(format!(
            "{} of {total} {what} failed; last: {last}",
            failures.len()
        ))
    })
}

// `None` when a record's end does not read: no page bound then covers it.
fn earliest_end(files: &[&SlskdFile]) -> Option<Timestamp> {
    files
        .iter()
        .map(|file| file.time(TimeField::Ended))
        .collect::<Option<Vec<_>>>()
        .and_then(|ends| ends.into_iter().min())
}

// An unresolvable `root` refuses them all: containment that cannot be proven is never assumed.
fn delete_batch_files_blocking(root: &Path, folders: &[BatchFolder]) -> DiskReport {
    match std::fs::canonicalize(root) {
        Ok(canonical_root) => folders
            .iter()
            .map(|batch| delete_folder_files_blocking(&canonical_root, batch))
            .fold(DiskReport::default(), DiskReport::merged),
        Err(err) => {
            let refusal = format!("downloads directory `{}`: {err}", path_excerpt(root));
            folders
                .iter()
                .map(|batch| DiskReport::refusing(&batch.files, &refusal))
                .fold(DiskReport::default(), DiskReport::merged)
        }
    }
}

fn delete_folder_files_blocking(canonical_root: &Path, batch: &BatchFolder) -> DiskReport {
    if batch.files.is_empty() {
        return DiskReport::default();
    }
    let folder = match confine_folder_blocking(canonical_root, &batch.folder) {
        Ok(Some(folder)) => folder,
        Ok(None) => return DiskReport::default(),
        Err(refusal) => return DiskReport::refusing(&batch.files, &refusal),
    };
    DiskReport {
        files: batch
            .files
            .iter()
            .map(|file| delete_batch_file_blocking(&folder, file))
            .collect(),
        prune_failures: prune_emptied_dirs_blocking(canonical_root, &folder)
            .err()
            .into_iter()
            .collect(),
    }
}

// A symlinked folder is refused rather than followed, and so is one that resolves outside the root or onto the root itself.
fn confine_folder_blocking(
    canonical_root: &Path,
    folder: &Path,
) -> Result<Option<PathBuf>, String> {
    confine::within_blocking(canonical_root, folder, Entry::Directory)
        .map(|confined| confined.map(|confined| confined.path))
        .map_err(|refusal| refusal.to_string())
}

// A symlink or other non-regular entry holds none of the batch's bytes and is
// unlinked as the entry itself without a size check: measuring a link's target
// would mean following it.
fn delete_batch_file_blocking(folder: &Path, file: &BatchFile) -> FileOutcome {
    let target = folder.join(&file.name);
    let left = |reason| FileOutcome::Left {
        path: target.clone(),
        reason,
    };
    match std::fs::symlink_metadata(&target) {
        Err(err) if err.kind() == ErrorKind::NotFound => FileOutcome::Gone,
        Err(err) => FileOutcome::Failed(format!("`{}`: {err}", path_excerpt(&target))),
        Ok(metadata) if metadata.is_dir() => FileOutcome::Failed(format!(
            "`{}` is a directory, not a batch file",
            path_excerpt(&target)
        )),
        Ok(metadata) if metadata.is_file() && metadata.len() != file.size => {
            left(LeftReason::SizeMismatch {
                on_disk_bytes: metadata.len(),
                record_bytes: file.size,
            })
        }
        Ok(_metadata) => match std::fs::remove_file(&target) {
            Err(err) if err.kind() != ErrorKind::NotFound => {
                FileOutcome::Failed(format!("`{}`: {err}", path_excerpt(&target)))
            }
            _ => FileOutcome::Gone,
        },
    }
}

// Remove `start` and each parent it leaves empty, bottom-up, stopping at the first directory that still holds something and never removing `canonical_root` itself.
fn prune_emptied_dirs_blocking(canonical_root: &Path, start: &Path) -> Result<(), String> {
    let mut dir = start;
    while dir != canonical_root && dir.starts_with(canonical_root) {
        match std::fs::remove_dir(dir) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) if err.kind() == ErrorKind::DirectoryNotEmpty => return Ok(()),
            Err(err) => return Err(format!("`{}`: {err}", path_excerpt(dir))),
        }
        let Some(parent) = dir.parent() else {
            return Ok(());
        };
        dir = parent;
    }
    Ok(())
}

#[cfg(test)]
mod test;
