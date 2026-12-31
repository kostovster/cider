//! Minimal media files: containers whose stated length a length reader can
//! read, audio a decoder can read, and tagged audio files; and the stand-ins for
//! the programs that read them.

use std::fs;
use std::num::TryFromIntError;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lofty::config::WriteOptions;
use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
use lofty::tag::{Tag, TagType};

/// An MP4 file of AAC silence, 50 ms at 8 kHz mono, as an encoder wrote it.
pub const SILENT_M4A: &[u8] = include_bytes!("../fixtures/audio/silence.m4a");

/// An Ogg file of Opus silence, 50 ms mono, as an encoder wrote it.
pub const SILENT_OPUS: &[u8] = include_bytes!("../fixtures/audio/silence.opus");

/// A Matroska file of black video, 100 minutes long, as an encoder wrote it.
pub const FILM_MKV: &[u8] = include_bytes!("../fixtures/video/film.mkv");

/// A Matroska file of black video, 6 minutes long, as an encoder wrote it.
pub const SHORT_MKV: &[u8] = include_bytes!("../fixtures/video/short.mkv");

/// An MP4 file of black video and FLAC silence, 100 minutes long, as an encoder
/// wrote it.
pub const FILM_MP4: &[u8] = include_bytes!("../fixtures/video/film.mp4");

/// An MP4 file of black video, 100 minutes long, written as a fragment per key
/// frame; its movie header states the first fragment's 10 minutes.
pub const FRAGMENT_PER_KEY_MP4: &[u8] = include_bytes!("../fixtures/video/fragment-per-key.mp4");

/// An MP4 file of black video, 100 minutes long, written as a fragment per 20
/// minutes; its movie header states the first fragment's.
pub const FRAGMENT_PER_TIME_MP4: &[u8] = include_bytes!("../fixtures/video/fragment-per-time.mp4");

/// A stand-in for the `ciderd` binary asked for a video file's length: it
/// answers as the [`LengthAnswer`] the file ends with says, and 100 minutes for
/// any other file.
pub const LENGTH_CHILD: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/fixtures/media-length-child.sh"
);

const MEDIA_TOOLS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/media-tools");

const TIMESCALE_PER_SECOND: u32 = 1_000;
const NOTES_PER_SECOND: u32 = 5;
const SOUND_HANDLER: [u8; 4] = *b"soun";
const VIDEO_HANDLER: [u8; 4] = *b"vide";
const BRAND: [u8; 4] = *b"isom";
const UNDETERMINED_LANGUAGE: [u8; 2] = [0x55, 0xc4];
const ATOM_HEADER_LEN: usize = 8;
const EBML: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];
const DOC_TYPE: [u8; 2] = [0x42, 0x82];
const DOC_TYPE_VERSION: [u8; 2] = [0x42, 0x87];
const DOC_TYPE_READ_VERSION: [u8; 2] = [0x42, 0x85];
const SEGMENT: [u8; 4] = [0x18, 0x53, 0x80, 0x67];
const SEGMENT_INFO: [u8; 4] = [0x15, 0x49, 0xA9, 0x66];
const TIMESTAMP_SCALE: [u8; 3] = [0x2A, 0xD7, 0xB1];
const DURATION: [u8; 2] = [0x44, 0x89];
const MUXING_APP: [u8; 2] = [0x4D, 0x80];
const WRITING_APP: [u8; 2] = [0x57, 0x41];
const TRACKS: [u8; 4] = [0x16, 0x54, 0xAE, 0x6B];
const TRACK_ENTRY: [u8; 1] = [0xAE];
const TRACK_NUMBER: [u8; 1] = [0xD7];
const TRACK_UID: [u8; 2] = [0x73, 0xC5];
const TRACK_TYPE: [u8; 1] = [0x83];
const CODEC_ID: [u8; 1] = [0x86];
const CLUSTER: [u8; 4] = [0x1F, 0x43, 0xB6, 0x75];
const CLUSTER_TIMESTAMP: [u8; 1] = [0xE7];
const VIDEO_TRACK: u64 = 1;
const MILLIS_PER_SECOND: u32 = 1_000;
const NANOS_PER_MILLI: u64 = 1_000_000;
// An EBML size written in eight bytes: a marker byte, then seven of length.
const SIZE_MARKER: u8 = 0x01;
const SIZE_BYTES: usize = 7;
const STREAMINFO_LEN: usize = 34;
// An MPEG-1 layer III frame at 128 kbps and 44.1 kHz, no CRC: its header, then
// 413 bytes, the first 32 of them side information.
const MP3_HEADER: [u8; 4] = [0xFF, 0xFB, 0x90, 0x00];
const MP3_PAYLOAD_LEN: usize = 413;
const MP3_SIDE_INFO_END: usize = 36;
const MP3_RATE: u128 = 44_100;
const MP3_FRAME_SAMPLES: u128 = 1_152;
const XING_FRAMES_AND_BYTES: [u8; 4] = [0, 0, 0, 3];
// An MPEG-2 layer III frame at 48 kbps and 16 kHz, one channel, no CRC.
const SOUND_FRAME_HEADER: [u8; 4] = [0xFF, 0xF3, 0x68, 0xC4];
const SOUND_FRAME_LEN: usize = 216;
const RIFF: [u8; 4] = *b"RIFF";
const WAVE_FORMAT: [u8; 8] = *b"WAVEfmt ";
const WAVE_DATA: [u8; 4] = *b"data";
// The header bytes a RIFF size counts besides the data: "WAVE", the format
// chunk and the data chunk's header.
const WAVE_HEADER_LEN: u64 = 36;
const PCM_FORMAT_LEN: u32 = 16;
const PCM_FORMAT: u16 = 1;
const PCM_BITS: u16 = 16;
const BITS_PER_BYTE: u16 = 8;
const PCM_BYTES: u16 = PCM_BITS / BITS_PER_BYTE;
const TAGGED_FLAC_BITS: u8 = 16;
const TAGGED_FLAC_RATE: u32 = 44_100;

