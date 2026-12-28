//! Carrying out a unit's settle on disk and in the database: copies deleted,
//! better copies, the unit's other files and the kept recorded files moved into
//! the album's folder, the unit's rows and the record of each delete and move
//! written in one transaction, then the old names and the emptied folders
//! removed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error as _;
use std::path::{Path, PathBuf};

use cider_core::{Album, AlbumEdition, Artist, MbId, MediaType, Track, TrackFile};
use cider_storage::{CopySettled, NewTrackFile, Relocation, Replacement, SettledUnit, Storage};
use jiff::Timestamp;

use super::duplicates::{
    AlbumCopies, Elsewhere, ElsewhereVerdict, HeldFile, HeldFiles, Kept, LeftOver, LibraryCopies,
    Listening, Verdict,
};
use super::import::Landing;
use super::matching::{self, OwnTitle, SlotMatch};
use super::outcome::MusicImportOutcome;
use super::parse::MusicTags;
use super::tags::{self, SongTags, SourceRelease, TitleTags};
use crate::error::ImportError;
use crate::fs::delete::Duplicate;
use crate::fs::moves::{Move, PendingReplacement};
use crate::fs::{self, FileIdentity, FileOpError};
use crate::landing;
use crate::naming::{self, TrackNameRequest};
use crate::place::{self, Destination, TitleFolder, TitleLevel};
use crate::reference;

/// One unit's settled files and how they are recorded on its album.
pub struct UnitRecord<'unit> {
    pub storage: &'unit Storage,
    pub album: &'unit Album,
    pub artist: &'unit Artist,
    pub held: &'unit HeldFiles,
    /// Whether the album turns monitored with the unit's records.
    pub seeds: bool,
    pub leftovers: Leftovers,
    pub now: Timestamp,
}

