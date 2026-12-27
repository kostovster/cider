//! Placing library files at their destinations, a batch all or none; a file
//! that replaces another stays staged until its caller commits it.

use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use crate::music::parse::MusicTags;
use crate::music::payload;
use crate::music::tags::edit::Edit;
use crate::music::tags::{self, RetagError, TitleTags};

use super::roots::ReachableRoots;
use super::staging::{self, CopyCheck, FileStamp};
use super::{self as fs, FileIdentity, FileOpError, temp_name};

/// One file to place at a library path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    from: PathBuf,
    to: PathBuf,
    replaces: Option<Replaces>,
    retag: Option<TitleTags>,
}

// Whom a move may take the name of.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Replaces {
    Another(FileIdentity),
    // The moved file itself, which keeps its name.
    Itself(Seen),
}

/// A plain file as it was before anything of it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen(FileStamp);

impl Seen {
    #[must_use]
    pub const fn size_bytes(&self) -> u64 {
        self.0.len
    }
}

impl Move {
    /// A move of `from` to `to`, a name no file may hold.
    #[must_use]
    pub const fn new(from: PathBuf, to: PathBuf) -> Self {
        Self {
            from,
            to,
            replaces: None,
            retag: None,
        }
    }

    /// A move of `song` onto its own name, only while it is the file `seen`.
    #[must_use]
    pub fn in_place(song: PathBuf, seen: Seen) -> Self {
        Self {
            from: song.clone(),
            to: song,
            replaces: Some(Replaces::Itself(seen)),
            retag: None,
        }
    }

    /// The same move onto the file `replaced` that holds its destination.
    #[must_use]
    pub fn replacing(self, replaced: FileIdentity) -> Self {
        Self {
            replaces: Some(Replaces::Another(replaced)),
            ..self
        }
    }

    /// The same move landing a copy of a FLAC, MPEG or MP4 file tagged with
    /// `tags`, whose audio must stay the source's; a file that carries them
    /// already lands as it is, and stays as it is on its own name.
    #[must_use]
    pub fn retagged(self, tags: TitleTags) -> Self {
        Self {
            retag: Some(tags),
            ..self
        }
    }

    const fn is_in_place(&self) -> bool {
        matches!(self.replaces, Some(Replaces::Itself(_)))
    }
}

/// A staged copy waiting to take the name of the file it replaces; one neither
/// committed nor discarded is left for the orphan sweep.
#[derive(Debug, PartialEq, Eq)]
pub struct PendingReplacement {
    tmp: PathBuf,
    to: PathBuf,
    size_bytes: u64,
    replaced: Standing,
}

// The file a move takes the name of.
#[derive(Debug, PartialEq, Eq)]
struct Standing {
    stamp: FileStamp,
    // It is the moved file itself, which keeps its name.
    is_source: bool,
}

impl PendingReplacement {
    /// Whether the staged copy takes the name `path`.
    #[must_use]
    pub fn lands_at(&self, path: &Path) -> bool {
        self.to == path
    }

    #[must_use]
    pub const fn size_bytes(&self) -> u64 {
        self.size_bytes
    }
}

// Its `Drop` unlinks, so it never leaves the pool closure.
#[derive(Debug)]
struct StagedMoves {
    items: Vec<(PathBuf, PathBuf, Option<Standing>)>,
    committed: bool,
}