/// The tags a tagged audio file carries; an absent one is not written.
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioTags<'tags> {
    pub disc: Option<u32>,
    pub track: Option<u32>,
    pub title: Option<&'tags str>,
    pub artist: Option<&'tags str>,
    pub album: Option<&'tags str>,
    pub album_artist: Option<&'tags str>,
    pub genre: Option<&'tags str>,
    /// The MusicBrainz release id.
    pub release: Option<&'tags str>,
    /// The MusicBrainz release-group id.
    pub release_group: Option<&'tags str>,
    /// The MusicBrainz recording id.
    pub recording: Option<&'tags str>,
}

/// What [`LENGTH_CHILD`] does when it is asked for a file's length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LengthAnswer {
    Stated(Duration),
    /// The file states no length.
    Unstated,
    /// The answer is no length.
    Garbled,
    /// The reader panics on the file.
    Panics,
    /// The file's bytes do not read; the child adds a line to `<file>.asked`.
    Fails,
    /// No answer comes; the child leaves `<file>.hangs` once it runs.
    Hangs,
}

impl LengthAnswer {
    /// The end of a file that gets this answer.
    #[must_use]
    pub fn file_end(self) -> String {
        let said = match self {
            Self::Stated(length) => length.as_millis().to_string(),
            Self::Unstated => String::new(),
            Self::Garbled => "garbled".to_owned(),
            Self::Panics => "panic".to_owned(),
            Self::Fails => "failure".to_owned(),
            Self::Hangs => "hang".to_owned(),
        };
        format!("length={said}")
    }
}

/// The folder of the stand-ins for `ffprobe` and `ffmpeg`.
///
/// Asked about `<video>` they print the file named after it with
/// `.ffprobe.json`, `.frames.json`, `.srt.out`, `.captions.out`, `.mp3.out` or
/// `.pauses.out` added, and fail where it is missing. While `<video>.hangs` lies
/// there they write their process id into it and give no answer; a
/// `<video>.asked` that lies there gets each of their arguments.
#[must_use]
pub fn media_tools() -> PathBuf {
    PathBuf::from(MEDIA_TOOLS)
}

/// `frames` frames of an MP3 as a video's sound is written: 216 bytes and 36 ms
/// each. No decoder reads them; each holds its number, from 0, as `#000042`.
#[must_use]
pub fn numbered_sound(frames: usize) -> Vec<u8> {
    (0..frames)
        .flat_map(|number| {
            let mut frame = [SOUND_FRAME_HEADER.as_slice(), b"#"].concat();
            frame.extend(format!("{number:06}").bytes());
            frame.resize(SOUND_FRAME_LEN, b' ');
            frame
        })
        .collect()
}

