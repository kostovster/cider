//! The music parse path.
//!
//! Extracts a track's `(disc, track)` slot, title, and the album's MusicBrainz
//! release-group id from BOTH the audio tags (ID3v2 / Vorbis comments, via
//! `lofty`) AND the file name.
//!
//! ## Why two sources
//!
//! A scene/torrent music file is not reliably named — a tagged FLAC may be
//! `06 Karma Police.flac`, `06 - Karma Police.flac`, `1-06 ...`, or just
//! `Karma Police.flac`. The audio tags are the authority when present (a release
//! is tagged with its real disc/track), but plenty of files carry partial or no
//! tags, so the file name backfills what the tags omit. When neither names a
//! disc, the enclosing `Disc N` / `CD N` folder is authoritative over a missing
//! tag (a multi-disc rip lays the discs out as `Disc 1/`, `Disc 2/`).
//!
//! Resolution precedence, per dimension:
//! - **track number**: tag > file name. No default — a file that resolves to no
//!   track number is a [`super::MusicImportOutcome::NoTrackMatch`] (fail-loud,
//!   never track 0).
//! - **disc number**: tag > file name > enclosing `Disc N` folder > `1`. The
//!   folder is authoritative over a *missing* tag, not over a present one.

use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_core::{AudioAttributes, AudioFormat, MbId, QualityTier};
use lofty::config::{ParseOptions, ParsingMode};
use lofty::error::{ErrorKind, LoftyError};
use lofty::file::{AudioFile as _, FileType, TaggedFile, TaggedFileExt as _};
use lofty::id3::v2::Id3v2Tag;
use lofty::prelude::{Accessor as _, ItemKey};
use lofty::probe::Probe;
use lofty::tag::TagType;

use crate::fs::{self, FileOpError};

const PLACEHOLDER_ALBUM_TITLES: [&str; 3] =
    ["[standalone recordings]", "[non-album tracks]", "[unknown]"];

const NAME_BRACKETS: [char; 4] = ['(', ')', '[', ']'];

const FIELD_SEPARATOR: &str = "-";

const TRACK_NUMBER_MAX_DIGITS: usize = 3;

// `DD`, the dash between, `TT`.
const FIELD_PAIR_TOKENS: usize = 3;

// The artist and the album: with one field before it, `Artist - 7 - 01 - Title`, the album is named `7`.
const FIELDS_BEFORE_PAIR: usize = 2;

// An old scene rip's name opens `NN-artist_title`, its number glued to the next word by a dash.
const SCENE_NUMBER_DIGITS: usize = 2;

const SCENE_NUMBER_SEPARATOR: char = '-';

// What may stand between a file name's track number and its title (`[03] Glass Onion`).
const NAME_TITLE_LEADS: [char; 5] = ['.', '-', ')', ']', '_'];

const ID3_RECORDING_DESCRIPTION: &str = "MusicBrainz Recording Id";

// Tag strings are untrusted input of any length, and every file's tags are held until its whole download resolves.
const MAX_TAG_BYTES: usize = 1024;
const MAX_GENRE_TEXTS: usize = 50;