impl UnitRecord<'_> {
    /// Carry out the settle of `settled`, a unit's files in order, and answer
    /// what became of each.
    ///
    /// # Errors
    /// [`ImportError`] when storage or a size read fails.
    pub async fn record(
        &self,
        settled: Vec<Settled<'_>>,
    ) -> Result<Vec<MusicImportOutcome>, ImportError> {
        let mut items: Vec<Item<'_>> = settled.into_iter().map(Item::of).collect();
        let placing = match self.held.home() {
            Some(home) => Some(Placing::read(self.storage, home, self.album, self.artist).await?),
            None => None,
        };
        if let Some(placing) = &placing {
            self.place_replacements(placing, &mut items).await?;
        }
        self.delete_copies(&mut items).await?;
        let mut held_moves = match &placing {
            Some(placing) => {
                if settles(&items) {
                    self.place_landings(placing, &mut items).await?;
                }
                self.place_held(placing, &items).await?
            }
            None => Vec::new(),
        };
        let pending = self.stage(&mut items, &mut held_moves).await;
        if self.write(&items, &held_moves, &pending).await? {
            self.finish(&items, &held_moves, pending).await;
        } else {
            tracing::info!(
                album_id = self.album.id,
                "a recorded file's row changed meanwhile; the unit's files stay where they are"
            );
            self.undo(&items, &held_moves, pending).await;
            self.drop_moves(&mut items);
            held_moves.clear();
            let recorded = self.write(&items, &held_moves, &[]).await?;
            debug_assert!(
                recorded,
                "a unit that replaces, unrecords and moves nothing is never refused"
            );
        }
        self.outcomes(items, &held_moves).await
    }

    // A better copy outside the album's folder that cannot take its place there
    // is kept unrecorded with every copy of it; one inside stays where it lies.
    async fn place_replacements(
        &self,
        placing: &Placing<'_>,
        items: &mut [Item<'_>],
    ) -> Result<(), ImportError> {
        let copies: Vec<PathBuf> = items
            .iter()
            .filter_map(|item| match item {
                Item::Copy(copy) => Some(copy.source.to_path_buf()),
                _ => None,
            })
            .collect();
        for index in 0..items.len() {
            let Item::Replaces {
                adoption, replaced, ..
            } = &items[index]
            else {
                continue;
            };
            let in_home = self.in_home(adoption.source, &placing.home);
            let found = placing
                .target(&Naming::of(adoption), &copies, Some(replaced))
                .await?;
            match found {
                Some(target) => {
                    if let Item::Replaces { to, .. } = &mut items[index] {
                        *to = Some(target);
                    }
                }
                None if !in_home => self.keep_unrecorded(items, index),
                None => {}
            }
        }
        Ok(())
    }

    // A landing in the album's folder keeps its name unless it is the kept file
    // of a deleted copy.
    async fn place_landings(
        &self,
        placing: &Placing<'_>,
        items: &mut [Item<'_>],
    ) -> Result<(), ImportError> {
        let kept: BTreeSet<usize> = items
            .iter()
            .filter_map(|item| match item {
                Item::Removed { copy, .. } => match copy.kept {
                    Kept::File(index) => Some(index),
                    Kept::Held(_) => None,
                },
                _ => None,
            })
            .collect();
        for (index, item) in items.iter_mut().enumerate() {
            if let Item::Lands { adoption, to, .. } = item
                && (kept.contains(&index) || !self.in_home(adoption.source, &placing.home))
            {
                *to = placing.target(&Naming::of(adoption), &[], None).await?;
            }
        }
        Ok(())
    }

    async fn place_held(
        &self,
        placing: &Placing<'_>,
        items: &[Item<'_>],
    ) -> Result<Vec<HeldMove>, ImportError> {
        let kept: BTreeMap<i64, &HeldFile> = items
            .iter()
            .filter_map(|item| match item {
                Item::Removed { copy, .. } => match copy.kept {
                    Kept::Held(held) => Some((copy.track_id, held)),
                    Kept::File(_) => None,
                },
                _ => None,
            })
            .collect();
        let mut moves = Vec::new();
        for held in kept.into_values() {
            let naming = Naming::new(held.path(), held.track(), held.tags());
            if let Some(to) = placing.target(&naming, &[], None).await? {
                moves.push(HeldMove {
                    file: held.row().clone(),
                    to,
                });
            }
        }
        Ok(moves)
    }

    fn in_home(&self, source: &Path, home: &TitleFolder) -> bool {
        TitleFolder::of(MediaType::Music, source, self.held.roots()).as_ref() == Some(home)
    }

    async fn delete_copies(&self, items: &mut [Item<'_>]) -> Result<(), ImportError> {
        for index in 0..items.len() {
            let Item::Copy(copy) = &items[index] else {
                continue;
            };
            let kept = kept_now(items, copy);
            let deleted = self.delete_copy(copy, kept.clone()).await?;
            let item = std::mem::replace(&mut items[index], Item::Kept);
            items[index] = match item {
                Item::Copy(copy) if deleted => Item::Removed { copy, kept },
                Item::Copy(copy) => Item::Reported(self.copy_kept(&copy)),
                other => other,
            };
        }
        Ok(())
    }

    async fn delete_copy(&self, copy: &CopyOf<'_>, kept: PathBuf) -> Result<bool, ImportError> {
        if landing::recorded_anywhere(self.storage, &copy.path).await? {
            tracing::info!(copy = %copy.path, "a copy stays: the library records it");
            return Ok(false);
        }
        let duplicate = Duplicate {
            copy: copy.source.to_path_buf(),
            kept,
        };
        let deleted =
            fs::delete::delete_copy_within_roots(self.held.roots().to_vec(), duplicate).await;
        Ok(deleted.unwrap_or_else(|err| {
            tracing::warn!(copy = %copy.path, error = %err, "a copy stays: it could not be deleted");
            false
        }))
    }

    async fn stage(
        &self,
        items: &mut [Item<'_>],
        held_moves: &mut Vec<HeldMove>,
    ) -> Vec<PendingReplacement> {
        let mut staging = UnitMoves {
            record: self,
            items,
            held_moves,
        };
        stage(self.held.roots(), self.album.id, &mut staging).await
    }

    async fn write(
        &self,
        items: &[Item<'_>],
        held_moves: &[HeldMove],
        pending: &[PendingReplacement],
    ) -> Result<bool, ImportError> {
        let mut landed = Vec::new();
        let mut replacements = Vec::new();
        let mut removals = Vec::new();
        let mut settled = Vec::new();
        for item in items {
            settled.extend(item.moving().map(|moving| moving.event()));
            match item {
                Item::Lands {
                    adoption,
                    to,
                    image,
                } => {
                    let at = lands_at(adoption.source, to.as_ref());
                    let size_bytes = landing::file_size(&at).await?;
                    landed.push(self.row(adoption, &at, size_bytes));
                    if let Some(image) = image {
                        removals.push(image.clone());
                        settled.push(CopySettled::Unrecorded {
                            image: image.path.clone(),
                            by: at.display().to_string(),
                        });
                    }
                }
                Item::Replaces {
                    adoption,
                    replaced,
                    to,
                } => {
                    let at = lands_at(adoption.source, to.as_ref());
                    let size_bytes = match to.as_ref().filter(|to| to.over.is_some()) {
                        Some(to) => staged_size(pending, &to.path),
                        None => landing::file_size(&at).await?,
                    };
                    replacements.push(Replacement {
                        replaced: replaced.clone(),
                        by: self.row(adoption, &at, size_bytes),
                    });
                    settled.push(CopySettled::Replaced {
                        replaced: replaced.path.clone(),
                        kept: at.display().to_string(),
                    });
                }
                Item::Removed { copy, kept } => settled.push(CopySettled::RemovedCopy {
                    copy: copy.path.clone(),
                    kept: kept_finally(items, held_moves, copy, kept)
                        .display()
                        .to_string(),
                }),
                Item::Kept | Item::Reported(_) | Item::Copy(_) => {}
            }
        }
        let mut relocations = Vec::with_capacity(held_moves.len());
        for held in held_moves {
            settled.push(held.moving().event());
            relocations.push(Relocation {
                file: held.file.clone(),
                path: held.to.path.display().to_string(),
                size_bytes: landing::file_size(&held.to.path).await?,
            });
        }
        let unit = SettledUnit {
            album_id: self.album.id,
            landed: &landed,
            replacements: &replacements,
            relocations: &relocations,
            reassignments: &[],
            removals: &removals,
            settled: &settled,
            monitors_album: self.seeds,
            at: self.now,
        };
        self.storage
            .track_files()
            .record_settled(&unit)
            .await
            .map_err(ImportError::from)
    }

    fn row(&self, adoption: &Adoption<'_>, at: &Path, size_bytes: u64) -> NewTrackFile {
        adoption
            .landing(self.album, self.now)
            .recorded(at, size_bytes)
    }

    // Disk follows the transaction; a failed clean-up leaves an extra copy for
    // the next pass, never a lost file, so it is only logged.
    async fn finish(
        &self,
        items: &[Item<'_>],
        held_moves: &[HeldMove],
        pending: Vec<PendingReplacement>,
    ) {
        let renamed_over = match fs::moves::commit_replacements(pending).await {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(album_id = self.album.id, error = %err, "a better copy could not take its replaced file's name; its source stays");
                false
            }
        };
        let old_names: Vec<Duplicate> = items
            .iter()
            .flat_map(|item| old_names(item, renamed_over))
            .chain(held_moves.iter().map(HeldMove::old_name))
            .collect();
        let mut gone = Vec::new();
        for old in old_names {
            let path = old.copy.clone();
            if unlink(self.held.roots(), old).await {
                gone.push(path);
            }
        }
        gone.extend(items.iter().filter_map(|item| match item {
            Item::Removed { copy, .. } => Some(copy.source.to_path_buf()),
            _ => None,
        }));
        self.prune(items, gone).await;
    }

    async fn prune(&self, items: &[Item<'_>], gone: Vec<PathBuf>) {
        let (unit_files, album_files): (Vec<PathBuf>, Vec<PathBuf>) = match self.leftovers {
            Leftovers::IntoTheAlbum => (Vec::new(), gone),
            Leftovers::Stay => {
                let sources: BTreeSet<&Path> = items.iter().filter_map(Item::source).collect();
                gone.into_iter()
                    .partition(|path| sources.contains(path.as_path()))
            }
        };
        if let Some(home) = self.held.home() {
            prune_emptied(self.album.id, self.held.roots(), home, &album_files).await;
        }
        prune_empty(self.album.id, self.held.roots(), &unit_files).await;
    }

    async fn undo(
        &self,
        items: &[Item<'_>],
        held_moves: &[HeldMove],
        pending: Vec<PendingReplacement>,
    ) {
        let staged: Vec<Duplicate> = movings(items, held_moves)
            .filter_map(|moving| moving.fresh_name())
            .collect();
        undo(self.held.roots(), self.album.id, pending, staged).await;
    }

    async fn outcomes(
        &self,
        items: Vec<Item<'_>>,
        held_moves: &[HeldMove],
    ) -> Result<Vec<MusicImportOutcome>, ImportError> {
        let compilation = self.artist.is_various_artists();
        let removed: Vec<Option<PathBuf>> = items
            .iter()
            .map(|item| match item {
                Item::Removed { copy, kept } => Some(kept_finally(&items, held_moves, copy, kept)),
                _ => None,
            })
            .collect();
        let mut outcomes = Vec::with_capacity(items.len());
        for (item, kept) in items.into_iter().zip(removed) {
            match (item, kept) {
                (Item::Reported(outcome), _) => outcomes.push(outcome),
                (Item::Lands { adoption, to, .. }, _) => {
                    let at = lands_at(adoption.source, to.as_ref());
                    let size_bytes = landing::file_size(&at).await?;
                    outcomes.push(adoption.landing(self.album, self.now).imported(
                        &at,
                        size_bytes,
                        compilation,
                    ));
                }
                (
                    Item::Replaces {
                        adoption,
                        replaced,
                        to,
                    },
                    _,
                ) => {
                    let at = lands_at(adoption.source, to.as_ref());
                    let size_bytes = landing::file_size(&at).await?;
                    outcomes.push(MusicImportOutcome::Replaced {
                        album_id: self.album.id,
                        landed: adoption.landing(self.album, self.now).landed(
                            &at,
                            size_bytes,
                            compilation,
                        ),
                        replaced: replaced.path,
                    });
                }
                (Item::Removed { copy, .. }, Some(kept)) => {
                    outcomes.push(MusicImportOutcome::RemovedAsCopy {
                        album_id: self.album.id,
                        track_id: copy.track_id,
                        source: copy.path,
                        kept: kept.display().to_string(),
                    });
                }
                (Item::Kept | Item::Copy(_) | Item::Removed { .. }, _) => {}
            }
        }
        Ok(outcomes)
    }

    fn keep_unrecorded(&self, items: &mut [Item<'_>], index: usize) {
        let item = std::mem::replace(&mut items[index], Item::Kept);
        items[index] = match item {
            Item::Replaces { adoption, .. }
            | Item::Lands {
                adoption,
                image: Some(_),
                ..
            } => Item::Reported(adoption.landing(self.album, self.now).onto_a_held_track()),
            other => other,
        };
        for each in items.iter_mut() {
            if let Item::Copy(copy) = each
                && matches!(copy.kept, Kept::File(kept) if kept == index)
            {
                let kept = self.copy_kept(copy);
                *each = Item::Reported(kept);
            }
        }
    }

    fn copy_kept(&self, copy: &CopyOf<'_>) -> MusicImportOutcome {
        MusicImportOutcome::ContestedSlot {
            album_id: self.album.id,
            track_id: copy.track_id,
            source: copy.path.clone(),
            duration_ms: copy.duration_ms,
            held: self.held.holds(copy.track_id),
        }
    }

    fn drop_moves(&self, items: &mut [Item<'_>]) {
        for index in 0..items.len() {
            match &mut items[index] {
                Item::Lands { image: Some(_), .. } | Item::Replaces { .. } => {
                    self.keep_unrecorded(items, index);
                }
                Item::Lands { to, .. } => *to = None,
                _ => {}
            }
        }
    }

    fn drop_move_of(
        &self,
        items: &mut [Item<'_>],
        held_moves: &mut Vec<HeldMove>,
        path: &Path,
    ) -> bool {
        let found = items
            .iter()
            .position(|item| item.moving().is_some_and(|moving| moving.names(path)));
        if let Some(index) = found {
            match &mut items[index] {
                Item::Lands { to, .. } => *to = None,
                Item::Replaces { adoption, to, .. }
                    if self
                        .held
                        .home()
                        .is_some_and(|home| self.in_home(adoption.source, home)) =>
                {
                    *to = None;
                }
                _ => self.keep_unrecorded(items, index),
            }
            return true;
        }
        let before = held_moves.len();
        held_moves.retain(|held| !held.moving().names(path));
        held_moves.len() != before
    }
}

pub enum Settled<'file> {
    Kept,
    Reported(MusicImportOutcome),
    Lands(Box<Adoption<'file>>),
    Copy(Box<CopyOf<'file>>),
    Replaces {
        adoption: Box<Adoption<'file>>,
        held: &'file HeldFile,
    },
    TakesFromImage {
        adoption: Box<Adoption<'file>>,
        image: &'file HeldFile,
    },
}

impl Settled<'_> {
    pub const fn ends_on_album(&self) -> bool {
        matches!(
            self,
            Self::Kept
                | Self::Lands(_)
                | Self::Copy(_)
                | Self::Replaces { .. }
                | Self::TakesFromImage { .. }
        )
    }

    pub fn landing_track(&self) -> Option<i64> {
        match self {
            Self::Lands(adoption) | Self::TakesFromImage { adoption, .. } => {
                Some(adoption.track.id)
            }
            Self::Kept | Self::Reported(_) | Self::Copy(_) | Self::Replaces { .. } => None,
        }
    }
}

pub struct Adoption<'file> {
    source: &'file Path,
    track: Track,
    tags: MusicTags,
}

pub struct CopyOf<'file> {
    source: &'file Path,
    path: String,
    track_id: i64,
    kept: Kept<'file>,
    duration_ms: Option<i64>,
}

impl<'file> Adoption<'file> {
    fn landing<'adoption>(
        &'adoption self,
        album: &'adoption Album,
        now: Timestamp,
    ) -> Landing<'adoption>
    where
        'file: 'adoption,
    {
        Landing {
            album,
            track: &self.track,
            tags: &self.tags,
            source: self.source,
            grab_id: None,
            now,
        }
    }
}

pub struct SettledClaim<'file> {
    pub album_id: i64,
    pub source: &'file Path,
    pub path: String,
    pub tags: MusicTags,
    pub slot: SlotMatch,
    pub verdict: Verdict<'file>,
}

pub fn settled_claim(claim: SettledClaim<'_>) -> Settled<'_> {
    let SettledClaim {
        album_id,
        source,
        path,
        tags,
        slot,
        verdict,
    } = claim;
    let track_id = slot.track.id;
    let duration_ms = tags.length_ms();
    let adoption = move || {
        Box::new(Adoption {
            source,
            track: slot.track,
            tags,
        })
    };
    match verdict {
        Verdict::Lands => Settled::Lands(adoption()),
        Verdict::Replaces { held } => Settled::Replaces {
            adoption: adoption(),
            held,
        },
        Verdict::TakesFromImage { image } => Settled::TakesFromImage {
            adoption: adoption(),
            image,
        },
        Verdict::Copy { kept } => Settled::Copy(Box::new(CopyOf {
            source,
            path,
            track_id,
            kept,
            duration_ms,
        })),
        Verdict::Yields { held } => Settled::Reported(MusicImportOutcome::ContestedSlot {
            album_id,
            track_id,
            source: path,
            duration_ms,
            held,
        }),
    }
}

/// Where the other files of a folder the unit's files left go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leftovers {
    /// Into the album's folder: the unit is the album's own.
    IntoTheAlbum,
    /// Nowhere: they stay, and their folder goes only once it holds nothing.
    Stay,
}

/// A file of a library-scan unit settled on an album the library holds, and
/// what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettledCopy {
    pub source: PathBuf,
    pub outcome: MusicImportOutcome,
}

/// Settle `files`, a library-scan unit's files no track of `album` takes,
/// against the copies the library holds, by fingerprint too with `listening`.
///
/// When it holds every one's content, each copy is deleted and each better
/// copy replaces the file it copies, moving into that album's folder;
/// otherwise nothing changes. The caller holds the adoption lock's turn.
///
/// # Errors
/// [`ImportError`] when storage or a file read fails.
pub async fn settle_library_copies(
    storage: &Storage,
    album: Option<&Album>,
    files: &[PathBuf],
    listening: Option<Listening<'_>>,
    now: Timestamp,
) -> Result<Vec<SettledCopy>, ImportError> {
    let copies = LibraryCopies::read(storage, album, files, listening).await?;
    if !copies.hold_every_file() {
        return Ok(Vec::new());
    }
    let own_album = album.map(|album| album.id);
    let mut settled = Vec::with_capacity(files.len());
    for AlbumCopies { album, held, files } in copies.into_albums() {
        let artist = reference::album_artist(storage, &album).await?;
        let items = files.iter().map(settled_elsewhere).collect();
        let outcomes = UnitRecord {
            storage,
            album: &album,
            artist: &artist,
            held: &held,
            seeds: false,
            leftovers: if own_album == Some(album.id) {
                Leftovers::IntoTheAlbum
            } else {
                Leftovers::Stay
            },
            now,
        }
        .record(items)
        .await?;
        settled.extend(
            files
                .into_iter()
                .zip(outcomes)
                .map(|((file, _), outcome)| SettledCopy {
                    source: file.source,
                    outcome,
                }),
        );
    }
    Ok(settled)
}

// A file is judged only when its path is UTF-8.
fn settled_elsewhere((file, elsewhere): &(LeftOver, Elsewhere)) -> Settled<'_> {
    match elsewhere.verdict {
        ElsewhereVerdict::Copy => Settled::Copy(Box::new(CopyOf {
            source: &file.source,
            path: file.source.to_string_lossy().into_owned(),
            track_id: elsewhere.track.id,
            kept: Kept::Held(&elsewhere.held),
            duration_ms: file.tags.length_ms(),
        })),
        ElsewhereVerdict::Replaces => Settled::Replaces {
            adoption: Box::new(Adoption {
                source: &file.source,
                track: elsewhere.track.clone(),
                tags: file.tags.clone(),
            }),
            held: &elsewhere.held,
        },
    }
}

enum Item<'file> {
    Kept,
    Reported(MusicImportOutcome),
    // `image`: the track's held image whose row goes as the file lands.
    Lands {
        adoption: Box<Adoption<'file>>,
        to: Option<Target>,
        image: Option<TrackFile>,
    },
    Copy(Box<CopyOf<'file>>),
    // `kept` is where the kept file lay when the copy was deleted.
    Removed {
        copy: Box<CopyOf<'file>>,
        kept: PathBuf,
    },
    Replaces {
        adoption: Box<Adoption<'file>>,
        replaced: TrackFile,
        to: Option<Target>,
    },
}

impl<'file> Item<'file> {
    fn of(settled: Settled<'file>) -> Self {
        match settled {
            Settled::Kept => Self::Kept,
            Settled::Reported(outcome) => Self::Reported(outcome),
            Settled::Lands(adoption) => Self::Lands {
                adoption,
                to: None,
                image: None,
            },
            Settled::TakesFromImage { adoption, image } => Self::Lands {
                image: Some(image.row().clone()),
                adoption,
                to: None,
            },
            Settled::Copy(copy) => Self::Copy(copy),
            Settled::Replaces { adoption, held } => Self::Replaces {
                replaced: held.row().clone(),
                adoption,
                to: None,
            },
        }
    }

    fn source(&self) -> Option<&Path> {
        match self {
            Self::Removed { copy, .. } => Some(copy.source),
            Self::Lands { adoption, .. } | Self::Replaces { adoption, .. } => Some(adoption.source),
            Self::Kept | Self::Reported(_) | Self::Copy(_) => None,
        }
    }

    fn moving(&self) -> Option<Moving<'_>> {
        match self {
            Self::Lands {
                adoption,
                to: Some(to),
                ..
            }
            | Self::Replaces {
                adoption,
                to: Some(to),
                ..
            } => Some(Moving {
                from: adoption.source,
                to,
            }),
            Self::Kept
            | Self::Reported(_)
            | Self::Lands { to: None, .. }
            | Self::Replaces { to: None, .. }
            | Self::Copy(_)
            | Self::Removed { .. } => None,
        }
    }
}

/// Where a file lands in its album's folder.
pub struct Target {
    path: PathBuf,
    // The replaced file the destination is, renamed over once its row is gone.
    over: Option<FileIdentity>,
    retag: Option<TitleTags>,
}

impl Target {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the file takes the name of the file it replaces.
    pub const fn renames_over(&self) -> bool {
        self.over.is_some()
    }

    /// The move of the file at `from` onto this target.
    pub fn move_from(&self, from: &Path) -> Move {
        let staged = Move::new(from.to_path_buf(), self.path.clone());
        let staged = match &self.retag {
            Some(retag) => staged.retagged(retag.clone()),
            None => staged,
        };
        match self.over {
            Some(replaced) => staged.replacing(replaced),
            None => staged,
        }
    }
}

struct Moving<'item> {
    from: &'item Path,
    to: &'item Target,
}

impl Moving<'_> {
    fn names(&self, path: &Path) -> bool {
        self.from == path || self.to.path == path
    }

    fn staged(&self) -> Move {
        self.to.move_from(self.from)
    }

    fn event(&self) -> CopySettled {
        CopySettled::Moved {
            from: self.from.display().to_string(),
            to: self.to.path.display().to_string(),
        }
    }

    // The name a move took before the unit's transaction; a move onto the
    // replaced file took none yet.
    fn fresh_name(&self) -> Option<Duplicate> {
        self.to.over.is_none().then(|| Duplicate {
            copy: self.to.path.clone(),
            kept: self.from.to_path_buf(),
        })
    }
}

struct HeldMove {
    file: TrackFile,
    to: Target,
}

impl HeldMove {
    fn moving(&self) -> Moving<'_> {
        Moving {
            from: Path::new(&self.file.path),
            to: &self.to,
        }
    }

    fn old_name(&self) -> Duplicate {
        Duplicate {
            copy: PathBuf::from(&self.file.path),
            kept: self.to.path.clone(),
        }
    }
}

