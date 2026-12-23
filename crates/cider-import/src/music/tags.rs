//! Writing the tags that name a music file's title, and checking that a tag
//! write left the file's audio alone.

use std::error::Error as _;
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Seek as _, SeekFrom, Take};
use std::ops::{ControlFlow, Range};
use std::path::Path;

use cider_core::MbId;
use lofty::config::{ParseOptions, WriteOptions};
use lofty::error::LoftyError;
use lofty::file::{AudioFile, FileType};
use lofty::flac::FlacFile;
use lofty::id3::v2::{Id3v2Tag, Id3v2Version};
use lofty::mp4::{Ilst, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::VorbisComments;
use lofty::prelude::Accessor as _;
use lofty::probe::Probe;
use lofty::tag::{ItemKey, ItemValue, MergeTag, SplitTag, Tag, TagItem};

use crate::fs::{self, FileOpError};

const ID3V2_MAGIC: &[u8] = b"ID3";
const ID3V2_HEADER_BYTES: u64 = 10;
const ID3V2_FLAGS_AT: usize = 5;
const ID3V2_SIZE_AT: Range<usize> = 6..10;
const ID3V2_FOOTER_FLAG: u8 = 0x10;
// Seven bits of each byte of an ID3v2 size count.
const SYNCHSAFE_BITS: u32 = 7;
const SYNCHSAFE_MASK: u8 = 0x7F;
const ID3V1_MAGIC: &[u8] = b"TAG";
const ID3V1_BYTES: u64 = 128;
const APE_MAGIC: &[u8] = b"APETAGEX";
const APE_FOOTER_BYTES: u64 = 32;
const APE_SIZE_AT: Range<usize> = 12..16;
const APE_FLAGS_AT: Range<usize> = 20..24;
const APE_HAS_HEADER_FLAG: u32 = 0x8000_0000;
const FLAC_MAGIC: &[u8] = b"fLaC";
const FLAC_MAGIC_BYTES: u64 = 4;
const FLAC_BLOCK_HEADER_BYTES: u64 = 4;
const FLAC_BLOCK_FLAGS_AT: usize = 0;
const FLAC_BLOCK_LENGTH_AT: Range<usize> = 1..4;
const FLAC_LAST_BLOCK_FLAG: u8 = 0x80;
// A real file carries a handful of metadata blocks, so a longer chain is refused.
const FLAC_MAX_METADATA_BLOCKS: usize = 1024;
const MP4_MEDIA_DATA: &[u8; 4] = b"mdat";
const MP4_SAMPLE_TABLE_PATH: [&[u8; 4]; 5] = [b"moov", b"trak", b"mdia", b"minf", b"stbl"];
const MP4_CHUNK_OFFSETS: &[u8; 4] = b"stco";
const MP4_LARGE_CHUNK_OFFSETS: &[u8; 4] = b"co64";
const MP4_CHUNK_OFFSET_BYTES: usize = 4;
const MP4_LARGE_CHUNK_OFFSET_BYTES: usize = 8;
// A full atom's version and flags, then its entry count.
const MP4_OFFSETS_AT: usize = 8;
const MP4_HEADER_BYTES: u64 = 8;
const MP4_SIZE_AT: Range<usize> = 0..4;
const MP4_KIND_AT: Range<usize> = 4..8;
const MP4_LARGE_SIZE_BYTES: u64 = 8;
// An atom size of 1 announces a 64-bit size after the type; 0 runs to the end.
const MP4_LARGE_SIZE: u64 = 1;
const MP4_TO_END: u64 = 0;
// A real atom holds a handful of children, so a longer list is refused.
const MP4_MAX_ATOMS_PER_LEVEL: usize = 1024;
const COMPILATION_FLAG_SET: &str = "1";
const SOURCE_RELEASE_KEYS: [ItemKey; 11] = [
    ItemKey::Barcode,
    ItemKey::CatalogNumber,
    ItemKey::Label,
    ItemKey::Publisher,
    ItemKey::ReleaseCountry,
    ItemKey::OriginalMediaType,
    ItemKey::MusicBrainzReleaseType,
    ItemKey::OriginalReleaseDate,
    ItemKey::ReleaseDate,
    ItemKey::Script,
    ItemKey::SetSubtitle,
];
// Totals a generic tag cannot hold, beside the ones it writes.
const VORBIS_OTHER_TOTALS: [&str; 2] = ["DISCC", "TRACKC"];
const ID3V2_OTHER_TOTALS: [&str; 4] = ["TOTALTRACKS", "TOTALDISCS", "DISCTOTAL", "TRACKTOTAL"];

/// The tags that name the title a music file is placed into. A `None` field
/// leaves the file's own value; the track artist is never written; its totals
/// are the only ones the file keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleTags {
    /// The track's title, given only when the file's own title agreed with it
    /// as written.
    pub title: Option<String>,
    pub album: String,
    pub album_artist: String,
    pub disc: u16,
    pub disc_total: u16,
    pub track: u16,
    pub track_total: u16,
    /// The album's release year.
    pub year: Option<i32>,
    /// The track's MusicBrainz recording.
    pub recording: Option<MbId>,
    pub release_group: Option<MbId>,
    /// The MusicBrainz release the album's tracklist came from.
    pub release: Option<MbId>,
    pub album_artist_id: Option<MbId>,
    pub source_release: SourceRelease,
}