/// The track identity recovered from a music file's tags + name.
///
/// Every field is optional because a file may be untagged, mis-named, or both;
/// the pipeline resolves the final `(disc, track)` from these plus the enclosing
/// folder and rejects a file that yields no track number. Each string read from
/// a file holds at most the first `MAX_TAG_BYTES` bytes of its tag, cut at a
/// character boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MusicTags {
    /// Disc number from the tag, when tagged.
    pub disc: Option<u16>,
    /// Track number from the tag, when tagged.
    pub track: Option<u16>,
    /// Track title from the tag, when tagged.
    pub title: Option<String>,
    /// Per-track artist from the tag (the file's own `TrackArtist`), when
    /// tagged. Used only in a compilation's file name, never for matching.
    pub artist: Option<String>,
    /// The album title from the tag, when tagged. The untagged-import fallback
    /// resolves the candidate album by this (plus [`Self::album_artist`]) when
    /// no release-group id is present.
    pub album_title: Option<String>,
    /// The album artist (`AlbumArtist` / `TPE2`) from the tag, when tagged. The
    /// untagged-import fallback resolves the candidate artist by this; it falls
    /// back to [`Self::artist`] when absent.
    pub album_artist: Option<String>,
    /// The first 50 genre texts of the tag as they are written, a joined one
    /// whole; an ID3 genre number reads as its name.
    pub genres: Vec<String>,
    /// The album's MusicBrainz release-group id from the tag, when tagged and
    /// valid. The pipeline matches the album by this id (the strict path).
    pub album_release_group_mbid: Option<MbId>,
    /// The MusicBrainz release (edition) id from the tag, when tagged and
    /// valid.
    pub release_mbid: Option<MbId>,
    /// The file's MusicBrainz recording id, when tagged and valid. It places a
    /// file whose own slot is not on the album.
    pub recording_mbid: Option<MbId>,
    /// The audio's length to the whole millisecond, when its stream properties
    /// declare one of at least a millisecond.
    pub duration: Option<Duration>,
    /// The quality tier the file's audio format classifies to, read from the
    /// stream whether or not the file is tagged; `None` when `lofty` cannot
    /// read the file at all.
    pub quality: Option<QualityTier>,
    /// The stream's bit depth and sample rate, when `lofty` reads the file.
    pub audio: Option<AudioAttributes>,
}

impl MusicTags {
    /// [`Self::duration`] in whole milliseconds.
    #[must_use]
    pub fn length_ms(&self) -> Option<i64> {
        self.duration
            .and_then(|length| i64::try_from(length.as_millis()).ok())
    }

    /// Whether the tags name an album of their own: a release-group id, or an
    /// album title that is neither blank nor a placeholder (`[standalone
    /// recordings]`, `[non-album tracks]`, `[unknown]`).
    pub(crate) fn names_an_album(&self) -> bool {
        self.album_release_group_mbid.is_some()
            || self.album_title.as_deref().is_some_and(|title| {
                let title = title.trim();
                !title.is_empty()
                    && !PLACEHOLDER_ALBUM_TITLES
                        .iter()
                        .any(|placeholder| title.eq_ignore_ascii_case(placeholder))
            })
    }
}

/// Read the music tags from the file at `path` via `lofty`, on the blocking pool.
///
/// A file that carries no tag reads only its stream's length, tier and
/// attributes, and one `lofty` cannot read an empty [`MusicTags`] (all `None`):
/// neither is an error here. A malformed id in the tag is dropped (treated as
/// absent) rather than failing the read.
///
/// # Errors
/// [`FileOpError::Task`] when the blocking task did not complete. A tag that
/// cannot be read is NOT an error (see above).
pub async fn read_tags(path: &Path) -> Result<MusicTags, FileOpError> {
    let target = path.to_path_buf();
    fs::blocking(path, move || Ok(read_tags_blocking(&target))).await
}

/// Whether the file at `path`, read into `tags`, is of a format the tag reader
/// recognises by its extension and its audio stream did not read.
#[must_use]
pub fn unreadable(path: &Path, tags: &MusicTags) -> bool {
    tags.quality.is_none() && FileType::from_path(path).is_some()
}

/// What one on-disk music file tells the rescan about itself: its tags and its
/// byte size, gathered in a single blocking hop.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TrackFileFacts {
    /// The file's tags; empty when it carries none (see [`read_tags`]).
    pub tags: MusicTags,
    /// The file's byte size, or `None` when it could not be stat'd — it vanished
    /// or became unreadable after the directory walk listed it.
    pub size_bytes: Option<u64>,
}

