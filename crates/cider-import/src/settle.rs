//! The same-content judge: which copies of one slot hold the same content, and
//! which copy the slot keeps.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, BufReader, Read as _};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_core::{AudioAttributes, MbId, MediaType, QualityProfile, QualityTier, Resolution};

use crate::fs::{self, FileOpError};
use crate::{landing, naming};

use self::watched::WatchedFile;

pub(crate) mod child;
// Public as a namespace: its items read by their path, `fingerprint::of`,
// `fingerprint::Program`, `fingerprint::answer`.
pub mod fingerprint;
mod matroska;
mod mp4;
pub(crate) mod video;
mod watched;

pub use crate::held::{VideoRow, episode_better_copy, held_tiers, movie_better_copy};

const TIMED_CONTAINERS: [&str; 5] = ["mkv", "webm", "mp4", "m4v", "3gp"];

pub(crate) const AUDIO_LENGTH_BAR: Duration = Duration::from_secs(3);
const VIDEO_LENGTH_BAR_DIVISOR: NonZeroU32 = match NonZeroU32::new(100) {
    Some(divisor) => divisor,
    None => unreachable!(),
};

/// How the matcher put a file on its item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    /// The file's recording id is the item's own.
    RecordingId,
    /// The file's number and its title as written name the item, no decoration set aside.
    NumberAndTitle,
    /// A movie's file, or an episode file naming its season and the same
    /// episodes as the file it is judged against.
    Video,
    /// Any other way: a decoration set aside, an approximate title, a renumbering.
    Loose,
}

impl Claim {
    pub(crate) const fn is_strict(self) -> bool {
        matches!(self, Self::RecordingId | Self::NumberAndTitle | Self::Video)
    }
}

/// One file on a slot, as the judge reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotCopy {
    pub path: PathBuf,
    /// The tier the copy is judged at.
    pub tier: QualityTier,
    /// Its measured length, `None` when unread.
    pub length: Option<Duration>,
    /// Its audio stream's attributes, for an audio file.
    pub audio: Option<AudioAttributes>,
    pub claim: Claim,
    /// The recording id its tags carry.
    pub recording: Option<MbId>,
    pub in_title_folder: bool,
    /// Its size in bytes.
    pub size: u64,
    /// Whether its length lies within 2 s of its slot's stored length.
    pub at_slot_length: bool,
    /// Whether it is more than twice its slot's stored length and at least
    /// 60 s longer: an image of a whole album or side.
    pub image_of_slot: bool,
    /// How its audio stands to each file its caller measured it against.
    pub heard: BTreeMap<PathBuf, Heard>,
}

impl SlotCopy {
    pub(crate) fn needs_hearing(&self, other: &Self, profile: &QualityProfile) -> bool {
        self.may_be_heard(other, profile)
            && !self.shares_content_with(other, profile)
            && !other.shares_content_with(self, profile)
    }

    pub(crate) fn may_be_heard(&self, other: &Self, profile: &QualityProfile) -> bool {
        matches!(profile.media_type, MediaType::Music)
            && profile.ranks(self.tier)
            && profile.ranks(other.tier)
            && self.length.is_some()
            && other.length.is_some()
            && self.recording_agrees(other)
            && self.heard_against(other).is_none()
    }

