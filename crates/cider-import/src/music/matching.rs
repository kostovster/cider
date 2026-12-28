//! Which track of its album a music file is, by its number, title, recording
//! id and length, and which of a file set's claims on one track stand.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;
use std::path::Path;
use std::time::Duration;

use cider_core::{Album, Artist, FileTitle, MbId, SlotTitle, Track};

use super::outcome::RefusalReason;
use super::parse::{self, FilePlacement, FileSlot, MusicTags};
use crate::landing;

/// The version of the rules that match a music file to a track of its album.
///
/// Bump it in the change that alters what any file matches. The music import
/// loop records it on each grab it judges and on the blocklist entry of a
/// release it refused, and a newer version judges those releases afresh.
pub const MATCHER_VERSION: i64 = 13;

pub const AS_WRITTEN: usize = 0;

pub const LENGTH_TOLERANCE: Duration = Duration::from_secs(2);

const MIN_MEASURED_FILES: usize = 4;

const AGREEING_SHARE_NUMERATOR: usize = 9;

const AGREEING_SHARE_DENOMINATOR: usize = 10;

/// What a file's tags may name an album by: its release group, title and
/// artist.
#[derive(Debug, Clone, Copy)]
pub struct AlbumIdentity<'names> {
    release_group: Option<&'names MbId>,
    title: &'names str,
    artist: Option<&'names str>,
}

impl<'names> AlbumIdentity<'names> {
    /// The identity of the stored `album` by `artist`.
    #[must_use]
    pub fn of(album: &'names Album, artist: &'names Artist) -> Self {
        Self {
            release_group: album.mb_id.as_ref(),
            title: &album.title,
            artist: Some(&artist.name),
        }
    }

    /// The identity of an album the library does not hold yet: the release
    /// group `release_group` titled `title`, credited to `artist` when known.
    #[must_use]
    pub const fn listed(
        release_group: &'names MbId,
        title: &'names str,
        artist: Option<&'names str>,
    ) -> Self {
        Self {
            release_group: Some(release_group),
            title,
            artist,
        }
    }
}

/// What placed a file on its track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoundBy {
    /// The file's number, its own slot's or counted straight through the discs.
    Number,
    /// The file's title.
    Title,
    /// The file's recording id, its title not agreeing as written.
    Recording,
}

pub struct ReadFile {
    pub tags: MusicTags,
    pub placement: FilePlacement,
}

pub struct CandidateTrack {
    pub track: Track,
    title: SlotTitle,
    // Held a recorded file when read (never, with files ignored); a renumber never lands on it.
    filled: bool,
}

impl CandidateTrack {
    pub fn prepare(tracks: Vec<Track>, held: &BTreeSet<i64>) -> Vec<Self> {
        tracks
            .into_iter()
            .map(|track| Self {
                title: SlotTitle::new(&track.title),
                filled: held.contains(&track.id),
                track,
            })
            .collect()
    }