/// Read one file's tags AND its byte size in a SINGLE blocking task.
///
/// Neither leg is fatal. A missing tag reads as an empty [`MusicTags`] and a
/// failed `stat` reads as `size_bytes: None`.
///
/// # Errors
/// [`FileOpError::Task`] when the blocking task did not complete. Neither an
/// unreadable tag nor a failed `stat` is an error (see above).
pub(crate) async fn read_tags_and_size(path: &Path) -> Result<TrackFileFacts, FileOpError> {
    let target: PathBuf = path.to_path_buf();
    // Wrapping each call separately would make a 12k-track library rescan two thread handoffs per track instead of one, so the two syscalls travel together.
    fs::blocking(path, move || {
        Ok(TrackFileFacts {
            tags: read_tags_blocking(&target),
            size_bytes: std::fs::metadata(&target).map(|meta| meta.len()).ok(),
        })
    })
    .await
}

fn stream_tier(tagged: &TaggedFile) -> QualityTier {
    audio_tier(
        tagged.file_type(),
        tagged.properties().bit_depth(),
        tagged.properties().audio_bitrate(),
    )
}

fn stream_audio(tagged: &TaggedFile) -> AudioAttributes {
    let properties = tagged.properties();
    AudioAttributes {
        bitrate_kbps: properties.audio_bitrate(),
        bit_depth: properties.bit_depth().map(u32::from),
        sample_rate_hz: properties.sample_rate(),
        length_secs: None,
    }
}

fn read_tags_blocking(path: &Path) -> MusicTags {
    read_tagged_blocking(path).map_or_else(|_err| MusicTags::default(), tags_of)
}

// The tags of a file of `file_type`, whatever its name; what the strict read
// refuses is read again leniently, since the file was read as a song before.
pub(super) fn written_tags_blocking(
    path: &Path,
    file_type: FileType,
) -> Result<MusicTags, LoftyError> {
    let read = |mode: ParsingMode| {
        Probe::open(path)?
            .set_file_type(file_type)
            .options(ParseOptions::new().parsing_mode(mode))
            .read()
    };
    read(ParsingMode::BestAttempt)
        .or_else(|_err| read(ParsingMode::Relaxed))
        .map(tags_of)
}

fn tags_of(mut tagged: TaggedFile) -> MusicTags {
    let quality = Some(stream_tier(&tagged));
    let audio = Some(stream_audio(&tagged));
    let duration = stream_length(tagged.properties().duration());
    let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) else {
        return MusicTags {
            duration,
            quality,
            audio,
            ..MusicTags::default()
        };
    };
    let mut tags = MusicTags {
        disc: tag.disk().and_then(|d| u16::try_from(d).ok()),
        track: tag.track().and_then(|t| u16::try_from(t).ok()),
        title: tag.title().as_deref().map(capped_tag),
        artist: tag.artist().as_deref().map(capped_tag),
        album_title: tag.album().as_deref().map(capped_tag),
        album_artist: tag.get_string(ItemKey::AlbumArtist).map(capped_tag),
        genres: tag
            .get_strings(ItemKey::Genre)
            .take(MAX_GENRE_TEXTS)
            .map(capped_tag)
            .collect(),
        album_release_group_mbid: tag
            .get_string(ItemKey::MusicBrainzReleaseGroupId)
            .and_then(|raw| MbId::try_from(raw).ok()),
        release_mbid: tag
            .get_string(ItemKey::MusicBrainzReleaseId)
            .and_then(|raw| MbId::try_from(raw).ok()),
        recording_mbid: tag
            .get_string(ItemKey::MusicBrainzRecordingId)
            .and_then(|raw| MbId::try_from(raw).ok()),
        duration,
        quality,
        audio,
    };
    if tags.recording_mbid.is_none() {
        tags.recording_mbid = id3_user_text_recording(&mut tagged);
    }
    tags
}

// lofty's default read refuses a whole file over a date tag that does not
// parse (`2019`, NUL, `2019`), so only that failure is read again leniently,
// which drops the bad tag alone. A lenient read of every file would also take
// a cut-off download for a readable one, and the twin rule deletes only an
// unreadable file.
fn read_tagged_blocking(path: &Path) -> Result<TaggedFile, LoftyError> {
    lofty::read_from_path(path).or_else(|err| {
        if matches!(err.kind(), ErrorKind::BadTimestamp(_)) {
            Probe::open(path)?
                .options(ParseOptions::new().parsing_mode(ParsingMode::Relaxed))
                .read()
        } else {
            Err(err)
        }
    })
}