/// What names a file in its album's folder and the tags it takes there.
#[derive(Debug, Clone, Copy)]
pub struct Naming<'file> {
    source: &'file Path,
    track: &'file Track,
    track_artist: Option<&'file str>,
    earned: Earned<'file>,
}

// What of its track's own names a file takes.
#[derive(Debug, Clone, Copy)]
enum Earned<'file> {
    // What its own title and length bear out.
    ByItsTags(&'file MusicTags),
    // All of them: its audio was judged to be the track's.
    All,
    Item {
        takes_title: bool,
        by_recording: bool,
    },
}

impl<'file> Naming<'file> {
    /// The naming of `source` on `track`, which takes as much of the track's own
    /// names as `tags`, the file's, bear out.
    pub fn new(source: &'file Path, track: &'file Track, tags: &'file MusicTags) -> Self {
        Self {
            source,
            track,
            track_artist: tags.artist.as_deref(),
            earned: Earned::ByItsTags(tags),
        }
    }

    /// The naming of `source`, whose audio is `track`'s whatever its tags say
    /// and whose tags name `track_artist`: it takes all of the track's names.
    pub const fn of_the_track(
        source: &'file Path,
        track: &'file Track,
        track_artist: Option<&'file str>,
    ) -> Self {
        Self {
            source,
            track,
            track_artist,
            earned: Earned::All,
        }
    }

