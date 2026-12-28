//! Which music folders the tidy-up and the writing of names into songs may use,
//! and why each other one is left alone.

use std::path::{Path, PathBuf};

use cider_core::MediaType;
use cider_import::ImportError;
use cider_import::fs::{self, FileOpError};
use cider_import::music::tidy::LibraryFolders;
use cider_storage::Storage;
use serde::Serialize;
use utoipa::ToSchema;

use crate::folder::{FolderAccess, FolderJudge};

/// The library's music folders as cider may use them now.
#[derive(Debug, Clone)]
pub struct MusicFolders {
    /// All of them, told which are fit for a tidy-up.
    pub library: LibraryFolders,
    /// Those cider may write to, one on a disk that does not tell upper from
    /// lower case among them.
    pub writable: Vec<PathBuf>,
    /// Those not fit for a tidy-up, in library-folder order.
    pub left_out: Vec<LeftOutFolder>,
}

/// A music folder the tidy-up leaves alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LeftOutFolder {
    /// The library folder's whole path.
    pub path: String,
    pub reason: LeftOutReason,
}

/// Why the tidy-up leaves a music folder alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LeftOutReason {
    /// No folder is at the path, or an empty one where files are known to be.
    Missing,
    /// cider may not list or enter it.
    NoAccess,
    /// cider may not write to it.
    ReadOnly,
    /// Its disk does not tell upper from lower case.
    CaseBlind,
}

impl LeftOutReason {
    fn of(access: FolderAccess, case_blind: bool) -> Option<Self> {
        match access {
            FolderAccess::Missing => Some(Self::Missing),
            FolderAccess::Closed => Some(Self::NoAccess),
            FolderAccess::ReadOnly => Some(Self::ReadOnly),
            FolderAccess::Ready => case_blind.then_some(Self::CaseBlind),
        }
    }
}

impl MusicFolders {
    /// Ask `judge` of every music folder on record, read from the disk now.
    ///
    /// # Errors
    /// [`ImportError`] when storage fails or a folder found fit to use cannot be
    /// read any more.
    pub async fn judge(storage: &Storage, judge: &FolderJudge) -> Result<Self, ImportError> {
        let stats = storage.root_folders().stats().await?;
        let mut judged = Vec::new();
        for folder in storage.root_folders().list().await? {
            if folder.media_type == MediaType::Music {
                let holds_files = stats
                    .get(&folder.id)
                    .is_some_and(|held| 0 < held.file_bytes);
                let path = PathBuf::from(folder.path);
                let access = judge_off_the_runtime(judge, &path, holds_files).await?;
                judged.push((path, access));
            }
        }
        let writable: Vec<PathBuf> = judged
            .iter()
            .filter(|(_, access)| matches!(access, FolderAccess::Ready))
            .map(|(path, _)| path.clone())
            .collect();
        let library = LibraryFolders::judge(storage, &writable).await?;
        let left_out = judged
            .into_iter()
            .filter_map(|(path, access)| {
                LeftOutReason::of(access, library.case_blind().contains(&path)).map(|reason| {
                    LeftOutFolder {
                        path: path.display().to_string(),
                        reason,
                    }
                })
            })
            .collect();
        Ok(Self {
            library,
            writable,
            left_out,
        })
    }
}

async fn judge_off_the_runtime(
    judge: &FolderJudge,
    path: &Path,
    holds_files: bool,
) -> Result<FolderAccess, FileOpError> {
    let (judge, at) = (judge.clone(), path.to_path_buf());
    fs::blocking(path, move || Ok(judge.judge(&at, holds_files))).await
}

#[cfg(test)]
mod test {
    use super::LeftOutReason;
    use crate::folder::FolderAccess;

    #[test]
    fn a_folder_is_left_out_for_what_cider_may_not_do_and_then_for_its_disk() {
        let told = [
            FolderAccess::Ready,
            FolderAccess::ReadOnly,
            FolderAccess::Closed,
            FolderAccess::Missing,
        ]
        .map(|access| [false, true].map(|case_blind| LeftOutReason::of(access, case_blind)));

        assert_eq!(
            [
                [None, Some(LeftOutReason::CaseBlind)],
                [Some(LeftOutReason::ReadOnly); 2],
                [Some(LeftOutReason::NoAccess); 2],
                [Some(LeftOutReason::Missing); 2],
            ],
            told,
        );
    }

    #[test]
    fn a_case_blind_folder_is_served_by_that_name() {
        assert_eq!(
            serde_json::json!("case_blind"),
            serde_json::json!(LeftOutReason::CaseBlind),
        );
    }
}