// Cut to the whole millisecond, the grain every 2 s length comparison has
// always read: a finer length would move what files match.
fn stream_length(declared: Duration) -> Option<Duration> {
    i64::try_from(declared.as_millis())
        .ok()
        .filter(|&length| 0 < length)
        .map(|length| Duration::from_millis(length.unsigned_abs()))
}

// lofty reads an ID3v2 recording id only from its UFID frame, while taggers also
// write it as a TXXX frame, which lofty keeps aside in the tag's own frames.
fn id3_user_text_recording(tagged: &mut TaggedFile) -> Option<MbId> {
    let id3 = Id3v2Tag::from(tagged.remove(TagType::Id3v2)?);
    id3.get_user_text(ID3_RECORDING_DESCRIPTION)
        .and_then(|raw| MbId::try_from(raw).ok())
}

fn audio_tier(
    file_type: FileType,
    bit_depth: Option<u8>,
    bitrate_kbps: Option<u32>,
) -> QualityTier {
    let format = match file_type {
        FileType::Flac => Some(AudioFormat::Flac),
        FileType::Wav => Some(AudioFormat::Wav),
        FileType::Mp4 => Some(AudioFormat::Mp4),
        FileType::Aac => Some(AudioFormat::Aac),
        FileType::Mpeg => Some(AudioFormat::Mp3),
        FileType::Vorbis => Some(AudioFormat::Vorbis),
        FileType::Opus => Some(AudioFormat::Opus),
        _ => None,
    };
    format.map_or(QualityTier::AudioOther, |format| {
        format.tier(AudioAttributes {
            bitrate_kbps,
            bit_depth: bit_depth.map(u32::from),
            sample_rate_hz: None,
            length_secs: None,
        })
    })
}

/// One reading of a file-name token as the file's place on its album.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NameReading {
    /// The disc the token names, when it names one.
    pub disc: Option<u16>,
    /// The track the token names.
    pub track: u16,
    /// Whether the token leads the name or follows a ` - `, so it places the
    /// file even when the album has no track there ([`FilePlacement::slot`]).
    pub leads: bool,
}

/// Every reading of a file *stem* (name without extension) as its place.
///
/// In name order, each a `(disc, track)`: `1-06`, `0101`, `Artist - Album - 02 -
/// 23 - Title`, `06 Title`, and `10-artist_title` opening the name; none for a
/// name without such a number (`Karma Police`).
#[must_use]
pub fn parse_track_filename(stem: &str) -> Vec<NameReading> {
    stem_readings(stem)
        .into_iter()
        .map(|read| read.reading)
        .collect()
}

/// The title the name `stem` gives after its first leading number naming
/// `slot`'s track and disc (`Johnson` in `Kruder & Dorfmeister - 1995 - 01 -
/// Johnson`); `None` when no such number leads the name or nothing follows it.
pub(crate) fn name_title(stem: &str, slot: FileSlot) -> Option<&str> {
    stem_readings(stem)
        .into_iter()
        .find(|read| {
            read.reading.leads
                && Some(read.reading.track) == slot.track
                && read.reading.disc.is_none_or(|disc| disc == slot.disc)
        })
        .map(|read| {
            read.after
                .trim_start_matches(|ch: char| ch.is_whitespace() || NAME_TITLE_LEADS.contains(&ch))
                .trim_end()
        })
        .filter(|title| !title.is_empty())
}

struct NameToken<'stem> {
    raw: &'stem str,
    // The stem from this token on.
    tail: &'stem str,
}

impl NameToken<'_> {
    fn is_dash(&self) -> bool {
        self.raw == FIELD_SEPARATOR
    }

    fn field_number(&self) -> Option<u16> {
        (self.raw.len() <= TRACK_NUMBER_MAX_DIGITS)
            .then_some(self.raw)
            .and_then(parse_u16)
    }
}

