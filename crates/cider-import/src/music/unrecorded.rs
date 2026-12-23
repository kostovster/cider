//! The boot pass that records the files lying unrecorded in an album's folder
//! on the album's missing tracks.

use std::collections::BTreeSet;

use cider_core::{Album, Artist, Track};
use cider_storage::Storage;
use cider_storage::repo::track_history::OperatorDeletes;
use jiff::Timestamp;

use crate::AdoptionLock;
use crate::error::ImportError;
use crate::landing;
use crate::reference;

use super::duplicates::Verdict;
use super::matching::{self, CandidateTrack};
use super::outcome::MusicImportOutcome;
use super::rescan::{self, RescanFile, UnrecordedFiles};
use super::{CopyNames, HeldFiles, NameRule, folder, folder_split};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordSummary {
    /// Files now recorded on a track.
    pub recorded: usize,
    /// Files left unrecorded at a missing track's own name, in monitored albums.
    pub refused: usize,
    /// The artists of the albums a file was recorded on.
    pub artists: BTreeSet<i64>,
}

/// Record, where it lies, each unrecorded file an album rescan would land on a
/// track holding none, in every album that holds a file and misses a wanted
/// track.
///
/// Nothing is moved, replaced or deleted. A file not known to be as long as its
/// track stays unrecorded, and so does one of a track the operator deleted a
/// file of, or one at a path such a file was recorded under.
pub async fn run(storage: &Storage, adoptions: &AdoptionLock, at: Timestamp) -> RecordSummary {
    let mut summary = RecordSummary::default();
    match storage.albums().holding_files_missing_wanted().await {
        Ok(albums) => {
            for album_id in albums {
                let _turn = adoptions.turn().await;
                if let Err(err) = judge_album(storage, album_id, at, &mut summary).await {
                    tracing::warn!(album_id, error = %err, "an album's unrecorded files could not be judged; the next start tries again");
                }
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "the pass over unrecorded album files could not read the library");
        }
    }
    tracing::info!(
        recorded = summary.recorded,
        refused = summary.refused,
        "unrecorded album files judged",
    );
    summary
}

async fn judge_album(
    storage: &Storage,
    album_id: i64,
    at: Timestamp,
    summary: &mut RecordSummary,
) -> Result<(), ImportError> {
    // The album may have gone since the pass listed it.
    let Some(album) = storage.albums().by_id(album_id).await? else {
        return Ok(());
    };
    let artist = reference::album_artist(storage, &album).await?;
    let files = unrecorded_of(storage, &album, &artist).await?;
    if !files.is_empty() {
        let pass = AlbumPass {
            storage,
            album: &album,
            artist: &artist,
            // Read after the folder, so a record deleted just before it was listed is seen.
            deletes: storage.track_history().operator_deletes().await?,
        };
        let judged = pass.record(files, at).await?;
        if 0 < judged.recorded {
            summary.recorded += judged.recorded;
            summary.artists.insert(artist.id);
        }
        if album.monitored {
            summary.refused += pass.log_refused(&judged.left).await?;
        }
    }
    Ok(())
}

async fn unrecorded_of(
    storage: &Storage,
    album: &Album,
    artist: &Artist,
) -> Result<Vec<RescanFile>, ImportError> {
    let root = reference::root_path(storage, artist.root_folder_id).await?;
    let canonical = folder::scheme_folder(storage, album, artist, &root).await?;
    let recorded = folder_split::album_files(storage, album.id).await?;
    let folders = rescan::album_folders(storage, album.id, &canonical, &recorded).await?;
    let owned = recorded
        .iter()
        .filter_map(|file| rescan::parent_folder(&file.path))
        .filter(|folder| folders.contains(folder))
        .collect();
    let held = recorded.iter().map(|file| file.track_id).collect();
    let candidates = CandidateTrack::prepare(storage.tracks().by_album(album.id).await?, &held);
    rescan::unrecorded_files(storage, &folders, &owned, album, artist, &candidates).await
}