/// An MP4 file whose one track is an audio track `length` long.
///
/// # Errors
/// When `length` in milliseconds does not fit 32 bits.
pub fn mp4_with_audio_track(length: Duration) -> Result<Vec<u8>, TryFromIntError> {
    mp4(SOUND_HANDLER, length)
}

/// An MP4 file whose one track is a video track `length` long, with no audio.
///
/// # Errors
/// When `length` in milliseconds does not fit 32 bits.
pub fn mp4_with_video_track_only(length: Duration) -> Result<Vec<u8>, TryFromIntError> {
    mp4(VIDEO_HANDLER, length)
}

/// A Matroska file stating `length` in its segment info, with one video track
/// and one empty cluster.
///
/// # Errors
/// When an element's length does not fit 64 bits.
pub fn mkv(length: Duration) -> Result<Vec<u8>, TryFromIntError> {
    let header = element(
        &EBML,
        &[
            element(&DOC_TYPE, b"matroska")?,
            element(&DOC_TYPE_VERSION, &4_u64.to_be_bytes())?,
            element(&DOC_TYPE_READ_VERSION, &2_u64.to_be_bytes())?,
        ]
        .concat(),
    )?;
    let millis = length.as_secs_f64() * f64::from(MILLIS_PER_SECOND);
    let info = element(
        &SEGMENT_INFO,
        &[
            element(&TIMESTAMP_SCALE, &NANOS_PER_MILLI.to_be_bytes())?,
            element(&DURATION, &millis.to_be_bytes())?,
            element(&MUXING_APP, b"cider")?,
            element(&WRITING_APP, b"cider")?,
        ]
        .concat(),
    )?;
    let track = element(
        &TRACK_ENTRY,
        &[
            element(&TRACK_NUMBER, &1_u64.to_be_bytes())?,
            element(&TRACK_UID, &1_u64.to_be_bytes())?,
            element(&TRACK_TYPE, &VIDEO_TRACK.to_be_bytes())?,
            element(&CODEC_ID, b"V_UNCOMPRESSED")?,
        ]
        .concat(),
    )?;
    let cluster = element(
        &CLUSTER,
        &element(&CLUSTER_TIMESTAMP, &0_u64.to_be_bytes())?,
    )?;
    let segment = element(
        &SEGMENT,
        &[info, element(&TRACKS, &track)?, cluster].concat(),
    )?;
    Ok([header, segment].concat())
}

/// A FLAC file of one STREAMINFO block (stereo, 1 to 32 `bits` a sample, at
/// `rate` Hz) stating `length`, with no audio frames; a zero `length` states
/// none.
///
/// # Errors
/// When `length` in samples does not fit 64 bits.
pub fn flac(length: Duration, bits: u8, rate: u32) -> Result<Vec<u8>, TryFromIntError> {
    let samples = u64::try_from(length.as_millis() * u128::from(rate) / 1_000)?;
    let packed =
        (u64::from(rate) << 44) | (1 << 41) | (u64::from(bits.strict_sub(1)) << 36) | samples;
    let mut streaminfo = [0; STREAMINFO_LEN];
    streaminfo[10..18].copy_from_slice(&packed.to_be_bytes());
    Ok(flac_header(&streaminfo))
}

/// A FLAC file of one zeroed STREAMINFO block, stating no length, rate, depth
/// or channels, with no audio frames.
#[must_use]
pub fn bare_flac() -> Vec<u8> {
    flac_header(&[0; STREAMINFO_LEN])
}

