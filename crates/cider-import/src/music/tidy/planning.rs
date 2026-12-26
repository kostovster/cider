//! What the tidy-up does with one album, read from the library and the disk
//! with nothing changed.

mod companions;
pub mod moves;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use cider_core::{Album, Artist, FileTitle, MediaType, ReleaseType, SlotTitle, Track, TrackFile};
use cider_storage::{RecordedUnder, Storage, StorageError};

use super::{LibraryFolders, Names, StayReason, Staying};
use crate::error::ImportError;
use crate::fs::contents::FolderEntry;
use crate::fs::{self, FileIdentity, FileOpError};
use crate::music::folder::ArtistAlbums;
use crate::music::matching;
use crate::music::parse;
use crate::music::partial;
use crate::music::settling::TitlePlacement;
use crate::naming::{self, FolderMark};
use crate::place::{self, TitleFolder};
use crate::{landing, reference};

use self::moves::{AlbumMoves, Renamed};

// The most copy counters the twin rule reads in a name.
const COUNTERS: RangeInclusive<usize> = 1..=99;

pub enum Plan {
    InPlace,
    Moves(AlbumMoves),
    Stays(Staying),
    LeftOut,
}

enum NoMoves {
    InPlace,
    LeftOut,
    Stays(Staying),
    Failed(ImportError),
}

impl NoMoves {
    fn stays_in(folder: &Path, reason: StayReason) -> Self {
        Self::Stays(Staying {
            folder: folder.to_path_buf(),
            reason,
        })
    }

    fn planned(self, folders: BTreeSet<PathBuf>) -> Result<Planned, ImportError> {
        let plan = match self {
            Self::InPlace => Plan::InPlace,
            Self::LeftOut => Plan::LeftOut,
            Self::Stays(staying) => Plan::Stays(staying),
            Self::Failed(err) => return Err(err),
        };
        Ok(Planned { plan, folders })
    }
}

impl From<ImportError> for NoMoves {
    fn from(err: ImportError) -> Self {
        Self::Failed(err)
    }
}

impl From<StorageError> for NoMoves {
    fn from(err: StorageError) -> Self {
        Self::Failed(err.into())
    }
}

impl Names {
    fn of(names: &[String]) -> Option<Self> {
        names.split_first().map(|(first, others)| Self {
            first: first.clone(),
            more: others.len(),
        })
    }
}

/// An album's plan, and every album folder it was read from: those its songs
/// lie in and the one they belong in.
pub struct Planned {
    pub plan: Plan,
    pub folders: BTreeSet<PathBuf>,
}

impl Planned {
    /// # Errors
    /// [`ImportError`] when storage fails or the look into a song did not
    /// complete; tags that do not read name nothing and are no error.
    pub async fn read(
        storage: &Storage,
        folders: &LibraryFolders,
        album: &Album,
    ) -> Result<Self, ImportError> {
        let artist_albums = ArtistAlbums::read(storage, album.artist_id).await?;
        Self::among(storage, folders, album, &artist_albums).await
    }

    /// The plan of `album`, one of `artist_albums`.
    ///
    /// # Errors
    /// As [`Self::read`].
    pub async fn among(
        storage: &Storage,
        folders: &LibraryFolders,
        album: &Album,
        artist_albums: &ArtistAlbums,
    ) -> Result<Self, ImportError> {
        let planning = Planning {
            storage,
            folders,
            album,
            artist_albums,
            recorded: storage.track_files().by_album(album.id).await?,
        };
        let target = match planning.target().await {
            Ok(target) => target,
            Err(none) => return none.planned(BTreeSet::new()),
        };
        let folders = planning.read_folders(&target.folder);
        match planning.moves(target).await {
            Ok(moves) => Ok(Self {
                plan: Plan::Moves(moves),
                folders,
            }),
            Err(none) => none.planned(folders),
        }
    }
}

struct Target {
    artist: Artist,
    root: PathBuf,
    folder: PathBuf,
}

struct Song {
    file: TrackFile,
    track: Track,
    // The scheme's.
    name: String,
}

impl Song {
    fn path(&self) -> &Path {
        Path::new(&self.file.path)
    }
}

struct Planning<'run> {
    storage: &'run Storage,
    folders: &'run LibraryFolders,
    album: &'run Album,
    artist_albums: &'run ArtistAlbums,
    recorded: Vec<TrackFile>,
}

