//! The files that are no songs: what lies in the folders an album leaves, and
//! where each file goes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::moves::{self, AlbumMoves, Renamed};
use super::{COUNTERS, NoMoves, Planning, Song, stays_in};
use crate::fs::contents::FolderEntry;
use crate::fs::delete::Duplicate;
use crate::fs::{self, FileIdentity, FileOpError};
use crate::landing;
use crate::music::partial;
use crate::music::relocation::Companion;
use crate::music::tidy::{Names, StayReason};
use crate::place::TitleFolder;

/// A folder the album leaves, with the files that go along.
pub struct LeftFolder {
    folder: PathBuf,
    others: Vec<FolderEntry>,
    // Each beside the old name of the recorded song it links.
    second_names: Vec<(PathBuf, PathBuf)>,
}

impl Planning<'_> {
    // The files that go along from each folder the album leaves; none from one
    // another album's songs still lie in.
    pub async fn left_folders(
        &self,
        folder: &Path,
        moving: &[&Song],
        identities: &BTreeMap<PathBuf, FileIdentity>,
    ) -> Result<Vec<LeftFolder>, NoMoves> {
        let leaving: BTreeSet<TitleFolder> = moving
            .iter()
            .filter_map(|song| self.title_folder(song.path()))
            .filter(|old| old.path() != folder)
            .collect();
        let mut left = Vec::with_capacity(leaving.len());
        for old in leaving {
            left.push(self.left_folder(old.path(), identities).await?);
        }
        Ok(left)
    }

    async fn left_folder(
        &self,
        old: &Path,
        identities: &BTreeMap<PathBuf, FileIdentity>,
    ) -> Result<LeftFolder, NoMoves> {
        let under = self
            .storage
            .track_files()
            .recorded_under(&landing::display(old))
            .await?;
        let shared = under.iter().any(|file| file.album_id != self.album.id);
        let known: BTreeSet<&Path> = under.iter().map(|file| Path::new(&file.path)).collect();
        let entries = fs::contents::contents(old)
            .await
            .map_err(|err| self.unreadable(&err))?;
        let mut left = LeftFolder {
            folder: old.to_path_buf(),
            others: Vec::new(),
            second_names: Vec::new(),
        };
        let mut unknown = Vec::new();
        for entry in entries
            .into_iter()
            .filter(|entry| !known.contains(entry.path.as_path()))
        {
            let song = identities
                .iter()
                .find(|(_, song)| song.same_inode(entry.identity))
                .map(|(song, _)| song.clone());
            if !entry.identity.is_regular_file() {
                return Err(stays_in(
                    old,
                    StayReason::NoPlainFile(moves::below(old, &entry.path)),
                ));
            }
            match (
                fs::prune::is_media_name(&moves::file_name(&entry.path)),
                song,
            ) {
                (true, Some(song)) => left.second_names.push((entry.path, song)),
                (true, None) => unknown.push(moves::below(old, &entry.path)),
                (false, _) if shared => {}
                (false, _) => left.others.push(entry),
            }
        }
        Names::of(&unknown).map_or(Ok(left), |names| {
            Err(stays_in(old, StayReason::UnknownSongs(names)))
        })
    }

    // The whole of the album's moves: its songs' and those of the files that go
    // along from the folders it leaves.
    pub async fn with_companions(
        &self,
        folder: PathBuf,
        songs: Vec<Renamed>,
        left: Vec<LeftFolder>,
    ) -> Result<AlbumMoves, NoMoves> {
        let mut names = CompanionNames {
            planning: self,
            songs: songs
                .iter()
                .flat_map(|song| [song.at.clone(), song.to.clone()])
                .chain(self.recorded_in(&folder).await?)
                .collect(),
            given: BTreeMap::new(),
            folder: &folder,
        };
        let mut companions = Vec::new();
        let mut second_names = 0;
        for old in left {
            for entry in old.others {
                let place = entry.path.strip_prefix(&old.folder);
                let to = folder.join(place.unwrap_or(&entry.path));
                companions.push(names.place(&old.folder, entry, &to).await?);
            }
            second_names += old.second_names.len();
            companions.extend(old.second_names.into_iter().filter_map(|(copy, song)| {
                songs
                    .iter()
                    .find(|renamed| Path::new(&renamed.file.path) == song)
                    .map(|renamed| {
                        Companion::Copy(Duplicate {
                            copy,
                            kept: renamed.at.clone(),
                        })
                    })
            }));
        }
        let moves = AlbumMoves {
            album_id: self.album.id,
            home: self.home(),
            folder,
            recorded: self.recorded.clone(),
            songs,
            companions,
            second_names,
        };
        debug_assert!(
            moves.invariant_held(),
            "invariant: every new name is its own"
        );
        Ok(moves)
    }
}

// The names the album's other files take in its new folder.
struct CompanionNames<'run> {
    planning: &'run Planning<'run>,
    folder: &'run Path,
    songs: BTreeSet<PathBuf>,
    // Which file goes to each name given so far.
    given: BTreeMap<PathBuf, PathBuf>,
}

impl CompanionNames<'_> {
    // `to`, or the first counted name beside it, that no other file holds; the
    // first that holds the same bytes makes the file a copy.
    async fn place(
        &mut self,
        old: &Path,
        FolderEntry { path, identity }: FolderEntry,
        to: &Path,
    ) -> Result<Companion, NoMoves> {
        let mut on_the_way: Vec<PathBuf> = to
            .ancestors()
            .skip(1)
            .take_while(|folder| *folder != self.folder)
            .map(Path::to_path_buf)
            .collect();
        on_the_way.reverse();
        if on_the_way
            .iter()
            .any(|folder| self.songs.contains(folder) || self.given.contains_key(folder))
        {
            return Err(stays_in(
                old,
                StayReason::NameHeld(moves::below(old, &path)),
            ));
        }
        self.planning.all_folders(on_the_way).await?;
        let counted = COUNTERS.map(|count| partial::counted_name(to, count));
        for name in std::iter::once(to.to_path_buf()).chain(counted) {
            if !moves::fits(&name) {
                return Err(stays_in(
                    old,
                    StayReason::NameTooLong(moves::below(old, &path)),
                ));
            }
            if self.songs.contains(&name) || self.is_folder_of_another(&name) {
                continue;
            }
            let holder = match self.given.get(&name) {
                Some(earlier) => Some(earlier.clone()),
                None => match self.planning.identity(&name).await? {
                    None => None,
                    Some(standing) if standing.same_inode(identity) => None,
                    Some(standing) if standing.is_regular_file() => Some(name.clone()),
                    Some(_no_file) => continue,
                },
            };
            let Some(holder) = holder else {
                self.given.insert(name.clone(), path.clone());
                return Ok(Companion::Goes {
                    from: path,
                    to: name,
                });
            };
            if self.same_bytes(&path, holder).await? {
                return Ok(Companion::Copy(Duplicate {
                    copy: path,
                    kept: name,
                }));
            }
        }
        Err(stays_in(
            old,
            StayReason::NameHeld(moves::below(old, &path)),
        ))
    }

    // Whether a file given a place already needs a folder of this name.
    fn is_folder_of_another(&self, name: &Path) -> bool {
        self.given
            .keys()
            .any(|given| given != name && given.starts_with(name))
    }

    async fn same_bytes(&self, path: &Path, other: PathBuf) -> Result<bool, NoMoves> {
        let own = path.to_path_buf();
        fs::blocking(path, move || fs::compare::same_bytes_blocking(&own, &other))
            .await
            .map_err(|err: FileOpError| self.planning.unreadable(&err))
    }
}