    pub const fn is_at(&self, disc_number: u16, track_number: u16) -> bool {
        self.track.disc_number == disc_number && self.track.track_number == track_number
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotMatch {
    pub track: Track,
    pub agreement: SlotAgreement,
    pub found_by: FoundBy,
}

impl SlotMatch {
    pub const fn exact(track: Track) -> Self {
        Self {
            track,
            agreement: SlotAgreement::Exact,
            found_by: FoundBy::Number,
        }
    }

    const fn variant(track: Track) -> Self {
        Self {
            track,
            agreement: SlotAgreement::Decorated,
            found_by: FoundBy::Number,
        }
    }

    // The slot matched with `decorations` set aside: as written at zero.
    const fn with_decorations(track: Track, decorations: usize) -> Self {
        Self {
            track,
            agreement: if decorations == 0 {
                SlotAgreement::Exact
            } else {
                SlotAgreement::Decorated
            },
            found_by: FoundBy::Number,
        }
    }

    fn found_by(self, found_by: FoundBy) -> Self {
        Self { found_by, ..self }
    }

    // Every claim the file's own number places stays unrelocated; a move by
    // number goes straight through the discs and is relocated.
    pub fn at_own_number(&self) -> bool {
        self.found_by == FoundBy::Number && self.agreement != SlotAgreement::Relocated
    }

    const fn relocated(track: Track, found_by: FoundBy) -> Self {
        Self {
            track,
            agreement: SlotAgreement::Relocated,
            found_by,
        }
    }
}

// How a file's title agreed with the track slot it resolved to, ordered strongest first (`contested_tracks` ranks competing claims by it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SlotAgreement {
    Exact,
    Decorated,
    Relocated,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AlbumClaim {
    Slot(SlotMatch),
    NoSlot,
    AnotherAlbum,
}

impl AlbumClaim {
    pub const fn slot(&self) -> Option<&SlotMatch> {
        match self {
            Self::Slot(slot) => Some(slot),
            Self::NoSlot | Self::AnotherAlbum => None,
        }
    }

    pub fn into_slot(self) -> Option<SlotMatch> {
        match self {
            Self::Slot(slot) => Some(slot),
            Self::NoSlot | Self::AnotherAlbum => None,
        }
    }
}

#[derive(Clone, Copy)]
pub enum FileSite {
    Unvouched,
    OwnedFolder,
    AdoptedUnit,
}

pub struct PlacedRefusal<'c> {
    pub disc: u16,
    pub track: Option<u16>,
    pub slot: Option<&'c CandidateTrack>,
    pub reason: RefusalReason,
}

// One file's claim in a file set: the file's position in the set, the slot it
// claims, and its title read as a twin key (two files of one title on one
// track are copies of one recording).
pub struct Claim<'claim> {
    file: usize,
    slot: &'claim SlotMatch,
    twin: Option<String>,
}

impl<'claim> Claim<'claim> {
    const fn untitled(file: usize, slot: &'claim SlotMatch) -> Self {
        Self {
            file,
            slot,
            twin: None,
        }
    }

    pub fn titled(file: usize, slot: &'claim SlotMatch, tags: &MusicTags) -> Self {
        Self {
            file,
            slot,
            twin: tags
                .title
                .as_deref()
                .map(cider_core::normalise_for_match)
                .filter(|title| !title.is_empty()),
        }
    }
}

pub fn placed(
    candidates: &[CandidateTrack],
    placement: &FilePlacement,
    tags: &MusicTags,
) -> FileSlot {
    placement.slot(tags, |disc_number, track_number| {
        candidates
            .iter()
            .any(|candidate| candidate.is_at(disc_number, track_number))
    })
}

pub fn title_as_written(
    source: &Path,
    tags: &MusicTags,
    track: &Track,
    candidates: &[CandidateTrack],
) -> bool {
    let placement = FilePlacement::read(source, &landing::file_stem_lossy(source));
    let slot = placed(candidates, &placement, tags);
    slot.disc == track.disc_number
        && slot.track == Some(track.track_number)
        && tags
            .title
            .as_deref()
            .and_then(|title| FileTitle::new(title, slot.track))
            .is_some_and(|title| {
                title.decorations_to_agree(&SlotTitle::new(&track.title)) == Some(AS_WRITTEN)
            })
}

/// What a file's own title says of the track it lies on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnTitle {
    /// It is the track's as written.
    ThisSong,
    /// It is another track's of the album as written, and not this one's.
    AnotherSong,
    /// It is neither, or there is none.
    Unlike,
}

impl OwnTitle {
    pub fn of(tags: &MusicTags, track: &Track, tracks: &[Track]) -> Self {
        let title = tags.title.as_deref().unwrap_or_default().trim();
        let others: Vec<(&Track, SlotTitle)> = tracks
            .iter()
            .filter(|other| other.id != track.id)
            .map(|other| (other, SlotTitle::new(&other.title)))
            .filter(|(_other, slot)| !slot.is_placeholder())
            .collect();
        // Letter for letter first: folding leaves nothing of a title without a
        // Latin letter or a digit.
        if title.is_empty() {
            return Self::Unlike;
        }
        if title == track.title.trim() {
            return Self::ThisSong;
        }
        if others
            .iter()
            .any(|(other, _slot)| title == other.title.trim())
        {
            return Self::AnotherSong;
        }
        let Some(title) = FileTitle::new(title, Some(track.track_number)) else {
            return Self::Unlike;
        };
        let names_another = || {
            others
                .iter()
                .any(|(_other, slot)| title.decorations_to_agree(slot) == Some(AS_WRITTEN))
        };
        match title.decorations_to_agree(&SlotTitle::new(&track.title)) {
            Some(AS_WRITTEN) => Self::ThisSong,
            None if names_another() => Self::AnotherSong,
            _ => Self::Unlike,
        }
    }
}

