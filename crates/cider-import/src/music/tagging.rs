//! Writing cider's names into the songs the library holds: the album's names,
//! and of the song's own what the file bears out.
//!
//! A song is looked at once for each set of names, whose mark its record keeps;
//! it takes a new head and nothing else of it changes.

use std::collections::{BTreeSet, VecDeque};
use std::error::Error as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use cider_core::{Album, MediaType, Track, TrackFile};
use cider_storage::{NamedFile, NamesMark, Storage};
use sha2::{Digest as _, Sha256};

use crate::error::ImportError;
use crate::fs::moves::{self, Move};
use crate::fs::{self, FileOpError};
use crate::{AdoptionLock, place};

use super::parse;
use super::settling::{Naming, TitlePlacement};
use super::tags::{RetagError, SourceRelease, TitleTags};

// Raised when the writer writes more or otherwise, so that every song is looked
// at again.
const WRITER_VERSION: u32 = 1;
const SONGS_A_TURN: usize = 4;
const BYTES_A_TURN: u64 = 512 * 1024 * 1024;

/// One run over the songs not looked at since cider's names for them changed, a
/// few a turn of the adoption lock.
pub struct Run<'run> {
    storage: &'run Storage,
    adoptions: &'run AdoptionLock,
    stopping: &'run AtomicBool,
    folders: Folders<'run>,
    albums: VecDeque<DueAlbum>,
    // Songs of the first album that had their turn, whatever became of them.
    answered: BTreeSet<i64>,
    total: usize,
    left_out: usize,
    disk_full: bool,
}

/// What a run did next.
#[derive(Debug)]
pub enum Step {
    Turn(Turn),
    Ended(Ended),
}

/// Why a run does no more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Every song had its turn.
    Finished,
    Stopped,
    /// The switch for names in songs is off.
    SwitchedOff,
    /// The disk had no space left for a song.
    DiskFull,
}

/// What one turn did with songs of one album, recorded by now.
#[derive(Debug)]
pub struct Turn {
    pub album: Album,
    pub songs: Vec<Song>,
}

#[derive(Debug)]
pub struct Song {
    pub path: String,
    pub outcome: Outcome,
}

/// What became of one song; it is as it was unless `Written`, or `written` in
/// `NamesAnother`.
#[derive(Debug)]
pub enum Outcome {
    /// It carries the names now and is `bytes` long.
    Written { bytes: u64 },
    /// It carried every name.
    AlreadyRight,
    /// Its own title names another song of its album: it takes the album's
    /// names alone, `written` bytes long when one differed.
    NamesAnother { title: String, written: Option<u64> },
    /// Its format or its tag cannot take the names.
    Unwritable(Box<RetagError>),
    /// It is a symbolic link, or anything else that is no plain file.
    NoPlainFile,
    /// It failed for a reason of the moment, and the next run tries it again.
    Failed(FileOpError),
}

