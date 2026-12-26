//! Giving an album's recorded files new names, all of them or none: each is
//! linked under its new name, recorded there, and only then loses the old one.

mod healing;

use std::collections::BTreeSet;
use std::error::Error as _;
use std::path::{Path, PathBuf};

use cider_core::TrackFile;
use cider_storage::{CopySettled, Relocation, SettledUnit, Storage, StorageError};
use jiff::Timestamp;

use crate::error::ImportError;
use crate::fs::delete::Duplicate;
use crate::fs::links::{LinkRefusal, Linked};
use crate::fs::prune::EmptiedFolder;
use crate::fs::{self, FileOpError};
use crate::{landing, place};

pub use self::healing::{Library, finish, remove_left_folders};

/// One album's files to move, and what goes with them.
pub struct Relocating<'album> {
    pub album_id: i64,
    /// Every recorded file of the album, as the caller read it.
    pub recorded: &'album [TrackFile],
    pub songs: Vec<SongMove<'album>>,
    pub companions: &'album [Companion],
}

/// A recorded file and the name it takes, which no other file holds.
#[derive(Clone, Copy)]
pub struct SongMove<'album> {
    pub file: &'album TrackFile,
    pub to: &'album Path,
}

/// A file no row records that goes with the album's songs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Companion {
    /// It moves to `to`, a name no other file holds.
    Goes { from: PathBuf, to: PathBuf },
    /// It is deleted: the file at the kept name is itself or holds its bytes.
    Copy(Duplicate),
}

impl Companion {
    /// The name it has before the move.
    pub fn old_name(&self) -> &Path {
        match self {
            Self::Goes { from, .. } => from,
            Self::Copy(Duplicate { copy, .. }) => copy,
        }
    }

    fn kept_name(&self) -> &Path {
        match self {
            Self::Goes { to, .. } => to,
            Self::Copy(Duplicate { kept, .. }) => kept,
        }
    }

    fn settled(&self) -> CopySettled {
        match self {
            Self::Goes { from, to } => CopySettled::Moved {
                from: landing::display(from),
                to: landing::display(to),
            },
            Self::Copy(Duplicate { copy, kept }) => CopySettled::RemovedCopy {
                copy: landing::display(copy),
                kept: landing::display(kept),
            },
        }
    }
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

/// Move the album's songs to their new names inside the open folders of
/// `library` and take its
/// companions along; an old name that cannot be removed afterwards is only
/// logged. A power cut leaves each row naming a file that holds its audio.
///
/// # Errors
/// [`Refusal`], with every row as it was and the new names this move made gone
/// again; one that linked a file of the album before it stands.
pub async fn relocate(
    storage: &Storage,
    library: Library<'_>,
    moving: &Relocating<'_>,
    at: Timestamp,
) -> Result<(), Refusal> {
    let (roots, mut placed) = (library.open, Vec::new());
    match place_and_record(storage, roots, moving, at, &mut placed).await {
        Ok(()) => {
            if record_is_durable(storage, moving.album_id).await {
                leave(roots, moving).await;
            }
            Ok(())
        }
        Err(refusal) => {
            withdraw(roots, moving.album_id, placed).await;
            Err(refusal)
        }
    }
}

// An old name of the album's files waits for this; `false`, logged, when the disk
// refuses.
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

async fn place_and_record<'album>(
    storage: &Storage,
    roots: &[PathBuf],
    moving: &Relocating<'album>,
    at: Timestamp,
    placed: &mut Vec<Placed<'album>>,
) -> Result<(), Refusal> {
    place(roots, moving, placed).await?;
    sync_names(roots, moving).await?;
    record(storage, moving, at).await
}

// A file and the new name it is linked under.
#[derive(Clone, Copy)]
struct Link<'album> {
    from: &'album Path,
    to: &'album Path,
}

// A link the move made, and the folders made for it.
struct Placed<'album> {
    link: Link<'album>,
    made: Option<EmptiedFolder>,
}

fn links<'album>(moving: &Relocating<'album>) -> Vec<Link<'album>> {
    let songs = moving.songs.iter().map(|song| Link {
        from: Path::new(&song.file.path),
        to: song.to,
    });
    let companions = moving
        .companions
        .iter()
        .filter_map(|companion| match companion {
            Companion::Goes { from, to } => Some(Link { from, to }),
            Companion::Copy(_) => None,
        });
    songs.chain(companions).collect()
}

async fn place<'album>(
    roots: &[PathBuf],
    moving: &Relocating<'album>,
    placed: &mut Vec<Placed<'album>>,
) -> Result<(), Refusal> {
    for link in links(moving) {
        let Link { from, to } = link;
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
        // A name that stood before is not the move's to take back.
        if let Some(made) = made {
            placed.push(Placed {
                link,
                made: made
                    .into_iter()
                    .next()
                    .map(|top| EmptiedFolder::new(to.parent().unwrap_or(to).to_path_buf(), top)),
            });
        }
    }
    Ok(())
}

// A name is on the disk for good once its folder is synced, and so is each
// folder above up to the library folder, whoever made it: a stopped move may
// have, a moment ago.
async fn sync_names(roots: &[PathBuf], moving: &Relocating<'_>) -> Result<(), Refusal> {
    let mut synced = BTreeSet::new();
    let names = moving
        .songs
        .iter()
        .map(|song| song.to)
        .chain(moving.companions.iter().map(Companion::kept_name));
    for name in names {
        let folders = name
            .ancestors()
            .skip(1)
            .take_while(|folder| place::root_of(folder, roots).is_some());
        for folder in folders {
            if synced.insert(folder) {
                fs::links::sync_folder(folder.to_path_buf())
                    .await
                    .map_err(|source| Refusal::Link {
                        name: name.to_path_buf(),
                        source,
                    })?;
            }
        }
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
    let mut settled = Vec::with_capacity(moving.songs.len() + moving.companions.len());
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
    settled.extend(moving.companions.iter().map(Companion::settled));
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
    for companion in moving.companions {
        let removed = match companion {
            Companion::Goes { from, to } => remove_name(roots, from, to).await,
            Companion::Copy(duplicate) => {
                fs::delete::delete_equal_copy(roots.to_vec(), duplicate.clone()).await
            }
        };
        warn_if_left(moving.album_id, companion.old_name(), removed);
    }
    for SongMove { file, to } in &moving.songs {
        let old = Path::new(&file.path);
        warn_if_left(moving.album_id, old, remove_name(roots, old, to).await);
    }
}

// Every name the move made goes while it links the file it was made for, and so
// does each folder that leaves empty: the last made first, since it may lie in
// an earlier one.
async fn withdraw(roots: &[PathBuf], album_id: i64, placed: Vec<Placed<'_>>) {
    let mut folders = Vec::new();
    for Placed { link, made } in placed.into_iter().rev() {
        let removed = remove_name(roots, link.to, link.from).await;
        warn_if_left(album_id, link.to, removed);
        folders.extend(made);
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