/// Three MPEG-1 layer III frames filled with `fill`, the first one's Xing
/// header stating a stream of `length` at `kbps`.
///
/// # Errors
/// When the stated frame count or byte size does not fit 32 bits.
pub fn mp3(length: Duration, kbps: u32, fill: u8) -> Result<Vec<u8>, TryFromIntError> {
    let millis = length.as_millis();
    let frames = u32::try_from(millis * MP3_RATE / (MP3_FRAME_SAMPLES * 1_000))?;
    let bytes = u32::try_from(millis * u128::from(kbps) / u128::from(BITS_PER_BYTE))?;
    let frame = mp3_frame(fill);
    let xing = [
        b"Xing".as_slice(),
        &XING_FRAMES_AND_BYTES,
        &frames.to_be_bytes(),
        &bytes.to_be_bytes(),
    ]
    .concat();
    let mut first = frame.clone();
    first[MP3_SIDE_INFO_END..MP3_SIDE_INFO_END.strict_add(xing.len())].copy_from_slice(&xing);
    Ok([first, frame.clone(), frame].concat())
}

/// Three silent MPEG-1 layer III frames at 128 kbps with no Xing header, about
/// 78 ms long.
#[must_use]
pub fn bare_mp3() -> Vec<u8> {
    mp3_frame(0).repeat(3)
}

/// A 16-bit PCM WAV file of `interleaved` samples, each within -1 to 1, at
/// `rate` Hz over `channels` channels.
///
/// # Errors
/// When the data or the byte rate does not fit 32 bits.
pub fn wav(rate: u32, channels: u16, interleaved: &[f64]) -> Result<Vec<u8>, TryFromIntError> {
    let data: Vec<u8> = interleaved
        .iter()
        .flat_map(|&sample| pcm(sample).to_le_bytes())
        .collect();
    let data_len = u32::try_from(data.len())?;
    let riff_len = u32::try_from(u64::from(data_len) + WAVE_HEADER_LEN)?;
    let frame = u16::try_from(u32::from(channels) * u32::from(PCM_BYTES))?;
    let byte_rate = u32::try_from(u64::from(rate) * u64::from(frame))?;
    Ok([
        RIFF.as_slice(),
        &riff_len.to_le_bytes(),
        &WAVE_FORMAT,
        &PCM_FORMAT_LEN.to_le_bytes(),
        &PCM_FORMAT.to_le_bytes(),
        &channels.to_le_bytes(),
        &rate.to_le_bytes(),
        &byte_rate.to_le_bytes(),
        &frame.to_le_bytes(),
        &PCM_BITS.to_le_bytes(),
        &WAVE_DATA,
        &data_len.to_le_bytes(),
        &data,
    ]
    .concat())
}

/// `seconds` of a mono melody at `rate` Hz, each sample within -1 to 1; one
/// `seed` is one recording at any rate.
#[must_use]
pub fn melody(seed: u32, rate: u32, seconds: f64) -> Vec<f64> {
    let note_len = sample_count(f64::from(rate) / f64::from(NOTES_PER_SECOND)).max(1);
    let mut state = seed;
    let mut freq = 0.0;
    let mut phases = [0.0_f64; 3];
    (0..sample_count(seconds * f64::from(rate)))
        .map(|at| {
            if at % note_len == 0 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let midi = 48 + (state >> 16) % 36;
                freq = 440.0 * ((f64::from(midi) - 69.0) / 12.0).exp2();
            }
            phases
                .iter_mut()
                .zip(1_u32..)
                .map(|(phase, harmonic)| {
                    *phase += std::f64::consts::TAU * freq * f64::from(harmonic) / f64::from(rate);
                    phase.sin() * 0.25 / f64::from(harmonic)
                })
                .sum()
        })
        .collect()
}

/// Writes `stream` to `path`, creating its folder, then saves `tags` on it as
/// a `tag_type` tag.
///
/// # Panics
/// When the folder, the stream or the tag cannot be written.
pub fn write_tagged(path: &Path, stream: &[u8], tag_type: TagType, tags: &AudioTags<'_>) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("the fixture's folder is created");
    }
    fs::write(path, stream).expect("the fixture's stream is written");
    let mut tag = Tag::new(tag_type);
    if let Some(disc) = tags.disc {
        tag.set_disk(disc);
    }
    if let Some(track) = tags.track {
        tag.set_track(track);
    }
    if let Some(title) = tags.title {
        tag.set_title(title.to_owned());
    }
    if let Some(artist) = tags.artist {
        tag.set_artist(artist.to_owned());
    }
    if let Some(album) = tags.album {
        tag.set_album(album.to_owned());
    }
    for (key, value) in [
        (ItemKey::AlbumArtist, tags.album_artist),
        (ItemKey::Genre, tags.genre),
        (ItemKey::MusicBrainzReleaseId, tags.release),
        (ItemKey::MusicBrainzReleaseGroupId, tags.release_group),
        (ItemKey::MusicBrainzRecordingId, tags.recording),
    ] {
        if let Some(value) = value {
            tag.insert_text(key, value.to_owned());
        }
    }
    tag.save_to_path(path, WriteOptions::default())
        .expect("the fixture's tags are saved");
}