    fn standing(&self, held: bool, contained: bool, profile: &QualityProfile) -> Standing<'_> {
        Standing {
            rank: landing::preference_rank(self.tier, profile),
            contained,
            resolution: Reverse(self.audio.map_or(0, |audio| {
                u64::from(audio.bit_depth.unwrap_or_default())
                    .strict_mul(u64::from(audio.sample_rate_hz.unwrap_or_default()))
            })),
            held: Reverse(held),
            in_title_folder: Reverse(self.in_title_folder),
            size: Reverse(self.size),
            path: &self.path,
        }
    }

    fn judgement(&self, winner: &Self, held: Option<&Self>, profile: &QualityProfile) -> Judgement {
        if std::ptr::eq(self, winner) {
            if held.is_some_and(|held| winner.shares_content_with(held, profile)) {
                Judgement::Replaces
            } else {
                Judgement::Distinct
            }
        } else if winner.shares_content_with(self, profile) {
            Judgement::Redundant
        } else {
            Judgement::Distinct
        }
    }

    // `self` is the slot's winner: the video bar is a share of its length.
    fn shares_content_with(&self, other: &Self, profile: &QualityProfile) -> bool {
        profile.ranks(self.tier)
            && profile.ranks(other.tier)
            && match self.heard_against(other) {
                Some(Heard::Payload) => true,
                Some(Heard::Holds) => self.contains(other),
                Some(Heard::Alike) => {
                    self.recording_agrees(other) && self.length_agrees(other, profile.media_type)
                }
                Some(Heard::HeldIn) | None => {
                    self.may_share_content(profile)
                        && other.may_share_content(profile)
                        && self.recording_agrees(other)
                        && self.length_agrees(other, profile.media_type)
                }
            }
    }

    // Its audio holds `other`'s whole audio, and it is the copy its slot
    // names: by the slot's recording id, or by the slot's length, and no image
    // of the slot, which gives its track up only by the image rule.
    fn contains(&self, other: &Self) -> bool {
        self.heard_against(other) == Some(Heard::Holds)
            && !self.image_of_slot
            && self.recording_agrees(other)
            && (self.claim == Claim::RecordingId || self.at_slot_length)
    }

    fn heard_against(&self, other: &Self) -> Option<Heard> {
        self.heard
            .get(&other.path)
            .copied()
            .or_else(|| other.heard.get(&self.path).copied().map(Heard::reversed))
    }

    fn may_share_content(&self, profile: &QualityProfile) -> bool {
        self.claim.is_strict() && !self.is_part_of_a_set(profile.media_type)
    }

    fn is_part_of_a_set(&self, media: MediaType) -> bool {
        let in_part_folder = || {
            self.path
                .parent()
                .and_then(Path::file_name)
                .and_then(OsStr::to_str)
                .is_some_and(|folder| cider_parser::is_part_folder(folder, media))
        };
        matches!(media, MediaType::Movies | MediaType::Tv)
            && (has_stack_marker(&landing::file_stem_lossy(&self.path)) || in_part_folder())
    }

    fn recording_agrees(&self, other: &Self) -> bool {
        match (&self.recording, &other.recording) {
            (Some(kept), Some(copy)) => kept == copy,
            (Some(_), None) | (None, Some(_) | None) => true,
        }
    }

    fn length_agrees(&self, other: &Self, media: MediaType) -> bool {
        self.length.zip(other.length).is_some_and(|(kept, copy)| {
            let bar = match media {
                MediaType::Music => AUDIO_LENGTH_BAR,
                MediaType::Movies | MediaType::Tv => kept / VIDEO_LENGTH_BAR_DIVISOR.get(),
            };
            kept.abs_diff(copy) <= bar
        })
    }
}

/// How a copy's audio stands to another file's, as its caller measured it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    /// The two carry one audio payload, byte for byte under any tags.
    Payload,
    /// Their fingerprints agree over the shorter one's length, and their
    /// lengths lie within 3 s.
    Alike,
    /// The copy's audio holds the other file's whole audio and runs more
    /// than 3 s longer.
    Holds,
    /// The other file's audio holds the copy's whole audio and runs more
    /// than 3 s longer.
    HeldIn,
}

impl Heard {
    const fn reversed(self) -> Self {
        match self {
            Self::Holds => Self::HeldIn,
            Self::HeldIn => Self::Holds,
            Self::Payload | Self::Alike => self,
        }
    }
}

/// What to do with a candidate copy of a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Judgement {
    /// The slot's winner holds the same content and ranks equal or better: delete it.
    Redundant,
    /// It is the slot's winner and holds the held file's content: it replaces the held file.
    Replaces,
    /// Keep it: it holds other content, or it is the winner of a slot it does not share.
    Distinct,
}

