//! Finishing the moves of an album a stop cut short after they were recorded.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cider_storage::{LeftBy, LeftName, Storage};

use crate::error::ImportError;
use crate::fs;
use crate::fs::delete::Duplicate;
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

/// Remove inside the open folders of `library` every old name the events of `album_id` say is gone,
/// while no row records it and the name that stands holds the same file, and
/// each folder the album left with nothing in it; answers how many names went.
///
/// # Errors
/// [`ImportError`] when storage fails.
pub async fn finish(
    storage: &Storage,
    library: Library<'_>,
    album_id: i64,
) -> Result<usize, ImportError> {
    let mut standing = Vec::new();
    let mut left_folders = BTreeSet::new();
    for left in storage.activity_events().left_names(album_id).await? {
        let name = left.name.as_path();
        let Some(folder) = name.parent().filter(|_folder| library.may_change(name)) else {
            continue;
        };
        left_folders.insert(folder.to_path_buf());
        if still_named(name).await
            && storage
                .track_files()
                .by_path(&landing::display(&left.name))
                .await?
                .is_none()
        {
            standing.push(left);
        }
    }
    let mut finished = 0;
    // The run that stopped may not have brought the record onto the disk.
    if !standing.is_empty() && super::record_is_durable(storage, album_id).await {
        for left in &standing {
            finished += usize::from(remove(library.open, album_id, left).await);
        }
    }
    remove_left_folders(library, left_folders).await;
    Ok(finished)
}

async fn still_named(name: &Path) -> bool {
    match fs::identity(name).await {
        Ok(standing) => standing.is_some(),
        Err(err) => {
            tracing::warn!(name = %name.display(), error = %err, "the old name of a moved file could not be read");
            false
        }
    }
}

async fn remove(roots: &[PathBuf], album_id: i64, left: &LeftName) -> bool {
    let (copy, kept) = (left.name.clone(), left.stands.clone());
    // A song put back at its old place is no leftover, however alike it is.
    let by_bytes =
        matches!(left.by, LeftBy::Copy) && !fs::prune::is_media_name(&left.name.to_string_lossy());
    let removed = if by_bytes {
        fs::delete::delete_equal_copy(roots.to_vec(), Duplicate { copy, kept }).await
    } else {
        fs::delete::delete_second_name(roots.to_vec(), copy, kept).await
    };
    match removed {
        Ok(true) => {
            tracing::info!(album_id, name = %left.name.display(), stands = %left.stands.display(), "removed the old name of a file a stopped move had left");
        }
        Ok(false) => {}
        Err(ref err) => {
            tracing::warn!(album_id, name = %left.name.display(), error = %err, "the old name of a moved file stays");
        }
    }
    matches!(removed, Ok(true))
}

/// Remove each folder of `left`, and those above it up to its library folder,
/// while nothing is left in it; one that cannot be read or removed is only
/// logged.
pub async fn remove_left_folders(library: Library<'_>, left: BTreeSet<PathBuf>) {
    let in_reach = library.folders_in_reach();
    for folder in left.iter().rev() {
        for each in folder.ancestors() {
            match fs::prune::remove_left_folder(in_reach.clone(), each.to_path_buf()).await {
                Ok(true) => {}
                Ok(false) => break,
                Err(err) => {
                    tracing::warn!(folder = %each.display(), error = %err, "a folder an album left stays");
                    break;
                }
            }
        }
    }
}