impl Outcome {
    /// How long the song is, when it was written.
    #[must_use]
    pub const fn written(&self) -> Option<u64> {
        match self {
            Self::Written { bytes } => Some(*bytes),
            Self::NamesAnother { written, .. } => *written,
            Self::AlreadyRight | Self::Unwritable(_) | Self::NoPlainFile | Self::Failed(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct DueAlbum {
    id: i64,
    songs: usize,
}

struct Folders<'run> {
    all: Vec<PathBuf>,
    usable: &'run [PathBuf],
}

impl Folders<'_> {
    fn hold(&self, song: &Path) -> bool {
        place::root_of(song, &self.all)
            .is_some_and(|folder| self.usable.iter().any(|usable| usable == folder))
    }
}

impl<'run> Run<'run> {
    /// A run over every song due in the music folders the caller judged
    /// `usable`; it starts no turn once `stopping` is set.
    ///
    /// # Errors
    /// [`ImportError`] when storage fails.
    pub async fn open(
        storage: &'run Storage,
        usable: &'run [PathBuf],
        adoptions: &'run AdoptionLock,
        stopping: &'run AtomicBool,
    ) -> Result<Self, ImportError> {
        let albums = storage.albums().holding_files().await?;
        Self::over(albums, storage, usable, adoptions, stopping).await
    }

    /// A run over the songs due of album `album_id` alone.
    ///
    /// # Errors
    /// [`ImportError`] when storage fails.
    pub async fn of_album(
        album_id: i64,
        storage: &'run Storage,
        usable: &'run [PathBuf],
        adoptions: &'run AdoptionLock,
        stopping: &'run AtomicBool,
    ) -> Result<Self, ImportError> {
        Self::over(vec![album_id], storage, usable, adoptions, stopping).await
    }

    async fn over(
        albums: Vec<i64>,
        storage: &'run Storage,
        usable: &'run [PathBuf],
        adoptions: &'run AdoptionLock,
        stopping: &'run AtomicBool,
    ) -> Result<Self, ImportError> {
        let all = storage.root_folders().paths_for(MediaType::Music).await?;
        let mut run = Self {
            storage,
            adoptions,
            stopping,
            folders: Folders { all, usable },
            albums: VecDeque::new(),
            answered: BTreeSet::new(),
            total: 0,
            left_out: 0,
            disk_full: false,
        };
        for id in albums {
            if stopping.load(Ordering::Acquire) {
                break;
            }
            let Some(album) = storage.albums().by_id(id).await? else {
                continue;
            };
            let due = run.due(&album).await?;
            run.left_out = run.left_out.strict_add(due.left_out);
            if !due.songs.is_empty() {
                let songs = due.songs.len();
                run.total = run.total.strict_add(songs);
                run.albums.push_back(DueAlbum { id, songs });
            }
        }
        Ok(run)
    }

    /// How many songs were due when the run opened.
    #[must_use]
    pub const fn total(&self) -> usize {
        self.total
    }

    /// How many of them had their turn, or are due no more.
    #[must_use]
    pub fn done(&self) -> usize {
        let left: usize = self.albums.iter().map(|album| album.songs).sum();
        self.total.strict_sub(left)
    }

    /// How many songs were due in music folders that are not usable, which the
    /// run leaves as they are.
    #[must_use]
    pub const fn left_out(&self) -> usize {
        self.left_out
    }

    /// Give the next few songs of one album their turn, the album read again on
    /// it and the switch and the stop looked at before. Sizes and marks are
    /// recorded once the songs are on the disk for good.
    ///
    /// # Errors
    /// [`ImportError`] when storage fails; a song written then is found right
    /// by the next run.
    pub async fn next_step(&mut self) -> Result<Step, ImportError> {
        if self.disk_full {
            return Ok(Step::Ended(Ended::DiskFull));
        }
        while let Some(next) = self.albums.front().copied() {
            let _turn = self.adoptions.turn().await;
            if self.stopping.load(Ordering::Acquire) {
                return Ok(Step::Ended(Ended::Stopped));
            }
            if !self.storage.library_settings().get().await?.tag_music_files {
                return Ok(Step::Ended(Ended::SwitchedOff));
            }
            let turn = match self.storage.albums().by_id(next.id).await? {
                Some(album) => self.name_some(album).await?,
                None => None,
            };
            if let Some(turn) = turn {
                self.albums[0].songs = next.songs.saturating_sub(turn.songs.len());
                return Ok(Step::Turn(turn));
            }
            self.albums.pop_front();
            self.answered.clear();
        }
        Ok(Step::Ended(Ended::Finished))
    }

    // `None` once every song of the album had its turn.
    async fn name_some(&mut self, album: Album) -> Result<Option<Turn>, ImportError> {
        let mut due = self.due(&album).await?;
        due.songs
            .retain(|song| !self.answered.contains(&song.file.id));
        let turn = first_songs(&due.songs);
        let (Some(artist), false) = (
            self.storage.artists().by_id(album.artist_id).await?,
            turn.is_empty(),
        ) else {
            return Ok(None);
        };
        let placement = TitlePlacement::read(self.storage, &album, &artist).await?;
        let mut looks = Vec::with_capacity(turn.len());
        for song in turn {
            self.answered.insert(song.file.id);
            let look = self.look_at(song, &placement).await;
            self.disk_full = matches!(look.outcome, Outcome::Failed(FileOpError::NoSpace { .. }));
            looks.push(look);
            if self.disk_full {
                break;
            }
        }
        self.disk_full |= self.record(&mut looks).await?;
        let songs = looks
            .into_iter()
            .map(|look| {
                look.log(album.id);
                Song {
                    path: look.song.file.path.clone(),
                    outcome: look.outcome,
                }
            })
            .collect();
        Ok(Some(Turn { album, songs }))
    }

    async fn due(&self, album: &Album) -> Result<Due, ImportError> {
        let mut due = Due::default();
        let files = self.storage.track_files().by_album(album.id).await?;
        let Some(artist) = self.storage.artists().by_id(album.artist_id).await? else {
            return Ok(due);
        };
        let marks = self.storage.track_files().names_marks(album.id).await?;
        let placement = TitlePlacement::read(self.storage, album, &artist).await?;
        for file in files {
            let Some(track) = placement.track(file.track_id) else {
                continue;
            };
            let names = placement.tags(&Naming::of_the_track(Path::new(&file.path), track, None));
            let mark = mark(&names, track);
            if marks.get(&file.id) == Some(&mark) {
                continue;
            }
            if self.folders.hold(Path::new(&file.path)) {
                due.songs.push(DueSong {
                    track: track.clone(),
                    file,
                    mark,
                });
            } else {
                due.left_out = due.left_out.strict_add(1);
            }
        }
        Ok(due)
    }

    async fn look_at<'song>(
        &self,
        song: &'song DueSong,
        placement: &TitlePlacement<'_>,
    ) -> Look<'song> {
        let path = Path::new(&song.file.path);
        let look = |outcome, bytes| Look {
            song,
            outcome,
            bytes,
        };
        let (names, bytes) = match self.names_of(song, placement).await {
            Ok(Some(read)) => read,
            Ok(None) => return look(Outcome::NoPlainFile, Some(song.file.size_bytes)),
            Err(err) => return look(Outcome::Failed(err), None),
        };
        let written = self.write(path, &names.wanted).await;
        match (written, names.of_another) {
            (Ok(written), Some(title)) => look(
                Outcome::NamesAnother { title, written },
                written.or(Some(bytes)),
            ),
            (Ok(Some(written)), None) => look(Outcome::Written { bytes: written }, Some(written)),
            (Ok(None), None) => look(Outcome::AlreadyRight, Some(bytes)),
            (Err(FileOpError::Retag { source, .. }), _) if source.is_of_the_file() => {
                look(Outcome::Unwritable(source), Some(bytes))
            }
            (Err(err), _) => look(Outcome::Failed(err), None),
        }
    }