    /// The naming of `source`, a file of another release an item grab brought
    /// for `track`, whose tags name `track_artist`: it `takes_title`, the
    /// track's, or keeps its own, takes the track's recording id only when
    /// `by_recording`, and its marks of that release go.
    pub const fn of_item(
        source: &'file Path,
        track: &'file Track,
        track_artist: Option<&'file str>,
        takes_title: bool,
        by_recording: bool,
    ) -> Self {
        Self {
            source,
            track,
            track_artist,
            earned: Earned::Item {
                takes_title,
                by_recording,
            },
        }
    }

    fn of(adoption: &'file Adoption<'_>) -> Self {
        Self::new(adoption.source, &adoption.track, &adoption.tags)
    }
}

/// What an album's files are named and tagged when they are placed into it,
/// wherever its folder lies.
pub struct TitlePlacement<'unit> {
    album: &'unit Album,
    artist: &'unit Artist,
    tracks: Vec<Track>,
    credits: HashMap<i64, String>,
    release: Option<MbId>,
}

impl<'unit> TitlePlacement<'unit> {
    /// The placement of `album`'s files by `artist`.
    ///
    /// # Errors
    /// [`ImportError`] when storage fails.
    pub async fn read(
        storage: &Storage,
        album: &'unit Album,
        artist: &'unit Artist,
    ) -> Result<Self, ImportError> {
        let release = match storage.albums().edition(album.id).await? {
            Some(AlbumEdition::Release(release)) => Some(release),
            Some(AlbumEdition::Standard) | None => None,
        };
        Ok(Self {
            album,
            artist,
            tracks: storage.tracks().by_album(album.id).await?,
            credits: storage.tracks().artist_credits(album.id).await?,
            release,
        })
    }

