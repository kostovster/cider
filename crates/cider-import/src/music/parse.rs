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
    let Ok(mut tagged) = read_tagged_blocking(path) else {
        return MusicTags::default();
    };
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
    let read_at = |at: usize| {
        let token = tokens.get(at)?;
        let leads = at == 0 || tokens[at - 1].is_dash();
        Some(field_pair(&tokens, at, leads).map_or_else(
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

fn field_pair<'stem>(
    tokens: &[NameToken<'stem>],
    at: usize,
    leads: bool,
) -> Option<StemReading<'stem>> {
    let fields_before = tokens[..at].iter().filter(|field| field.is_dash()).count();
    match tokens.get(at..) {
        Some([disc, between, track, after, _title, ..])
            if leads
                && fields_before >= FIELDS_BEFORE_PAIR
                && between.is_dash()
                && after.is_dash() =>
        {
            disc.field_number()
                .zip(track.field_number())
                .map(|(disc_number, track_number)| StemReading {
                    reading: NameReading {
                        disc: Some(disc_number),
                        track: track_number,
                        leads: true,
                    },
                    after: &track.tail[track.raw.len()..],
                })
        }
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

fn capped_tag(value: &str) -> String {
    value[..value.floor_char_boundary(MAX_TAG_BYTES)].to_owned()
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::path::Path;
    use std::time::Duration;

    use cider_core::{MbId, QualityTier, Track};
    use cider_test_support::media_files;
    use lofty::file::FileType;

    use super::{
        FilePlacement, FileSlot, MAX_TAG_BYTES, MusicTags, audio_tier, disc_from_folder,
        name_title, parse_track_filename, read_tags, read_tags_and_size, stream_length,
    };

    #[tokio::test]
    async fn an_untagged_flac_classifies_as_flac() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("01 Untagged.flac");
        std::fs::write(&path, media_files::bare_flac()).expect("write minimal flac");

        let tags = read_tags(&path).await.expect("read");

        assert_eq!(
            MusicTags {
                quality: Some(QualityTier::Flac),
                audio: tags.audio,
                ..MusicTags::default()
            },
            tags,
            "the stream format classifies a file that carries no tag",
        );
    }

    #[tokio::test]
    async fn an_untagged_file_keeps_its_stream_length() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("10 - Jazz Potato.flac");
        let flac = media_files::flac(Duration::from_secs(365), 16, 44_100).expect("a FLAC stream");
        std::fs::write(&path, flac).expect("write the flac");

        let tags = read_tags(&path).await.expect("read");

        assert_eq!(
            MusicTags {
                duration: Some(Duration::from_secs(365)),
                quality: Some(QualityTier::Flac),
                audio: tags.audio,
                ..MusicTags::default()
            },
            tags,
            "the length the stream states is read though the file carries no tag",
        );
    }

    #[tokio::test]
    async fn a_file_reports_its_streams_bit_depth_and_sample_rate() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("01 Untagged.flac");
        let flac = media_files::flac(Duration::from_secs(1), 24, 44_100).expect("a FLAC stream");
        std::fs::write(&path, flac).expect("write the flac");

        let audio = read_tags(&path).await.expect("read").audio;

        assert_eq!(
            (Some(24), Some(44_100)),
            (
                audio.and_then(|audio| audio.bit_depth),
                audio.and_then(|audio| audio.sample_rate_hz),
            ),
            "the STREAMINFO block's 24 bits at 44.1 kHz are read",
        );
    }

    // A tagged FLAC whose STREAMINFO declares `samples` at 44.1 kHz.
    fn tagged_flac_of(path: &Path, samples: u64) {
        use lofty::config::WriteOptions;
        use lofty::prelude::{Accessor as _, TagExt as _};
        use lofty::tag::{Tag, TagType};
        let mut flac = media_files::bare_flac();
        let packed: u64 = (44_100 << 44) | (1 << 41) | (15 << 36) | samples;
        flac[18..26].copy_from_slice(&packed.to_be_bytes());
        std::fs::write(path, flac).expect("write flac");
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.set_title("Circles".to_owned());
        tag.save_to_path(path, WriteOptions::default())
            .expect("save flac tags");
    }

    #[tokio::test]
    async fn a_zero_length_stream_declares_no_length() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("05 Circles.flac");
        tagged_flac_of(&path, 0);

        let tags = read_tags(&path).await.expect("read");

        assert_eq!(Some("Circles"), tags.title.as_deref(), "the file is tagged");
        assert_eq!(None, tags.duration, "a zero length is unknown, never 0 ms");
    }

    #[tokio::test]
    async fn a_stream_length_off_the_millisecond_agrees_with_its_track_as_whole_milliseconds() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("05 Circles.flac");
        // 8,026,240 samples at 44.1 kHz run 182,000.907 ms.
        tagged_flac_of(&path, 8_026_240);
        let track = Track {
            id: 7,
            album_id: 1,
            mb_id: None,
            disc_number: 1,
            track_number: 5,
            title: "Circles".to_owned(),
            duration_ms: Some(180_000),
        };

        let tags = read_tags(&path).await.expect("read");

        assert_eq!(
            Some(Duration::from_secs(182)),
            tags.duration,
            "182,000.907 ms reads as 182,000 ms"
        );
        assert_eq!(
            Some(true),
            crate::music::length_matches(tags.duration, &track),
            "2000 ms apart in whole milliseconds, though 2000.907 ms in samples",
        );
    }

    #[test]
    fn a_declared_length_is_cut_to_the_whole_millisecond() {
        assert_eq!(
            Some(Duration::from_secs(182)),
            stream_length(Duration::from_micros(182_000_900)),
            "182,000.9 ms is cut to 182,000 ms"
        );
        assert_eq!(
            None,
            stream_length(Duration::ZERO),
            "a zero length is unknown"
        );
        assert_eq!(
            None,
            stream_length(Duration::from_micros(999)),
            "so is one under a millisecond"
        );
    }

    #[tokio::test]
    async fn a_128_kbps_mp3_classifies_below_mp3_320() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("01 Untagged.mp3");
        std::fs::write(&path, media_files::bare_mp3()).expect("write minimal mp3");

        assert_eq!(
            Some(QualityTier::Mp3_V0),
            read_tags(&path).await.expect("read").quality,
            "an MPEG stream under 320 kbps is never recorded as 320",
        );
    }

    // An ID3v2.4 tag holding each `(id, text)` frame as UTF-8 text.
    fn id3v24(frames: &[(&str, &[u8])]) -> Vec<u8> {
        let synchsafe = |len: usize| {
            let len = u32::try_from(len).expect("a short tag");
            [21, 14, 7, 0].map(|shift| u8::try_from((len >> shift) & 0x7f).expect("seven bits"))
        };
        let body: Vec<u8> = frames
            .iter()
            .flat_map(|(id, text)| {
                let content = [&[3_u8][..], text].concat();
                [id.as_bytes(), &synchsafe(content.len()), &[0, 0], &content].concat()
            })
            .collect();
        [b"ID3".as_slice(), &[4, 0, 0], &synchsafe(body.len()), &body].concat()
    }

    #[tokio::test]
    async fn an_mp3_whose_date_tag_does_not_parse_still_reads() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let tag = id3v24(&[("TIT2", b"Rising"), ("TDRC", b"2019\x002019")]);
        let whole = dir.path().join("01 Rising.mp3");
        let stream = media_files::mp3(Duration::from_secs(200), 320, 0).expect("an MP3 stream");
        std::fs::write(&whole, [tag.as_slice(), &stream].concat()).expect("write the mp3");
        let cut = dir.path().join("02 Rising.mp3");
        std::fs::write(&cut, &tag).expect("write the tag alone");

        let whole_tags = read_tags(&whole).await.expect("read");
        let cut_tags = read_tags(&cut).await.expect("read");

        assert_eq!(
            (
                true,
                MusicTags {
                    title: Some("Rising".to_owned()),
                    quality: Some(QualityTier::Mp3_320),
                    duration: whole_tags.duration,
                    audio: whole_tags.audio,
                    ..MusicTags::default()
                },
                MusicTags::default(),
            ),
            (whole_tags.duration.is_some(), whole_tags, cut_tags),
            "a date tag holding the year twice drops only that tag, while a tag with no stream \
             after it still reads as nothing",
        );
    }

    #[tokio::test]
    async fn read_tags_reads_the_files_release_group() {
        use lofty::config::WriteOptions;
        use lofty::prelude::TagExt as _;
        use lofty::tag::{ItemKey, Tag, TagType};
        const RELEASE_GROUP: &str = "dbb8eb62-553c-4c5a-9133-5a301816adbb";
        let dir = tempfile::TempDir::new().expect("tempdir");
        let tagged = dir.path().join("01 Turn It Up.flac");
        let untagged = dir.path().join("02 Untagged.flac");
        std::fs::write(&tagged, media_files::bare_flac()).expect("write minimal flac");
        std::fs::write(&untagged, media_files::bare_flac()).expect("write minimal flac");
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.insert_text(ItemKey::MusicBrainzReleaseGroupId, RELEASE_GROUP.to_owned());
        tag.save_to_path(&tagged, WriteOptions::default())
            .expect("save flac tags");

        assert_eq!(
            (
                Some(MbId::try_from(RELEASE_GROUP).expect("a valid mbid")),
                None
            ),
            (
                read_tags(&tagged)
                    .await
                    .expect("the tagged file's tags read")
                    .album_release_group_mbid,
                read_tags(&untagged)
                    .await
                    .expect("the untagged file's tags read")
                    .album_release_group_mbid,
            ),
            "the tagged file names its release group and the untagged one none",
        );
    }

    #[tokio::test]
    async fn read_tags_reads_the_musicbrainz_release_id() {
        use lofty::config::WriteOptions;
        use lofty::id3::v2::Id3v2Tag;
        use lofty::prelude::TagExt as _;
        use lofty::tag::{ItemKey, Tag, TagType};
        const RELEASE: &str = "24036e7c-ef22-40db-a688-d30f2b9f4b44";
        let dir = tempfile::TempDir::new().expect("a temp dir is created");
        let flac = dir.path().join("01 Devil.flac");
        let mp3 = dir.path().join("02 Devil.mp3");
        let m4a = dir.path().join("03 Devil.m4a");
        std::fs::write(&flac, media_files::bare_flac()).expect("the flac container is written");
        std::fs::write(&mp3, media_files::bare_mp3()).expect("the mp3 frames are written");
        std::fs::write(&m4a, media_files::SILENT_M4A).expect("the m4a container is written");
        for (path, tag_type) in [(&flac, TagType::VorbisComments), (&m4a, TagType::Mp4Ilst)] {
            let mut tag = Tag::new(tag_type);
            tag.insert_text(ItemKey::MusicBrainzReleaseId, RELEASE.to_owned());
            tag.save_to_path(path, WriteOptions::default())
                .expect("the release tag is saved");
        }
        let mut id3 = Id3v2Tag::new();
        id3.insert_user_text("MusicBrainz Album Id".to_owned(), RELEASE.to_owned());
        id3.save_to_path(&mp3, WriteOptions::default())
            .expect("the TXXX frame is saved");

        let mut read = Vec::new();
        for path in [&flac, &mp3, &m4a] {
            read.push(read_tags(path).await.expect("the tags read").release_mbid);
        }

        assert_eq!(
            vec![Some(MbId::try_from(RELEASE).expect("a valid mbid")); 3],
            read,
            "the Vorbis MUSICBRAINZ_ALBUMID, the ID3 TXXX \"MusicBrainz Album Id\" and the MP4 \
             \"----:com.apple.iTunes:MusicBrainz Album Id\" each name the release",
        );
    }

    #[tokio::test]
    async fn read_tags_reads_the_recording_id_an_mp3_names_in_a_txxx_frame() {
        use lofty::config::WriteOptions;
        use lofty::id3::v2::Id3v2Tag;
        use lofty::prelude::TagExt as _;
        const RECORDING: &str = "e2bf4b7b-0633-4b3d-ba0b-9b515b167c10";
        let dir = tempfile::TempDir::new().expect("a temp dir is created");
        let mp3 = dir.path().join("02 Lucy's Talking.mp3");
        std::fs::write(&mp3, media_files::bare_mp3()).expect("the mp3 frames are written");
        let mut id3 = Id3v2Tag::new();
        id3.insert_user_text("MusicBrainz Recording Id".to_owned(), RECORDING.to_owned());
        id3.save_to_path(&mp3, WriteOptions::default())
            .expect("the TXXX frame is saved");

        let read = read_tags(&mp3).await.expect("the tags read").recording_mbid;

        assert_eq!(
            Some(MbId::try_from(RECORDING).expect("a valid mbid")),
            read,
            "the ID3 TXXX \"MusicBrainz Recording Id\" names the file's recording",
        );
    }

    #[test]
    fn each_audio_format_takes_the_tier_the_scorer_gives_its_codec() {
        const LOSSLESS_BIT_DEPTH: Option<u8> = Some(16);
        assert_eq!(
            [
                QualityTier::Flac,
                QualityTier::Flac,
                QualityTier::AudioOther,
                QualityTier::AudioOther,
                QualityTier::AudioOther,
                QualityTier::Flac,
                QualityTier::Aac_256,
                QualityTier::Aac_256,
                QualityTier::Mp3_320,
                QualityTier::Mp3_320,
                QualityTier::Mp3_V0,
                QualityTier::Mp3_V0,
                QualityTier::Vorbis_High,
                QualityTier::Vorbis_High,
                QualityTier::AudioOther,
                QualityTier::AudioOther,
            ],
            [
                (FileType::Flac, LOSSLESS_BIT_DEPTH, None),
                (FileType::Wav, LOSSLESS_BIT_DEPTH, None),
                (FileType::Aiff, LOSSLESS_BIT_DEPTH, None),
                (FileType::Ape, LOSSLESS_BIT_DEPTH, None),
                (FileType::WavPack, LOSSLESS_BIT_DEPTH, None),
                (FileType::Mp4, LOSSLESS_BIT_DEPTH, None),
                (FileType::Mp4, None, None),
                (FileType::Aac, None, None),
                (FileType::Mpeg, None, Some(320)),
                (FileType::Mpeg, None, Some(319)),
                (FileType::Mpeg, None, Some(245)),
                (FileType::Mpeg, None, None),
                (FileType::Vorbis, None, None),
                (FileType::Opus, None, None),
                (FileType::Mpc, None, None),
                (FileType::Speex, None, None),
            ]
            .map(|(file_type, bit_depth, bitrate)| audio_tier(file_type, bit_depth, bitrate)),
            "FLAC, WAV and an MP4 declaring a bit depth (ALAC) are Flac, an MP4 without one \
             is AAC, an MPEG stream at 320 kbps (or truncated a kbps under) is Mp3_320 and \
             any other is Mp3_V0, and a format cider does not import is AudioOther",
        );
    }

    // The rescan ignores such a file (it tags no better than it stats, so it matches nothing); erroring here would abort the whole rescan, after its prunes had already been committed.
    #[tokio::test]
    async fn an_unstattable_file_reports_no_size_rather_than_failing() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let vanished = dir.path().join("gone.flac");

        let facts = read_tags_and_size(&vanished)
            .await
            .expect("a failed stat is not an error");

        assert_eq!(None, facts.size_bytes, "an unstattable file has no size");
        assert_eq!(
            MusicTags::default(),
            facts.tags,
            "an unreadable file also reads no tags",
        );
    }

    // An oversized tag costs bounded memory for as long as its download takes to resolve.
    #[tokio::test]
    async fn oversized_tag_strings_are_kept_only_to_the_byte_cap() {
        use lofty::config::WriteOptions;
        use lofty::prelude::{Accessor as _, TagExt as _};
        use lofty::tag::{ItemKey, Tag, TagType};
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("01 Huge.flac");
        // lofty tags only a real container.
        std::fs::write(&path, media_files::bare_flac()).expect("write minimal flac");
        let huge = format!("a{}", "\u{e9}".repeat(1_000));
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.set_track(1);
        tag.set_title(huge.clone());
        tag.set_artist(huge.clone());
        tag.set_album(huge.clone());
        tag.insert_text(ItemKey::AlbumArtist, huge.clone());
        tag.save_to_path(&path, WriteOptions::default())
            .expect("save flac tags");

        let facts = read_tags_and_size(&path).await.expect("read");

        let kept = format!("a{}", "\u{e9}".repeat((MAX_TAG_BYTES - 2) / 2));
        assert_eq!(
            MAX_TAG_BYTES - 1,
            kept.len(),
            "the cut backs off a split character"
        );
        assert_eq!(
            MusicTags {
                track: Some(1),
                title: Some(kept.clone()),
                artist: Some(kept.clone()),
                album_title: Some(kept.clone()),
                album_artist: Some(kept),
                quality: Some(QualityTier::Flac),
                audio: facts.tags.audio,
                ..MusicTags::default()
            },
            facts.tags,
            "every tag string is cut to the byte cap",
        );
    }

    #[tokio::test]
    async fn a_readable_file_reports_its_byte_size() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("track.flac");
        std::fs::write(&path, b"not really flac").expect("write fixture");

        let facts = read_tags_and_size(&path).await.expect("read");

        assert_eq!(Some(15), facts.size_bytes, "the file's real byte length");
        assert_eq!(
            MusicTags::default(),
            facts.tags,
            "a non-audio payload carries no tags, which is not an error",
        );
    }

    // The readings of `stem` as `(disc, track, leads)` triples.
    fn readings(stem: &str) -> Vec<(Option<u16>, u16, bool)> {
        parse_track_filename(stem)
            .into_iter()
            .map(|reading| (reading.disc, reading.track, reading.leads))
            .collect()
    }

    #[test]
    fn bare_leading_track_number() {
        assert_eq!(vec![(None, 6, true)], readings("06 Karma Police"));
        assert_eq!(vec![(None, 6, true)], readings("06 - Karma Police"));
        assert_eq!(vec![(None, 12, true)], readings("12.Exit Music"));
        assert_eq!(vec![(None, 3, true)], readings("[03] Glass Onion"));
    }

    #[test]
    fn explicit_disc_track_pair() {
        assert_eq!(vec![(Some(1), 6, true)], readings("1-06 Karma Police"));
        assert_eq!(vec![(Some(2), 3, true)], readings("02-03 - Glass Onion"));
        assert_eq!(vec![(Some(1), 6, true)], readings("01.06 Karma Police"));
    }

    #[test]
    fn a_disc_track_pair_a_dot_ends_is_still_a_pair() {
        assert_eq!(vec![(Some(1), 6, true)], readings("1-06. Karma Police"));
        assert_eq!(vec![(Some(1), 6, true)], readings("01-06.Karma Police"));
        assert_eq!(vec![(Some(1), 6, true)], readings("01.06.Karma Police"));
    }

    #[test]
    fn a_scene_name_reads_its_leading_two_digit_number() {
        let none = Vec::<(Option<u16>, u16, bool)>::new();
        assert_eq!(
            [
                vec![(None, 10, true)],
                vec![(None, 1, true)],
                none.clone(),
                none.clone(),
                none.clone(),
                none,
            ],
            [
                readings("10-r_and_c--hold_us_down_(faze_action_reggae_remix)-sb"),
                readings("01-artist-title-group"),
                readings("Artist - 10-title"),
                readings("100-title"),
                readings("1-title"),
                readings("10-2pac"),
            ],
            "two digits, a dash and a letter read as the track only at the start of a name",
        );
    }

    #[test]
    fn unnumbered_name_yields_nothing() {
        assert_eq!(
            Vec::<(Option<u16>, u16, bool)>::new(),
            readings("Karma Police")
        );
        assert_eq!(Vec::<(Option<u16>, u16, bool)>::new(), readings(""));
    }

    #[test]
    fn a_number_after_the_artist_leads_and_one_in_the_title_is_no_reading() {
        assert_eq!(
            vec![(None, 1, true)],
            readings("skeewiff - 01 Blue Monday 2")
        );
        assert_eq!(
            vec![(None, 3, true)],
            readings("Artist - Album - 03 - Title")
        );
        assert_eq!(Vec::<(Option<u16>, u16, bool)>::new(), readings("Song 2"));
    }

    #[test]
    fn two_number_fields_between_dashes_read_as_disc_and_track() {
        assert_eq!(
            vec![(Some(2), 23, true)],
            readings("Danny Byrd - Fast Soul Music - 02 - 23 - Soul Function")
        );
        assert_eq!(
            vec![(Some(1), 1, true)],
            readings("Chameleon - Points in Time 009 - 01 - 01 - Listen")
        );
        assert_eq!(
            vec![(None, 2, true), (None, 23, true)],
            readings("Artist - Album - 02 - 23"),
            "with no title field after them the two numbers stay tracks",
        );
        assert_eq!(
            vec![(None, 2, true), (None, 23, true)],
            readings("02 - 23 - Title"),
            "a number opening the name is no field between dashes",
        );
        assert_eq!(
            vec![(None, 7, true), (None, 1, true)],
            readings("Paul Kalkbrenner - 7 - 01 - Battery Park"),
            "with only the artist before them the first number is the album",
        );
    }

    #[test]
    fn the_documented_pair_example_reads_as_disc_and_track() {
        assert_eq!(
            vec![(Some(2), 23, true)],
            readings("Artist - Album - 02 - 23 - Title")
        );
    }

    #[test]
    fn four_digits_and_inner_pairs_are_read_but_do_not_lead() {
        assert_eq!(vec![(Some(1), 1, false)], readings("0101 Title"));
        assert_eq!(
            vec![(Some(19), 99, false), (None, 2, true)],
            readings("1999 - 02 Title")
        );
        assert_eq!(vec![(Some(20), 24, false)], readings("2024 Live Set"));
        assert_eq!(
            vec![(Some(2), 1, false)],
            readings("Orchestral Manoeuvres in the Dark_02-01_Bonus")
        );
    }

    fn placement(stem: &str) -> FilePlacement {
        FilePlacement::read(Path::new("/dl/Album/x.flac"), stem)
    }

    fn two_discs(disc: u16, track: u16) -> bool {
        matches!((disc, track), (1 | 2, 1..=3))
    }

    #[test]
    fn a_name_gives_the_title_after_the_leading_number_naming_the_slot() {
        let title_at = |stem: &'static str, disc: u16, track: u16| {
            name_title(
                stem,
                FileSlot {
                    disc,
                    track: Some(track),
                },
            )
        };
        for (stem, disc, track, title) in [
            (
                "Kruder & Dorfmeister - 1995 - 01 - Johnson",
                1,
                1,
                Some("Johnson"),
            ),
            ("01 - Samba", 1, 1, Some("Samba")),
            ("22 - What's Goin' On", 1, 22, Some("What's Goin' On")),
            ("12.Exit Music", 1, 12, Some("Exit Music")),
            ("[03] Glass Onion", 1, 3, Some("Glass Onion")),
            ("1-06 Karma Police", 1, 6, Some("Karma Police")),
            ("01.06.Karma Police", 1, 6, Some("Karma Police")),
            ("02-03 - Glass Onion", 2, 3, Some("Glass Onion")),
            ("02-03 - Glass Onion", 1, 3, None),
            ("Artist - Album - 02 - 23 - Title", 2, 23, Some("Title")),
            ("Artist - Album - 02 - 23 - Title", 1, 2, None),
            ("01 - Samba", 1, 2, None),
            ("0101 Title", 1, 1, None),
            ("06", 1, 6, None),
            ("06 - ", 1, 6, None),
        ] {
            assert_eq!(
                title,
                title_at(stem, disc, track),
                "{stem:?} gives the title {title:?} at {disc}-{track}",
            );
        }
    }

    #[test]
    fn a_year_the_album_does_not_confirm_yields_to_a_later_leading_number() {
        assert_eq!(
            FileSlot {
                disc: 1,
                track: Some(2)
            },
            placement("1999 - 02 Title").slot(&MusicTags::default(), two_discs),
            "a year is not disc 19 track 99",
        );
    }

    #[test]
    fn four_digits_the_album_confirms_place_the_file() {
        assert_eq!(
            FileSlot {
                disc: 2,
                track: Some(1)
            },
            placement("0201 Title").slot(&MusicTags::default(), two_discs),
            "0201 is disc 2 track 1",
        );
    }

    #[test]
    fn an_unconfirmed_year_places_nothing() {
        assert_eq!(
            FileSlot {
                disc: 1,
                track: None
            },
            placement("2024 Live Set").slot(&MusicTags::default(), two_discs),
            "a year never leads, so it is no fallback",
        );
    }

    #[test]
    fn a_leading_number_the_album_lacks_still_places_the_file() {
        assert_eq!(
            FileSlot {
                disc: 1,
                track: Some(13)
            },
            placement("skeewiff - 13 Title").slot(&MusicTags::default(), two_discs),
            "the first leading reading is the fallback",
        );
    }

    #[test]
    fn an_untagged_file_named_by_disc_and_track_fields_takes_that_slot() {
        let two_long_discs = |disc: u16, track: u16| matches!((disc, track), (1 | 2, 1..=30));
        assert_eq!(
            FileSlot {
                disc: 2,
                track: Some(23)
            },
            placement("Danny Byrd - Fast Soul Music - 02 - 23 - Soul Function")
                .slot(&MusicTags::default(), two_long_discs),
            "the fields name disc 2 track 23, not track 2",
        );
    }

    #[test]
    fn an_album_named_by_a_number_is_no_disc() {
        let track_one = MusicTags {
            track: Some(1),
            ..MusicTags::default()
        };
        let one_disc = |disc: u16, track: u16| disc == 1 && (1..=12).contains(&track);
        assert_eq!(
            FileSlot {
                disc: 1,
                track: Some(1)
            },
            placement("Paul Kalkbrenner - 7 - 01 - Battery Park").slot(&track_one, one_disc),
            "the album `7` names no disc 7",
        );
    }

    #[test]
    fn an_inner_pair_names_the_disc_the_tags_leave_out() {
        let track_one = MusicTags {
            track: Some(1),
            ..MusicTags::default()
        };
        assert_eq!(
            FileSlot {
                disc: 2,
                track: Some(1)
            },
            placement("Artist_02-01_Bonus").slot(&track_one, two_discs),
            "the tag names track 1 and the name disc 2",
        );
    }

    #[test]
    fn the_disc_tag_outranks_a_name_naming_another_disc() {
        let disc_one = MusicTags {
            disc: Some(1),
            ..MusicTags::default()
        };
        assert_eq!(
            FileSlot {
                disc: 1,
                track: None
            },
            placement("0201 Title").slot(&disc_one, two_discs),
            "the name's disc 2 reading is set aside, so no track is named",
        );
    }

    // The reading's disc 20 contradicts the tag, so the later ` - 01` places the file.
    #[test]
    fn a_reading_whose_disc_the_tag_contradicts_is_set_aside() {
        let one_disc = |disc: u16, track: u16| disc == 1 && (1..=5).contains(&track);
        let disc_one = MusicTags {
            disc: Some(1),
            ..MusicTags::default()
        };
        assert_eq!(
            FileSlot {
                disc: 1,
                track: Some(1)
            },
            placement("Artist - 2003 - Album - 01 - Title").slot(&disc_one, one_disc)
        );
    }

    #[test]
    fn disc_from_disc_n_folder() {
        let path = Path::new("/dl/Album/Disc 2/06 - Track.flac");
        assert_eq!(Some(2), disc_from_folder(path));
    }

    #[test]
    fn disc_from_cd_n_folder_case_insensitive() {
        assert_eq!(
            Some(3),
            disc_from_folder(Path::new("/dl/Album/CD 3/06.flac"))
        );
        assert_eq!(
            Some(1),
            disc_from_folder(Path::new("/dl/Album/disc.1/06.flac"))
        );
    }

    #[test]
    fn disc_from_a_disc_folder_written_without_a_space() {
        for (folder, disc) in [("CD1", 1), ("cd02", 2), ("Disc3", 3), ("Disk4", 4)] {
            assert_eq!(
                Some(disc),
                disc_from_folder(&Path::new("/dl/Album").join(folder).join("06.flac")),
                "{folder}",
            );
        }
    }

    #[test]
    fn disc_from_disc_n_with_title() {
        assert_eq!(
            Some(2),
            disc_from_folder(Path::new("/dl/Album/Disc 2 - The Second/06.flac"))
        );
    }

    #[test]
    fn no_disc_folder_yields_none() {
        assert_eq!(
            None,
            disc_from_folder(Path::new("/dl/Album/06 - Track.flac"))
        );
    }
}