pub fn track_refusal<'c>(
    candidates: &'c [CandidateTrack],
    album_present: bool,
    placement: &FilePlacement,
    tags: &MusicTags,
) -> PlacedRefusal<'c> {
    let FileSlot { disc, track } = placed(candidates, placement, tags);
    let slot = track.and_then(|track| {
        candidates
            .iter()
            .find(|candidate| candidate.is_at(disc, track))
    });
    let titled = tags
        .title
        .as_deref()
        .and_then(|title| FileTitle::new(title, track))
        .is_some();
    let reason = match (album_present, track.is_some(), slot.is_some(), titled) {
        (false, _, _, _) => RefusalReason::NoAlbum,
        (true, false, _, _) => RefusalReason::NoTrackNumber,
        (true, true, false, _) => RefusalReason::NoSlot,
        (true, true, true, true) => RefusalReason::TitleDisagrees,
        (true, true, true, false) => RefusalReason::Untitled,
    };
    PlacedRefusal {
        disc,
        track,
        slot,
        reason,
    }
}

// A file neither vouched for nor naming the album is a no-match (IGNORE), but for an untitled file in the adopt whose file name gives its own slot's title, so a stray file that merely shares a disc/track slot is never adopted.
pub fn match_rescan_track(
    source: &Path,
    tags: &MusicTags,
    album: AlbumIdentity<'_>,
    site: FileSite,
    candidates: &[CandidateTrack],
) -> AlbumClaim {
    let placement = FilePlacement::read(source, &landing::file_stem_lossy(source));
    let slot = placed(candidates, &placement, tags);
    let titled = tags
        .title
        .as_deref()
        .and_then(|title| FileTitle::new(title, slot.track))
        .is_some();
    let named = rescan_identity_matches(tags, album, site);
    let vouched = titled
        && match site {
            FileSite::Unvouched => false,
            FileSite::OwnedFolder => tags.album_release_group_mbid.is_none(),
            // The adopt already chose this album for the unit, so a title
            // landing on one of its tracks outweighs whatever album the tags name.
            FileSite::AdoptedUnit => !named,
        };
    let refused = || {
        if tags.names_an_album() {
            AlbumClaim::AnotherAlbum
        } else {
            AlbumClaim::NoSlot
        }
    };
    let claim = || match_track_in_album(candidates, slot.disc, slot.track, tags);
    match site {
        FileSite::AdoptedUnit if !titled && !named => {
            named_by_file_name(candidates, source, slot, tags)
                .map_or_else(refused, AlbumClaim::Slot)
        }
        _ if !vouched && !named => refused(),
        FileSite::AdoptedUnit if vouched => claim()
            .filter(|found| {
                tags.track
                    .is_none_or(|number| number == found.track.track_number)
            })
            .map_or_else(refused, AlbumClaim::Slot),
        FileSite::Unvouched | FileSite::OwnedFolder | FileSite::AdoptedUnit => {
            claim().map_or(AlbumClaim::NoSlot, AlbumClaim::Slot)
        }
    }
}

fn named_by_file_name(
    candidates: &[CandidateTrack],
    source: &Path,
    slot: FileSlot,
    tags: &MusicTags,
) -> Option<SlotMatch> {
    let number = slot.track?;
    let own = candidates
        .iter()
        .find(|candidate| candidate.is_at(slot.disc, number))?;
    let stem = landing::file_stem_lossy(source);
    let name_title = FileTitle::new(parse::name_title(&stem, slot)?, Some(number))?;
    let names_another = candidates
        .iter()
        .filter(|candidate| candidate.track.id != own.track.id)
        .any(|candidate| names(&name_title, candidate));
    (name_title.decorations_to_agree(&own.title) == Some(AS_WRITTEN)
        && !names_another
        && !tags_name_another_track(candidates, own, tags, None))
    .then(|| SlotMatch::exact(own.track.clone()))
}