    /// The tags `naming`'s file takes, when the content probe reads it as a
    /// format the retag can write; `None` otherwise. What its own tags bear out
    /// is judged by its content, whatever its name.
    ///
    /// # Errors
    /// [`ImportError`] when the file's format cannot be probed.
    pub async fn retag(&self, naming: &Naming<'_>) -> Result<Option<TitleTags>, ImportError> {
        if !tags::retaggable(naming.source).await? {
            return Ok(None);
        }
        let read = match naming.earned {
            Earned::ByItsTags(_) => tags::of_song(naming.source).await?,
            Earned::All | Earned::Item { .. } => None,
        };
        let naming = Naming {
            earned: read.as_ref().map_or(naming.earned, Earned::ByItsTags),
            ..*naming
        };
        Ok(Some(self.tags(&naming)))
    }

    /// The naming scheme's file name for a copy of `track` in `extension`; on a
    /// compilation credited to the artists MusicBrainz credits the track to,
    /// where they are not known to `track_artist`, else to the album's artist.
    pub fn track_file_name(
        &self,
        extension: &str,
        track: &Track,
        track_artist: Option<&str>,
    ) -> String {
        let credit = self.credits.get(&track.id).map(String::as_str);
        naming::track_file_name(&TrackNameRequest {
            disc: track.disc_number,
            track: track.track_number,
            multi_disc: self.tracks.iter().any(|track| 1 < track.disc_number),
            compilation: self.artist.is_various_artists(),
            track_artist: credit.or(track_artist).or(Some(self.artist.name.as_str())),
            title: &track.title,
            extension,
        })
    }