    // What the song takes and how long it is; `None` when it is no plain file.
    async fn names_of(
        &self,
        song: &DueSong,
        placement: &TitlePlacement<'_>,
    ) -> Result<Option<(Names, u64)>, FileOpError> {
        let path = Path::new(&song.file.path);
        if fs::identity(path)
            .await?
            .is_some_and(|standing| !standing.is_regular_file())
        {
            return Ok(None);
        }
        let facts = parse::read_tags_and_size(path).await?;
        let bytes = facts.size_bytes.ok_or_else(|| {
            FileOpError::from_io(path, std::io::Error::from(std::io::ErrorKind::NotFound))
        })?;
        let wanted = placement.tags(&Naming::new(path, &song.track, &facts.tags));
        let of_another = facts.tags.title.filter(|_title| wanted.song.is_none());
        Ok(Some((Names { wanted, of_another }, bytes)))
    }

    // How long the song is once it took `wanted`; `None` when it carried them.
    async fn write(&self, path: &Path, wanted: &TitleTags) -> Result<Option<u64>, FileOpError> {
        let Some(standing) = fs::identity(path).await? else {
            return Ok(None);
        };
        let renamed = Move::new(path.to_path_buf(), path.to_path_buf())
            .retagged(wanted.clone())
            .replacing(standing);
        let staged = moves::stage_moves(self.folders.usable.to_vec(), vec![renamed]).await?;
        let written = staged.first().map(moves::PendingReplacement::size_bytes);
        moves::commit_replacements(staged).await.map(|()| written)
    }