fn rescan_identity_matches(tags: &MusicTags, album: AlbumIdentity<'_>, site: FileSite) -> bool {
    let same_group = tags
        .album_release_group_mbid
        .as_ref()
        .zip(album.release_group)
        .is_some_and(|(tagged, stored)| tagged.as_str() == stored.as_str());
    let same_title = tags.album_title.as_deref().is_some_and(|title| match site {
        FileSite::AdoptedUnit => cider_core::album_titles_agree(title, album.title),
        FileSite::Unvouched | FileSite::OwnedFolder => {
            cider_core::normalise_for_match(title) == cider_core::normalise_for_match(album.title)
        }
    });
    // The adopt already chose this album for the unit, so an untagged file's album tag vouches for it.
    let same_artist = matches!(site, FileSite::AdoptedUnit)
        && tags.album_release_group_mbid.is_none()
        || tags
            .album_artist
            .as_deref()
            .or(tags.artist.as_deref())
            .zip(album.artist)
            .is_some_and(|(tagged, name)| {
                cider_core::normalise_for_match(tagged) == cider_core::normalise_for_match(name)
            });
    same_group || (same_title && same_artist)
}

pub fn match_track_in_album(
    candidates: &[CandidateTrack],
    disc_number: u16,
    track_number: Option<u16>,
    tags: &MusicTags,
) -> Option<SlotMatch> {
    let file_title = tags
        .title
        .as_deref()
        .and_then(|title| FileTitle::new(title, track_number));

    if let Some(track_number) = track_number {
        return candidates
            .iter()
            .find(|candidate| candidate.is_at(disc_number, track_number))
            .map_or_else(
                || relocate(candidates, track_number, tags),
                |slot| {
                    match_numbered_slot(candidates, slot, file_title.as_ref())
                        .or_else(|| approximate(candidates, slot, file_title.as_ref()?, tags))
                        .or_else(|| renumber(candidates, tags, file_title.as_ref()?))
                },
            );
    }

    // No track number anywhere: resolve by a UNIQUE title match on this disc.
    let file_title = file_title?;
    titled_alike(candidates, disc_number, &file_title)
}

pub fn relocate(
    candidates: &[CandidateTrack],
    track_number: u16,
    tags: &MusicTags,
) -> Option<SlotMatch> {
    let file_title = tags
        .title
        .as_deref()
        .and_then(|title| FileTitle::new(title, Some(track_number)));
    let placed = match recording_move(candidates, tags) {
        RecordingMove::To(found) => Some((
            found.track.clone(),
            by_recording(file_title.as_ref(), found),
        )),
        RecordingMove::Refused => None,
        RecordingMove::Unnamed => file_title.as_ref().and_then(|file_title| {
            // A multi-disc album downloaded as one flat disc numbers its tracks straight through.
            straight_through(candidates, track_number)
                .and_then(|slot| match_numbered_slot(candidates, slot, Some(file_title)))
                .map(|slot| (slot.track, FoundBy::Number))
                .or_else(|| {
                    titled_as_written(candidates, file_title)
                        .filter(|found| length_matches(tags.duration, &found.track) != Some(false))
                        .map(|found| (found.track.clone(), FoundBy::Title))
                })
        }),
    };
    placed.map(|(track, found_by)| SlotMatch::relocated(track, found_by))
}

// A recording id places the file, but a title agreeing as written is the evidence shown.
fn by_recording(file_title: Option<&FileTitle>, found: &CandidateTrack) -> FoundBy {
    if file_title.is_some_and(|title| title.decorations_to_agree(&found.title) == Some(AS_WRITTEN))
    {
        FoundBy::Title
    } else {
        FoundBy::Recording
    }
}

// Whether the numbered files of a download nearly all agree with their own
// tracks' lengths: at least `MIN_MEASURED_FILES` of them, and the agreeing
// share of those whose slot the album has.
pub fn lengths_agree(candidates: &[CandidateTrack], files: &[ReadFile]) -> bool {
    let own_lengths: Vec<Option<bool>> = files
        .iter()
        .filter_map(|file| {
            let slot = placed(candidates, &file.placement, &file.tags);
            let number = slot.track?;
            candidates
                .iter()
                .find(|candidate| candidate.is_at(slot.disc, number))
                .map(|own| length_matches(file.tags.duration, &own.track))
        })
        .collect();
    let agreeing = own_lengths
        .iter()
        .filter(|matches| **matches == Some(true))
        .count();
    let needed = own_lengths.len().checked_mul(AGREEING_SHARE_NUMERATOR);
    let held = agreeing.checked_mul(AGREEING_SHARE_DENOMINATOR);
    MIN_MEASURED_FILES <= agreeing
        && needed
            .zip(held)
            .is_some_and(|(needed, held)| needed <= held)
}