impl Planning<'_> {
    async fn target(&self) -> Result<Target, NoMoves> {
        if self.recorded.is_empty() {
            return Err(NoMoves::InPlace);
        }
        let artist = reference::album_artist(self.storage, self.album).await?;
        let root = reference::root_path(self.storage, artist.root_folder_id).await?;
        self.all_in(&root)?;
        let folder = self.folder(&artist, &root).await?;
        // One library folder can lie where another's artist folder would.
        self.belongs_in(&folder, &root)?;
        Ok(Target {
            artist,
            root,
            folder,
        })
    }

    async fn moves(
        &self,
        Target {
            artist,
            root,
            folder,
        }: Target,
    ) -> Result<AlbumMoves, NoMoves> {
        let tracks = self.storage.tracks().by_album(self.album.id).await?;
        let songs = self.songs(&artist, &tracks).await?;
        let moving = self.moving(&folder, &songs)?;
        self.only_folders_lead_to(&root, &folder, &moving).await?;
        let identities = self.identities(&moving).await?;
        let left = self.left_folders(&folder, &moving, &identities).await?;
        let renamed = self.renamed(&folder, &songs, &moving, &identities).await?;
        self.titled_as_recorded(&tracks, &moving).await?;
        self.with_companions(folder, renamed, left).await
    }

    fn read_folders(&self, target: &Path) -> BTreeSet<PathBuf> {
        self.recorded
            .iter()
            .map(|file| self.old_folder(Path::new(&file.path)))
            .chain([target.to_path_buf()])
            .collect()
    }

    // An album with a song in a library folder that is shut is nobody's to
    // judge; only then does a song elsewhere hold it.
    fn all_in(&self, root: &Path) -> Result<(), NoMoves> {
        let paths = || self.recorded.iter().map(|file| Path::new(&file.path));
        if paths().any(|path| self.lies_in_a_shut_folder(path)) {
            return Err(NoMoves::LeftOut);
        }
        for path in paths() {
            match place::root_of(path, &self.folders.all) {
                Some(own) if own == root => {}
                Some(_other) => return Err(self.other_library_folder(path)),
                None => {
                    return Err(self.stays(StayReason::OutsideLibrary(landing::display(path))));
                }
            }
        }
        Ok(())
    }

    fn belongs_in(&self, folder: &Path, root: &Path) -> Result<(), NoMoves> {
        if self.lies_in_a_shut_folder(folder) {
            Err(NoMoves::LeftOut)
        } else if place::root_of(folder, &self.folders.all) == Some(root) {
            Ok(())
        } else {
            Err(self.other_library_folder(Path::new(&self.recorded[0].path)))
        }
    }

    fn lies_in_a_shut_folder(&self, path: &Path) -> bool {
        place::root_of(path, &self.folders.all)
            .is_some_and(|own| !self.folders.open.iter().any(|open| open == own))
    }

    fn other_library_folder(&self, song: &Path) -> NoMoves {
        self.stays(StayReason::OtherLibraryFolder(landing::display(song)))
    }

    // The scheme's folder, unless all the album's songs lie in one that is its
    // own already and no other album uses.
    async fn folder(&self, artist: &Artist, root: &Path) -> Result<PathBuf, NoMoves> {
        let scheme = self.artist_albums.scheme_folder(self.album, artist, root);
        let held: BTreeSet<Option<TitleFolder>> = self
            .recorded
            .iter()
            .map(|file| self.title_folder(Path::new(&file.path)))
            .collect();
        let own = match held.into_iter().collect::<Vec<_>>().as_slice() {
            [Some(only)] => Some(only.path().to_path_buf()),
            _ => None,
        }
        .filter(|only| *only != scheme && only.parent() == scheme.parent())
        .filter(|only| {
            only.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| own_folder_names(self.album).iter().any(|own| own == name))
        });
        Ok(match own {
            Some(own) if self.uses_alone(&own).await? => own,
            _ => scheme,
        })
    }

    async fn uses_alone(&self, folder: &Path) -> Result<bool, StorageError> {
        self.recorded_under(folder)
            .await
            .map(|under| under.iter().all(|file| file.album_id == self.album.id))
    }

    // The songs on record below `folder`, but for those of another library
    // folder that lies in it.
    async fn recorded_under(&self, folder: &Path) -> Result<Vec<RecordedUnder>, StorageError> {
        let library_folder = |path: &Path| place::root_of(path, &self.folders.all);
        let own = library_folder(folder);
        let mut under = self
            .storage
            .track_files()
            .recorded_under(&landing::display(folder))
            .await?;
        under.retain(|file| library_folder(Path::new(&file.path)) == own);
        Ok(under)
    }

    async fn songs(&self, artist: &Artist, tracks: &[Track]) -> Result<Vec<Song>, NoMoves> {
        let placement = TitlePlacement::read(self.storage, self.album, artist).await?;
        let mut songs = Vec::with_capacity(self.recorded.len());
        let mut uncredited = Vec::new();
        for file in &self.recorded {
            let Some(track) = tracks.iter().find(|track| track.id == file.track_id) else {
                return Err(self.stays(StayReason::Changed));
            };
            let path = Path::new(&file.path);
            if placement.lacks_credit(track) {
                uncredited.push(self.below(path));
            }
            songs.push(Song {
                name: placement.track_file_name(&landing::extension_lossy(path), track, None),
                file: file.clone(),
                track: track.clone(),
            });
        }
        Names::of(&uncredited).map_or(Ok(songs), |names| {
            Err(self.stays(StayReason::UnknownArtists(names)))
        })
    }

    // The songs that get another path, no two of the album wanting one name.
    fn moving<'songs>(
        &self,
        folder: &Path,
        songs: &'songs [Song],
    ) -> Result<Vec<&'songs Song>, NoMoves> {
        let moving: Vec<&Song> = songs
            .iter()
            .filter(|song| folder.join(&song.name) != song.path())
            .collect();
        if moving.is_empty() {
            return Err(NoMoves::InPlace);
        }
        let mut names = BTreeSet::new();
        for song in songs {
            if !names.insert(song.name.as_str()) {
                return Err(self.stays(StayReason::NameWantedTwice(song.name.clone())));
            }
            if !moves::fits(&folder.join(&song.name)) {
                return Err(self.stays(StayReason::NameTooLong(song.name.clone())));
            }
        }
        Ok(moving)
    }

    // Every folder on the way to a song's old or new name is one, or is not
    // there yet.
    async fn only_folders_lead_to(
        &self,
        root: &Path,
        folder: &Path,
        moving: &[&Song],
    ) -> Result<(), NoMoves> {
        let on_the_way: BTreeSet<PathBuf> = moving
            .iter()
            .filter_map(|song| song.path().parent())
            .chain([folder])
            .flat_map(Path::ancestors)
            .filter(|each| each.starts_with(root) && *each != root)
            .map(Path::to_path_buf)
            .collect();
        self.all_folders(on_the_way.into_iter().collect()).await
    }

    // `folders` come each before those below it.
    async fn all_folders(&self, folders: Vec<PathBuf>) -> Result<(), NoMoves> {
        match fs::contents::first_no_folder(folders).await {
            Ok(None) => Ok(()),
            Ok(Some(FolderEntry { path, identity })) => {
                let name = moves::file_name(&path);
                Err(self.stays(if identity.is_regular_file() {
                    StayReason::NameHeld(name)
                } else {
                    StayReason::NoPlainFile(name)
                }))
            }
            Err(err) => Err(self.unreadable(&err)),
        }
    }

    async fn identities(
        &self,
        moving: &[&Song],
    ) -> Result<BTreeMap<PathBuf, FileIdentity>, NoMoves> {
        let mut identities = BTreeMap::new();
        for song in moving {
            let identity = self
                .identity(song.path())
                .await?
                .ok_or_else(|| self.stays(StayReason::SongMissing(self.below(song.path()))))?;
            if !identity.is_regular_file() {
                return Err(self.stays(StayReason::NoPlainFile(self.below(song.path()))));
            }
            identities.insert(song.path().to_path_buf(), identity);
        }
        Ok(identities)
    }

    async fn renamed(
        &self,
        folder: &Path,
        songs: &[Song],
        moving: &[&Song],
        identities: &BTreeMap<PathBuf, FileIdentity>,
    ) -> Result<Vec<Renamed>, NoMoves> {
        let leaving: BTreeSet<&Path> = moving.iter().map(|song| song.path()).collect();
        let mut taken: BTreeSet<PathBuf> =
            songs.iter().map(|song| folder.join(&song.name)).collect();
        let recorded = self.recorded_in(folder).await?;
        let mut renamed = Vec::with_capacity(moving.len());
        for song in moving {
            let to = folder.join(&song.name);
            let held = || self.stays(StayReason::NameHeld(song.name.clone()));
            let source = FolderEntry {
                path: song.path().to_path_buf(),
                identity: identities[song.path()],
            };
            let at = if leaving.contains(to.as_path()) {
                let free = self
                    .counted(folder, &to, &source, |name| {
                        taken.contains(name) || recorded.contains(name)
                    })
                    .await?
                    .ok_or_else(held)?;
                taken.insert(free.clone());
                free
            } else if !recorded.contains(&to) && self.holder(folder, &to, &source).await?.is_none()
            {
                to.clone()
            } else {
                return Err(held());
            };
            renamed.push(Renamed {
                file: song.file.clone(),
                old_folder: self.old_folder(song.path()),
                at,
                to,
            });
        }
        Ok(renamed)
    }

    // The first counted name beside `name` that `file` can take.
    async fn counted<T>(
        &self,
        folder: &Path,
        name: &Path,
        file: &FolderEntry,
        taken: T,
    ) -> Result<Option<PathBuf>, NoMoves>
    where
        T: Fn(&Path) -> bool,
    {
        for count in COUNTERS {
            let counted = partial::counted_name(name, count);
            if moves::fits(&counted)
                && !taken(&counted)
                && self.holder(folder, &counted, file).await?.is_none()
            {
                return Ok(Some(counted));
            }
        }
        Ok(None)
    }

    // What holds the name in `folder` that `file` would take; not the file
    // itself, which a stopped run linked there. A disk that takes the name for
    // the one the file has already gives it no other.
    async fn holder(
        &self,
        folder: &Path,
        name: &Path,
        file: &FolderEntry,
    ) -> Result<Option<FileIdentity>, NoMoves> {
        let standing = self.identity(name).await?;
        if !standing.is_some_and(|standing| standing.same_inode(file.identity)) {
            return Ok(standing);
        }
        let two = fs::names::are_two(&file.path, name)
            .await
            .map_err(|err| self.unreadable(&err))?;
        two.then_some(None)
            .ok_or_else(|| self.stays(StayReason::LinkRefused(moves::below(folder, name))))
    }

    // An old name that says which song it is spares the look into its file.
    async fn titled_as_recorded(&self, tracks: &[Track], moving: &[&Song]) -> Result<(), NoMoves> {
        let titles: Vec<(i64, SlotTitle)> = tracks
            .iter()
            .map(|track| (track.id, SlotTitle::new(&track.title)))
            .collect();
        let mut wrong = Vec::new();
        for song in moving {
            let own = SlotTitle::new(&song.track.title);
            if own.named_by_file_name(&moves::file_name(song.path())) {
                continue;
            }
            let title = parse::read_tags(song.path())
                .await
                .map_err(ImportError::from)?
                .title
                .and_then(|title| FileTitle::new(&title, Some(song.track.track_number)));
            if title.is_some_and(|title| names_another(&title, &own, song.track.id, &titles)) {
                wrong.push(self.below(song.path()));
            }
        }
        Names::of(&wrong).map_or(Ok(()), |names| {
            Err(self.stays(StayReason::OtherTitles(names)))
        })
    }

    async fn recorded_in(&self, folder: &Path) -> Result<BTreeSet<PathBuf>, StorageError> {
        self.recorded_under(folder)
            .await
            .map(|under| under.into_iter().map(|file| file.path.into()).collect())
    }

    async fn identity(&self, path: &Path) -> Result<Option<FileIdentity>, NoMoves> {
        fs::identity(path)
            .await
            .map_err(|err| self.unreadable(&err))
    }

    fn title_folder(&self, path: &Path) -> Option<TitleFolder> {
        TitleFolder::of(MediaType::Music, path, &self.folders.all)
    }

    fn home(&self) -> PathBuf {
        let paths: Vec<&str> = self
            .recorded
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        place::home_of(MediaType::Music, &paths, &self.folders.all).map_or_else(
            || moves::folder_of(Path::new(paths[0])),
            |home| home.path().to_path_buf(),
        )
    }

    // A song's album folder, or the folder it lies in where that is none.
    fn old_folder(&self, song: &Path) -> PathBuf {
        self.title_folder(song).map_or_else(
            || moves::folder_of(song),
            |folder| folder.path().to_path_buf(),
        )
    }

    fn below(&self, song: &Path) -> String {
        moves::below(&self.old_folder(song), song)
    }

    fn stays(&self, reason: StayReason) -> NoMoves {
        NoMoves::stays_in(&self.home(), reason)
    }

    fn unreadable(&self, err: &FileOpError) -> NoMoves {
        tracing::warn!(album_id = self.album.id, error = %err, "an album stays: its files could not be read");
        self.stays(StayReason::Unreadable)
    }
}

// Every name the folder of `album` can carry, whichever albums of its name
// stand beside it.
fn own_folder_names(album: &Album) -> [String; 3] {
    let beside = |release_type| {
        FolderMark::of(
            album,
            &[Album {
                id: !album.id,
                release_type,
                ..album.clone()
            }],
        )
    };
    let another_type = if matches!(album.release_type, ReleaseType::Album) {
        ReleaseType::Single
    } else {
        ReleaseType::Album
    };
    [None, beside(another_type), beside(album.release_type)]
        .map(|mark| naming::album_folder_of(album, mark.as_ref()))
}

fn names_another(
    title: &FileTitle,
    own: &SlotTitle,
    own_track: i64,
    titles: &[(i64, SlotTitle)],
) -> bool {
    title.decorations_to_agree(own).is_none()
        && titles.iter().any(|(track, other)| {
            *track != own_track
                && !other.is_placeholder()
                && title.decorations_to_agree(other) == Some(matching::AS_WRITTEN)
        })
}