/// Which copy of a slot is its winner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Winner {
    Held,
    /// The candidate at this index.
    Candidate(usize),
}

/// A candidate copy with its judgement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judged {
    pub copy: SlotCopy,
    pub judgement: Judgement,
}

// The resolution comes from the name the tier came from, so a gate keyed on it judges the claim the file is named and recorded with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NamedTier {
    pub(crate) tier: QualityTier,
    pub(crate) resolution: Option<Resolution>,
}

impl NamedTier {
    pub(crate) const UNKNOWN: Self = Self {
        tier: QualityTier::Unknown,
        resolution: None,
    };
}

// Where a copy stands among its slot's copies: the least wins.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Standing<'copy> {
    rank: usize,
    // Another copy of the slot holds its whole audio and wins at its rank.
    contained: bool,
    resolution: Reverse<u64>,
    held: Reverse<bool>,
    in_title_folder: Reverse<bool>,
    size: Reverse<u64>,
    path: &'copy Path,
}

/// Judges every candidate of one slot against the slot's winner, in their order.
///
/// The winner is the best of `held`, one recorded file of the slot, and the
/// candidates; an item holding several files is judged once per held file.
#[must_use]
pub fn judge(
    held: Option<&SlotCopy>,
    candidates: Vec<SlotCopy>,
    profile: &QualityProfile,
) -> Vec<Judged> {
    let judgements = judgements(held, &candidates, profile);
    candidates
        .into_iter()
        .zip(judgements)
        .map(|(copy, judgement)| Judged { copy, judgement })
        .collect()
}

/// The copy a slot's candidates are judged against; `None` with no copy at
/// all.
#[must_use]
pub fn winner_of(
    held: Option<&SlotCopy>,
    candidates: &[SlotCopy],
    profile: &QualityProfile,
) -> Option<Winner> {
    winner(held, candidates, profile).map(|winner| {
        candidates
            .iter()
            .position(|candidate| std::ptr::eq(candidate, winner))
            .map_or(Winner::Held, Winner::Candidate)
    })
}

/// The tier a file is judged at.
///
/// It is `recorded` unless that is absent or [`QualityTier::Unknown`], else the
/// tier its file name carries (the naming scheme's tag, else a release name's),
/// else the tier its folder's name parses to, else [`QualityTier::Unknown`].
#[must_use]
pub fn effective_tier(recorded: Option<QualityTier>, path: &Path) -> QualityTier {
    recorded
        .filter(|tier| tier.is_classified())
        .unwrap_or_else(|| named_tier(path).tier)
}

/// The length a Matroska, WebM or MP4-family video file states, to the
/// millisecond; `None` for any other container or a file whose length cannot
/// be read.
///
/// # Errors
/// [`FileOpError::Task`] when the blocking task did not complete.
pub async fn media_length(path: &Path) -> Result<Option<Duration>, FileOpError> {
    let target = path.to_path_buf();
    fs::blocking(path, move || {
        Ok(stated_length_blocking(&target)
            .inspect_err(|err| {
                tracing::debug!(path = %target.display(), error = %err, "no media length: the file did not read");
            })
            .ok()
            .flatten())
    })
    .await
}

// As `media_length`, but a file whose bytes do not read is an error.
pub(crate) async fn stated_length(path: &Path) -> Result<Option<Duration>, FileOpError> {
    let target = path.to_path_buf();
    fs::blocking(path, move || {
        stated_length_blocking(&target).map_err(|err| FileOpError::from_io(&target, err))
    })
    .await
}

pub(crate) fn named_tier(path: &Path) -> NamedTier {
    let stem = landing::file_stem_lossy(path);
    name_reading(&stem, naming::scheme_tier(&stem))
        .or_else(|| {
            path.parent()
                .and_then(Path::file_name)
                .and_then(|folder| name_reading(&folder.to_string_lossy(), None))
        })
        .unwrap_or(NamedTier::UNKNOWN)
}

