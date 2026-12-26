use std::error::Error as _;
use std::path::{Path, PathBuf};

use cider_core::{Artist, TrackFile};
use cider_storage::{CopySettled, Replacement, SettledUnit, Storage};

use super::duplicates::{HeldFiles, TaggedSource};
use super::import::Landing;
use super::outcome::MusicImportOutcome;
use super::payload;
use super::settling::{self, Naming, Placing, Target};
use crate::error::ImportError;
use crate::fs::delete::Duplicate;
use crate::fs::moves::PendingReplacement;
use crate::fs::{self, FileOpError};
use crate::landing;
use crate::place::TitleFolder;

/// The scheme's path for `landing`'s file in `home`.
///
/// # Errors
/// [`ImportError`] when storage fails or the path is over the length limit.
pub async fn home_destination(
    storage: &Storage,
    landing: &Landing<'_>,
    home: &TitleFolder,
    artist: &Artist,
) -> Result<PathBuf, ImportError> {
    Placing::read(storage, home, landing.album, artist)
        .await?
        .destination(
            landing.source,
            landing.track,
            landing.tags.artist.as_deref(),
        )
        .map_err(|overlong| landing::too_long(&overlong))
}

/// Put `landing`'s file in place of its track's one held file when it is a
/// better copy of it; `None`, every file and row left as it was, otherwise.
///
/// # Errors
/// [`ImportError`] when storage, a probe or a stage fails otherwise.
pub async fn replace(
    storage: &Storage,
    landing: &Landing<'_>,
    artist: &Artist,
    compilation: bool,
) -> Result<Option<MusicImportOutcome>, ImportError> {
    let tracks = storage.tracks().by_album(landing.album.id).await?;
    let held = HeldFiles::read_track(storage, landing.album, &tracks, landing.track.id).await?;
    let as_written = landing.title_as_written(tracks);
    let naming = Naming::new(
        landing.source,
        landing.track,
        landing.tags.artist.as_deref(),
        as_written,
    );
    replace_held(
        storage,
        landing,
        artist,
        compilation,
        held,
        &naming,
        as_written,
    )
    .await
}

/// Put `landing`'s file, of another release an item grab brought for its track,
/// in place of the track's one held file when it is a better copy of it, named
/// and tagged by `naming`; it is a strict claim only by its recording id.
/// `None`, every file and row left as it was, otherwise.
///
/// # Errors
/// [`ImportError`] when storage, a probe or a stage fails otherwise.
pub async fn replace_with_item(
    storage: &Storage,
    landing: &Landing<'_>,
    artist: &Artist,
    compilation: bool,
    naming: &Naming<'_>,
) -> Result<Option<MusicImportOutcome>, ImportError> {
    let tracks = storage.tracks().by_album(landing.album.id).await?;
    let held = HeldFiles::read_track(storage, landing.album, &tracks, landing.track.id).await?;
    replace_held(storage, landing, artist, compilation, held, naming, false).await
}

// `numbered_as_written`: the file's own number and its title as written name
// the track, which the judge counts as a strict claim.
async fn replace_held(
    storage: &Storage,
    landing: &Landing<'_>,
    artist: &Artist,
    compilation: bool,
    mut held: HeldFiles,
    naming: &Naming<'_>,
    numbered_as_written: bool,
) -> Result<Option<MusicImportOutcome>, ImportError> {
    held.measure(&[TaggedSource {
        source: landing.source,
        tags: landing.tags,
    }])
    .await?;
    let size = landing::file_size(landing.source).await?;
    let copy = held.copy_of(
        landing.source,
        landing.tags,
        size,
        landing.track,
        numbered_as_written,
    );
    match (held.home(), held.replaced_by(landing.track.id, copy)) {
        (Some(home), Some(replaced)) => {
            let placing = Placing::read(storage, home, landing.album, artist).await?;
            let replacing = HeldReplacement {
                storage,
                landing,
                naming,
                roots: held.roots(),
                home,
                replaced: replaced.row(),
                compilation,
            };
            replacing.place(&placing).await
        }
        _ => Ok(None),
    }
}

struct HeldReplacement<'a> {
    storage: &'a Storage,
    landing: &'a Landing<'a>,
    naming: &'a Naming<'a>,
    roots: &'a [PathBuf],
    home: &'a TitleFolder,
    replaced: &'a TrackFile,
    compilation: bool,
}

