//! Tidying up the music folders: every song cider knows comes into the folder
//! and under the name a new download gets, an album whole or not at all.
//!
//! Songs are linked and renamed, never copied, retagged or deleted, and what
//! else lies in a folder an album leaves goes along.

mod planning;

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use cider_core::{Album, MediaType};
use cider_storage::Storage;
use jiff::Timestamp;

use crate::AdoptionLock;
use crate::error::ImportError;
use crate::fs;
use crate::music::folder::ArtistAlbums;
use crate::music::relocation::{self, Library};

use self::planning::moves::AlbumMoves;
use self::planning::{Plan, Planned};

/// The library's music folders, and which of them the tidy-up may touch.
#[derive(Debug, Clone)]
pub struct LibraryFolders {
    all: Vec<PathBuf>,
    open: Vec<PathBuf>,
    case_blind: Vec<PathBuf>,
}

impl LibraryFolders {
    /// The music folders on record, of which the caller judged `usable` fit to
    /// use; one on a disk that does not tell upper from lower case is left out
    /// all the same.
    ///
    /// # Errors
    /// [`ImportError`] when storage fails or a usable folder cannot be read.
    pub async fn judge(storage: &Storage, usable: &[PathBuf]) -> Result<Self, ImportError> {
        let all = storage.root_folders().paths_for(MediaType::Music).await?;
        let (mut open, mut case_blind) = (Vec::new(), Vec::new());
        for folder in all.iter().filter(|folder| usable.contains(folder)) {
            if fs::letter_case::tells_case_apart(folder).await? {
                open.push(folder.clone());
            } else {
                case_blind.push(folder.clone());
            }
        }
        Ok(Self {
            all,
            open,
            case_blind,
        })
    }

    /// The usable folders left out because their disk does not tell upper from
    /// lower case.
    #[must_use]
    pub fn case_blind(&self) -> &[PathBuf] {
        &self.case_blind
    }

    fn library(&self) -> Library<'_> {
        Library {
            all: &self.all,
            open: &self.open,
        }
    }
}

/// How the tidy-up left one album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tidied {
    /// Every song had its folder and name already.
    InPlace,
    /// `songs` got another name or folder, and `files` that are no songs left
    /// the old folder with them.
    Moved { songs: usize, files: usize },
    /// Nothing of it changed.
    Stays(Staying),
    /// A song of it lies in a library folder the tidy-up may not touch, or its
    /// new folder would.
    LeftOut,
}

/// An album that stays as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staying {
    /// The folder of the album the reason is about.
    pub folder: PathBuf,
    pub reason: StayReason,
}

/// Why an album stays as it is; a name is a path below the album folder it
/// lies in or would take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StayReason {
    /// The album would leave songs behind that cider has no record of.
    UnknownSongs(Names),
    /// The artists of these songs of a compilation are not known yet.
    UnknownArtists(Names),
    /// Songs carry the title of another song of the album.
    OtherTitles(Names),
    /// Two songs of the album want this name.
    NameWantedTwice(String),
    /// A file that is not the album's, or that cider does not know, holds this
    /// name.
    NameHeld(String),
    /// A new name is over the length limit.
    NameTooLong(String),
    /// A song is not on the disk.
    SongMissing(String),
    /// This is a symbolic link, or anything else that is no plain file.
    NoPlainFile(String),
    /// The song at this whole path lies in no library folder.
    OutsideLibrary(String),
    /// The song at this whole path lies in another library folder than the one
    /// it belongs in.
    OtherLibraryFolder(String),
    /// The disk gave this name no link, or did not bring it onto itself for good.
    LinkRefused(String),
    /// The disk did not let cider read the album's files.
    Unreadable,
    /// The album changed while it was being moved.
    Changed,
}

/// One name, and how many more share its fate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Names {
    pub first: String,
    pub more: usize,
}

/// What a turn of the tidy-up did with one album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TidiedAlbum {
    /// Old names an earlier, stopped run had left, removed now.
    pub leftovers: usize,
    pub outcome: Tidied,
}

/// Take the old names a stopped run left of album `album_id` off the disk;
/// answers how many went.
///
/// The caller holds the adoption lock's turn.
///
/// # Errors
/// [`ImportError`] when storage fails.
pub async fn finish(
    storage: &Storage,
    folders: &LibraryFolders,
    album_id: i64,
) -> Result<usize, ImportError> {
    relocation::finish(storage, folders.library(), album_id).await
}