// A release title read as a file's name is, for a file naming no tier.
pub(crate) fn titled_tier(title: &str) -> NamedTier {
    name_reading(title, None).unwrap_or(NamedTier::UNKNOWN)
}

fn judgement_against(candidate: &SlotCopy, held: &SlotCopy, profile: &QualityProfile) -> Judgement {
    winner(Some(held), std::slice::from_ref(candidate), profile)
        .map_or(Judgement::Distinct, |winner| {
            candidate.judgement(winner, Some(held), profile)
        })
}

fn judgements(
    held: Option<&SlotCopy>,
    candidates: &[SlotCopy],
    profile: &QualityProfile,
) -> Vec<Judgement> {
    winner(held, candidates, profile).map_or_else(Vec::new, |winner| {
        candidates
            .iter()
            .map(|copy| copy.judgement(winner, held, profile))
            .collect()
    })
}

fn winner<'slot>(
    held: Option<&'slot SlotCopy>,
    candidates: &'slot [SlotCopy],
    profile: &QualityProfile,
) -> Option<&'slot SlotCopy> {
    let copies: Vec<(&SlotCopy, bool)> = held
        .map(|copy| (copy, true))
        .into_iter()
        .chain(candidates.iter().map(|copy| (copy, false)))
        .collect();
    copies
        .iter()
        .min_by_key(|(copy, is_held)| {
            let contained = copies.iter().any(|(other, _)| other.contains(copy));
            copy.standing(*is_held, contained, profile)
        })
        .map(|(copy, _is_held)| *copy)
}

fn has_stack_marker(stem: &str) -> bool {
    stem.char_indices()
        .filter(|&(at, ch)| {
            ch.is_alphanumeric()
                && stem[..at]
                    .chars()
                    .next_back()
                    .is_none_or(|before| !before.is_alphanumeric())
        })
        .any(|(at, _ch)| {
            let rest = &stem[at..];
            cider_core::disc_folder_number(rest).is_some()
                || cider_core::part_number(rest).is_some()
        })
}

fn name_reading(name: &str, scheme_tier: Option<QualityTier>) -> Option<NamedTier> {
    let parsed = cider_parser::parse(name);
    scheme_tier
        .or_else(|| Some(parsed.quality_tier()).filter(|tier| tier.is_classified()))
        .map(|tier| NamedTier {
            tier,
            // The tier's own resolution wins, so another token in the name cannot lower it; a tier grading none (Sdtv) takes the name's. Relies on the parser property that a name stating 720p or more always reads a tier.
            resolution: tier.resolution().or(parsed.resolution),
        })
}

fn stated_length_blocking(path: &Path) -> io::Result<Option<Duration>> {
    let (file, watch) = WatchedFile::open_blocking(path)?;
    let len = file.file().metadata()?.len();
    let length = header_length_blocking(BufReader::new(file), len, path);
    watch.failure().map_or(Ok(length), Err)
}

// The containers whose header cider reads a length from, by the file's name: the
// one list, which the reader below goes by too.
pub(crate) fn states_a_length(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| {
            TIMED_CONTAINERS
                .iter()
                .any(|timed| timed.eq_ignore_ascii_case(extension))
        })
}

fn header_length_blocking(
    mut reader: BufReader<WatchedFile>,
    len: u64,
    path: &Path,
) -> Option<Duration> {
    if !states_a_length(path) {
        return None;
    }
    let mut magic = [0; matroska::EBML_MAGIC.len()];
    let stated = match reader.read_exact(&mut magic) {
        Ok(()) if magic == matroska::EBML_MAGIC => {
            matroska::stated_length_blocking(&mut reader, len)
        }
        Ok(()) => mp4::stated_length_blocking(&mut reader, len),
        Err(err) => {
            tracing::debug!(path = %path.display(), error = %err, "no media length: the file's first bytes did not read");
            return None;
        }
    };
    stated
        .inspect_err(|err| {
            tracing::debug!(path = %path.display(), error = ?err, "no media length: the header states none");
        })
        .ok()
}

#[cfg(test)]
mod test;