impl StagedMoves {
    // All or none: a failed rename removes every name this batch already took,
    // whose sources still hold the files.
    fn commit_blocking(mut self) -> Result<Vec<PendingReplacement>, FileOpError> {
        let staged_sizes = self
            .items
            .iter()
            .filter(|(_tmp, _to, replaced)| replaced.is_some())
            .map(|(tmp, _to, _replaced)| staging::file_stamp_blocking(tmp).map(|staged| staged.len))
            .collect::<Result<Vec<u64>, _>>()?;
        self.committed = true;
        let (fresh, replacing): (Vec<_>, Vec<_>) = std::mem::take(&mut self.items)
            .into_iter()
            .partition(|(_tmp, _to, replaced)| replaced.is_none());
        let pending: Vec<PendingReplacement> = replacing
            .into_iter()
            .zip(staged_sizes)
            .filter_map(|((tmp, to, replaced), size_bytes)| {
                replaced.map(|replaced| PendingReplacement {
                    tmp,
                    to,
                    size_bytes,
                    replaced,
                })
            })
            .collect();
        let mut landed = Vec::new();
        let outcome = fresh.iter().try_for_each(|(tmp, to, _replaced)| {
            staging::commit_blocking(tmp, to).map(|()| landed.push(to))
        });
        match outcome {
            Ok(()) => Ok(pending),
            Err(err) => {
                for (tmp, _to, _replaced) in &fresh {
                    staging::remove_staged_blocking(tmp);
                }
                for to in landed {
                    tracing::info!(path = %to.display(), "removing a moved file its failed batch had landed");
                    if let Err(err) = std::fs::remove_file(to) {
                        tracing::warn!(path = %to.display(), error = %err, "a moved file of a failed batch stays, a copy of its source");
                    }
                }
                discard_replacements_blocking(&pending);
                Err(err)
            }
        }
    }
}

impl Drop for StagedMoves {
    fn drop(&mut self) {
        if !self.committed {
            for (tmp, _, _) in &self.items {
                let _ = std::fs::remove_file(tmp);
            }
        }
    }
}

/// The plain file at `path` as it is now; `None` for a symbolic link or anything
/// else that is no plain file.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when the stat fails,
/// a file that is gone included, [`FileOpError::Task`] when the blocking task
/// did not complete.
pub async fn seen(path: &Path) -> Result<Option<Seen>, FileOpError> {
    let target = path.to_path_buf();
    fs::blocking(path, move || {
        let plain =
            fs::identity_blocking(&target)?.is_none_or(super::FileIdentity::is_regular_file);
        plain
            .then(|| staging::file_stamp_blocking(&target).map(Seen))
            .transpose()
    })
    .await
}

/// The tags of the song at `path`, told by its content whatever its name, read
/// while it is the file `seen`.
///
/// # Errors
/// [`FileOpError::Retag`] when its format or its tag does not read,
/// [`FileOpError::SourceChanged`] when another file took its name or it is
/// gone, [`FileOpError::Task`] when the blocking task did not complete.
pub async fn tags_of(path: &Path, seen: &Seen) -> Result<MusicTags, FileOpError> {
    let (song, Seen(before)) = (path.to_path_buf(), seen.clone());
    fs::blocking(path, move || {
        unchanged_blocking(&song, &before, tags::song_tags_blocking(&song))
    })
    .await
}

/// Place every move's file at its destination, hardlinked or copied, never over
/// another file, all or none; a move onto the file it replaces comes back
/// staged.
///
/// # Errors
/// `OutsideLibrary` or `DestinationExists` (one repeated in the batch too)
/// before anything is staged; `SourceChanged` or `Retag` for a refused copy;
/// any other first failure. A failed call leaves no copy and no new name.
pub async fn stage_moves(
    roots: Vec<PathBuf>,
    moves: Vec<Move>,
) -> Result<Vec<PendingReplacement>, FileOpError> {
    let Some(context) = moves.first().map(|first| first.to.clone()) else {
        return Ok(Vec::new());
    };
    fs::blocking(&context, move || stage_moves_blocking(roots, &moves)).await
}

/// Rename each staged replacement over the file it replaces, or onto its
/// destination when that file is gone; a song's own copy only over the song.
///
/// # Errors
/// [`FileOpError::DestinationExists`] when another file now holds a
/// destination, which is kept; [`FileOpError::SourceChanged`] when a song is
/// another file by now or gone; the first failed rename. The replacements not
/// committed are removed.
pub async fn commit_replacements(pending: Vec<PendingReplacement>) -> Result<(), FileOpError> {
    let Some(context) = pending.first().map(|first| first.to.clone()) else {
        return Ok(());
    };
    fs::blocking(&context, move || commit_replacements_blocking(pending)).await
}