/// Finish what a stopped run left of `album`, then bring its songs into the
/// folder and under the names of a new download, all or none.
///
/// The caller holds the adoption lock's turn.
///
/// # Errors
/// [`ImportError`] when storage fails; the album is then as it was, or wholly
/// moved.
pub async fn album(
    storage: &Storage,
    folders: &LibraryFolders,
    album: &Album,
    at: Timestamp,
) -> Result<TidiedAlbum, ImportError> {
    let leftovers = finish(storage, folders, album.id).await?;
    let planned = Planned::read(storage, folders, album).await?;
    let outcome = tidied(storage, folders, planned.plan, at).await?;
    Ok(TidiedAlbum { leftovers, outcome })
}

async fn tidied(
    storage: &Storage,
    folders: &LibraryFolders,
    plan: Plan,
    at: Timestamp,
) -> Result<Tidied, ImportError> {
    match plan {
        Plan::InPlace => Ok(Tidied::InPlace),
        Plan::LeftOut => Ok(Tidied::LeftOut),
        Plan::Stays(staying) => Ok(Tidied::Stays(staying)),
        Plan::Moves(moves) => carry_out(storage, folders, &moves, at).await,
    }
}

async fn carry_out(
    storage: &Storage,
    folders: &LibraryFolders,
    moves: &AlbumMoves,
    at: Timestamp,
) -> Result<Tidied, ImportError> {
    if let Err(refusal) = relocation::relocate(storage, folders.library(), &moves.first(), at).await
    {
        return moves.refused(refusal).map(Tidied::Stays);
    }
    let recorded = storage.track_files().by_album(moves.album_id()).await?;
    if let Some(second) = moves.second(&recorded)
        && let Err(refusal) = relocation::relocate(storage, folders.library(), &second, at).await
    {
        tracing::warn!(
            album_id = moves.album_id(),
            reason = %refusal,
            cause = refusal.source(),
            "songs that traded names keep their counted ones until the next run",
        );
    }
    tracing::info!(
        album_id = moves.album_id(),
        folder = %moves.folder().display(),
        songs = moves.songs(),
        files = moves.files(),
        "an album has its folder and names tidied up",
    );
    Ok(Tidied::Moved {
        songs: moves.songs(),
        files: moves.files(),
    })
}

/// One run over every album holding files, an album a turn of the lock.
pub struct Run<'run> {
    storage: &'run Storage,
    folders: &'run LibraryFolders,
    adoptions: &'run AdoptionLock,
    stopping: &'run AtomicBool,
    // Each at its place, and those waiting that are due another turn.
    albums: BTreeMap<usize, i64>,
    // Names of an album a stopped run had left, removed as this one began.
    leftovers: BTreeMap<i64, usize>,
    // Albums that stay, by the folders their plan was read from, until another
    // album moves out of or into one.
    waiting: BTreeMap<usize, Waiting>,
}

struct Waiting {
    turn: AlbumTurn,
    folders: BTreeSet<PathBuf>,
}

/// How an album's turn in a run ended.
#[derive(Debug)]
pub struct AlbumTurn {
    pub album: Album,
    /// An error leaves the album as it was, or wholly moved, and the run may go
    /// on.
    pub result: Result<TidiedAlbum, ImportError>,
}

impl<'run> Run<'run> {
    /// A run over the albums that hold files now, artist by artist, once what a
    /// stopped one left of any of them is finished; it starts no album once
    /// `stopping` is set.
    ///
    /// # Errors
    /// [`ImportError`] when storage fails.
    pub async fn open(
        storage: &'run Storage,
        folders: &'run LibraryFolders,
        adoptions: &'run AdoptionLock,
        stopping: &'run AtomicBool,
    ) -> Result<Self, ImportError> {
        let albums = storage.albums().holding_files().await?;
        let mut leftovers = BTreeMap::new();
        // Before any plan: one album's leftover is an unknown song to another.
        for album in storage.left_names().albums().await? {
            if stopping.load(Ordering::Acquire) {
                break;
            }
            let _turn = adoptions.turn().await;
            let finished = finish(storage, folders, album).await?;
            if 0 < finished {
                leftovers.insert(album, finished);
            }
        }
        Ok(Self {
            storage,
            folders,
            adoptions,
            stopping,
            albums: albums.into_iter().enumerate().collect(),
            leftovers,
            waiting: BTreeMap::new(),
        })
    }