    pub fn track(&self, id: i64) -> Option<&Track> {
        self.tracks.iter().find(|track| track.id == id)
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// Whether `track` is a compilation's and the artists MusicBrainz credits it
    /// to are not known.
    pub fn lacks_credit(&self, track: &Track) -> bool {
        self.artist.is_various_artists() && !self.credits.contains_key(&track.id)
    }

    /// The tags `naming`'s file takes.
    pub fn tags(&self, naming: &Naming<'_>) -> TitleTags {
        TitleTags {
            album: self.album.title.clone(),
            album_artist: self.artist.name.clone(),
            year: self.album.released_at.map(naming::year_of),
            song: self.song_tags(naming),
            release_group: self.album.mb_id.clone(),
            release: self.release.clone(),
            album_artist_id: self.artist.mb_id.clone(),
            source_release: match naming.earned {
                Earned::ByItsTags(_) | Earned::All => SourceRelease::Kept,
                Earned::Item { .. } => SourceRelease::Dropped {
                    compilation: self.artist.is_various_artists(),
                },
            },
        }
    }

    // `None` for a file whose own title names another song of the album.
    fn song_tags(&self, naming: &Naming<'_>) -> Option<SongTags> {
        let track = naming.track;
        let (title, recording) = match naming.earned {
            Earned::All => (true, true),
            Earned::Item {
                takes_title,
                by_recording,
            } => (takes_title, by_recording),
            Earned::ByItsTags(tags) => match OwnTitle::of(tags, track, &self.tracks) {
                OwnTitle::AnotherSong => return None,
                OwnTitle::ThisSong => (
                    !matching::names_a_guest_of_its_own(tags, track),
                    matching::length_matches(tags.duration, track) == Some(true),
                ),
                OwnTitle::Unlike => (false, false),
            },
        };
        let highest = |numbers: &mut dyn Iterator<Item = u16>, fallback: u16| {
            numbers.max().unwrap_or(fallback)
        };
        Some(SongTags {
            title: title.then(|| track.title.clone()),
            disc: track.disc_number,
            disc_total: highest(
                &mut self.tracks.iter().map(|other| other.disc_number),
                track.disc_number,
            ),
            track: track.track_number,
            track_total: highest(
                &mut self
                    .tracks
                    .iter()
                    .filter(|other| other.disc_number == track.disc_number)
                    .map(|other| other.track_number),
                track.track_number,
            ),
            recording: track.mb_id.clone().filter(|_recording| recording),
        })
    }
}

/// An album's folder and what names a file placed in it.
pub struct Placing<'unit> {
    home: TitleFolder,
    title: TitlePlacement<'unit>,
}

