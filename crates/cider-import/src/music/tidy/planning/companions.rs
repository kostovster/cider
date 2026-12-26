//! The files that are no songs: what lies in the folders an album leaves, and
//! where each file goes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::moves::{self, AlbumMoves, Renamed};
use super::{COUNTERS, NoMoves, Planning, Song};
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
    second_names: Vec<SecondName>,
}

// A name no row records that links the song recorded at `song`.
struct SecondName {
    name: PathBuf,
    song: PathBuf,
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
            self.changes_more_than_spelling(old.path(), folder).await?;
            left.push(self.left_folder(old.path(), identities).await?);
        }
        Ok(left)
    }

    // A folder the disk takes both spellings for keeps the one it has, so rows
    // that spelled the new one would not be what a listing shows.
    async fn changes_more_than_spelling(&self, old: &Path, new: &Path) -> Result<(), NoMoves> {
        for (old, new) in old
            .ancestors()
            .zip(new.ancestors())
            .take_while(|(old, new)| old != new)
        {
            if let (Some(old), Some(standing)) =
                (self.identity(old).await?, self.identity(new).await?)
                && old.same_inode(standing)
            {
                return Err(self.stays(StayReason::LinkRefused(moves::file_name(new))));
            }
        }
        Ok(())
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
                return Err(NoMoves::stays_in(
                    old,
                    StayReason::NoPlainFile(moves::below(old, &entry.path)),
                ));
            }
            match (
                fs::prune::is_media_name(&moves::file_name(&entry.path)),
                song,
            ) {
                (true, Some(song)) => left.second_names.push(SecondName {
                    name: entry.path,
                    song,
                }),
                (true, None) => unknown.push(moves::below(old, &entry.path)),
                (false, _) if shared => {}
                (false, _) => left.others.push(entry),
            }
        }
        Names::of(&unknown).map_or(Ok(left), |names| {
            Err(NoMoves::stays_in(old, StayReason::UnknownSongs(names)))
        })
    }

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
        for old in left {
            for entry in old.others {
                let place = entry.path.strip_prefix(&old.folder);
                let to = folder.join(place.unwrap_or(&entry.path));
                companions.push(names.place(&old.folder, entry, &to).await?);
            }
            companions.extend(old.second_names.into_iter().filter_map(|second| {
                songs
                    .iter()
                    .find(|renamed| Path::new(&renamed.file.path) == second.song)
                    .map(|renamed| {
                        Companion::Copy(Duplicate {
                            copy: second.name,
                            kept: renamed.at.clone(),
                        })
                    })
            }));
        }
        Ok(AlbumMoves::new(
            self.album.id,
            self.home(),
            folder,
            self.recorded.clone(),
            songs,
            companions,
        ))
    }
}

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
        file: FolderEntry,
        to: &Path,
    ) -> Result<Companion, NoMoves> {
        let held = || NoMoves::stays_in(old, StayReason::NameHeld(moves::below(old, &file.path)));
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
            return Err(held());
        }
        self.planning.all_folders(on_the_way).await?;
        let counted = COUNTERS.map(|count| partial::counted_name(to, count));
        for name in std::iter::once(to.to_path_buf()).chain(counted) {
            if !moves::fits(&name) {
                return Err(NoMoves::stays_in(
                    old,
                    StayReason::NameTooLong(moves::below(old, &file.path)),
                ));
            }
            if self.songs.contains(&name) || self.is_folder_of_another(&name) {
                continue;
            }
            let holder = match self.given.get(&name) {
                Some(earlier) => Some(earlier.clone()),
                None => match self.planning.holder(self.folder, &name, &file).await? {
                    None => None,
                    Some(standing) if standing.is_regular_file() => Some(name.clone()),
                    Some(_no_file) => continue,
                },
            };
            let Some(holder) = holder else {
                self.given.insert(name.clone(), file.path.clone());
                return Ok(Companion::Goes {
                    from: file.path,
                    to: name,
                });
            };
            if self.same_bytes(&file.path, holder).await? {
                return Ok(Companion::Copy(Duplicate {
                    copy: file.path,
                    kept: name,
                }));
            }
        }
        Err(held())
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