    /// Tidy up the next album, read again on its turn of the lock, its moves
    /// dated `at`; `None` once the run is over or stopping. Each album is
    /// answered once, one that stays only after every album that moves: a run
    /// that stops before leaves it unanswered.
    ///
    /// # Errors
    /// [`ImportError`] when the album's row cannot be read.
    pub async fn next_album(&mut self, at: Timestamp) -> Result<Option<AlbumTurn>, ImportError> {
        while let Some((place, id)) = self.next_id() {
            let _turn = self.adoptions.turn().await;
            // One deleted or merged since the run began has no turn.
            let Some(album) = self.storage.albums().by_id(id).await? else {
                continue;
            };
            let Planned { plan, folders } =
                match Planned::read(self.storage, self.folders, &album).await {
                    Ok(planned) => planned,
                    Err(err) => {
                        return Ok(Some(AlbumTurn {
                            album,
                            result: Err(err),
                        }));
                    }
                };
            let result = tidied(self.storage, self.folders, plan, at)
                .await
                .map(|outcome| TidiedAlbum {
                    leftovers: self.leftovers.get(&id).copied().unwrap_or_default(),
                    outcome,
                });
            let stays = matches!(&result, Ok(ended) if matches!(ended.outcome, Tidied::Stays(_)));
            let moved =
                matches!(&result, Ok(ended) if matches!(ended.outcome, Tidied::Moved { .. }));
            let turn = AlbumTurn { album, result };
            if stays {
                self.waiting.insert(place, Waiting { turn, folders });
                continue;
            }
            if moved {
                self.wake(&folders);
            }
            return Ok(Some(turn));
        }
        Ok(self.waiting.pop_first().map(|(_, waiting)| waiting.turn))
    }

    fn next_id(&mut self) -> Option<(usize, i64)> {
        let left = self.albums.len().strict_add(self.waiting.len());
        if self.stopping.load(Ordering::Acquire) && 0 < left {
            tracing::info!(
                albums = left,
                "the tidy-up of the music folders is stopped; the next run goes on"
            );
            self.albums.clear();
            self.waiting.clear();
        }
        self.albums.pop_first()
    }

    // An album that moved may have given up a name or a song that kept another
    // one; that one is due before any later album, so a run a stop cut in two
    // moves the albums in the order a whole one does.
    fn wake(&mut self, moved: &BTreeSet<PathBuf>) {
        let due: Vec<usize> = self
            .waiting
            .iter()
            .filter(|(_, waiting)| !waiting.folders.is_disjoint(moved))
            .map(|(&place, _)| place)
            .collect();
        for place in due {
            if let Some(waiting) = self.waiting.remove(&place) {
                self.albums.insert(place, waiting.turn.album.id);
            }
        }
    }
}

/// What a run would do with the library as it lies now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layout {
    /// By new folder.
    pub changes: Vec<AlbumChange>,
    /// By folder.
    pub stays: Vec<StayingAlbum>,
    pub in_place: usize,
    /// Albums with a song in, or whose new folder would lie in, a library
    /// folder the tidy-up may not touch.
    pub left_out: usize,
}

/// An album a run would move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumChange {
    pub album_id: i64,
    /// The folders its songs leave; none when only their names change.
    pub old_folders: Vec<PathBuf>,
    pub folder: PathBuf,
    /// How many songs get another name or folder.
    pub songs: usize,
    pub example: Example,
}

/// One song of a change: its old path below its old folder and its new name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Example {
    pub old: String,
    pub new: String,
}

/// An album a run would leave as it is, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StayingAlbum {
    pub album_id: i64,
    pub staying: Staying,
}

/// Plan every album holding files and change nothing.
///
/// # Errors
/// [`ImportError`] when storage fails or the look into a song did not complete;
/// tags that do not read name nothing and are no error.
pub async fn preview(storage: &Storage, folders: &LibraryFolders) -> Result<Layout, ImportError> {
    let mut layout = Layout::default();
    let mut last_artist: Option<ArtistAlbums> = None;
    // The ids come artist by artist.
    for id in storage.albums().holding_files().await? {
        let Some(album) = storage.albums().by_id(id).await? else {
            continue;
        };
        let artist_albums = match last_artist.take() {
            Some(albums) if albums.are_of(album.artist_id) => albums,
            _other_artist => ArtistAlbums::read(storage, album.artist_id).await?,
        };
        let planned = Planned::among(storage, folders, &album, &artist_albums).await?;
        last_artist = Some(artist_albums);
        match planned.plan {
            Plan::InPlace => layout.in_place += 1,
            Plan::LeftOut => layout.left_out += 1,
            Plan::Moves(moves) => layout.changes.push(moves.change()),
            Plan::Stays(staying) => layout.stays.push(StayingAlbum {
                album_id: album.id,
                staying,
            }),
        }
    }
    layout.changes.sort_by(|a, b| a.folder.cmp(&b.folder));
    layout
        .stays
        .sort_by(|a, b| a.staying.folder.cmp(&b.staying.folder));
    Ok(layout)
}

#[cfg(test)]
pub(super) mod test;