    // A song whose folder did not reach the disk for good is looked at again;
    // `true` when the disk had no space for that.
    async fn record(&self, looks: &mut [Look<'_>]) -> Result<bool, ImportError> {
        let mut full = false;
        let folders: BTreeSet<PathBuf> = looks
            .iter()
            .filter(|look| look.outcome.written().is_some())
            .filter_map(|look| Path::new(&look.song.file.path).parent())
            .map(Path::to_path_buf)
            .collect();
        for folder in folders {
            if let Err(err) = fs::links::sync_folder(folder.clone()).await {
                full |= matches!(err, FileOpError::NoSpace { .. });
                let reason = err.to_string();
                for look in looks.iter_mut().filter(|look| {
                    look.outcome.written().is_some()
                        && Path::new(&look.song.file.path).parent() == Some(&folder)
                }) {
                    look.outcome = Outcome::Failed(FileOpError::Io {
                        path: folder.display().to_string(),
                        source: std::io::Error::other(reason.clone()),
                    });
                    look.bytes = None;
                }
            }
        }
        let named: Vec<NamedFile> = looks
            .iter()
            .filter_map(|look| {
                look.bytes.map(|size_bytes| NamedFile {
                    file_id: look.song.file.id,
                    path: look.song.file.path.clone(),
                    size_bytes,
                    mark: (!matches!(look.outcome, Outcome::NamesAnother { .. }))
                        .then_some(look.song.mark),
                })
            })
            .collect();
        self.storage.track_files().record_names(&named).await?;
        Ok(full)
    }
}

struct Names {
    wanted: TitleTags,
    // The title that names another song of the album.
    of_another: Option<String>,
}

#[derive(Default)]
struct Due {
    songs: Vec<DueSong>,
    left_out: usize,
}

struct DueSong {
    file: TrackFile,
    track: Track,
    mark: NamesMark,
}

struct Look<'song> {
    song: &'song DueSong,
    outcome: Outcome,
    // How long the song is now; `None` for one whose record stays as it is.
    bytes: Option<u64>,
}

impl Look<'_> {
    fn log(&self, album_id: i64) {
        let path = &self.song.file.path;
        match &self.outcome {
            Outcome::Written { .. } | Outcome::AlreadyRight => {}
            Outcome::NamesAnother { title, .. } => tracing::info!(
                album_id,
                path,
                title,
                track = %self.song.track.title,
                "a song's own title names another song of its album; it takes the album's names alone",
            ),
            Outcome::Unwritable(reason) if matches!(**reason, RetagError::Unsupported) => {}
            Outcome::Unwritable(reason) => tracing::warn!(
                album_id,
                path,
                reason = %reason,
                cause = reason.source(),
                "a song cannot take cider's names and stays as it is",
            ),
            Outcome::NoPlainFile => tracing::warn!(
                album_id,
                path,
                "a recorded song is no plain file and stays as it is",
            ),
            Outcome::Failed(err) => tracing::warn!(
                album_id,
                path,
                error = %err,
                cause = err.source(),
                "a song did not take cider's names this time; the next run tries it again",
            ),
        }
    }
}

// The songs of one turn: a few, no more than a turn's bytes, and a bigger one
// alone.
fn first_songs(songs: &[DueSong]) -> &[DueSong] {
    let mut bytes = 0_u64;
    let fitting = songs
        .iter()
        .take(SONGS_A_TURN)
        .take_while(|song| {
            bytes = bytes.saturating_add(song.file.size_bytes);
            bytes <= BYTES_A_TURN
        })
        .count();
    &songs[..fitting.max(1).min(songs.len())]
}

// Everything on record that a song's names, or what of them it takes, depend
// on; a total is none of it, since it is no reason to write.
fn mark(names: &TitleTags, track: &Track) -> NamesMark {
    let TitleTags {
        album,
        album_artist,
        year,
        release_group,
        release,
        album_artist_id,
        song: _,
        source_release: SourceRelease::Kept | SourceRelease::Dropped { .. },
    } = names;
    let mut digest = Sha256::new();
    let mut add = |field: Option<&[u8]>| {
        digest.update([u8::from(field.is_some())]);
        let field = field.unwrap_or_default();
        digest.update(field.len().to_le_bytes());
        digest.update(field);
    };
    add(Some(&WRITER_VERSION.to_le_bytes()));
    add(Some(album.as_bytes()));
    add(Some(album_artist.as_bytes()));
    add(year.map(i32::to_le_bytes).as_ref().map(|year| &year[..]));
    for id in [release_group, release, album_artist_id, &track.mb_id] {
        add(id.as_ref().map(|id| id.as_str().as_bytes()));
    }
    add(Some(&track.disc_number.to_le_bytes()));
    add(Some(&track.track_number.to_le_bytes()));
    add(Some(track.title.as_bytes()));
    add(track
        .duration_ms
        .map(i64::to_le_bytes)
        .as_ref()
        .map(|length| &length[..]));
    NamesMark::new(digest.finalize().into())
}

#[cfg(test)]
mod test;