/// What becomes of the marks of the release a file came from.
///
/// The marks: its MusicBrainz release id where [`TitleTags`] writes none, its
/// release track id, its compilation flag and that release's own tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceRelease {
    Kept,
    /// The file came from another release than its title's: the ids and the
    /// release's tags go, and the flag is set when `compilation` (its title is
    /// a compilation), else removed.
    Dropped {
        compilation: bool,
    },
}

impl TitleTags {
    // `true` when any field differed from what `tag` held.
    fn apply(&self, tag: &mut Tag) -> bool {
        let dropped = self.drop_source_release(tag);
        let id = |id: Option<&MbId>| id.map(ToString::to_string);
        let year = self.year.map(|year| year.to_string()).filter(|year| {
            !tag.get_string(ItemKey::RecordingDate)
                .is_some_and(|date| date.starts_with(year.as_str()))
        });
        let differing: Vec<(ItemKey, String)> = [
            (ItemKey::TrackTitle, self.title.clone()),
            (ItemKey::AlbumTitle, Some(self.album.clone())),
            (ItemKey::AlbumArtist, Some(self.album_artist.clone())),
            (ItemKey::MusicBrainzRecordingId, id(self.recording.as_ref())),
            (
                ItemKey::MusicBrainzReleaseGroupId,
                id(self.release_group.as_ref()),
            ),
            (ItemKey::MusicBrainzReleaseId, id(self.release.as_ref())),
            (
                ItemKey::MusicBrainzReleaseArtistId,
                id(self.album_artist_id.as_ref()),
            ),
        ]
        .into_iter()
        .filter_map(|(key, wanted)| {
            wanted
                .filter(|wanted| tag.get_string(key) != Some(wanted.as_str()))
                .map(|wanted| (key, wanted))
        })
        .chain(year.map(|year| (ItemKey::RecordingDate, year)))
        .collect();
        let texts_changed = !differing.is_empty();
        for (key, wanted) in differing {
            put_text(tag, key, wanted);
        }
        dropped | texts_changed | self.apply_numbers(tag)
    }

    fn drop_source_release(&self, tag: &mut Tag) -> bool {
        match self.source_release {
            SourceRelease::Kept => false,
            SourceRelease::Dropped { compilation } => {
                let release = self
                    .release
                    .is_none()
                    .then_some(ItemKey::MusicBrainzReleaseId);
                let flag = (!compilation).then_some(ItemKey::FlagCompilation);
                let held: Vec<ItemKey> = release
                    .into_iter()
                    .chain(flag)
                    .chain([ItemKey::MusicBrainzTrackId])
                    .chain(SOURCE_RELEASE_KEYS)
                    .filter(|key| tag.get(*key).is_some())
                    .collect();
                for key in &held {
                    tag.remove_key(*key);
                }
                let flagged = compilation
                    && tag.get_string(ItemKey::FlagCompilation) != Some(COMPILATION_FLAG_SET);
                if flagged {
                    put_text(
                        tag,
                        ItemKey::FlagCompilation,
                        COMPILATION_FLAG_SET.to_owned(),
                    );
                }
                !held.is_empty() | flagged
            }
        }
    }

