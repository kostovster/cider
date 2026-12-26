//! Making one album of two albums of an artist whose tracks carry the same
//! recordings: every file of the album that goes settles against its
//! counterpart track of the album kept, then the album that goes is removed.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cider_core::{Album, Artist, MediaType, QualityProfile, Track, TrackFile};
use cider_storage::{
    AlbumMerge, CopySettled, LeftDownloads, NewTrackFile, OneWorkPair, Reassignment, Replacement,
    SettledUnit, Storage,
};
use jiff::Timestamp;

use crate::error::ImportError;
use crate::fs;
use crate::fs::delete::Duplicate;
use crate::fs::moves::{Move, PendingReplacement};
use crate::landing;
use crate::place::TitleFolder;
use crate::reference;
use crate::settle;

use super::duplicates::{self, AloneVerdict, HeldFile, HeldFiles};
use super::matching::CandidateTrack;
use super::settling::{self, Naming, Placing, Staging, Target};

/// What became of two albums of one artist whose tracks carry the same
/// recordings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkMerge {
    /// `removed` was merged into `kept`: of its files, `moved` took `kept`'s
    /// empty tracks, `deleted` were copies of `kept`'s files and `replaced`
    /// replaced them. `downloads` are those its open grabs left, for the caller
    /// to remove.
    Merged {
        kept: i64,
        removed: i64,
        moved: usize,
        deleted: usize,
        replaced: usize,
        downloads: LeftDownloads,
    },
    /// The file of `removed` at `path` is not a copy of its counterpart's file,
    /// or its track or its counterpart holds several, so neither album changed.
    Distinct {
        kept: i64,
        removed: i64,
        path: String,
    },
    /// The albums or their files changed since they were read, and both still
    /// stand.
    Changed,
}

/// Merge the two albums of `pair` into the one holding more recorded files,
/// then the better best tiers, then the lower id; the caller holds the
/// adoption lock's turn.
///
/// # Errors
/// [`ImportError`] when storage or a file read fails.
pub async fn merge_one_work(
    storage: &Storage,
    pair: OneWorkPair,
    now: Timestamp,
) -> Result<WorkMerge, ImportError> {
    let albums = storage.albums();
    let read = (
        albums.by_id(pair.lower).await?,
        albums.by_id(pair.higher).await?,
    );
    match read {
        (Some(lower), Some(higher)) if lower.artist_id == higher.artist_id => {
            merge_albums(storage, lower, higher, now).await
        }
        _ => Ok(WorkMerge::Changed),
    }
}

async fn merge_albums(
    storage: &Storage,
    one: Album,
    other: Album,
    now: Timestamp,
) -> Result<WorkMerge, ImportError> {
    let profile = duplicates::album_profile(storage, &one).await?;
    let one = Side::read(storage, one).await?;
    let other = Side::read(storage, other).await?;
    let (kept, removed) = if one.standing(&profile) <= other.standing(&profile) {
        (one, other)
    } else {
        (other, one)
    };
    match counterparts(&removed.tracks, &kept.tracks) {
        Some(pairs) => settle_pairs(storage, &kept, &removed, &pairs, now).await,
        None => Ok(WorkMerge::Changed),
    }
}

async fn settle_pairs(
    storage: &Storage,
    kept: &Side,
    removed: &Side,
    pairs: &[(&Track, &Track)],
    now: Timestamp,
) -> Result<WorkMerge, ImportError> {
    let held = HeldFiles::read(storage, &kept.album, &kept.tracks).await?;
    let candidates = held.candidates(kept.tracks.clone());
    let mut fates = Vec::new();
    let mut apart = None;
    for (gone, onto) in pairs {
        match settle_files(&held, &candidates, removed.files_of(gone.id), onto).await? {
            Settles::Nothing => {}
            Settles::As(fate) => fates.push(*fate),
            Settles::Apart(path) => {
                apart = Some(path);
                break;
            }
        }
    }
    if let Some(path) = apart {
        Ok(WorkMerge::Distinct {
            kept: kept.album.id,
            removed: removed.album.id,
            path,
        })
    } else {
        let artist = reference::album_artist(storage, &kept.album).await?;
        let merging = Merging {
            storage,
            album: &kept.album,
            artist: &artist,
            held: &held,
            now,
        };
        merging.carry_out(fates, removed.album.id).await
    }
}