impl<'unit> Placing<'unit> {
    /// The placing of `album`'s files in `home`.
    ///
    /// # Errors
    /// [`ImportError`] when storage fails.
    pub async fn read(
        storage: &Storage,
        home: &TitleFolder,
        album: &'unit Album,
        artist: &'unit Artist,
    ) -> Result<Self, ImportError> {
        Ok(Self {
            home: home.clone(),
            title: TitlePlacement::read(storage, album, artist).await?,
        })
    }

    /// The scheme's path for `source` on `track`, whose tags name
    /// `track_artist`, in the album's folder.
    ///
    /// # Errors
    /// The path in the album's folder, when it is over the length limit.
    pub fn destination(
        &self,
        source: &Path,
        track: &Track,
        track_artist: Option<&str>,
    ) -> Result<PathBuf, PathBuf> {
        let name =
            self.title
                .track_file_name(&landing::extension_lossy(source), track, track_artist);
        Destination::in_home(self.home.clone(), &self.home.path().join(name))
            .map(|destination| destination.path().to_path_buf())
    }

    /// Where `naming`'s file lands in the album's folder, retagged when its
    /// format allows: a name no file holds, the name of `replaced`, or a name
    /// one of `copies` holds; `None` otherwise.
    ///
    /// # Errors
    /// [`ImportError`] when the destination or the file's format cannot be
    /// probed.
    pub async fn target(
        &self,
        naming: &Naming<'_>,
        copies: &[PathBuf],
        replaced: Option<&TrackFile>,
    ) -> Result<Option<Target>, ImportError> {
        let Ok(path) = self.destination(naming.source, naming.track, naming.track_artist) else {
            return Ok(None);
        };
        let retag = self.title.retag(naming).await?;
        standing_target(path, retag, copies, replaced).await
    }
}

// A name no file holds, the file `replaced` it is, or a name one of `copies`
// holds, which the unit deletes before the move; `None` otherwise.
async fn standing_target(
    path: PathBuf,
    retag: Option<TitleTags>,
    copies: &[PathBuf],
    replaced: Option<&TrackFile>,
) -> Result<Option<Target>, ImportError> {
    let standing = fs::identity(&path).await?;
    let replacing = replaced.is_some_and(|replaced| Path::new(&replaced.path) == path);
    Ok(match standing {
        None => Some(Target {
            path,
            over: None,
            retag,
        }),
        Some(held) if replacing => Some(Target {
            path,
            over: Some(held),
            retag,
        }),
        Some(_) if copies.contains(&path) => Some(Target {
            path,
            over: None,
            retag,
        }),
        Some(_) => None,
    })
}

/// Prune the folders the files `gone` from them emptied, up to their title
/// folders, never `home`; a failure is only logged.
pub async fn prune_emptied(album_id: i64, roots: &[PathBuf], home: &TitleFolder, gone: &[PathBuf]) {
    let emptied = place::emptied_folders(TitleLevel::Album, roots, gone);
    if let Err(err) =
        fs::prune::prune_emptied_folders(roots.to_vec(), home.path().to_path_buf(), emptied).await
    {
        tracing::warn!(album_id, error = %err, "a folder the settle emptied stays");
    }
}

// Like `prune_emptied`, but a folder goes only once it holds nothing: its
// other files never move into another title's folder.
pub(super) async fn prune_empty(album_id: i64, roots: &[PathBuf], gone: &[PathBuf]) {
    let emptied = place::emptied_folders(TitleLevel::Album, roots, gone);
    if let Err(err) = fs::prune::prune_empty_folders(roots.to_vec(), emptied).await {
        tracing::warn!(album_id, error = %err, "a folder the settle emptied stays");
    }
}

fn settles(items: &[Item<'_>]) -> bool {
    items
        .iter()
        .any(|item| matches!(item, Item::Removed { .. } | Item::Replaces { .. }))
}

fn movings<'item>(
    items: &'item [Item<'_>],
    held_moves: &'item [HeldMove],
) -> impl Iterator<Item = Moving<'item>> {
    items
        .iter()
        .filter_map(Item::moving)
        .chain(held_moves.iter().map(HeldMove::moving))
}

pub(super) fn lands_at(source: &Path, to: Option<&Target>) -> PathBuf {
    to.map_or_else(|| source.to_path_buf(), |to| to.path.clone())
}