/// Writes a FLAC file carrying `tags` to `path`, creating its folder: a
/// 16-bit 44.1 kHz stream stating `length`, or with none a bare stream.
///
/// # Panics
/// When `length` does not fit the stream, or the file cannot be written.
pub fn write_tagged_flac(path: &Path, length: Option<Duration>, tags: &AudioTags<'_>) {
    let stream = length.map_or_else(bare_flac, |length| {
        flac(length, TAGGED_FLAC_BITS, TAGGED_FLAC_RATE).expect("the FLAC stream states its length")
    });
    write_tagged(path, &stream, TagType::VorbisComments, tags);
}

// allow-reason: a test signal's sample count is finite, non-negative and far below usize::MAX, so the cast only floors it.
#[allow(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn sample_count(samples: f64) -> usize {
    samples as usize
}

// allow-reason: a sample within -1 to 1 scales into i16's range, so the cast only rounds it.
#[allow(clippy::as_conversions, clippy::cast_possible_truncation)]
fn pcm(sample: f64) -> i16 {
    (sample * f64::from(i16::MAX)).round() as i16
}

fn flac_header(streaminfo: &[u8; STREAMINFO_LEN]) -> Vec<u8> {
    [b"fLaC".as_slice(), &[0x80, 0x00, 0x00, 0x22], streaminfo].concat()
}

fn mp3_frame(fill: u8) -> Vec<u8> {
    [MP3_HEADER.as_slice(), &[fill; MP3_PAYLOAD_LEN]].concat()
}

fn element(id: &[u8], body: &[u8]) -> Result<Vec<u8>, TryFromIntError> {
    let length = u64::try_from(body.len())?.to_be_bytes();
    Ok([
        id,
        &[SIZE_MARKER],
        &length[length.len().strict_sub(SIZE_BYTES)..],
        body,
    ]
    .concat())
}

fn mp4(handler: [u8; 4], length: Duration) -> Result<Vec<u8>, TryFromIntError> {
    let mdia = [media_header(length)?, handler_reference(handler)?].concat();
    let track = atom(*b"trak", &atom(*b"mdia", &mdia)?)?;
    let moov = atom(*b"moov", &[movie_header(length)?, track].concat())?;
    let ftyp = atom(*b"ftyp", &[BRAND.as_slice(), &[0; 4], &BRAND].concat())?;
    Ok([ftyp, moov].concat())
}

fn movie_header(length: Duration) -> Result<Vec<u8>, TryFromIntError> {
    atom(*b"mvhd", &[timing(length)?, vec![0; 80]].concat())
}

fn media_header(length: Duration) -> Result<Vec<u8>, TryFromIntError> {
    let body = [timing(length)?.as_slice(), &UNDETERMINED_LANGUAGE, &[0; 2]].concat();
    atom(*b"mdhd", &body)
}

// How the movie's and a track's header open: version, flags and dates, then the
// length in the timescale's units.
fn timing(length: Duration) -> Result<Vec<u8>, TryFromIntError> {
    let units = u32::try_from(length.as_millis())?;
    Ok([
        [0; 12].as_slice(),
        &TIMESCALE_PER_SECOND.to_be_bytes(),
        &units.to_be_bytes(),
    ]
    .concat())
}

fn handler_reference(handler: [u8; 4]) -> Result<Vec<u8>, TryFromIntError> {
    atom(*b"hdlr", &[[0; 8].as_slice(), &handler, &[0; 13]].concat())
}

fn atom(kind: [u8; 4], body: &[u8]) -> Result<Vec<u8>, TryFromIntError> {
    u32::try_from(body.len().strict_add(ATOM_HEADER_LEN))
        .map(|size| [size.to_be_bytes().as_slice(), &kind, body].concat())
}
