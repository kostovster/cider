//! Taking the old names of moved files off the disk, once their move is
//! recorded.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error as _;
use std::path::{Path, PathBuf};

use cider_storage::{LeftBy, LeftName, Storage};

use crate::error::ImportError;
use crate::fs::delete::Duplicate;
use crate::fs::{self, FileOpError};
use crate::{landing, place};

/// The library's music folders, and those of them the caller may change.
#[derive(Debug, Clone, Copy)]
pub struct Library<'folders> {
    pub all: &'folders [PathBuf],
    pub open: &'folders [PathBuf],
}

impl Library<'_> {
    fn may_change(&self, path: &Path) -> bool {
        place::root_of(path, self.all).is_some_and(|own| self.open.iter().any(|open| open == own))
    }

    // A shut library folder inside an open one looks like any empty folder.
    fn folders_in_reach(&self) -> Vec<PathBuf> {
        self.all
            .iter()
            .filter(|each| place::root_of(each, self.open).is_some())
            .cloned()
            .collect()
    }
}

/// Remove every old name still to go of album `album_id`, then each folder that
/// leaves with nothing in it; answers how many names went.
///
/// A name that holds nothing of the move any more, or that a row records,
/// stays and is to go no longer. One the disk does not give up, or that lies in
/// a folder the caller may not change, is still to go. Any failure of the disk
/// is only logged.
///
/// # Errors
/// [`ImportError`] when storage fails.
pub async fn finish(
    storage: &Storage,
    library: Library<'_>,
    album_id: i64,
) -> Result<usize, ImportError> {
    let (mut standing, mut settled) = (Vec::new(), Vec::new());
    for left in storage.left_names().of_album(album_id).await? {
        if !library.may_change(&left.name) {
            continue;
        }
        match look(storage, &left).await? {
            Look::Stands => standing.push(left),
            Look::Settled => settled.push(left),
            Look::Unseen => {}
        }
    }
    let mut removed = 0;
    // The run that stopped may not have brought the record onto the disk.
    if !standing.is_empty() && record_is_durable(storage, album_id).await {
        for left in standing {
            if let Some(went) = remove(library.open, album_id, &left).await {
                removed += usize::from(went);
                settled.push(left);
            }
        }
    }
    let gone = leave_folders(library, settled).await;
    storage.left_names().forget(&gone).await?;
    Ok(removed)
}

enum Look {
    Stands,
    // It is gone, or another song's.
    Settled,
    // The disk may not be there.
    Unseen,
}

async fn look(storage: &Storage, left: &LeftName) -> Result<Look, ImportError> {
    let path = landing::display(&left.name);
    Ok(match is_there(&left.name).await {
        Some(true) if storage.track_files().by_path(&path).await?.is_none() => Look::Stands,
        Some(true) => Look::Settled,
        Some(false) if is_there(&left.stands).await == Some(true) => Look::Settled,
        Some(false) | None => Look::Unseen,
    })
}

// `None`, logged, when the disk does not say.
async fn is_there(name: &Path) -> Option<bool> {
    fs::identity(name)
        .await
        .inspect_err(|err| {
            tracing::warn!(name = %name.display(), error = %err, "a name of a moved file could not be read");
        })
        .ok()
        .map(|standing| standing.is_some())
}

async fn record_is_durable(storage: &Storage, album_id: i64) -> bool {
    let durable = make_durable(storage).await;
    if let Err(err) = &durable {
        tracing::warn!(
            album_id,
            error = %err,
            "the old names of an album's files stay: its record is not on the disk for good",
        );
    }
    durable.is_ok()
}

async fn make_durable(storage: &Storage) -> Result<(), ImportError> {
    #[cfg(test)]
    fs::cut::step(storage.data_dir()).await?;
    storage
        .make_commits_durable()
        .await
        .map_err(ImportError::from)
}

// Whether the old name went; `None` while it is still to go.
async fn remove(roots: &[PathBuf], album_id: i64, left: &LeftName) -> Option<bool> {
    let (roots, name, stands) = (roots.to_vec(), left.name.clone(), left.stands.clone());
    let removed = match left.by {
        LeftBy::Move => fs::delete::delete_second_name(roots, name, stands).await,
        LeftBy::Copy => {
            let duplicate = Duplicate {
                copy: name,
                kept: stands,
            };
            fs::delete::delete_equal_copy(roots, duplicate).await
        }
    };
    if !matches!(removed, Ok(true)) {
        let error = removed.as_ref().err();
        tracing::warn!(
            album_id,
            name = %left.name.display(),
            stands = %left.stands.display(),
            error = error.map(tracing::field::display),
            cause = error.and_then(|err| err.source()).map(tracing::field::display),
            "an old name of an album's file stays",
        );
    }
    removed.ok()
}

// Those of `settled` whose old name and folder the disk has let go of for good:
// a power cut could bring back any other, with nothing left to tell of it.
async fn leave_folders(library: Library<'_>, settled: Vec<LeftName>) -> Vec<LeftName> {
    let in_reach = library.folders_in_reach();
    let folders: BTreeSet<&Path> = settled
        .iter()
        .filter_map(|left| left.name.parent())
        .collect();
    let mut stopped_at = BTreeMap::new();
    for folder in folders.into_iter().rev() {
        match remove_upwards(&in_reach, folder).await {
            Ok(last) => {
                stopped_at.insert(folder.to_path_buf(), last);
            }
            Err(err) => {
                tracing::warn!(folder = %folder.display(), error = %err, "a folder an album left stays");
            }
        }
    }
    let mut kept_for_good = BTreeMap::new();
    for last in stopped_at.values() {
        if !kept_for_good.contains_key(last) {
            let synced = fs::links::sync_folder(last.clone()).await;
            if let Err(err) = &synced {
                tracing::warn!(folder = %last.display(), error = %err, "the disk did not keep the removal of an album's old names");
            }
            kept_for_good.insert(last.clone(), synced.is_ok());
        }
    }
    settled
        .into_iter()
        .filter(|left| {
            left.name
                .parent()
                .and_then(|folder| stopped_at.get(folder))
                .and_then(|last| kept_for_good.get(last))
                .is_some_and(|kept| *kept)
        })
        .collect()
}

// Remove `folder` and those above it while nothing is left in them; answers the
// first that stays, a library folder at the latest.
async fn remove_upwards(library: &[PathBuf], folder: &Path) -> Result<PathBuf, FileOpError> {
    let mut last = folder;
    for each in folder.ancestors() {
        last = each;
        if !fs::prune::remove_left_folder(library.to_vec(), each.to_path_buf()).await? {
            break;
        }
    }
    Ok(last.to_path_buf())
}
