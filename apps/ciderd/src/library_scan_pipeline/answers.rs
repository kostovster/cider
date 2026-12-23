use std::borrow::Cow;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use cider_api::{AdoptionOutcome, AlbumAdoption, ScanReviewError, UnrecordedCause, UnrecordedFile};
use cider_core::Track;
use cider_import::music::MusicImportOutcome;

const NO_FILE_RECORDED: &str = "no file in the folder was recorded on the chosen album";

const DUPLICATES_HELD_TRACKS: &str =
    "every file in the folder duplicates a track that already holds a file";

const UNKNOWN_RELEASE_GROUP: &str =
    "the picked release group could not be resolved to an album of this artist";

const UNKNOWN_ARTIST: &str = "the picked artist could not be resolved at the metadata provider";

const TRACKLIST_UNLISTED: &str = "the chosen album lists no tracks";

// A refused review Adopt names at most this many files per cause, so its 422
// sentence stays short for a folder of any size.
const NAMED_FILES_PER_CAUSE: usize = 3;

const ONE_FILE: &str = "1 file";

const UNKNOWN_LENGTH: &str = "of unknown length";

const MS_PER_SECOND: NonZeroU64 = match NonZeroU64::new(1_000) {
    Some(ms) => ms,
    None => unreachable!(),
};

const SECONDS_PER_MINUTE: NonZeroU64 = match NonZeroU64::new(60) {
    Some(seconds) => seconds,
    None => unreachable!(),
};

pub enum MusicAdoption {
    Adopted(AlbumFiles),
    UnknownArtist,
    UnknownReleaseGroup,
    TracklistUnlisted,
}

impl MusicAdoption {
    pub fn whole(&self) -> bool {
        matches!(self, Self::Adopted(files) if files.whole())
    }
}

pub struct AlbumFiles {
    pub album_id: i64,
    pub artist: String,
    pub title: String,
    pub monitored: bool,
    pub left_out: Vec<LeftOutFile>,
    pub landing: Landing,
}

impl AlbumFiles {
    fn whole(&self) -> bool {
        matches!(self.landing, Landing::Recorded { .. }) && self.left_out.is_empty()
    }

    fn review_answer(self, unit: &Path) -> Result<AdoptionOutcome, ScanReviewError> {
        match self.landing {
            Landing::Recorded {
                imported,
                already_recorded,
                removed,
            } => Ok(AdoptionOutcome::Album(AlbumAdoption {
                album_id: self.album_id,
                artist: self.artist,
                title: self.title,
                recorded: imported,
                already_recorded,
                removed,
                unrecorded: self
                    .left_out
                    .iter()
                    .filter_map(|left| left.unrecorded(unit))
                    .collect(),
                monitored: self.monitored,
            })),
            Landing::EveryFileHeld => Err(self.refusal(DUPLICATES_HELD_TRACKS, unit)),
            Landing::NothingRecorded => Err(self.refusal(NO_FILE_RECORDED, unit)),
        }
    }

    fn refusal(&self, lead: &str, unit: &Path) -> ScanReviewError {
        let mut causes: Vec<(UnrecordedCause, Vec<String>)> = Vec::new();
        for left in &self.left_out {
            let Some(named) = left.named(unit) else {
                continue;
            };
            match causes.iter_mut().find(|(cause, _)| *cause == left.cause) {
                Some((_, files)) => files.push(named),
                None => causes.push((left.cause, vec![named])),
            }
        }
        let causes: Vec<String> = causes
            .iter()
            .map(|(cause, files)| refusal_cause(cause.sentence(), files))
            .collect();
        let sentence = if causes.is_empty() {
            lead.to_owned()
        } else {
            format!("{lead}: {}", causes.join("; "))
        };
        ScanReviewError::NoFileMatched {
            message: Cow::Owned(sentence),
            files: self
                .left_out
                .iter()
                .filter_map(|left| left.unrecorded(unit))
                .collect(),
        }
    }
}

pub enum Landing {
    // At least one of the unit's files is on the album, by this adoption or an
    // earlier one, or was deleted as a copy of a file the album keeps.
    Recorded {
        imported: usize,
        already_recorded: usize,
        removed: usize,
    },
    // None is, and every one duplicates a track that already holds a file.
    EveryFileHeld,
    NothingRecorded,
}

pub struct LeftOutFile {
    pub path: PathBuf,
    pub cause: UnrecordedCause,
    pub detail: Option<String>,
}

impl LeftOutFile {
    pub fn sentence(&self) -> String {
        self.cause.told_with(self.detail.as_deref())
    }