enum Settles {
    Nothing,
    As(Box<Fate>),
    // The file at this path holds other content, so nothing merges.
    Apart(String),
}

async fn settle_files(
    held: &HeldFiles,
    candidates: &[CandidateTrack],
    files: &[TrackFile],
    onto: &Track,
) -> Result<Settles, ImportError> {
    match files {
        [] => Ok(Settles::Nothing),
        [one] => {
            let file = held.recorded_copy(one, onto, candidates).await?;
            let fate = match held.settle_one(onto.id, &file) {
                AloneVerdict::Lands => Some(Fate::Moves { file, to: None }),
                AloneVerdict::Copy { kept } => Some(Fate::Deleted {
                    file: one.clone(),
                    kept: kept.path().to_path_buf(),
                }),
                AloneVerdict::Replaces { held } => Some(Fate::Replaces {
                    replaced: held.row().clone(),
                    file,
                    to: None,
                }),
                AloneVerdict::Yields => None,
            };
            Ok(fate.map_or_else(
                || Settles::Apart(one.path.clone()),
                |fate| Settles::As(Box::new(fate)),
            ))
        }
        [first, ..] => Ok(Settles::Apart(first.path.clone())),
    }
}

struct Side {
    album: Album,
    tracks: Vec<Track>,
    files: BTreeMap<i64, Vec<TrackFile>>,
}

// The album kept has the smaller standing: field order is the comparison order.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Standing {
    files: Reverse<usize>,
    ranks: Vec<Rank>,
    id: i64,
}

// Declared order is sort order: every ranked tier before an unranked one.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Ranked(usize),
    Unranked,
}

impl Side {
    async fn read(storage: &Storage, album: Album) -> Result<Self, ImportError> {
        let tracks = storage.tracks().by_album(album.id).await?;
        let files = storage.track_files().by_album(album.id).await?;
        Ok(Self {
            album,
            tracks,
            files: duplicates::files_by_track(files),
        })
    }

    fn standing(&self, profile: &QualityProfile) -> Standing {
        let mut ranks: Vec<Rank> = self
            .files
            .values()
            .flatten()
            .map(|file| {
                let tier = settle::effective_tier(file.quality, Path::new(&file.path));
                profile
                    .preference_rank(tier)
                    .map_or(Rank::Unranked, Rank::Ranked)
            })
            .collect();
        ranks.sort_unstable();
        Standing {
            files: Reverse(ranks.len()),
            ranks,
            id: self.album.id,
        }
    }

    fn files_of(&self, track_id: i64) -> &[TrackFile] {
        self.files.get(&track_id).map_or(&[], Vec::as_slice)
    }
}

// Paired by recording in slot order; `None` unless the two carry the same
// recordings one to one.
fn counterparts<'tracks>(
    removed: &'tracks [Track],
    kept: &'tracks [Track],
) -> Option<Vec<(&'tracks Track, &'tracks Track)>> {
    let removed_by = by_recording(removed)?;
    let kept_by = by_recording(kept)?;
    let same_shape =
        !removed.is_empty() && removed.len() == kept.len() && removed_by.len() == kept_by.len();
    same_shape
        .then(|| {
            removed_by
                .into_iter()
                .map(|(recording, tracks)| {
                    kept_by
                        .get(recording)
                        .filter(|others| others.len() == tracks.len())
                        .map(|others| tracks.into_iter().zip(others.iter().copied()))
                })
                .collect::<Option<Vec<_>>>()
                .map(|groups| groups.into_iter().flatten().collect())
        })
        .flatten()
}

fn by_recording(tracks: &[Track]) -> Option<BTreeMap<&str, Vec<&Track>>> {
    let mut by = BTreeMap::<&str, Vec<&Track>>::new();
    for track in tracks {
        by.entry(track.mb_id.as_ref()?.as_str())
            .or_default()
            .push(track);
    }
    for slots in by.values_mut() {
        slots.sort_by_key(|track| (track.disc_number, track.track_number));
    }
    Some(by)
}

// `file` is a file of the album that goes, read as one of its counterpart track.
enum Fate {
    Moves {
        file: HeldFile,
        to: Option<Target>,
    },
    Deleted {
        file: TrackFile,
        kept: PathBuf,
    },
    Replaces {
        file: HeldFile,
        replaced: TrackFile,
        to: Option<Target>,
    },
}