    fn apply_numbers(&self, tag: &mut Tag) -> bool {
        renumber(tag, Tag::disk, Tag::set_disk, self.disc)
            | renumber(tag, Tag::disk_total, Tag::set_disk_total, self.disc_total)
            | renumber(tag, Tag::track, Tag::set_track, self.track)
            | renumber(
                tag,
                Tag::track_total,
                Tag::set_track_total,
                self.track_total,
            )
    }
}

/// Why a music file could not be retagged safely.
#[derive(Debug, thiserror::Error)]
pub enum RetagError {
    /// Its format has no retag whose audio cider can check afterwards.
    #[error("cider does not retag this format")]
    Unsupported,
    /// The file could not be read or written as audio.
    #[error("the file could not be read or written as audio")]
    Audio(#[source] LoftyError),
    /// The file could not be read to check its audio.
    #[error("the audio could not be checked")]
    Check(#[source] FileOpError),
    /// The audio bytes or the length differ from the source's after the write.
    #[error("the tag write changed the audio")]
    AudioChanged,
}

// A format's own tag: how it is written back (an ID3v2.3 tag stays 2.3), and
// the totals it holds beside the ones the generic tag writes.
trait NativeTag {
    fn write_options(&self) -> WriteOptions;
    // `true` when such a total was held and is now gone.
    fn drop_other_totals(&mut self) -> bool;
}

impl NativeTag for Id3v2Tag {
    fn write_options(&self) -> WriteOptions {
        WriteOptions::default().use_id3v23(self.original_version() == Id3v2Version::V3)
    }

    fn drop_other_totals(&mut self) -> bool {
        0 < ID3V2_OTHER_TOTALS
            .iter()
            .map(|description| std::iter::from_fn(|| self.remove_user_text(description)).count())
            .sum::<usize>()
    }
}

impl NativeTag for VorbisComments {
    fn write_options(&self) -> WriteOptions {
        WriteOptions::default()
    }

    // `remove` reorders the comments it leaves, so the others are taken out and
    // pushed back in their order.
    fn drop_other_totals(&mut self) -> bool {
        let other_total = |key: &str| {
            VORBIS_OTHER_TOTALS
                .iter()
                .any(|total| total.eq_ignore_ascii_case(key))
        };
        let held = self.items().any(|(key, _value)| other_total(key));
        if held {
            for (key, value) in self.take_items().filter(|(key, _value)| !other_total(key)) {
                self.push(key, value);
            }
        }
        held
    }
}

// `trkn` and `disk` hold an MP4's only totals.
impl NativeTag for Ilst {
    fn write_options(&self) -> WriteOptions {
        WriteOptions::default()
    }

    fn drop_other_totals(&mut self) -> bool {
        false
    }
}

struct Atom {
    kind: [u8; 4],
    body: Range<u64>,
}

// One FLAC metadata block's end, and whether it was the last.
struct FlacBlock {
    next: u64,
    last: bool,
}

// Unchecked: an ID3v2 tag maps its recording id onto a UFID frame only when the
// tag is merged back, so the checked insert would refuse that key.
fn put_text(tag: &mut Tag, key: ItemKey, value: String) {
    tag.insert_unchecked(TagItem::new(key, ItemValue::Text(value)));
}

// `true` when the number `held` reads differs from `wanted`, which `set` writes.
fn renumber(
    tag: &mut Tag,
    held: fn(&Tag) -> Option<u32>,
    set: fn(&mut Tag, u32),
    wanted: u16,
) -> bool {
    let differs = held(tag) != Some(u32::from(wanted));
    if differs {
        set(tag, u32::from(wanted));
    }
    differs
}

// `true` when a field differed and the file was rewritten.
pub(crate) fn write_title_tags_blocking(
    path: &Path,
    wanted: &TitleTags,
) -> Result<bool, RetagError> {
    match retaggable_type_blocking(path)? {
        FileType::Flac => edit_blocking::<FlacFile, VorbisComments>(
            path,
            wanted,
            FlacFile::remove_vorbis_comments,
            FlacFile::set_vorbis_comments,
        ),
        FileType::Mpeg => edit_blocking::<MpegFile, Id3v2Tag>(
            path,
            wanted,
            MpegFile::remove_id3v2,
            MpegFile::set_id3v2,
        ),
        _ => edit_blocking::<Mp4File, Ilst>(path, wanted, Mp4File::remove_ilst, Mp4File::set_ilst),
    }
}

// Whether the content probe reads the file as a format the retag can check;
// a file it cannot read is not one, and the cause is logged.
pub(crate) async fn retaggable(path: &Path) -> Result<bool, FileOpError> {
    let target = path.to_path_buf();
    fs::blocking(path, move || {
        Ok(match retaggable_type_blocking(&target) {
            Ok(_file_type) => true,
            Err(RetagError::Unsupported) => false,
            Err(err) => {
                tracing::debug!(path = %target.display(), error = %err, cause = ?err.source().map(ToString::to_string), "the file's format could not be probed; it moves untagged");
                false
            }
        })
    })
    .await
}

pub(crate) async fn carries_audio_of(copy: &Path, source: &Path) -> Result<bool, FileOpError> {
    let (placed, source) = (copy.to_path_buf(), source.to_path_buf());
    fs::blocking(copy, move || carries_audio_blocking(&placed, &source)).await
}

// Whether `copy` holds `held`'s audio under any tags; a file whose audio holds
// no byte has no content to share, and one that does not read shares none.
pub(crate) async fn same_payload(copy: &Path, held: &Path) -> Result<bool, FileOpError> {
    let (copy, held) = (copy.to_path_buf(), held.to_path_buf());
    fs::blocking(&copy.clone(), move || {
        Ok(holds_audio_blocking(&held)
            && carries_audio_blocking(&copy, &held).unwrap_or_else(|err| {
                tracing::debug!(copy = %copy.display(), held = %held.display(), error = %err, "two files' audio could not be compared; they are judged by their tags");
                false
            }))
    })
    .await
}

// Byte equality covers the formats the audio check cannot read.
fn carries_audio_blocking(placed: &Path, source: &Path) -> Result<bool, FileOpError> {
    Ok(fs::compare::same_bytes_blocking(placed, source)?
        || match verify_audio_blocking(source, placed) {
            Ok(()) => true,
            Err(RetagError::AudioChanged | RetagError::Unsupported) => false,
            Err(err) => {
                tracing::debug!(path = %placed.display(), error = %err, cause = ?err.source().map(ToString::to_string), "the file at the name could not be read as audio; its name stays taken");
                false
            }
        })
}

fn holds_audio_blocking(path: &Path) -> bool {
    match retaggable_type_blocking(path) {
        Ok(file_type) => File::open(path)
            .and_then(|mut file| audio_spans_blocking(&mut file, file_type))
            .ok()
            .flatten()
            .is_some_and(|spans| spans.iter().any(|span| span.start < span.end)),
        Err(RetagError::Unsupported) => true,
        Err(_) => false,
    }
}

// FLAC, MPEG or MP4: the formats whose audio the check can find.
fn retaggable_type_blocking(path: &Path) -> Result<FileType, RetagError> {
    Probe::open(path)
        .map_err(RetagError::Audio)?
        .guess_file_type()
        .map_err(|err| RetagError::Audio(LoftyError::from(err)))?
        .file_type()
        .filter(|file_type| matches!(file_type, FileType::Flac | FileType::Mpeg | FileType::Mp4))
        .ok_or(RetagError::Unsupported)
}

// The file's own tag is split, so every item the generic tag cannot hold (art,
// ReplayGain, comments, a format's own frames) but another total goes back
// untouched.
fn edit_blocking<A, T>(
    path: &Path,
    wanted: &TitleTags,
    take: fn(&mut A) -> Option<T>,
    put: fn(&mut A, T) -> Option<T>,
) -> Result<bool, RetagError>
where
    A: AudioFile,
    T: SplitTag + Default + NativeTag,
    <T as SplitTag>::Remainder: MergeTag<Merged = T>,
{
    let write_err = |err: io::Error| RetagError::Audio(LoftyError::from(err));
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(write_err)?;
    let mut audio = A::read_from(&mut file, ParseOptions::new()).map_err(RetagError::Audio)?;
    let mut held = take(&mut audio).unwrap_or_default();
    let options = held.write_options();
    let totals_dropped = held.drop_other_totals();
    let (remainder, mut tag) = held.split_tag();
    let changed = totals_dropped | wanted.apply(&mut tag);
    if changed {
        put(&mut audio, remainder.merge_tag(tag));
        file.rewind().map_err(write_err)?;
        audio
            .save_to(&mut file, options)
            .map_err(RetagError::Audio)?;
    }
    Ok(changed)
}

// The copy's audio must be the source's byte for byte, and read as long.
pub(crate) fn verify_audio_blocking(source: &Path, copy: &Path) -> Result<(), RetagError> {
    let file_type = retaggable_type_blocking(source)?;
    // Read as the source's type: a staged copy's name carries no audio extension.
    let length = |path: &Path| {
        Probe::open(path)
            .map(|probe| probe.set_file_type(file_type))
            .and_then(Probe::read)
            .map(|tagged| tagged.properties().duration())
            .map_err(RetagError::Audio)
    };
    let same = same_audio_blocking(file_type, source, copy).map_err(RetagError::Check)?
        && length(source)? == length(copy)?;
    if same {
        Ok(())
    } else {
        Err(RetagError::AudioChanged)
    }
}

fn same_audio_blocking(
    file_type: FileType,
    source: &Path,
    copy: &Path,
) -> Result<bool, FileOpError> {
    let open = |path: &Path| File::open(path).map_err(|err| FileOpError::from_io(path, err));
    let (mut source_file, mut copy_file) = (open(source)?, open(copy)?);
    let source_spans = audio_spans_blocking(&mut source_file, file_type)
        .map_err(|err| FileOpError::from_io(source, err))?;
    let copy_spans = audio_spans_blocking(&mut copy_file, file_type)
        .map_err(|err| FileOpError::from_io(copy, err))?;
    let lengths = |spans: &[Range<u64>]| {
        spans
            .iter()
            .map(|span| span.end.strict_sub(span.start))
            .collect::<Vec<_>>()
    };
    let comparable = source_spans
        .zip(copy_spans)
        .filter(|(source_spans, copy_spans)| {
            !source_spans.is_empty() && lengths(source_spans) == lengths(copy_spans)
        });
    comparable.map_or(Ok(false), |(source_spans, copy_spans)| {
        let bytes_same =
            source_spans
                .iter()
                .zip(&copy_spans)
                .try_fold(true, |same, (left, right)| {
                    if same {
                        let mut left_reader = span_reader_blocking(&mut source_file, left)
                            .map_err(|err| FileOpError::from_io(source, err))?;
                        let mut right_reader = span_reader_blocking(&mut copy_file, right)
                            .map_err(|err| FileOpError::from_io(copy, err))?;
                        fs::compare::same_streams_blocking(
                            &mut left_reader,
                            source,
                            &mut right_reader,
                            copy,
                        )
                    } else {
                        Ok(false)
                    }
                })?;
        let shift = source_spans
            .first()
            .zip(copy_spans.first())
            .map(|(before, after)| i128::from(after.start) - i128::from(before.start));
        match (bytes_same, file_type, shift) {
            (true, FileType::Mp4, Some(shift)) => {
                mp4_offsets_follow_blocking(&mut source_file, &mut copy_file, shift)
                    .map_err(|err| FileOpError::from_io(copy, err))
            }
            (same, _, _) => Ok(same),
        }
    })
}

fn span_reader_blocking<'file>(
    file: &'file mut File,
    span: &Range<u64>,
) -> io::Result<Take<&'file mut File>> {
    file.seek(SeekFrom::Start(span.start))
        .map(|_at| file.take(span.end.strict_sub(span.start)))
}