/// Remove each staged replacement, keeping the files they would replace.
///
/// # Errors
/// [`FileOpError::Task`] when the blocking task did not complete.
pub async fn discard_replacements(pending: Vec<PendingReplacement>) -> Result<(), FileOpError> {
    let Some(context) = pending.first().map(|first| first.tmp.clone()) else {
        return Ok(());
    };
    fs::blocking(&context, move || {
        discard_replacements_blocking(&pending);
        Ok(())
    })
    .await
}

fn stage_moves_blocking(
    roots: Vec<PathBuf>,
    moves: &[Move],
) -> Result<Vec<PendingReplacement>, FileOpError> {
    let roots = ReachableRoots::resolve_blocking(roots);
    let replaced = moves
        .iter()
        .enumerate()
        .map(|(index, each)| {
            let repeated = moves[..index].iter().any(|earlier| earlier.to == each.to);
            (!repeated)
                .then_some(())
                .ok_or_else(|| fs::destination_exists(&each.to))
                .and_then(|()| roots.destination_blocking(&each.to))
                .and_then(|()| standing_replacement_blocking(each))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut staged = StagedMoves {
        items: Vec::with_capacity(moves.len()),
        committed: false,
    };
    moves
        .iter()
        .zip(replaced)
        .try_for_each(|(each, replaced)| {
            stage_move_blocking(each).map(|tmp| {
                staged
                    .items
                    .extend(tmp.map(|tmp| (tmp, each.to.clone(), replaced)));
            })
        })?;
    staged.commit_blocking()
}

// The staged copy's path; `None` for a song that stays where it is and carries
// its tags already.
fn stage_move_blocking(each: &Move) -> Result<Option<PathBuf>, FileOpError> {
    let in_place = each.is_in_place();
    if !in_place {
        tracing::info!(from = %each.from.display(), to = %each.to.display(), retagged = each.retag.is_some(), "placing a file in its title folder");
    }
    let tmp = temp_name::temp_path_for(&each.to);
    let retagged = each
        .retag
        .as_ref()
        .map_or(Ok(false), |tags| stage_retagged_blocking(each, &tmp, tags))?;
    match (retagged, in_place) {
        (true, _) => Ok(Some(tmp)),
        (false, true) => Ok(None),
        (false, false) => {
            staging::hardlink_or_copy_blocking(&each.from, &tmp, CopyCheck::SourceUnchanged)
                .map(|()| Some(tmp))
        }
    }
}

// The stamp of the file a move may replace, when it still holds the
// destination; any other file there refuses the move.
fn standing_replacement_blocking(each: &Move) -> Result<Option<Standing>, FileOpError> {
    let replaced = match &each.replaces {
        Some(Replaces::Itself(Seen(stamp))) => {
            return unchanged_blocking(&each.to, stamp, Ok(())).map(|()| {
                Some(Standing {
                    stamp: stamp.clone(),
                    is_source: true,
                })
            });
        }
        Some(Replaces::Another(replaced)) => Some(*replaced),
        None => None,
    };
    match (fs::identity_blocking(&each.to)?, replaced) {
        (None, _) => Ok(None),
        (Some(standing), Some(replaced)) if standing.same_inode(replaced) => {
            staging::file_stamp_blocking(&each.to).map(|stamp| {
                Some(Standing {
                    stamp,
                    is_source: false,
                })
            })
        }
        (Some(_), _) => Err(fs::destination_exists(&each.to)),
    }
}

// `false`, with no copy made, when the file carries every tag already.
fn stage_retagged_blocking(
    each: &Move,
    dst_tmp: &Path,
    wanted: &TitleTags,
) -> Result<bool, FileOpError> {
    let src = each.from.as_path();
    let before = match &each.replaces {
        Some(Replaces::Itself(Seen(stamp))) => stamp.clone(),
        Some(Replaces::Another(_)) | None => staging::file_stamp_blocking(src)?,
    };
    let mut source = File::open(src).map_err(|err| FileOpError::from_io(src, err))?;
    let edit = payload::retaggable_type_blocking(src).and_then(|file_type| {
        tags::edit_blocking(src, &mut source, file_type, wanted).map(|edit| (file_type, edit))
    });
    let (file_type, edit) = unchanged_blocking(src, &before, edit)?;
    if edit.is_empty() {
        return Ok(false);
    }
    staging::create_parent_blocking(dst_tmp)?;
    let copy = File::options()
        .write(true)
        .create_new(true)
        .open(dst_tmp)
        .map_err(|err| FileOpError::from_io(dst_tmp, err))?;
    write_retagged_blocking(each, &mut source, copy, &edit)
        .map_err(|err| FileOpError::from_io(dst_tmp, err))
        .and_then(|()| {
            let checked = payload::verify_audio_blocking(src, dst_tmp)
                .and_then(|()| tags::verify_names_blocking(dst_tmp, file_type, wanted));
            unchanged_blocking(src, &before, checked)
        })
        .inspect_err(|_err| staging::remove_staged_blocking(dst_tmp))
        .map(|()| true)
}

// The tags go only into this private copy, never into an inode a download or
// another library name still links.
fn write_retagged_blocking(
    each: &Move,
    source: &mut File,
    mut copy: File,
    edit: &Edit,
) -> io::Result<()> {
    edit.copy_blocking(source, &mut copy)?;
    let meta = source.metadata()?;
    // A song keeps its owner; a download's copy is cider's, as any it lands.
    if each.is_in_place()
        && let Err(err) = std::os::unix::fs::fchown(&copy, Some(meta.uid()), Some(meta.gid()))
    {
        tracing::debug!(path = %each.to.display(), error = %err, "a song written anew keeps the owner cider runs as");
    }
    copy.set_permissions(meta.permissions())?;
    copy.sync_all()
}

// What was found in the file at `path`, only while it is the one stamped
// `before`: a file that changed meanwhile fails through no fault of its own.
fn unchanged_blocking<T>(
    path: &Path,
    before: &FileStamp,
    found: Result<T, RetagError>,
) -> Result<T, FileOpError> {
    let named = || path.display().to_string();
    if staging::file_stamp_blocking(path).is_ok_and(|after| after == *before) {
        found.map_err(|source| FileOpError::Retag {
            path: named(),
            source: Box::new(source),
        })
    } else {
        Err(FileOpError::SourceChanged { path: named() })
    }
}

fn commit_replacements_blocking(pending: Vec<PendingReplacement>) -> Result<(), FileOpError> {
    let mut pending = pending.into_iter();
    let outcome = pending.by_ref().try_for_each(|each| {
        commit_replacement_blocking(&each)
            .inspect_err(|_err| staging::remove_staged_blocking(&each.tmp))
    });
    discard_replacements_blocking(&pending.collect::<Vec<_>>());
    outcome
}

fn commit_replacement_blocking(each: &PendingReplacement) -> Result<(), FileOpError> {
    if each.replaced.is_source {
        // One that is gone stays gone.
        unchanged_blocking(&each.to, &each.replaced.stamp, Ok(()))?;
        tracing::debug!(path = %each.to.display(), "a song takes its name back, written anew");
    } else {
        match staging::file_stamp_blocking(&each.to) {
            Ok(standing) if standing == each.replaced.stamp => Ok(()),
            Ok(_other) => Err(fs::destination_exists(&each.to)),
            Err(FileOpError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
                Ok(())
            }
            Err(err) => Err(err),
        }?;
        tracing::info!(path = %each.to.display(), "replacing a library file with its staged copy");
    }
    std::fs::rename(&each.tmp, &each.to).map_err(|e| FileOpError::from_io(&each.to, e))
}

fn discard_replacements_blocking(pending: &[PendingReplacement]) {
    for each in pending {
        staging::remove_staged_blocking(&each.tmp);
    }
}

#[cfg(test)]
mod test;