struct NumberRead {
    reading: NameReading,
    length: usize,
}

struct StemReading<'stem> {
    reading: NameReading,
    after: &'stem str,
}

fn stem_readings(stem: &str) -> Vec<StemReading<'_>> {
    let tokens: Vec<NameToken<'_>> = name_tokens(stem).collect();
    // Found once: a peer's name has any length, and fields counted anew at each
    // token would cost its square.
    let pairs_after = tokens
        .iter()
        .enumerate()
        .filter_map(|(at, token)| token.is_dash().then_some(at))
        .nth(FIELDS_BEFORE_PAIR - 1);
    let read_at = |at: usize| {
        let token = tokens.get(at)?;
        let leads = at == 0 || tokens[at - 1].is_dash();
        let pair = (leads && pairs_after.is_some_and(|dash| dash < at))
            .then(|| field_pair(&tokens[at..]))
            .flatten();
        Some(pair.map_or_else(
            || {
                let read = (!token.is_dash())
                    .then(|| token_reading(token, leads))
                    .flatten()
                    .or_else(|| (at == 0).then(|| scene_number(token)).flatten());
                (read, at + 1)
            },
            |pair| (Some(pair), at + FIELD_PAIR_TOKENS),
        ))
    };
    std::iter::successors(read_at(0), |(_, next)| read_at(*next))
        .filter_map(|(read, _)| read)
        .collect()
}

fn field_pair<'stem>(tokens: &[NameToken<'stem>]) -> Option<StemReading<'stem>> {
    match tokens {
        [disc, between, track, after, _title, ..] if between.is_dash() && after.is_dash() => disc
            .field_number()
            .zip(track.field_number())
            .map(|(disc_number, track_number)| StemReading {
                reading: NameReading {
                    disc: Some(disc_number),
                    track: track_number,
                    leads: true,
                },
                after: &track.tail[track.raw.len()..],
            }),
        _ => None,
    }
}

fn name_tokens(stem: &str) -> impl Iterator<Item = NameToken<'_>> {
    let is_separator = |ch: char| ch.is_whitespace() || ch == '_';
    let mut rest = stem;
    std::iter::from_fn(move || {
        let tail = rest.trim_start_matches(is_separator);
        let end = tail.find(is_separator).unwrap_or(tail.len());
        rest = &tail[end..];
        (!tail.is_empty()).then(|| NameToken {
            raw: &tail[..end],
            tail,
        })
    })
}

fn token_reading<'stem>(token: &NameToken<'stem>, leads: bool) -> Option<StemReading<'stem>> {
    let numbered = token.raw.trim_matches(NAME_BRACKETS);
    let start = token.raw.len() - token.raw.trim_start_matches(NAME_BRACKETS).len();
    let number = numbered.split('.').next().unwrap_or_default();
    let read = split_disc_track(numbered, leads)
        .or_else(|| four_digits(number))
        .or_else(|| leading_number(number, leads))?;
    Some(StemReading {
        reading: read.reading,
        after: &token.tail[start + read.length..],
    })
}

fn scene_number<'stem>(token: &NameToken<'stem>) -> Option<StemReading<'stem>> {
    let (digits, rest) = token.raw.split_at_checked(SCENE_NUMBER_DIGITS)?;
    let mut after_digits = rest.chars();
    let glued = after_digits.next() == Some(SCENE_NUMBER_SEPARATOR)
        && after_digits.next().is_some_and(char::is_alphabetic);
    parse_u16(digits)
        .filter(|_track| glued)
        .map(|track| StemReading {
            reading: NameReading {
                disc: None,
                track,
                leads: true,
            },
            after: &token.tail[SCENE_NUMBER_DIGITS..],
        })
}

/// A file's place on its album, as [`FilePlacement::slot`] settles it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileSlot {
    /// The disc: the tag's, else the file name's, else the enclosing `Disc N`
    /// folder's, else `1`.
    pub disc: u16,
    /// The track: the tag's, else the file name's; `None` when neither names
    /// one.
    pub track: Option<u16>,
}