// Where the audio lies: FLAC frames after the metadata blocks, the MP4 `mdat`
// atoms, MPEG frames between an ID3v2 tag and an APE or ID3v1 trailer. `None`
// when the file is not laid out as its type says, which fails the check.
fn audio_spans_blocking(
    file: &mut File,
    file_type: FileType,
) -> io::Result<Option<Vec<Range<u64>>>> {
    let end = file.metadata()?.len();
    match (file_type, id3v2_end_blocking(file, end)?) {
        (_, None) => Ok(None),
        (FileType::Flac, Some(tag_end)) => {
            flac_audio_start_blocking(file, tag_end, end).map(|start| {
                start.map(|start| {
                    let frames = start..end;
                    vec![frames]
                })
            })
        }
        (FileType::Mpeg, Some(tag_end)) => mpeg_trailer_start_blocking(file, end).map(|stop| {
            stop.filter(|stop| tag_end < *stop).map(|stop| {
                let frames = tag_end..stop;
                vec![frames]
            })
        }),
        (_, Some(_tag_end)) => mp4_media_spans_blocking(file, end),
    }
}

// Where a leading ID3v2 tag ends (0 with none); `None` when it runs past `end`.
fn id3v2_end_blocking(file: &mut File, end: u64) -> io::Result<Option<u64>> {
    let header = (ID3V2_HEADER_BYTES <= end)
        .then(|| read_at_blocking(file, 0, ID3V2_HEADER_BYTES))
        .transpose()?
        .filter(|header| header.starts_with(ID3V2_MAGIC));
    Ok(header.map_or(Some(0), |header| {
        let size = header[ID3V2_SIZE_AT].iter().fold(0_u64, |size, byte| {
            (size << SYNCHSAFE_BITS) | u64::from(byte & SYNCHSAFE_MASK)
        });
        let footer = if header[ID3V2_FLAGS_AT] & ID3V2_FOOTER_FLAG == 0 {
            0
        } else {
            ID3V2_HEADER_BYTES
        };
        ID3V2_HEADER_BYTES
            .checked_add(size)
            .and_then(|tag_end| tag_end.checked_add(footer))
            .filter(|tag_end| *tag_end <= end)
    }))
}