    fn file_in(&self, unit: &Path) -> Option<&str> {
        let file = UnrecordedFile::relative_path(unit, &self.path);
        debug_assert!(
            file.is_some(),
            "a left-out file comes from the walk of its unit folder, so lies inside it as UTF-8"
        );
        file
    }

    fn unrecorded(&self, unit: &Path) -> Option<UnrecordedFile> {
        self.file_in(unit)?;
        UnrecordedFile::new(unit, &self.path, self.cause, self.detail.as_deref())
    }

    fn named(&self, unit: &Path) -> Option<String> {
        let file = self.file_in(unit)?;
        Some(self.detail.as_ref().map_or_else(
            || format!("\"{file}\""),
            |detail| format!("\"{file}\" ({detail})"),
        ))
    }
}

pub const fn no_file(message: &'static str) -> ScanReviewError {
    ScanReviewError::NoFileMatched {
        message: Cow::Borrowed(message),
        files: Vec::new(),
    }
}

pub fn music_review_answer(
    outcome: MusicAdoption,
    unit: &Path,
) -> Result<AdoptionOutcome, ScanReviewError> {
    match outcome {
        MusicAdoption::Adopted(files) => files.review_answer(unit),
        MusicAdoption::UnknownArtist => {
            Err(ScanReviewError::UnknownCandidate(UNKNOWN_ARTIST.to_owned()))
        }
        MusicAdoption::UnknownReleaseGroup => Err(ScanReviewError::UnknownCandidate(
            UNKNOWN_RELEASE_GROUP.to_owned(),
        )),
        MusicAdoption::TracklistUnlisted => Err(no_file(TRACKLIST_UNLISTED)),
    }
}

fn refusal_cause(reason: &str, files: &[String]) -> String {
    let count = match files {
        [_] => ONE_FILE.to_owned(),
        _ => format!("{} files", files.len()),
    };
    let named = files
        .iter()
        .take(NAMED_FILES_PER_CAUSE)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let unnamed = files
        .get(NAMED_FILES_PER_CAUSE..)
        .map_or(0, <[String]>::len);
    let more = if unnamed == 0 {
        String::new()
    } else {
        format!(" and {unnamed} more")
    };
    format!("{reason} ({count}): {named}{more}")
}

pub fn describe_held_track(track: &Track, file_ms: Option<i64>, held_by: Option<&str>) -> String {
    let holder = held_by.map_or_else(String::new, |name| format!(" and held by \"{name}\""));
    format!(
        "this file is {}; track {} \"{}\" is {}{holder}",
        length(file_ms),
        track.track_number,
        track.title,
        length(track.duration_ms),
    )
}

fn length(ms: Option<i64>) -> String {
    ms.and_then(|ms| u64::try_from(ms).ok()).map_or_else(
        || UNKNOWN_LENGTH.to_owned(),
        |ms| {
            let seconds = ms / MS_PER_SECOND;
            format!(
                "{}:{:02}",
                seconds / SECONDS_PER_MINUTE,
                seconds % SECONDS_PER_MINUTE
            )
        },
    )
}

#[derive(Debug, PartialEq, Eq)]
pub struct Unrecorded<'outcome> {
    pub file: &'outcome str,
    pub cause: UnrecordedCause,
}

pub fn unrecorded_file(outcome: &MusicImportOutcome) -> Option<Unrecorded<'_>> {
    let unrecorded = match outcome {
        MusicImportOutcome::Imported { .. }
        | MusicImportOutcome::SkippedIdentical { .. }
        | MusicImportOutcome::RemovedAsCopy { .. }
        | MusicImportOutcome::Replaced { .. } => None,
        MusicImportOutcome::Conflict { source, .. } => Some((source, UnrecordedCause::Conflict)),
        MusicImportOutcome::NoTrackMatch { source }
        | MusicImportOutcome::LengthRefused { source, .. } => {
            Some((source, UnrecordedCause::NoTrack))
        }
        MusicImportOutcome::ContestedSlot {
            source, held: true, ..
        } => Some((source, UnrecordedCause::HeldTrack)),
        MusicImportOutcome::ContestedSlot {
            source,
            held: false,
            ..
        } => Some((source, UnrecordedCause::CompetingClaim)),
        MusicImportOutcome::RecordedOnAnotherAlbum { source, .. } => {
            Some((source, UnrecordedCause::OnAnotherAlbum))
        }
        MusicImportOutcome::TaggedForAnotherAlbum { source, .. } => {
            Some((source, UnrecordedCause::TaggedForAnotherAlbum))
        }
        MusicImportOutcome::SkippedNonUtf8Path { path } => {
            Some((path, UnrecordedCause::NonUtf8Path))
        }
    };
    unrecorded.map(|(file, cause)| Unrecorded { file, cause })
}

#[cfg(test)]
mod test;