impl Fate {
    fn moving(&self) -> Option<(&Path, &Target)> {
        match self {
            Self::Moves { file, to: Some(to) }
            | Self::Replaces {
                file, to: Some(to), ..
            } => Some((file.path(), to)),
            Self::Moves { to: None, .. }
            | Self::Replaces { to: None, .. }
            | Self::Deleted { .. } => None,
        }
    }

    fn placeable(&mut self) -> Option<Placeable<'_>> {
        match self {
            Self::Moves { file, to } => Some(Placeable {
                file,
                replaced: None,
                to,
            }),
            Self::Replaces { file, replaced, to } => Some(Placeable {
                file,
                replaced: Some(replaced),
                to,
            }),
            Self::Deleted { .. } => None,
        }
    }

    fn stay(&mut self) {
        if let Self::Moves { to, .. } | Self::Replaces { to, .. } = self {
            *to = None;
        }
    }

    fn names(&self, path: &Path) -> bool {
        self.moving()
            .is_some_and(|(from, to)| from == path || to.path() == path)
    }

    // The names the merge leaves behind once its rows are written.
    fn old_names(&self, renamed_over: bool) -> Vec<Duplicate> {
        match self {
            Self::Deleted { file, kept } => vec![Duplicate {
                copy: PathBuf::from(&file.path),
                kept: kept.clone(),
            }],
            Self::Moves { file, to: Some(to) } => vec![Duplicate {
                copy: file.path().to_path_buf(),
                kept: to.path().to_path_buf(),
            }],
            Self::Moves { to: None, .. } => Vec::new(),
            Self::Replaces { file, replaced, to } => settling::replacement_old_names(
                file.path(),
                &replaced.path,
                to.as_ref(),
                renamed_over,
            ),
        }
    }
}

struct Placeable<'fate> {
    file: &'fate HeldFile,
    replaced: Option<&'fate TrackFile>,
    to: &'fate mut Option<Target>,
}

struct FateMoves<'fates>(&'fates mut [Fate]);

impl Staging for FateMoves<'_> {
    fn moves(&self) -> Vec<Move> {
        self.0
            .iter()
            .filter_map(Fate::moving)
            .map(|(from, to)| to.move_from(from))
            .collect()
    }

    fn set_aside(&mut self, path: &Path) -> bool {
        let found = self.0.iter_mut().find(|fate| fate.names(path));
        let set_aside = found.is_some();
        if let Some(fate) = found {
            fate.stay();
        }
        set_aside
    }

    fn set_all_aside(&mut self) {
        self.0.iter_mut().for_each(Fate::stay);
    }
}

struct Merging<'merge> {
    storage: &'merge Storage,
    album: &'merge Album,
    artist: &'merge Artist,
    held: &'merge HeldFiles,
    now: Timestamp,
}