// `None` when no whole FLAC metadata section starts at `start`.
fn flac_audio_start_blocking(file: &mut File, start: u64, end: u64) -> io::Result<Option<u64>> {
    let blocks = start
        .checked_add(FLAC_MAGIC_BYTES)
        .filter(|blocks| *blocks <= end);
    match blocks {
        Some(blocks) if read_at_blocking(file, start, FLAC_MAGIC_BYTES)? == FLAC_MAGIC => (0
            ..FLAC_MAX_METADATA_BLOCKS)
            .try_fold(blocks, |at, _block| {
                match flac_block_blocking(file, at, end) {
                    Ok(Some(FlacBlock { next, last: false })) => ControlFlow::Continue(next),
                    Ok(Some(FlacBlock { next, last: true })) => ControlFlow::Break(Ok(Some(next))),
                    Ok(None) => ControlFlow::Break(Ok(None)),
                    Err(err) => ControlFlow::Break(Err(err)),
                }
            })
            .break_value()
            .unwrap_or(Ok(None)),
        _ => Ok(None),
    }
}

// The metadata block at `at`; `None` when its header or body passes `end`.
fn flac_block_blocking(file: &mut File, at: u64, end: u64) -> io::Result<Option<FlacBlock>> {
    let header_end = at
        .checked_add(FLAC_BLOCK_HEADER_BYTES)
        .filter(|header_end| *header_end <= end);
    let header = header_end
        .map(|_header_end| read_at_blocking(file, at, FLAC_BLOCK_HEADER_BYTES))
        .transpose()?;
    Ok(header.zip(header_end).and_then(|(header, header_end)| {
        header_end
            .checked_add(big_endian(&header[FLAC_BLOCK_LENGTH_AT]))
            .filter(|next| *next <= end)
            .map(|next| FlacBlock {
                next,
                last: header[FLAC_BLOCK_FLAGS_AT] & FLAC_LAST_BLOCK_FLAG != 0,
            })
    }))
}