pub(super) fn staged_size(pending: &[PendingReplacement], path: &Path) -> u64 {
    let Some(staged) = pending.iter().find(|staged| staged.lands_at(path)) else {
        unreachable!(
            "invariant: a move onto the replaced file is staged before the rows are written"
        )
    };
    staged.size_bytes()
}

pub(super) fn replacement_old_names(
    source: &Path,
    replaced: &str,
    to: Option<&Target>,
    renamed_over: bool,
) -> Vec<Duplicate> {
    let at = lands_at(source, to);
    let moved = to.map(|_moved| Duplicate {
        copy: source.to_path_buf(),
        kept: at.clone(),
    });
    match to.and_then(|to| to.over) {
        None => std::iter::once(Duplicate {
            copy: PathBuf::from(replaced),
            kept: at,
        })
        .chain(moved)
        .collect(),
        Some(_) if renamed_over => moved.into_iter().collect(),
        Some(_) => Vec::new(),
    }
}

pub(super) trait Staging {
    fn moves(&self) -> Vec<Move>;
    fn set_aside(&mut self, path: &Path) -> bool;
    fn set_all_aside(&mut self);
}

// A move that cannot be staged is set aside, so the rest still settle; any
// other failure sets every move aside.
pub(super) async fn stage<S>(
    roots: &[PathBuf],
    album_id: i64,
    staging: &mut S,
) -> Vec<PendingReplacement>
where
    S: Staging,
{
    loop {
        match fs::moves::stage_moves(roots.to_vec(), staging.moves()).await {
            Ok(pending) => return pending,
            Err(
                ref err @ (FileOpError::Retag { ref path, .. }
                | FileOpError::SourceChanged { ref path }
                | FileOpError::DestinationExists { ref path }),
            ) if staging.set_aside(Path::new(path)) => {
                tracing::warn!(path = %path, error = %err, cause = err.source(), "a settled file stays where it is: it could not be placed");
            }
            Err(err) => {
                tracing::warn!(album_id, error = %err, cause = err.source(), "the settled files stay where they are");
                staging.set_all_aside();
                return Vec::new();
            }
        }
    }
}

// A refused settle removes the names it staged; their sources still hold the files.
pub(super) async fn undo(
    roots: &[PathBuf],
    album_id: i64,
    pending: Vec<PendingReplacement>,
    staged: Vec<Duplicate>,
) {
    if let Err(err) = fs::moves::discard_replacements(pending).await {
        tracing::warn!(album_id, error = %err, "a staged copy stays for the orphan sweep");
    }
    for name in staged {
        unlink(roots, name).await;
    }
}

pub(super) async fn unlink(roots: &[PathBuf], old: Duplicate) -> bool {
    let path = old.copy.display().to_string();
    fs::delete::delete_copy_within_roots(roots.to_vec(), old)
        .await
        .unwrap_or_else(|err| {
            tracing::warn!(path = %path, error = %err, "a settled file's old name stays");
            false
        })
}

struct UnitMoves<'unit, 'items, 'file> {
    record: &'unit UnitRecord<'unit>,
    items: &'items mut [Item<'file>],
    held_moves: &'items mut Vec<HeldMove>,
}

impl Staging for UnitMoves<'_, '_, '_> {
    fn moves(&self) -> Vec<Move> {
        movings(self.items, self.held_moves)
            .map(|moving| moving.staged())
            .collect()
    }

    fn set_aside(&mut self, path: &Path) -> bool {
        self.record.drop_move_of(self.items, self.held_moves, path)
    }

    fn set_all_aside(&mut self) {
        self.record.drop_moves(self.items);
        self.held_moves.clear();
    }
}

fn kept_now(items: &[Item<'_>], copy: &CopyOf<'_>) -> PathBuf {
    match copy.kept {
        Kept::Held(held) => held.path().to_path_buf(),
        Kept::File(index) => match &items[index] {
            Item::Lands { adoption, .. } | Item::Replaces { adoption, .. } => {
                adoption.source.to_path_buf()
            }
            _ => unreachable!("invariant: a copy's kept file of the unit takes its track"),
        },
    }
}

fn kept_finally(
    items: &[Item<'_>],
    held_moves: &[HeldMove],
    copy: &CopyOf<'_>,
    kept: &Path,
) -> PathBuf {
    match copy.kept {
        Kept::File(index) => match &items[index] {
            Item::Lands { adoption, to, .. } | Item::Replaces { adoption, to, .. } => {
                lands_at(adoption.source, to.as_ref())
            }
            _ => kept.to_path_buf(),
        },
        Kept::Held(_) => held_moves
            .iter()
            .find(|held| held.file.track_id == copy.track_id)
            .map_or_else(|| kept.to_path_buf(), |held| held.to.path.clone()),
    }
}

fn old_names(item: &Item<'_>, renamed_over: bool) -> Vec<Duplicate> {
    match item {
        Item::Replaces {
            adoption,
            replaced,
            to,
        } => replacement_old_names(adoption.source, &replaced.path, to.as_ref(), renamed_over),
        Item::Lands {
            adoption,
            to: Some(to),
            ..
        } => vec![Duplicate {
            copy: adoption.source.to_path_buf(),
            kept: to.path.clone(),
        }],
        Item::Kept
        | Item::Reported(_)
        | Item::Lands { to: None, .. }
        | Item::Copy(_)
        | Item::Removed { .. } => Vec::new(),
    }
}

#[cfg(test)]
mod test;
