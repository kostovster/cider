//! Giving an album's recorded files new names, all of them or none: each is
//! linked under its new name, recorded there, and only then loses the old one.

use std::collections::BTreeSet;
use std::error::Error as _;
use std::path::{Path, PathBuf};

use cider_core::TrackFile;
use cider_storage::{CopySettled, Relocation, SettledUnit, Storage, StorageError};
use jiff::Timestamp;

use crate::error::ImportError;
use crate::fs::links::{LinkRefusal, Linked};
use crate::fs::prune::EmptiedFolder;
use crate::fs::{self, FileOpError};
use crate::landing;

/// One album's files to move.
pub struct Relocating<'album> {
    pub album_id: i64,
    /// Every recorded file of the album, as the caller read it.
    pub recorded: &'album [TrackFile],
    pub songs: Vec<SongMove<'album>>,
}

/// A recorded file and the name it takes, which no other file holds.
#[derive(Clone, Copy)]
pub struct SongMove<'album> {
    pub file: &'album TrackFile,
    pub to: &'album Path,
}

/// Why an album's files kept their names.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    #[error("a file it moves is gone")]
    SourceGone(PathBuf),
    #[error("a file it moves is no regular file")]
    SourceNotAFile(PathBuf),
    #[error("another file holds a new name")]
    NameHeld(PathBuf),
    #[error("its files could not be placed")]
    Link {
        name: PathBuf,
        #[source]
        source: FileOpError,
    },
    #[error("a file of the album was recorded or changed since the plan")]
    Changed,
    #[error("its files could not be read again")]
    ReadRows(#[source] StorageError),
    #[error("a new name's size could not be read")]
    ReadSize(#[source] ImportError),
    #[error("its record failed")]
    Record(#[source] StorageError),
}

/// Move the album's songs to their new names inside `roots`; an old name that
/// cannot be removed afterwards is only logged.
///
/// # Errors
/// [`Refusal`], with every file under its old name alone and every row as it
/// was.
pub async fn relocate(
    storage: &Storage,
    roots: &[PathBuf],
    moving: &Relocating<'_>,
    at: Timestamp,
) -> Result<(), Refusal> {
    let mut placed = Vec::new();
    let recorded = match place(roots, moving, &mut placed).await {
        Ok(()) => record(storage, moving, at).await,
        Err(refusal) => Err(refusal),
    };
    match recorded {
        Ok(()) => {
            leave(roots, moving).await;
            Ok(())
        }
        Err(refusal) => {
            withdraw(roots, moving.album_id, placed).await;
            Err(refusal)
        }
    }
}

struct Placed<'album> {
    from: &'album Path,
    to: &'album Path,
    // The folders made for the name, or its own when a stopped move had placed it.
    folder: Option<EmptiedFolder>,
}

async fn place<'album>(
    roots: &[PathBuf],
    moving: &Relocating<'album>,
    placed: &mut Vec<Placed<'album>>,
) -> Result<(), Refusal> {
    for &SongMove { file, to } in &moving.songs {
        let from = Path::new(&file.path);
        let Linked { made } = fs::links::link(roots.to_vec(), from.to_path_buf(), to.to_path_buf())
            .await
            .map_err(|refusal| match refusal {
                LinkRefusal::SourceGone => Refusal::SourceGone(from.to_path_buf()),
                LinkRefusal::SourceNotAFile => Refusal::SourceNotAFile(from.to_path_buf()),
                LinkRefusal::NameHeld => Refusal::NameHeld(to.to_path_buf()),
                LinkRefusal::Refused(source) => Refusal::Link {
                    name: to.to_path_buf(),
                    source,
                },
            })?;
        let folder = to.parent().unwrap_or(to).to_path_buf();
        let top = made.map_or_else(|| Some(folder.clone()), |made| made.into_iter().next());
        placed.push(Placed {
            from,
            to,
            folder: top.map(|top| EmptiedFolder::new(folder, top)),
        });
    }
    Ok(())
}

async fn record(storage: &Storage, moving: &Relocating<'_>, at: Timestamp) -> Result<(), Refusal> {
    let now = storage
        .track_files()
        .by_album(moving.album_id)
        .await
        .map_err(Refusal::ReadRows)?;
    if named(&now) != named(moving.recorded) {
        return Err(Refusal::Changed);
    }
    let mut relocations = Vec::with_capacity(moving.songs.len());
    let mut settled = Vec::with_capacity(moving.songs.len());
    for SongMove { file, to } in &moving.songs {
        let size_bytes = landing::file_size(to).await.map_err(Refusal::ReadSize)?;
        if size_bytes != file.size_bytes {
            tracing::debug!(
                file_id = file.id,
                recorded = file.size_bytes,
                on_disk = size_bytes,
                "a moved file's size is recorded as it is on disk",
            );
        }
        let path = landing::display(to);
        settled.push(CopySettled::Moved {
            from: file.path.clone(),
            to: path.clone(),
        });
        relocations.push(Relocation {
            file: (*file).clone(),
            path,
            size_bytes,
        });
    }
    storage
        .track_files()
        .record_settled(&SettledUnit {
            album_id: moving.album_id,
            landed: &[],
            replacements: &[],
            relocations: &relocations,
            reassignments: &[],
            removals: &[],
            settled: &settled,
            monitors_album: false,
            at,
        })
        .await
        .map_err(Refusal::Record)?
        .then_some(())
        .ok_or(Refusal::Changed)
}

async fn leave(roots: &[PathBuf], moving: &Relocating<'_>) {
    for SongMove { file, to } in &moving.songs {
        let old = Path::new(&file.path);
        warn_if_left(moving.album_id, old, remove_name(roots, old, to).await);
    }
}

// Every new name goes while it links the file it was made for, and so does each
// folder that leaves empty.
async fn withdraw(roots: &[PathBuf], album_id: i64, placed: Vec<Placed<'_>>) {
    let mut folders = Vec::new();
    for Placed { from, to, folder } in placed {
        warn_if_left(album_id, to, remove_name(roots, to, from).await);
        folders.extend(folder);
    }
    if let Err(err) = fs::prune::prune_empty_folders(roots.to_vec(), folders).await {
        tracing::warn!(album_id, error = %err, "a folder made for an album that stays could not be removed");
    }
}

async fn remove_name(roots: &[PathBuf], name: &Path, kept: &Path) -> Result<bool, FileOpError> {
    fs::delete::delete_second_name(roots.to_vec(), name.to_path_buf(), kept.to_path_buf()).await
}

fn warn_if_left(album_id: i64, name: &Path, removed: Result<bool, FileOpError>) {
    let error = match removed {
        Ok(true) => return,
        Ok(false) => None,
        Err(err) => Some(err),
    };
    tracing::warn!(
        album_id,
        name = %name.display(),
        error = error.as_ref().map(tracing::field::display),
        cause = error.as_ref().and_then(|err| err.source()).map(tracing::field::display),
        "a second name of an album's file stays",
    );
}

fn named(files: &[TrackFile]) -> BTreeSet<(i64, &str)> {
    files
        .iter()
        .map(|file| (file.id, file.path.as_str()))
        .collect()
}