// Where the frames end; `None` when an APE tag claims more than the file holds.
fn mpeg_trailer_start_blocking(file: &mut File, end: u64) -> io::Result<Option<u64>> {
    let id3v1 = end
        .checked_sub(ID3V1_BYTES)
        .map(|at| read_at_blocking(file, at, ID3V1_BYTES).map(|tag| (at, tag)))
        .transpose()?
        .filter(|(_at, tag)| tag.starts_with(ID3V1_MAGIC));
    let stop = id3v1.map_or(end, |(at, _tag)| at);
    let ape = stop
        .checked_sub(APE_FOOTER_BYTES)
        .map(|at| read_at_blocking(file, at, APE_FOOTER_BYTES))
        .transpose()?
        .filter(|footer| footer.starts_with(APE_MAGIC));
    Ok(ape.map_or(Some(stop), |footer| {
        let le = |range: Range<usize>| {
            footer[range]
                .iter()
                .rev()
                .fold(0_u32, |value, byte| (value << u8::BITS) | u32::from(*byte))
        };
        let header = if le(APE_FLAGS_AT) & APE_HAS_HEADER_FLAG == 0 {
            0
        } else {
            APE_FOOTER_BYTES
        };
        u64::from(le(APE_SIZE_AT))
            .checked_add(header)
            .and_then(|tag_len| stop.checked_sub(tag_len))
    }))
}