/// Where a file's name and enclosing folder place it on its album, read before
/// the album is known; [`Self::slot`] settles it against the album's tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePlacement {
    readings: Vec<NameReading>,
    folder_disc: Option<u16>,
}

impl FilePlacement {
    /// The placement of the file at `path`, whose name without its extension is
    /// `stem`.
    #[must_use]
    pub fn read(path: &Path, stem: &str) -> Self {
        Self {
            readings: parse_track_filename(stem),
            folder_disc: disc_from_folder(path),
        }
    }

    /// The file's disc and track on an album holding a track at exactly the
    /// slots `has_slot` accepts. Tags outrank the name: disc is tag > name >
    /// enclosing `Disc N` folder > `1`, track is tag > name, and `None` when
    /// neither names one. A reading naming a disc other than the disc tag's is
    /// set aside; of the rest, the name's reading is the first that, under the
    /// tags, names a slot the album has; else the first that
    /// [leads](NameReading::leads) the name.
    pub fn slot<F>(&self, tags: &MusicTags, has_slot: F) -> FileSlot
    where
        F: Fn(u16, u16) -> bool,
    {
        let place = |reading: Option<&NameReading>| FileSlot {
            disc: tags
                .disc
                .or_else(|| reading.and_then(|reading| reading.disc))
                .or(self.folder_disc)
                .unwrap_or(1),
            track: tags.track.or_else(|| reading.map(|reading| reading.track)),
        };
        let readings = || {
            self.readings.iter().filter(|reading| {
                tags.disc
                    .zip(reading.disc)
                    .is_none_or(|(tagged, named)| tagged == named)
            })
        };
        readings()
            .map(|reading| place(Some(reading)))
            .find(|slot| slot.track.is_some_and(|track| has_slot(slot.disc, track)))
            .unwrap_or_else(|| place(readings().find(|reading| reading.leads)))
    }
}

/// Derive the disc number from an enclosing disc folder of `path` (`Disc 2`,
/// `CD1`, `Disc 2 - Title`), the nearest one when several enclose it.
#[must_use]
pub fn disc_from_folder(path: &Path) -> Option<u16> {
    path.ancestors()
        .skip(1)
        .filter_map(|dir| dir.file_name().and_then(|name| name.to_str()))
        .find_map(cider_core::disc_folder_number)
}

fn split_disc_track(token: &str, leads: bool) -> Option<NumberRead> {
    let (disc_raw, rest) = token.split_once(['-', '.'])?;
    let track_raw = rest.split('.').next().unwrap_or_default();
    let disc = parse_u16(disc_raw)?;
    let track = parse_u16(track_raw)?;
    Some(NumberRead {
        reading: NameReading {
            disc: Some(disc),
            track,
            leads,
        },
        length: token.len() - rest.len() + track_raw.len(),
    })
}

// A year reads as `DDTT` too, so it never leads.
fn four_digits(number: &str) -> Option<NumberRead> {
    let disc = parse_u16(number.get(..2)?)?;
    let track = parse_u16(number.get(2..)?)?;
    (number.len() == 4).then_some(NumberRead {
        reading: NameReading {
            disc: Some(disc),
            track,
            leads: false,
        },
        length: number.len(),
    })
}

fn leading_number(number: &str, leads: bool) -> Option<NumberRead> {
    let track = parse_u16(number).filter(|_| leads && number.len() <= TRACK_NUMBER_MAX_DIGITS)?;
    Some(NumberRead {
        reading: NameReading {
            disc: None,
            track,
            leads,
        },
        length: number.len(),
    })
}

fn parse_u16(token: &str) -> Option<u16> {
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    token.parse::<u16>().ok()
}

pub(super) fn capped_tag(value: &str) -> String {
    value[..value.floor_char_boundary(MAX_TAG_BYTES)].to_owned()
}

#[cfg(test)]
mod test;
