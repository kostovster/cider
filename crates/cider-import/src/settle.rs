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

pub use video::{VideoRow, episode_better_copy, held_tiers, movie_better_copy};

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
mod test {
    #![allow(clippy::expect_used)]
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use cider_core::{
        AudioAttributes, MbId, MediaType, ProfileLanguage, QualityProfile, QualityTier, Resolution,
    };
    use cider_test_support::media_files::{FILM_MKV, FILM_MP4};
    use lofty::file::{AudioFile as _, FileType, TaggedFileExt as _};

    use crate::naming;

    use super::{
        Claim, Heard, Judged, Judgement, NamedTier, SlotCopy, Winner, effective_tier, judge,
        media_length, named_tier, states_a_length, winner_of,
    };

    const VOCAL: &str = "0f6a5e3c-1d2b-4c5d-8e9f-0a1b2c3d4e5f";
    const INSTRUMENTAL: &str = "1a2b3c4d-5e6f-4a1b-9c2d-3e4f5a6b7c8d";
    const AVI_HEADER: [u8; 16] = *b"RIFF\x08\0\0\0AVI LIST";
    const EBML_HEADER: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];

    #[test]
    fn audio_lengths_agree_within_three_seconds() {
        for (gap_ms, expected) in [
            (0, Judgement::Redundant),
            (2_900, Judgement::Redundant),
            (3_000, Judgement::Redundant),
            (3_100, Judgement::Distinct),
        ] {
            let held = track("01 - Song.flac", QualityTier::Flac, 200_000);
            let copy = track("copy/01 - Song.flac", QualityTier::Flac, 200_000 + gap_ms);
            assert_eq!(
                vec![expected],
                verdicts(Some(&held), vec![copy], &music()),
                "{gap_ms} ms"
            );
        }
    }

    #[test]
    fn video_lengths_agree_within_one_percent_of_the_winners_length() {
        for (gap_ms, expected) in [
            (9_900, Judgement::Redundant),
            (10_000, Judgement::Redundant),
            (10_100, Judgement::Distinct),
        ] {
            let held = movie(
                "Heat (1995) WEBDL-1080p.mkv",
                QualityTier::WebDl1080p,
                1_000_000,
            );
            let copy = movie(
                "Heat.1995.1080p.WEB-DL.mkv",
                QualityTier::WebDl1080p,
                1_000_000 - gap_ms,
            );
            assert_eq!(
                vec![expected],
                verdicts(Some(&held), vec![copy], &video()),
                "{gap_ms} ms"
            );
        }
    }

    #[test]
    fn an_unknown_length_is_never_the_same_content() {
        let known = track("01 - Song.flac", QualityTier::Flac, 200_000);
        let unknown = SlotCopy {
            length: None,
            ..track("copy/01 - Song.flac", QualityTier::Flac, 0)
        };
        assert_eq!(
            vec![Judgement::Distinct],
            verdicts(Some(&known), vec![unknown.clone()], &music())
        );
        assert_eq!(
            vec![Judgement::Distinct],
            verdicts(Some(&unknown), vec![known], &music())
        );
    }

    #[test]
    fn identical_audio_is_one_content_whatever_the_claims_and_recordings() {
        let held = SlotCopy {
            recording: Some(mbid(VOCAL)),
            ..track("02 - Live at 2:37.flac", QualityTier::Flac, 375_107)
        };
        let unmeasured = SlotCopy {
            path: PathBuf::from("/music/Peshay/Miles From Home/02 - Live at 2-37.flac"),
            recording: Some(mbid(INSTRUMENTAL)),
            claim: Claim::Loose,
            ..held.clone()
        };
        let measured = SlotCopy {
            heard: BTreeMap::from([(held.path.clone(), Heard::Payload)]),
            ..unmeasured.clone()
        };
        let unranked = SlotCopy {
            tier: QualityTier::Unknown,
            ..measured.clone()
        };
        assert_eq!(
            vec![
                Judgement::Distinct,
                Judgement::Redundant,
                Judgement::Distinct
            ],
            verdicts(Some(&held), vec![unmeasured, measured, unranked], &music()),
            "a loose copy of another recording id holds the held file's content once its audio \
             is measured the same, never with a tier the profile does not rank",
        );
    }

    #[test]
    fn copies_heard_alike_are_one_content_within_the_length_bar_whatever_their_claims() {
        let held = SlotCopy {
            claim: Claim::Loose,
            ..track("01 - Smash & Grab.mp3", QualityTier::Mp3_320, 254_000)
        };
        let alike = |length_ms| SlotCopy {
            claim: Claim::Loose,
            heard: BTreeMap::from([(held.path.clone(), Heard::Alike)]),
            ..track(
                "copy/01 - Smash & Grab.mp3",
                QualityTier::Mp3_320,
                length_ms,
            )
        };
        assert_eq!(
            vec![Judgement::Redundant, Judgement::Distinct],
            verdicts(Some(&held), vec![alike(252_000), alike(250_000)], &music()),
            "loose copies heard alike are one content within 3 s, never past it",
        );
    }

    #[test]
    fn a_copy_holding_the_held_files_audio_replaces_it_only_when_it_names_the_slot() {
        let held = track("03 Moving With You.mp3", QualityTier::Mp3_320, 270_000);
        let holding = SlotCopy {
            heard: BTreeMap::from([(held.path.clone(), Heard::Holds)]),
            ..track("copy/03 Moving With You.mp3", QualityTier::Mp3_320, 314_000)
        };
        let at_its_length = SlotCopy {
            at_slot_length: true,
            ..holding.clone()
        };
        let by_its_recording = SlotCopy {
            claim: Claim::RecordingId,
            ..holding.clone()
        };
        let worse = SlotCopy {
            tier: QualityTier::Mp3_V0,
            ..at_its_length.clone()
        };
        assert_eq!(
            [
                vec![Judgement::Replaces],
                vec![Judgement::Replaces],
                vec![Judgement::Distinct],
                vec![Judgement::Distinct],
            ],
            [
                verdicts(Some(&held), vec![at_its_length], &music()),
                verdicts(Some(&held), vec![by_its_recording], &music()),
                verdicts(Some(&held), vec![holding], &music()),
                verdicts(Some(&held), vec![worse], &music()),
            ],
            "a copy holding the held file replaces it at the slot's length or recording, ranking \
             equal or better; otherwise both stay",
        );
    }

    #[test]
    fn a_copy_inside_the_held_file_goes_only_when_the_held_file_names_the_slot() {
        let held = track("04 - Work.mp3", QualityTier::Mp3_320, 263_000);
        let inside = SlotCopy {
            heard: BTreeMap::from([(held.path.clone(), Heard::HeldIn)]),
            ..track("copy/01-04 - Work.mp3", QualityTier::Mp3_320, 252_000)
        };
        let held_at_its_length = SlotCopy {
            at_slot_length: true,
            ..held.clone()
        };
        assert_eq!(
            (vec![Judgement::Redundant], vec![Judgement::Distinct]),
            (
                verdicts(Some(&held_at_its_length), vec![inside.clone()], &music()),
                verdicts(Some(&held), vec![inside], &music()),
            ),
            "the copy inside goes only while the held file is at its track's length",
        );
    }

    #[test]
    fn an_image_holding_a_claims_audio_never_wins_by_it() {
        let image = SlotCopy {
            claim: Claim::RecordingId,
            recording: Some(mbid(VOCAL)),
            image_of_slot: true,
            ..track("Side A.flac", QualityTier::Flac, 600_000)
        };
        let claim = SlotCopy {
            claim: Claim::Loose,
            at_slot_length: true,
            heard: BTreeMap::from([(image.path.clone(), Heard::HeldIn)]),
            ..track("04 - Song.flac", QualityTier::Flac, 240_000)
        };
        assert_eq!(
            (vec![Judgement::Distinct], vec![Judgement::Distinct]),
            (
                verdicts(Some(&image), vec![claim.clone()], &music()),
                verdicts(None, vec![image.clone(), claim], &music())
                    .into_iter()
                    .skip(1)
                    .collect(),
            ),
            "a 10-minute image of the track's recording holding a loose claim's 4-minute \
             audio deletes nothing",
        );
    }

    #[test]
    fn a_fingerprint_never_joins_two_recording_ids() {
        let held = SlotCopy {
            recording: Some(mbid(VOCAL)),
            at_slot_length: true,
            ..track("05 - Warm & Easy.mp3", QualityTier::Mp3_320, 183_000)
        };
        let heard = |heard, length_ms| SlotCopy {
            recording: Some(mbid(INSTRUMENTAL)),
            at_slot_length: true,
            heard: BTreeMap::from([(held.path.clone(), heard)]),
            ..track("copy/05 - Warm & Easy.mp3", QualityTier::Flac, length_ms)
        };
        assert_eq!(
            vec![Judgement::Distinct, Judgement::Distinct],
            verdicts(
                Some(&held),
                vec![heard(Heard::Alike, 183_000), heard(Heard::Holds, 190_000)],
                &music()
            ),
            "copies of two recording ids stay apart however they sound",
        );
    }

    #[test]
    fn a_pair_needs_hearing_only_while_nothing_else_decides_it() {
        let held = SlotCopy {
            recording: Some(mbid(VOCAL)),
            ..track("01 - Song.flac", QualityTier::Flac, 200_000)
        };
        let other = |length_ms| track("copy/01 - Song.flac", QualityTier::Flac, length_ms);
        let cases = [
            ("a strict copy within 3 s", other(201_000), false),
            ("a copy 10 s longer", other(210_000), true),
            (
                "a loose copy within 3 s",
                SlotCopy {
                    claim: Claim::Loose,
                    ..other(201_000)
                },
                true,
            ),
            (
                "a copy of another recording id",
                SlotCopy {
                    recording: Some(mbid(INSTRUMENTAL)),
                    ..other(210_000)
                },
                false,
            ),
            (
                "a copy of unknown length",
                SlotCopy {
                    length: None,
                    ..other(0)
                },
                false,
            ),
            (
                "a copy of a tier the profile does not rank",
                SlotCopy {
                    tier: QualityTier::Unknown,
                    ..other(210_000)
                },
                false,
            ),
            (
                "a copy of the same audio payload",
                SlotCopy {
                    heard: BTreeMap::from([(held.path.clone(), Heard::Payload)]),
                    ..other(210_000)
                },
                false,
            ),
        ];
        for (case, copy, needs) in cases {
            assert_eq!(needs, copy.needs_hearing(&held, &music()), "{case}");
        }
    }

    #[test]
    fn a_copy_ranking_equal_or_worse_is_redundant_and_a_better_one_replaces() {
        for (held_tier, copy_tier, expected) in [
            (QualityTier::Flac, QualityTier::Flac, Judgement::Redundant),
            (QualityTier::Mp3_320, QualityTier::Flac, Judgement::Replaces),
            (
                QualityTier::Flac,
                QualityTier::Mp3_320,
                Judgement::Redundant,
            ),
        ] {
            let held = track("01 - Song.flac", held_tier, 200_000);
            let copy = track("copy/01 - Song.flac", copy_tier, 200_000);
            assert_eq!(
                vec![expected],
                verdicts(Some(&held), vec![copy], &music()),
                "{held_tier:?} held, {copy_tier:?} copy"
            );
        }
    }

    #[test]
    fn an_unknown_or_out_of_profile_tier_is_never_the_same_content() {
        for (held_tier, copy_tier) in [
            (QualityTier::WebDl1080p, QualityTier::Unknown),
            (QualityTier::Unknown, QualityTier::WebDl1080p),
            (QualityTier::WebDl1080p, QualityTier::WebDl2160p),
            (QualityTier::BluRay2160p, QualityTier::WebDl1080p),
        ] {
            let held = movie("Heat (1995).mkv", held_tier, 6_000_000);
            let copy = movie("copy/Heat (1995).mkv", copy_tier, 6_000_000);
            assert_eq!(
                vec![Judgement::Distinct],
                verdicts(Some(&held), vec![copy], &video()),
                "{held_tier:?} held, {copy_tier:?} copy"
            );
        }
    }

    #[test]
    fn recording_ids_must_agree_when_both_copies_carry_one() {
        for (held_id, copy_id, expected) in [
            (Some(VOCAL), Some(VOCAL), Judgement::Redundant),
            (Some(VOCAL), Some(INSTRUMENTAL), Judgement::Distinct),
            (Some(VOCAL), None, Judgement::Redundant),
            (None, Some(VOCAL), Judgement::Redundant),
        ] {
            let held = SlotCopy {
                recording: held_id.map(mbid),
                ..track("01 - Song.flac", QualityTier::Flac, 200_000)
            };
            let copy = SlotCopy {
                recording: copy_id.map(mbid),
                ..track("copy/01 - Song.flac", QualityTier::Flac, 200_000)
            };
            assert_eq!(
                vec![expected],
                verdicts(Some(&held), vec![copy], &music()),
                "{held_id:?} held, {copy_id:?} copy"
            );
        }
    }

    #[test]
    fn only_a_strict_claim_on_both_copies_makes_the_same_content() {
        for (held_claim, copy_claim, expected) in [
            (
                Claim::NumberAndTitle,
                Claim::NumberAndTitle,
                Judgement::Redundant,
            ),
            (
                Claim::RecordingId,
                Claim::NumberAndTitle,
                Judgement::Redundant,
            ),
            (
                Claim::NumberAndTitle,
                Claim::RecordingId,
                Judgement::Redundant,
            ),
            (Claim::NumberAndTitle, Claim::Loose, Judgement::Distinct),
            (Claim::Loose, Claim::RecordingId, Judgement::Distinct),
        ] {
            let held = SlotCopy {
                claim: held_claim,
                ..track("01 - Song.flac", QualityTier::Flac, 200_000)
            };
            let copy = SlotCopy {
                claim: copy_claim,
                ..track("copy/01 - Song.flac", QualityTier::Flac, 200_000)
            };
            assert_eq!(
                vec![expected],
                verdicts(Some(&held), vec![copy], &music()),
                "{held_claim:?} held, {copy_claim:?} copy"
            );
        }
    }

    #[test]
    fn an_instrumental_claiming_a_held_vocal_slot_is_kept() {
        let vocal = track("04 - Living The Dream.flac", QualityTier::Flac, 227_290);
        let instrumental = SlotCopy {
            claim: Claim::Loose,
            ..track(
                "06 - Living The Dream (Instrumental).flac",
                QualityTier::Flac,
                227_160,
            )
        };
        assert_eq!(
            vec![Judgement::Distinct],
            verdicts(Some(&vocal), vec![instrumental], &music())
        );
        let remix = track(
            "02 - Rastar (Ursula 1000 Remix).flac",
            QualityTier::Flac,
            296_306,
        );
        let remix_instrumental = SlotCopy {
            claim: Claim::Loose,
            ..track(
                "03 - Rastar (Ursula 1000 Remix Instrumental).flac",
                QualityTier::Flac,
                296_306,
            )
        };
        assert_eq!(
            vec![Judgement::Distinct],
            verdicts(Some(&remix), vec![remix_instrumental], &music())
        );
    }

    #[test]
    fn a_video_name_with_a_stack_marker_is_never_the_same_content() {
        for stem in [
            "Heat (1995) CD2",
            "Heat (1995) cd 2",
            "Heat (1995) Disc 1",
            "Heat.1995.part1",
            "Heat (1995) Part 2",
            "Heat.1995.pt.2",
            "Heat (1995) - pt2",
        ] {
            let held = movie("Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
            let part = movie(&format!("{stem}.mkv"), QualityTier::WebDl1080p, 3_000_000);
            assert_eq!(
                vec![Judgement::Distinct],
                verdicts(Some(&held), vec![part.clone()], &video()),
                "{stem} copy"
            );
            let plain = movie("copy/Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
            assert_eq!(
                vec![Judgement::Distinct],
                verdicts(Some(&part), vec![plain], &video()),
                "{stem} held"
            );
        }
    }

    #[test]
    fn a_video_in_a_disc_folder_is_never_the_same_content() {
        let held = movie("CD1/Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
        let part = movie("CD2/Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
        assert_eq!(
            vec![Judgement::Distinct],
            verdicts(Some(&held), vec![part], &video())
        );
        let plain = movie("Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
        let in_disc = movie("Disc 2/Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
        assert_eq!(
            vec![Judgement::Distinct],
            verdicts(Some(&plain), vec![in_disc], &video())
        );
    }

    #[test]
    fn a_word_holding_a_stack_word_is_no_stack_marker() {
        for stem in ["Departed (2006)", "Discovery (2001)", "Heat (1995) Part"] {
            let held = movie("Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
            let copy = movie(&format!("{stem}.mkv"), QualityTier::WebDl1080p, 3_000_000);
            assert_eq!(
                vec![Judgement::Redundant],
                verdicts(Some(&held), vec![copy], &video()),
                "{stem}"
            );
        }
    }

    #[test]
    fn a_part_word_in_a_music_title_is_no_stack_marker() {
        for name in [
            "05 - Another Brick in the Wall, Pt. 2.flac",
            "01 - Symphony No. 5, Part 1.flac",
            "03 - Live at the Disc 2 Stage.flac",
        ] {
            let held = track(name, QualityTier::Flac, 240_000);
            let copy = track(&format!("copy/{name}"), QualityTier::Flac, 240_000);
            assert_eq!(
                vec![Judgement::Redundant],
                verdicts(Some(&held), vec![copy], &music()),
                "{name}"
            );
        }
    }

    #[test]
    fn a_hi_res_copy_beats_a_cd_copy_at_the_same_tier() {
        let cd = SlotCopy {
            audio: Some(attributes(16, 44_100)),
            ..track("01 - Song.flac", QualityTier::Flac, 200_000)
        };
        let hi_res = SlotCopy {
            audio: Some(attributes(24, 192_000)),
            ..track("copy/01 - Song.m4a", QualityTier::Flac, 200_500)
        };
        assert_eq!(
            vec![Judgement::Replaces],
            verdicts(Some(&cd), vec![hi_res.clone()], &music())
        );
        assert_eq!(
            vec![Judgement::Redundant],
            verdicts(Some(&hi_res), vec![cd], &music())
        );
    }

    #[test]
    fn every_copy_is_judged_against_the_winner_not_the_held_file() {
        let held = track("01 - Song.mp3", QualityTier::Mp3_320, 203_000);
        let better = track("flac/01 - Song.flac", QualityTier::Flac, 200_000);
        let six_seconds_off = track("other/01 - Song.mp3", QualityTier::Mp3_320, 206_000);
        assert_eq!(
            vec![Judgement::Replaces, Judgement::Distinct],
            verdicts(Some(&held), vec![better, six_seconds_off], &music())
        );
    }

    #[test]
    fn twins_with_no_held_file_keep_the_best_and_the_rest_are_redundant() {
        let small = SlotCopy {
            size: 100,
            ..track("01 - Song.flac", QualityTier::Flac, 200_000)
        };
        let large = SlotCopy {
            size: 200,
            ..track("01 - Song (1).flac", QualityTier::Flac, 200_000)
        };
        assert_eq!(
            vec![Judgement::Redundant, Judgement::Distinct],
            verdicts(None, vec![small, large], &music())
        );
    }

    #[test]
    fn the_winner_is_the_held_file_or_the_candidate_the_others_are_judged_against() {
        let held = track("01 - Song.mp3", QualityTier::Mp3_320, 203_000);
        let better = track("flac/01 - Song.flac", QualityTier::Flac, 200_000);
        let worse = track("copy/01 - Song.mp3", QualityTier::Mp3_320, 203_000);
        assert_eq!(
            (
                Some(Winner::Candidate(1)),
                Some(Winner::Held),
                Some(Winner::Candidate(0)),
                None,
            ),
            (
                winner_of(Some(&held), &[worse.clone(), better.clone()], &music()),
                winner_of(Some(&held), std::slice::from_ref(&worse), &music()),
                winner_of(None, &[better], &music()),
                winner_of(None, &[], &music()),
            ),
        );
    }

    #[test]
    fn ties_go_to_the_held_file_then_the_title_folder_then_size_then_path() {
        let base = track("a/01 - Song.flac", QualityTier::Flac, 200_000);
        let held = SlotCopy {
            in_title_folder: false,
            size: 1,
            ..base.clone()
        };
        let in_folder = SlotCopy {
            path: PathBuf::from("/music/b/01 - Song.flac"),
            ..base.clone()
        };
        assert_eq!(
            vec![Judgement::Redundant],
            verdicts(Some(&held), vec![in_folder.clone()], &music())
        );
        let outside = SlotCopy {
            in_title_folder: false,
            size: 2_000,
            ..base.clone()
        };
        assert_eq!(
            vec![Judgement::Distinct, Judgement::Redundant],
            verdicts(None, vec![in_folder.clone(), outside], &music())
        );
        let larger = SlotCopy {
            size: 2_000,
            path: PathBuf::from("/music/z/01 - Song.flac"),
            ..base.clone()
        };
        assert_eq!(
            vec![Judgement::Redundant, Judgement::Distinct],
            verdicts(None, vec![in_folder.clone(), larger], &music())
        );
        assert_eq!(
            vec![Judgement::Distinct, Judgement::Redundant],
            verdicts(None, vec![base, in_folder], &music())
        );
    }

    #[test]
    fn each_held_cut_is_judged_on_its_own() {
        let theatrical = movie(
            "Heat (1995) WEBDL-720p.mkv",
            QualityTier::WebDl720p,
            6_000_000,
        );
        let extended = movie(
            "Heat (1995) Bluray-1080p.mkv",
            QualityTier::BluRay1080p,
            7_000_000,
        );
        let candidate = movie(
            "new/Heat (1995) WEBDL-1080p.mkv",
            QualityTier::WebDl1080p,
            6_000_000,
        );
        assert_eq!(
            vec![Judgement::Replaces],
            verdicts(Some(&theatrical), vec![candidate.clone()], &video())
        );
        assert_eq!(
            vec![Judgement::Distinct],
            verdicts(Some(&extended), vec![candidate], &video())
        );
    }

    #[test]
    fn a_candidate_keeps_its_own_facts_through_the_judgement() {
        let held = track("01 - Song.flac", QualityTier::Flac, 200_000);
        let copy = track("copy/01 - Song.flac", QualityTier::Flac, 200_000);
        assert_eq!(
            vec![Judged {
                copy: copy.clone(),
                judgement: Judgement::Redundant,
            }],
            judge(Some(&held), vec![copy], &music())
        );
    }

    #[test]
    fn an_unknown_tier_reads_the_file_name_then_the_folder_name() {
        for (recorded, path, expected) in [
            (
                Some(QualityTier::BluRay720p),
                "/m/Heat (1995)/Heat (1995) WEBDL-1080p.mkv",
                QualityTier::BluRay720p,
            ),
            (
                Some(QualityTier::Unknown),
                "/m/Heat (1995)/Heat (1995) WEBDL-1080p.mkv",
                QualityTier::WebDl1080p,
            ),
            (
                None,
                "/m/Heat (1995)/Heat (1995) WEBDL-1080p.mkv",
                QualityTier::WebDl1080p,
            ),
            (
                None,
                "/m/Heat (1995)/Heat.1995.1080p.WEB-DL.x264-GRP.mkv",
                QualityTier::WebDl1080p,
            ),
            (
                None,
                "/m/Heat.1995.2160p.BluRay.REMUX/movie.mkv",
                QualityTier::BluRay2160p,
            ),
            (None, "/m/Heat (1995)/movie.mkv", QualityTier::Unknown),
        ] {
            assert_eq!(
                expected,
                effective_tier(recorded, Path::new(path)),
                "{path}"
            );
        }
    }

    #[test]
    fn every_tier_the_naming_scheme_writes_reads_back_from_the_name() {
        let root = Path::new("/library");
        for tier in QualityTier::video_ladder()
            .iter()
            .copied()
            .filter(|tier| tier.is_classified())
        {
            let movie = naming::destination_path(root, "Heat", Some(1995), tier, "mkv");
            assert_eq!(tier, effective_tier(None, &movie), "{}", movie.display());
            let episode =
                naming::episode_destination_path(root, "Lost", 1, &[2], Some("Pilot"), tier, "mkv");
            assert_eq!(
                tier,
                effective_tier(None, &episode),
                "{}",
                episode.display()
            );
        }
    }

    #[test]
    fn a_files_resolution_is_read_from_the_name_its_tier_is() {
        for (path, tier, resolution) in [
            (
                "/dl/Heat.1999.1080p.CAM.x264-GRP/Heat.1999.1080p.CAM.x264-GRP.mkv",
                QualityTier::Sdtv,
                Some(Resolution::R1080p),
            ),
            (
                "/dl/Heat.1999.1080p.BluRay.x264-GRP/movie.mkv",
                QualityTier::BluRay1080p,
                Some(Resolution::R1080p),
            ),
            (
                "/dl/Heat.1999.2160p.BluRay.x265-GRP/Heat.1999.720p.WEB-DL.x264-GRP.mkv",
                QualityTier::WebDl720p,
                Some(Resolution::R720p),
            ),
            (
                "/dl/Heat.1999.1080p.BluRay.x264-GRP/Heat.1999.576p.DVDRip.x264-GRP.mkv",
                QualityTier::BluRay1080p,
                Some(Resolution::R1080p),
            ),
            (
                "/dl/Heat.1999.480p.DVDRip.x264-GRP/movie.mkv",
                QualityTier::Sdtv,
                Some(Resolution::R480p),
            ),
            (
                "/m/Heat (1995)/Heat (1995) Bluray-1080p.mkv",
                QualityTier::BluRay1080p,
                Some(Resolution::R1080p),
            ),
            (
                "/dl/Heat.1999.1080p.BluRay.x264-GRP/Heat.1999.480p Bluray-1080p.mkv",
                QualityTier::BluRay1080p,
                Some(Resolution::R1080p),
            ),
            (
                "/dl/Heat.1999.1080p.SDTV.x264-GRP/Heat.1999.1080p SDTV.mkv",
                QualityTier::Sdtv,
                Some(Resolution::R1080p),
            ),
            ("/m/Heat (1995)/movie.mkv", QualityTier::Unknown, None),
        ] {
            assert_eq!(
                NamedTier { tier, resolution },
                named_tier(Path::new(path)),
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn an_mp4_gives_the_length_its_movie_header_states() {
        let dir = tempfile::tempdir().expect("tempdir");
        let length = Duration::from_millis(6_123_456);
        let with_sound = cider_test_support::media_files::mp4_with_audio_track(length);
        let silent = cider_test_support::media_files::mp4_with_video_track_only(length);
        for (name, mp4) in [("Heat (1995).mp4", with_sound), ("Heat (1995).m4v", silent)] {
            let path = dir.path().join(name);
            std::fs::write(&path, mp4.expect("mp4")).expect("write mp4");
            assert_eq!(
                Some(length),
                media_length(&path).await.expect("read"),
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn an_mkv_or_webm_gives_the_length_its_segment_states() {
        let dir = tempfile::tempdir().expect("tempdir");
        let length = Duration::from_millis(6_123_456);
        for name in ["Heat (1995).mkv", "Heat (1995).webm"] {
            let path = dir.path().join(name);
            let mkv = cider_test_support::media_files::mkv(length).expect("mkv");
            std::fs::write(&path, mkv).expect("write mkv");
            assert_eq!(
                Some(length),
                media_length(&path).await.expect("read"),
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn a_length_is_read_of_exactly_the_containers_the_pages_go_by() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (extension, whole, states_one) in [
            ("mkv", FILM_MKV, true),
            ("WebM", FILM_MKV, true),
            ("mp4", FILM_MP4, true),
            ("M4V", FILM_MP4, true),
            ("3gp", FILM_MP4, true),
            ("mov", FILM_MP4, false),
            ("avi", FILM_MKV, false),
            ("wmv", FILM_MKV, false),
            ("ts", FILM_MKV, false),
            ("m2ts", FILM_MKV, false),
        ] {
            let path = dir.path().join(format!("Heat (1995).{extension}"));
            std::fs::write(&path, whole).expect("write the video");
            let length = media_length(&path).await.expect("read");
            assert_eq!(
                (states_one, states_one),
                (states_a_length(&path), length.is_some()),
                "{extension}",
            );
        }
    }

    #[tokio::test]
    async fn an_avi_or_a_bare_ebml_header_has_no_length() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, header) in [
            ("Heat (1995).avi", AVI_HEADER.as_slice()),
            ("Heat (1995).mkv", EBML_HEADER.as_slice()),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, header).expect("write");
            assert_eq!(None, media_length(&path).await.expect("read"), "{name}");
        }
    }

    #[tokio::test]
    async fn a_file_lofty_reads_as_another_format_has_no_media_length() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("Song.mp3");
        std::fs::write(&path, cider_test_support::media_files::bare_mp3()).expect("write mp3");
        let tagged = lofty::read_from_path(&path).expect("lofty reads the mp3");
        assert!(matches!(tagged.file_type(), FileType::Mpeg));
        assert!(!tagged.properties().duration().is_zero());
        assert_eq!(None, media_length(&path).await.expect("read"));
    }

    fn verdicts(
        held: Option<&SlotCopy>,
        candidates: Vec<SlotCopy>,
        profile: &QualityProfile,
    ) -> Vec<Judgement> {
        judge(held, candidates, profile)
            .into_iter()
            .map(|judged| judged.judgement)
            .collect()
    }

    fn track(name: &str, tier: QualityTier, length_ms: u64) -> SlotCopy {
        SlotCopy {
            path: Path::new("/music/Artist/Album").join(name),
            tier,
            length: Some(Duration::from_millis(length_ms)),
            audio: None,
            claim: Claim::NumberAndTitle,
            recording: None,
            in_title_folder: true,
            size: 1_000,
            at_slot_length: false,
            image_of_slot: false,
            heard: BTreeMap::new(),
        }
    }

    fn movie(name: &str, tier: QualityTier, length_ms: u64) -> SlotCopy {
        SlotCopy {
            path: Path::new("/movies/Heat (1995)").join(name),
            ..track(name, tier, length_ms)
        }
    }

    fn attributes(bit_depth: u32, sample_rate_hz: u32) -> AudioAttributes {
        AudioAttributes {
            bitrate_kbps: None,
            bit_depth: Some(bit_depth),
            sample_rate_hz: Some(sample_rate_hz),
            length_secs: None,
        }
    }

    fn mbid(raw: &str) -> MbId {
        MbId::try_from(raw).expect("a valid mbid")
    }

    fn music() -> QualityProfile {
        profile(
            MediaType::Music,
            vec![QualityTier::Flac, QualityTier::Mp3_320, QualityTier::Mp3_V0],
        )
    }

    fn video() -> QualityProfile {
        profile(
            MediaType::Movies,
            vec![
                QualityTier::WebDl1080p,
                QualityTier::BluRay1080p,
                QualityTier::WebDl720p,
                QualityTier::BluRay720p,
            ],
        )
    }

    fn profile(media_type: MediaType, preferred_order: Vec<QualityTier>) -> QualityProfile {
        QualityProfile {
            name: "Profile".to_owned(),
            media_type,
            allowed: preferred_order.iter().copied().collect::<BTreeSet<_>>(),
            cutoff: preferred_order[0],
            preferred_order,
            upgrade_allowed: false,
            language: ProfileLanguage::Any,
        }
    }
}