// The atoms laid end to end over all of `within`; `None` when they do not fill
// it exactly, one is shorter than its header, or there are too many.
fn atoms_blocking(file: &mut File, within: &Range<u64>) -> io::Result<Option<Vec<Atom>>> {
    (0..=MP4_MAX_ATOMS_PER_LEVEL)
        .try_fold((within.start, Vec::new()), |(at, mut atoms), count| match (
            at < within.end,
            count < MP4_MAX_ATOMS_PER_LEVEL,
        ) {
            (false, _) => ControlFlow::Break(Ok(Some(atoms))),
            (true, false) => ControlFlow::Break(Ok(None)),
            (true, true) => match atom_at_blocking(file, at, within.end) {
                Ok(Some(atom)) => {
                    debug_assert!(
                        at < atom.body.end,
                        "invariant: every atom moves the walk on"
                    );
                    let next = atom.body.end;
                    atoms.push(atom);
                    ControlFlow::Continue((next, atoms))
                }
                Ok(None) => ControlFlow::Break(Ok(None)),
                Err(err) => ControlFlow::Break(Err(err)),
            },
        })
        .break_value()
        .unwrap_or(Ok(None))
}

// The atom starting at `at`; `None` when its header or body passes `end`.
fn atom_at_blocking(file: &mut File, at: u64, end: u64) -> io::Result<Option<Atom>> {
    let fits = |len: u64| at.checked_add(len).filter(|stop| *stop <= end);
    let header = fits(MP4_HEADER_BYTES)
        .map(|_header_end| read_at_blocking(file, at, MP4_HEADER_BYTES))
        .transpose()?;
    let sized = match header {
        Some(header) => atom_size_blocking(file, at, end, &header)?.map(|size| (header, size)),
        None => None,
    };
    Ok(sized.and_then(|(header, (header_len, atom_len))| {
        let kind = <[u8; 4]>::try_from(&header[MP4_KIND_AT]).ok()?;
        fits(atom_len)
            .filter(|_atom_end| header_len <= atom_len)
            .map(|atom_end| Atom {
                kind,
                body: at.strict_add(header_len)..atom_end,
            })
    }))
}

// The atom's header and whole length; `None` when a 64-bit size passes `end`.
fn atom_size_blocking(
    file: &mut File,
    at: u64,
    end: u64,
    header: &[u8],
) -> io::Result<Option<(u64, u64)>> {
    let large_header = MP4_HEADER_BYTES.strict_add(MP4_LARGE_SIZE_BYTES);
    match big_endian(&header[MP4_SIZE_AT]) {
        MP4_LARGE_SIZE => at
            .checked_add(large_header)
            .filter(|header_end| *header_end <= end)
            .map(|_header_end| {
                read_at_blocking(file, at.strict_add(MP4_HEADER_BYTES), MP4_LARGE_SIZE_BYTES)
            })
            .transpose()
            .map(|large| large.map(|large| (large_header, big_endian(&large)))),
        MP4_TO_END => Ok(Some((MP4_HEADER_BYTES, end.strict_sub(at)))),
        size => Ok(Some((MP4_HEADER_BYTES, size))),
    }
}