// A file of a measured download takes its own numbered slot whatever its title
// says, unless its title names a version the slot's title does not or its tags
// name another track of the album.
pub fn measured_slot(
    candidates: &[CandidateTrack],
    slot: FileSlot,
    tags: &MusicTags,
) -> Option<SlotMatch> {
    let number = slot.track?;
    let own = candidates
        .iter()
        .find(|candidate| candidate.is_at(slot.disc, number))?;
    let file_title = tags
        .title
        .as_deref()
        .and_then(|title| FileTitle::new(title, Some(number)));
    let another_version = tags
        .title
        .as_deref()
        .is_some_and(|title| cider_core::names_a_version_beyond(title, &own.track.title));
    (!another_version && !tags_name_another_track(candidates, own, tags, file_title.as_ref()))
        .then(|| SlotMatch::variant(own.track.clone()))
}

fn approximate(
    candidates: &[CandidateTrack],
    slot: &CandidateTrack,
    file_title: &FileTitle,
    tags: &MusicTags,
) -> Option<SlotMatch> {
    let same_length = length_matches(tags.duration, &slot.track) == Some(true);
    let titled_elsewhere = candidates
        .iter()
        .any(|candidate| names(file_title, candidate));
    let close_enough = slot.title.is_placeholder()
        || file_title.one_letter_from(&slot.title)
        || file_title.credits_the_same_version(&slot.title);
    (same_length && !titled_elsewhere && close_enough)
        .then(|| SlotMatch::with_decorations(slot.track.clone(), 1))
}

fn renumber(
    candidates: &[CandidateTrack],
    tags: &MusicTags,
    file_title: &FileTitle,
) -> Option<SlotMatch> {
    let found = match recording_move(candidates, tags) {
        RecordingMove::To(found) => Some((found, by_recording(Some(file_title), found))),
        RecordingMove::Refused => None,
        RecordingMove::Unnamed => titled_as_written(candidates, file_title)
            .filter(|found| length_matches(tags.duration, &found.track) != Some(false))
            .map(|found| (found, FoundBy::Title)),
    };
    found
        .filter(|(found, _)| !found.filled)
        .map(|(found, found_by)| SlotMatch::relocated(found.track.clone(), found_by))
}

// The track's title in the place of the file's would lose the guest.
pub fn names_a_guest_of_its_own(tags: &MusicTags, track: &Track) -> bool {
    tags.title
        .as_deref()
        .is_some_and(|title| cider_core::names_a_guest_beyond(title, &track.title))
}

pub fn length_matches(file: Option<Duration>, track: &Track) -> Option<bool> {
    file.zip(length_of(track))
        .map(|(file, track)| file.abs_diff(track) <= LENGTH_TOLERANCE)
}

pub fn length_of(track: &Track) -> Option<Duration> {
    track
        .duration_ms
        .and_then(|ms| u64::try_from(ms).ok())
        .map(Duration::from_millis)
}

enum RecordingMove<'candidate> {
    // The file's recording id names no single track; other evidence decides.
    Unnamed,
    To(&'candidate CandidateTrack),
    // It names a track whose length disagrees with the file's: tags and length
    // naming two tracks leave the file to be placed by hand.
    Refused,
}

fn recording_move<'candidate>(
    candidates: &'candidate [CandidateTrack],
    tags: &MusicTags,
) -> RecordingMove<'candidate> {
    match carrying_recording(candidates.iter(), tags) {
        None => RecordingMove::Unnamed,
        Some(found) if length_matches(tags.duration, &found.track) == Some(false) => {
            RecordingMove::Refused
        }
        Some(found) => RecordingMove::To(found),
    }
}

// Whether a file numbered to `own` names another track of the album: its
// recording id is that track's and not `own`'s, or its title names that track
// and does not agree with `own`'s.
pub fn tags_name_another_track(
    candidates: &[CandidateTrack],
    own: &CandidateTrack,
    tags: &MusicTags,
    file_title: Option<&FileTitle>,
) -> bool {
    let others = || {
        candidates
            .iter()
            .filter(|candidate| candidate.track.id != own.track.id)
    };
    let recording = tags.recording_mbid.as_ref().is_some_and(|recording| {
        own.track.mb_id.as_ref() != Some(recording)
            && others().any(|other| other.track.mb_id.as_ref() == Some(recording))
    });
    let titled = file_title.is_some_and(|file_title| {
        file_title.decorations_to_agree(&own.title).is_none()
            && !file_title.reads_alike(&own.title)
            && others().any(|other| names(file_title, other))
    });
    recording || titled
}