impl Merging<'_> {
    async fn carry_out(
        &self,
        mut fates: Vec<Fate>,
        removed: i64,
    ) -> Result<WorkMerge, ImportError> {
        if let Some(home) = self.held.home() {
            let placing = Placing::read(self.storage, home, self.album, self.artist).await?;
            for fate in &mut fates {
                self.place(&placing, home, fate).await?;
            }
        }
        let pending =
            settling::stage(self.held.roots(), self.album.id, &mut FateMoves(&mut fates)).await;
        match self.write(&fates, &pending).await {
            Ok(true) => self.finish(fates, pending, removed).await,
            Ok(false) => {
                tracing::info!(
                    album_id = self.album.id,
                    removed,
                    "a file row of the two albums changed meanwhile; both stay as they are"
                );
                self.undo(&fates, pending).await;
                Ok(WorkMerge::Changed)
            }
            Err(err) => {
                self.undo(&fates, pending).await;
                Err(err)
            }
        }
    }

    // A file outside the album's folder moves into it under the scheme's name;
    // one that cannot is recorded where it lies.
    async fn place(
        &self,
        placing: &Placing<'_>,
        home: &TitleFolder,
        fate: &mut Fate,
    ) -> Result<(), ImportError> {
        if let Some(Placeable { file, replaced, to }) = fate.placeable() {
            let in_home = TitleFolder::of(MediaType::Music, file.path(), self.held.roots())
                .as_ref()
                == Some(home);
            if !in_home {
                let naming = Naming::new(
                    file.path(),
                    file.track(),
                    file.track_artist(),
                    file.title_as_written(),
                );
                *to = placing.target(&naming, &[], replaced).await?;
            }
        }
        Ok(())
    }

    async fn write(
        &self,
        fates: &[Fate],
        pending: &[PendingReplacement],
    ) -> Result<bool, ImportError> {
        let mut reassignments = Vec::new();
        let mut replacements = Vec::new();
        let mut removals = Vec::new();
        let mut settled = Vec::new();
        for fate in fates {
            if let Some((from, to)) = fate.moving() {
                settled.push(CopySettled::Moved {
                    from: from.display().to_string(),
                    to: to.path().display().to_string(),
                });
            }
            match fate {
                Fate::Moves { file, to } => {
                    let at = settling::lands_at(file.path(), to.as_ref());
                    reassignments.push(Reassignment {
                        file: file.row().clone(),
                        track_id: file.track().id,
                        path: at.display().to_string(),
                        size_bytes: landing::file_size(&at).await?,
                    });
                }
                Fate::Deleted { file, kept } => {
                    removals.push(file.clone());
                    settled.push(CopySettled::RemovedCopy {
                        copy: file.path.clone(),
                        kept: kept.display().to_string(),
                    });
                }
                Fate::Replaces { file, replaced, to } => {
                    let at = settling::lands_at(file.path(), to.as_ref());
                    let size_bytes = match to.as_ref().filter(|to| to.renames_over()) {
                        Some(to) => settling::staged_size(pending, to.path()),
                        None => landing::file_size(&at).await?,
                    };
                    removals.push(file.row().clone());
                    replacements.push(Replacement {
                        replaced: replaced.clone(),
                        by: NewTrackFile {
                            track_id: file.track().id,
                            path: at.display().to_string(),
                            size_bytes,
                            quality: file.row().quality,
                            parsed: file.row().parsed.clone(),
                            imported_at: self.now,
                            grab_id: file.row().grab_id,
                        },
                    });
                    settled.push(CopySettled::Replaced {
                        replaced: replaced.path.clone(),
                        kept: at.display().to_string(),
                    });
                }
            }
        }
        let unit = SettledUnit {
            album_id: self.album.id,
            landed: &[],
            replacements: &replacements,
            relocations: &[],
            reassignments: &reassignments,
            removals: &removals,
            settled: &settled,
            monitors_album: false,
            at: self.now,
        };
        self.storage
            .track_files()
            .record_settled(&unit)
            .await
            .map_err(ImportError::from)
    }

    // Disk follows the transaction; a failed clean-up leaves an extra copy for
    // a later pass, never a lost file, so it is only logged.
    async fn finish(
        &self,
        fates: Vec<Fate>,
        pending: Vec<PendingReplacement>,
        removed: i64,
    ) -> Result<WorkMerge, ImportError> {
        let merged = self
            .storage
            .albums()
            .merge_into(AlbumMerge {
                kept: self.album.id,
                removed,
            })
            .await?;
        let renamed_over = match fs::moves::commit_replacements(pending).await {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(album_id = self.album.id, error = %err, "a better copy could not take its replaced file's name; its source stays");
                false
            }
        };
        let mut gone = Vec::new();
        for old in fates.iter().flat_map(|fate| fate.old_names(renamed_over)) {
            let path = old.copy.clone();
            if settling::unlink(self.held.roots(), old).await {
                gone.push(path);
            }
        }
        if let Some(home) = self.held.home() {
            settling::prune_emptied(self.album.id, self.held.roots(), home, &gone).await;
        }
        let count = |of: fn(&Fate) -> bool| fates.iter().filter(|fate| of(fate)).count();
        Ok(match merged {
            Some(downloads) => WorkMerge::Merged {
                kept: self.album.id,
                removed,
                moved: count(|fate| matches!(fate, Fate::Moves { .. })),
                deleted: count(|fate| matches!(fate, Fate::Deleted { .. })),
                replaced: count(|fate| matches!(fate, Fate::Replaces { .. })),
                downloads,
            },
            None => WorkMerge::Changed,
        })
    }

    async fn undo(&self, fates: &[Fate], pending: Vec<PendingReplacement>) {
        let staged = fates
            .iter()
            .filter_map(Fate::moving)
            .filter(|(_, to)| !to.renames_over())
            .map(|(from, to)| Duplicate {
                copy: to.path().to_path_buf(),
                kept: from.to_path_buf(),
            })
            .collect();
        settling::undo(self.held.roots(), self.album.id, pending, staged).await;
    }
}
