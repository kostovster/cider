//! The moves that tidy up one album, a value that cannot be wrong.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cider_core::TrackFile;

use crate::error::ImportError;
use crate::fs;
use crate::fs::delete::Duplicate;
use crate::landing;
use crate::music::relocation::{Companion, Refusal, Relocating, SongMove};
use crate::music::tidy::{AlbumChange, Example, StayReason, Staying};

const NAME_MAX_BYTES: usize = 255;

/// The moves that bring one album into its folder and under its names. Every
/// new name lies in the songs' own library folder, within the length limit, is
/// no other's of the album, and is held by nothing but the file that takes it
/// or, for a final name alone, by a song of the album that leaves it.
pub struct AlbumMoves {
    album_id: i64,
    home: PathBuf,
    folder: PathBuf,
    recorded: Vec<TrackFile>,
    songs: Vec<Renamed>,
    companions: Vec<Companion>,
}

pub struct Renamed {
    pub file: TrackFile,
    // Its album folder, or the one it lies in where that is none.
    pub old_folder: PathBuf,
    // The name it is recorded under first: its final one, or a counted one
    // beside it while another song that leaves still holds the final one.
    pub at: PathBuf,
    pub to: PathBuf,
}

impl Renamed {
    fn example(&self) -> Example {
        Example {
            old: below(&self.old_folder, Path::new(&self.file.path)),
            new: file_name(&self.to),
        }
    }
}

impl AlbumMoves {
    /// The moves of an album whose files are `recorded` and lie in `home`, most
    /// of them, into `folder`.
    pub fn new(
        album_id: i64,
        home: PathBuf,
        folder: PathBuf,
        recorded: Vec<TrackFile>,
        songs: Vec<Renamed>,
        companions: Vec<Companion>,
    ) -> Self {
        let moves = Self {
            album_id,
            home,
            folder,
            recorded,
            songs,
            companions,
        };
        debug_assert!(
            moves.invariant_held(),
            "invariant: a song moves, and every new name is its own and lies in the folder",
        );
        moves
    }

    pub const fn album_id(&self) -> i64 {
        self.album_id
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The album as it stays when `refusal` ends its move; a failed write is an
    /// error and no reason.
    pub fn refused(&self, refusal: Refusal) -> Result<Staying, ImportError> {
        let reason = match refusal {
            Refusal::SourceNotAFile(file) => StayReason::NoPlainFile(file_name(&file)),
            Refusal::NameHeld(name) => StayReason::NameHeld(below(&self.folder, &name)),
            Refusal::Link { name, source } => {
                tracing::warn!(album_id = self.album_id, name = %name.display(), error = %source, "an album stays: the disk did not take a new name");
                StayReason::LinkRefused(below(&self.folder, &name))
            }
            Refusal::SourceGone(_) | Refusal::Changed => StayReason::Changed,
            Refusal::ReadRows(err) | Refusal::Record(err) => return Err(err.into()),
            Refusal::ReadSize(err) => return Err(err),
        };
        Ok(Staying {
            folder: self.home.clone(),
            reason,
        })
    }

    pub fn songs(&self) -> usize {
        self.songs.len()
    }

    /// How many files that are no songs leave their old folder.
    pub fn files(&self) -> usize {
        self.companions
            .iter()
            .filter(|companion| !self.is_second_name(companion))
            .count()
    }

    fn is_second_name(&self, companion: &Companion) -> bool {
        match companion {
            Companion::Goes { .. } => false,
            Companion::Copy(Duplicate { kept, .. }) => {
                self.songs.iter().any(|song| song.at == *kept)
            }
        }
    }

    pub fn change(&self) -> AlbumChange {
        let old_folders: BTreeSet<&PathBuf> = self
            .songs
            .iter()
            .map(|song| &song.old_folder)
            .filter(|old| **old != self.folder)
            .collect();
        let example = self
            .songs
            .iter()
            .map(Renamed::example)
            .reduce(|first, other| if first.old == first.new { other } else { first })
            .unwrap_or_else(|| unreachable!("invariant: an album that moves has a song that does"));
        AlbumChange {
            album_id: self.album_id,
            old_folders: old_folders.into_iter().cloned().collect(),
            folder: self.folder.clone(),
            songs: self.songs.len(),
            example,
        }
    }

    /// The first move: every song to the name it is recorded under first, and
    /// the companions with them.
    pub fn first(&self) -> Relocating<'_> {
        Relocating {
            album_id: self.album_id,
            recorded: &self.recorded,
            songs: self
                .songs
                .iter()
                .map(|song| SongMove {
                    file: &song.file,
                    to: &song.at,
                })
                .collect(),
            companions: &self.companions,
        }
    }

    /// The second move, once the first is recorded as `recorded`: each song
    /// under a counted name to its own; `None` when there is none.
    pub fn second<'moves>(
        &'moves self,
        recorded: &'moves [TrackFile],
    ) -> Option<Relocating<'moves>> {
        let songs: Vec<SongMove<'_>> = self
            .songs
            .iter()
            .filter(|song| song.at != song.to)
            .filter_map(|song| {
                recorded
                    .iter()
                    .find(|file| Path::new(&file.path) == song.at)
                    .map(|file| SongMove { file, to: &song.to })
            })
            .collect();
        (!songs.is_empty()).then_some(Relocating {
            album_id: self.album_id,
            recorded,
            songs,
            companions: &[],
        })
    }

    /// Every folder a file of the album leaves, each once.
    pub fn left(&self) -> BTreeSet<PathBuf> {
        self.songs
            .iter()
            .map(|song| Path::new(&song.file.path))
            .chain(self.companions.iter().map(Companion::old_name))
            .map(folder_of)
            .collect()
    }

    fn invariant_held(&self) -> bool {
        let given = self
            .companions
            .iter()
            .filter_map(|companion| match companion {
                Companion::Goes { to, .. } => Some(to),
                Companion::Copy(_) => None,
            });
        let finals: BTreeSet<&PathBuf> = self.songs.iter().map(|song| &song.to).collect();
        let firsts: Vec<&PathBuf> = self
            .songs
            .iter()
            .map(|song| &song.at)
            .chain(given)
            .collect();
        !finals.is_empty()
            && finals.len() == self.songs.len()
            && firsts.iter().collect::<BTreeSet<_>>().len() == firsts.len()
            && firsts
                .into_iter()
                .chain(finals)
                .all(|name| fits(name) && name.starts_with(&self.folder))
    }
}

/// Whether a disk takes `path`: its whole length and its last name's.
pub fn fits(path: &Path) -> bool {
    fs::path_within_limit(path)
        && path
            .file_name()
            .is_some_and(|name| name.len() <= NAME_MAX_BYTES)
}

pub fn folder_of(path: &Path) -> PathBuf {
    path.parent().unwrap_or(path).to_path_buf()
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// `path` as text, below `folder` where it lies there.
pub fn below(folder: &Path, path: &Path) -> String {
    landing::display(path.strip_prefix(folder).unwrap_or(path))
}