fn carrying_recording<'candidate, C>(
    candidates: C,
    tags: &MusicTags,
) -> Option<&'candidate CandidateTrack>
where
    C: Iterator<Item = &'candidate CandidateTrack>,
{
    let recording = tags.recording_mbid.as_ref()?;
    sole(candidates.filter(|candidate| candidate.track.mb_id.as_ref() == Some(recording)))
}

fn titled_as_written<'candidate>(
    candidates: &'candidate [CandidateTrack],
    file_title: &FileTitle,
) -> Option<&'candidate CandidateTrack> {
    (!names_two_tracks(candidates, file_title))
        .then(|| {
            sole(candidates.iter().filter(|candidate| {
                file_title.decorations_to_agree(&candidate.title) == Some(AS_WRITTEN)
            }))
        })
        .flatten()
}

fn titled_alike(
    candidates: &[CandidateTrack],
    disc_number: u16,
    file_title: &FileTitle,
) -> Option<SlotMatch> {
    let on_disc = candidates.iter().filter(|candidate| {
        candidate.track.disc_number == disc_number && file_title.reads_alike(&candidate.title)
    });
    (!names_two_tracks(candidates, file_title))
        .then(|| sole(on_disc))
        .flatten()
        .map(|only| {
            if file_title.decorations_to_agree(&only.title) == Some(AS_WRITTEN) {
                SlotMatch::exact(only.track.clone())
            } else {
                SlotMatch::variant(only.track.clone())
            }
            .found_by(FoundBy::Title)
        })
}

fn names(file_title: &FileTitle, candidate: &CandidateTrack) -> bool {
    file_title.decorations_to_agree(&candidate.title).is_some()
        || file_title.reads_alike(&candidate.title)
}

fn names_two_tracks(candidates: &[CandidateTrack], file_title: &FileTitle) -> bool {
    let named: Vec<&CandidateTrack> = candidates
        .iter()
        .filter(|candidate| names(file_title, candidate))
        .collect();
    // Tracks named as written or decorated are told apart by closeness; only a variant is ambiguous.
    matches!(named.as_slice(), [_, _, ..])
        && named
            .iter()
            .any(|candidate| file_title.decorations_to_agree(&candidate.title).is_none())
}

// The track `absolute` reaches counting straight through the album's discs in order, each disc as long as its highest track number.
fn straight_through(candidates: &[CandidateTrack], absolute: u16) -> Option<&CandidateTrack> {
    let disc_lengths =
        candidates
            .iter()
            .fold(BTreeMap::<u16, u16>::new(), |mut lengths, candidate| {
                let length = lengths.entry(candidate.track.disc_number).or_default();
                *length = (*length).max(candidate.track.track_number);
                lengths
            });
    disc_lengths
        .into_iter()
        .try_fold(absolute, |remaining, (disc_number, length)| {
            if remaining <= length {
                ControlFlow::Break((disc_number, remaining))
            } else {
                ControlFlow::Continue(remaining - length)
            }
        })
        .break_value()
        .and_then(|(disc_number, track_number)| {
            candidates
                .iter()
                .find(|candidate| candidate.is_at(disc_number, track_number))
        })
}

fn sole<T, I>(mut items: I) -> Option<T>
where
    I: Iterator<Item = T>,
{
    let only = items.next()?;
    items.next().is_none().then_some(only)
}

fn match_numbered_slot(
    candidates: &[CandidateTrack],
    slot: &CandidateTrack,
    file_title: Option<&FileTitle>,
) -> Option<SlotMatch> {
    file_title.map_or_else(
        || Some(SlotMatch::exact(slot.track.clone())),
        |file_title| {
            file_title
                .decorations_to_agree(&slot.title)
                .filter(|&decorations| {
                    !agrees_closer_elsewhere(candidates, slot, file_title, decorations)
                        // A title agreeing as written with the slot checked, its own or
                        // the straight-through one relocation tries, is that track,
                        // whatever else it names.
                        && (decorations == AS_WRITTEN || !names_two_tracks(candidates, file_title))
                })
                .map(|decorations| SlotMatch::with_decorations(slot.track.clone(), decorations))
                .or_else(|| {
                    (file_title.reads_alike(&slot.title)
                        && !names_two_tracks(candidates, file_title))
                    .then(|| SlotMatch::variant(slot.track.clone()))
                })
        },
    )
}