struct AlbumPass<'album> {
    storage: &'album Storage,
    album: &'album Album,
    artist: &'album Artist,
    deletes: OperatorDeletes,
}

impl AlbumPass<'_> {
    async fn record(&self, files: Vec<RescanFile>, at: Timestamp) -> Result<Judged, ImportError> {
        // Apart before the settle, so a file that may not be recorded never wins a track from one that may.
        let (recordable, mut left): (Vec<RescanFile>, Vec<RescanFile>) =
            files.into_iter().partition(|file| self.may_record(file));
        let tracks = self.storage.tracks().by_album(self.album.id).await?;
        let mut unit = UnrecordedFiles {
            storage: self.storage,
            album: self.album,
            artist: self.artist,
            held: HeldFiles::read(self.storage, self.album, &tracks).await?,
            files: recordable,
        };
        let outcomes = unit
            .settle(at, |verdict| matches!(verdict, Verdict::Lands))
            .await?;
        let mut recorded = 0;
        for (file, outcome) in unit.files.into_iter().zip(outcomes) {
            if let MusicImportOutcome::Imported { landed, .. } = outcome {
                tracing::info!(album_id = self.album.id, track_id = landed.track_id, path = %landed.path, "recorded an unrecorded file on its missing track");
                recorded += 1;
            } else {
                left.push(file);
            }
        }
        Ok(Judged { recorded, left })
    }

    fn may_record(&self, file: &RescanFile) -> bool {
        !self.deletes.paths.contains(&file.path)
            && file.claim.as_ref().is_some_and(|slot| {
                !self.deletes.tracks.contains(&slot.track.id)
                    && matching::length_matches(file.tags.duration, &slot.track) == Some(true)
            })
    }

    async fn log_refused(&self, left: &[RescanFile]) -> Result<usize, ImportError> {
        let refused = self.holding_names(left).await?;
        for NameHeld { file, track } in &refused {
            tracing::info!(
                album_id = self.album.id,
                track_id = track.id,
                path = %file.path,
                file_ms = file.tags.length_ms(),
                track_ms = track.duration_ms,
                reason = self.refusal(file, track),
                "left a file unrecorded at a missing track's own name",
            );
        }
        Ok(refused.len())
    }

    async fn holding_names<'file>(
        &self,
        files: &'file [RescanFile],
    ) -> Result<Vec<NameHeld<'file>>, ImportError> {
        let names = CopyNames::read(self.storage, self.album, self.artist, NameRule::Album).await?;
        let extensions: BTreeSet<String> = files
            .iter()
            .map(|file| landing::extension_lossy(&file.source))
            .collect();
        let missing = self
            .storage
            .tracks()
            .wanted_without_file(self.album.id)
            .await?;
        let mut holding = Vec::new();
        for track in missing {
            for extension in &extensions {
                let holder = names.holder(&track, extension).await?;
                holding.extend(
                    files
                        .iter()
                        .find(|file| Some(&file.source) == holder.as_ref())
                        .map(|file| NameHeld {
                            file,
                            track: track.clone(),
                        }),
                );
            }
        }
        Ok(holding)
    }

    fn refusal(&self, file: &RescanFile, track: &Track) -> &'static str {
        let claims_it = file
            .claim
            .as_ref()
            .is_some_and(|slot| slot.track.id == track.id);
        if self.deletes.tracks.contains(&track.id) {
            "a file of the track was deleted by hand"
        } else if self.deletes.paths.contains(&file.path) {
            "the file was deleted from the library by hand"
        } else {
            match matching::length_matches(file.tags.duration, track) {
                Some(false) => "its length is not the track's",
                None => "its length or the track's is not known",
                Some(true) if claims_it => "another file claims the track too",
                Some(true) => "its tags do not name the track",
            }
        }
    }
}

struct Judged {
    recorded: usize,
    left: Vec<RescanFile>,
}

struct NameHeld<'file> {
    file: &'file RescanFile,
    track: Track,
}