fn big_endian(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0_u64, |value, byte| (value << u8::BITS) | u64::from(*byte))
}

fn mp4_media_spans_blocking(file: &mut File, end: u64) -> io::Result<Option<Vec<Range<u64>>>> {
    let whole = 0..end;
    atoms_blocking(file, &whole).map(|atoms| {
        atoms.map(|atoms| {
            atoms
                .into_iter()
                .filter(|atom| atom.kind == *MP4_MEDIA_DATA)
                .map(|atom| atom.body)
                .collect()
        })
    })
}

// Every chunk offset the sample tables of the `moov` atom hold, in file order;
// `None` when an atom on the way cannot be read.
fn mp4_chunk_offsets_blocking(file: &mut File) -> io::Result<Option<Vec<u64>>> {
    let whole = 0..file.metadata()?.len();
    let tables = MP4_SAMPLE_TABLE_PATH
        .iter()
        .try_fold(Some(vec![whole]), |found, kind| {
            found.map_or(Ok(None), |found| descend_blocking(file, &found, **kind))
        })?;
    tables.map_or(Ok(None), |tables| {
        tables.iter().try_fold(Some(Vec::new()), |offsets, table| {
            table_offsets_blocking(file, table).map(|listed| {
                offsets.zip(listed).map(|(mut offsets, listed)| {
                    offsets.extend(listed);
                    offsets
                })
            })
        })
    })
}

fn descend_blocking(
    file: &mut File,
    found: &[Range<u64>],
    kind: [u8; 4],
) -> io::Result<Option<Vec<Range<u64>>>> {
    found.iter().try_fold(Some(Vec::new()), |deeper, within| {
        atoms_blocking(file, within).map(|atoms| {
            deeper.zip(atoms).map(|(mut deeper, atoms)| {
                deeper.extend(
                    atoms
                        .into_iter()
                        .filter(|atom| atom.kind == kind)
                        .map(|atom| atom.body),
                );
                deeper
            })
        })
    })
}

fn table_offsets_blocking(file: &mut File, table: &Range<u64>) -> io::Result<Option<Vec<u64>>> {
    let offset_tables = atoms_blocking(file, table)?.map(|atoms| {
        atoms
            .into_iter()
            .filter_map(|atom| match &atom.kind {
                MP4_CHUNK_OFFSETS => Some((atom.body, MP4_CHUNK_OFFSET_BYTES)),
                MP4_LARGE_CHUNK_OFFSETS => Some((atom.body, MP4_LARGE_CHUNK_OFFSET_BYTES)),
                _ => None,
            })
            .collect::<Vec<_>>()
    });
    offset_tables.map_or(Ok(None), |offset_tables| {
        offset_tables
            .into_iter()
            .try_fold(Some(Vec::new()), |offsets, (body, width)| {
                read_at_blocking(file, body.start, body.end.strict_sub(body.start)).map(|entries| {
                    let listed = entries
                        .get(MP4_OFFSETS_AT..)
                        .filter(|listed| listed.len() % width == 0)
                        .map(|listed| listed.chunks(width).map(big_endian).collect::<Vec<_>>());
                    offsets.zip(listed).map(|(mut offsets, listed)| {
                        offsets.extend(listed);
                        offsets
                    })
                })
            })
    })
}

// Each chunk offset must have moved with the media data, which a tag write
// that grows the `moov` before it shifts.
fn mp4_offsets_follow_blocking(
    source: &mut File,
    copy: &mut File,
    shift: i128,
) -> io::Result<bool> {
    let before = mp4_chunk_offsets_blocking(source)?;
    let after = mp4_chunk_offsets_blocking(copy)?;
    Ok(before.zip(after).is_some_and(|(before, after)| {
        before.len() == after.len()
            && before
                .iter()
                .zip(&after)
                .all(|(before, after)| i128::from(*after) - i128::from(*before) == shift)
    }))
}

fn read_at_blocking(file: &mut File, at: u64, len: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(at))?;
    file.by_ref().take(len).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).ok() == Some(len) {
        Ok(bytes)
    } else {
        Err(io::Error::from(io::ErrorKind::UnexpectedEof))
    }
}

#[cfg(test)]
mod test;