fn agrees_closer_elsewhere(
    candidates: &[CandidateTrack],
    slot: &CandidateTrack,
    file_title: &FileTitle,
    decorations: usize,
) -> bool {
    0 < decorations
        && candidates
            .iter()
            .filter(|candidate| !candidate.is_at(slot.track.disc_number, slot.track.track_number))
            .filter_map(|candidate| file_title.decorations_to_agree(&candidate.title))
            .any(|other| other < decorations)
}

// The files of an import's set whose claims yield: a claim on a track another
// file claims more strongly (as written over decorated, either over
// relocated), or among two or more claims of the strongest kind on one track,
// unless they are claims as written of different titles, which all stand, or
// twins of one title, of which the first stands. Nothing is held out.
pub fn contested_tracks<'claim, I>(claims: I) -> BTreeSet<usize>
where
    I: IntoIterator<Item = Claim<'claim>>,
{
    let mut by_track = BTreeMap::<i64, Vec<Claim<'claim>>>::new();
    for claim in claims {
        by_track.entry(claim.slot.track.id).or_default().push(claim);
    }
    let mut contested = BTreeSet::new();
    for mut claims in by_track.into_values() {
        claims.sort_by_key(|claim| (claim.slot.agreement, claim.file));
        let strongest = claims
            .first()
            .map_or(SlotAgreement::Exact, |claim| claim.slot.agreement);
        let (rivals, weaker): (Vec<Claim<'claim>>, Vec<Claim<'claim>>) = claims
            .into_iter()
            .partition(|claim| claim.slot.agreement == strongest);
        contested.extend(weaker.iter().map(|claim| claim.file));
        let standing = standing_in_import(&rivals, strongest);
        contested.extend(
            rivals
                .iter()
                .map(|claim| claim.file)
                .filter(|file| !standing.contains(file)),
        );
    }
    contested
}

// `rivals` are in file order, all of `agreement`.
fn standing_in_import(rivals: &[Claim<'_>], agreement: SlotAgreement) -> Vec<usize> {
    let first_of_its_title = |index: usize| {
        let claim = &rivals[index];
        claim.twin.is_none()
            || !rivals[..index]
                .iter()
                .any(|earlier| earlier.twin == claim.twin)
    };
    let one_recording = rivals.first().is_some_and(|first| {
        first.twin.is_some() && rivals.iter().all(|claim| claim.twin == first.twin)
    });
    if agreement == SlotAgreement::Exact || one_recording {
        (0..rivals.len())
            .filter(|&index| first_of_its_title(index))
            .map(|index| rivals[index].file)
            .collect()
    } else {
        rivals
            .first()
            .filter(|_| rivals.len() == 1)
            .map(|claim| vec![claim.file])
            .unwrap_or_default()
    }
}

pub fn first_claims(claims: &[Option<&SlotMatch>]) -> Vec<bool> {
    let mut groups: BTreeMap<(i64, SlotAgreement), (usize, &SlotMatch)> = BTreeMap::new();
    for (file, slot) in claims
        .iter()
        .enumerate()
        .filter_map(|(file, claim)| claim.map(|slot| (file, slot)))
    {
        groups
            .entry((slot.track.id, slot.agreement))
            .or_insert((file, slot));
    }
    // One claim per track and agreement: only a stronger agreement makes one yield.
    let yielding = contested_tracks(
        groups
            .values()
            .map(|&(file, slot)| Claim::untitled(file, slot)),
    );
    let standing: BTreeSet<(i64, SlotAgreement)> = groups
        .into_iter()
        .filter(|(_, (file, _))| !yielding.contains(file))
        .map(|(group, _)| group)
        .collect();
    let mut proposed = BTreeSet::new();
    claims
        .iter()
        .map(|claim| {
            claim.is_some_and(|slot| {
                standing.contains(&(slot.track.id, slot.agreement))
                    && proposed.insert(slot.track.id)
            })
        })
        .collect()
}

#[cfg(test)]
mod test;