impl HeldReplacement<'_> {
    async fn place(
        &self,
        placing: &Placing<'_>,
    ) -> Result<Option<MusicImportOutcome>, ImportError> {
        if let Some(target) = placing
            .target(self.naming, &[], Some(self.replaced))
            .await?
        {
            self.stage(target).await
        } else if let Some(placed) = self.placed_copy(placing).await? {
            self.record(Placement::TakenOver(placed)).await
        } else {
            tracing::info!(source = %self.landing.source.display(), replaced = %self.replaced.path, "a better copy stays in its download: its name is taken or too long");
            Ok(None)
        }
    }

    // A pass that stopped before its row write left its copy at the name.
    async fn placed_copy(&self, placing: &Placing<'_>) -> Result<Option<PathBuf>, ImportError> {
        let destination = placing
            .destination(
                self.landing.source,
                self.landing.track,
                self.landing.tags.artist.as_deref(),
            )
            .ok();
        let placed = match &destination {
            Some(path) => {
                fs::exists(path).await?
                    && !landing::recorded_anywhere(self.storage, &path.display().to_string())
                        .await?
                    && payload::carries_audio_of(path, self.landing.source).await?
            }
            None => false,
        };
        Ok(destination.filter(|_path| placed))
    }

    async fn stage(&self, target: Target) -> Result<Option<MusicImportOutcome>, ImportError> {
        let staged = fs::moves::stage_moves(
            self.roots.to_vec(),
            vec![target.move_from(self.landing.source)],
        )
        .await;
        match staged {
            Ok(pending) => {
                self.record(Placement::Staged {
                    target: &target,
                    pending,
                })
                .await
            }
            Err(
                err @ (FileOpError::DestinationExists { .. }
                | FileOpError::SourceChanged { .. }
                | FileOpError::Retag { .. }),
            ) => {
                tracing::info!(source = %self.landing.source.display(), error = %err, cause = err.source(), "a better copy stays in its download: it could not be placed");
                Ok(None)
            }
            Err(err) => Err(ImportError::File(err)),
        }
    }

    async fn record(
        &self,
        placement: Placement<'_>,
    ) -> Result<Option<MusicImportOutcome>, ImportError> {
        let path = placement.path().to_path_buf();
        let staged_size = match &placement {
            Placement::Staged { pending, .. } => {
                pending.first().map(PendingReplacement::size_bytes)
            }
            Placement::TakenOver(_) => None,
        };
        let size_bytes = match staged_size {
            Some(size_bytes) => size_bytes,
            None => landing::file_size(&path).await?,
        };
        let album_id = self.landing.album.id;
        let replacements = [Replacement {
            replaced: self.replaced.clone(),
            by: self.landing.recorded(&path, size_bytes),
        }];
        let settled = [CopySettled::Replaced {
            replaced: self.replaced.path.clone(),
            kept: path.display().to_string(),
        }];
        let unit = SettledUnit {
            album_id,
            landed: &[],
            replacements: &replacements,
            relocations: &[],
            reassignments: &[],
            removals: &[],
            settled: &settled,
            monitors_album: false,
            at: self.landing.now,
        };
        match self.storage.track_files().record_settled(&unit).await {
            Ok(true) => {
                self.finish(placement).await;
                Ok(Some(MusicImportOutcome::Replaced {
                    album_id,
                    landed: self.landing.landed(&path, size_bytes, self.compilation),
                    replaced: self.replaced.path.clone(),
                }))
            }
            Ok(false) => {
                tracing::info!(replaced = %self.replaced.path, "a better copy stays in its download: the held file's row changed meanwhile");
                self.undo(placement).await;
                Ok(None)
            }
            Err(err) => {
                self.undo(placement).await;
                Err(ImportError::from(err))
            }
        }
    }

    async fn undo(&self, placement: Placement<'_>) {
        let undone = match placement {
            Placement::Staged { target, pending } if target.renames_over() => {
                Some(fs::moves::discard_replacements(pending).await)
            }
            Placement::Staged { target, .. } => Some(
                fs::delete::delete_within_roots(
                    self.roots.to_vec(),
                    vec![target.path().to_path_buf()],
                )
                .await,
            ),
            Placement::TakenOver(path) => {
                tracing::info!(path = %path.display(), "a placed copy stays unrecorded for the next pass");
                None
            }
        };
        if let Some(Err(err)) = undone {
            tracing::warn!(error = %err, "a placed copy its row did not take stays");
        }
    }

    // Disk follows the transaction; a failed clean-up leaves an extra file,
    // never a lost one, so it is only logged.
    async fn finish(&self, placement: Placement<'_>) {
        match placement {
            Placement::Staged { target, pending } if target.renames_over() => {
                if let Err(err) = fs::moves::commit_replacements(pending).await {
                    tracing::warn!(path = %target.path().display(), error = %err, "a better copy could not take its replaced file's name");
                }
            }
            beside => {
                let old = PathBuf::from(&self.replaced.path);
                let duplicate = Duplicate {
                    copy: old.clone(),
                    kept: beside.path().to_path_buf(),
                };
                match fs::delete::delete_copy_within_roots(self.roots.to_vec(), duplicate).await {
                    Ok(true) => {
                        settling::prune_emptied(
                            self.landing.album.id,
                            self.roots,
                            self.home,
                            &[old],
                        )
                        .await;
                    }
                    Ok(false) => {}
                    Err(err) => {
                        tracing::warn!(path = %self.replaced.path, error = %err, "a replaced file's name stays");
                    }
                }
            }
        }
    }
}

enum Placement<'target> {
    Staged {
        target: &'target Target,
        pending: Vec<PendingReplacement>,
    },
    // A copy an earlier pass placed and never recorded; this pass never deletes it.
    TakenOver(PathBuf),
}

impl Placement<'_> {
    fn path(&self) -> &Path {
        match self {
            Self::Staged { target, .. } => target.path(),
            Self::TakenOver(path) => path,
        }
    }
}
