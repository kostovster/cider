//! Finding where the audio lies in a FLAC, MPEG or MP4 file, and comparing two
//! files' audio byte for byte whatever tags they carry.

use std::error::Error as _;
use std::fs::File;
use std::io::{self, BufReader, Read as _, Seek as _, SeekFrom, Take};
use std::ops::{ControlFlow, Range};
use std::path::Path;
use std::time::Duration;

use lofty::config::ParseOptions;
use lofty::error::LoftyError;
use lofty::file::{AudioFile as _, FileType};
use lofty::probe::Probe;

use crate::fs::{self, FileOpError};

use super::octets::{self, big_endian, length, read_at_blocking};
use super::tags::RetagError;

pub(super) const ID3V2_MAGIC: &[u8] = b"ID3";
pub(super) const ID3V2_HEADER_BYTES: u64 = 10;
const ID3V2_VERSION_AT: usize = 3;
const ID3V2_FLAGS_AT: usize = 5;
const ID3V2_SIZE_AT: usize = 6;
// A footer repeats the header behind a tag, which 2.4 alone knows.
pub(super) const ID3V2_FOOTER_FLAG: u8 = 0x10;
const ID3V2_FOOTER_VERSION: u8 = 4;
// A real file carries one or two, so a longer row is refused.
const ID3V2_MAX_TAGS: usize = 16;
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
pub(super) const FLAC_LAST_BLOCK_FLAG: u8 = 0x80;
// A real file carries a handful of metadata blocks, so a longer chain is refused.
const FLAC_MAX_METADATA_BLOCKS: usize = 1024;
const MP4_MEDIA_DATA: &[u8; 4] = b"mdat";
pub(super) const MP4_MOVIE: &[u8; 4] = b"moov";
const MP4_SAMPLE_TABLE_PATH: [&[u8; 4]; 4] = [b"trak", b"mdia", b"minf", b"stbl"];
const MP4_CHUNK_OFFSETS: &[u8; 4] = b"stco";
const MP4_LARGE_CHUNK_OFFSETS: &[u8; 4] = b"co64";
const MP4_CHUNK_OFFSET_BYTES: usize = 4;
const MP4_LARGE_CHUNK_OFFSET_BYTES: usize = 8;
// A full atom's version and flags, then its entry count.
const MP4_OFFSETS_AT: u64 = 8;
const MP4_OFFSET_COUNT_AT: u64 = 4;
const MP4_OFFSET_COUNT_BYTES: u64 = 4;
// Days of sound stay far below it.
const MP4_MAX_OFFSETS_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const MP4_HEADER_BYTES: u64 = 8;
const MP4_SIZE_AT: Range<usize> = 0..4;
const MP4_KIND_AT: Range<usize> = 4..8;
pub(super) const MP4_LARGE_SIZE_BYTES: u64 = 8;
// An atom size of 1 announces a 64-bit size after the type; 0 runs to the end.
pub(super) const MP4_LARGE_SIZE: u64 = 1;
pub(super) const MP4_TO_END: u64 = 0;
// A real atom holds a handful of children, so a longer list is refused.
const MP4_MAX_ATOMS_PER_LEVEL: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Atom {
    pub(super) kind: [u8; 4],
    pub(super) start: u64,
    pub(super) body: Range<u64>,
}

/// An ID3v2 tag at the start of a file: its frames and their padding lie in
/// `body`, and `whole` holds its header and footer too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Id3v2Place {
    pub(super) version: u8,
    pub(super) flags: u8,
    pub(super) whole: Range<u64>,
    pub(super) body: Range<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FlacBlock {
    pub(super) kind: u8,
    pub(super) start: u64,
    pub(super) body: Range<u64>,
    pub(super) last: bool,
}

pub(super) async fn carries_audio_of(copy: &Path, source: &Path) -> Result<bool, FileOpError> {
    let (placed, source) = (copy.to_path_buf(), source.to_path_buf());
    fs::blocking(copy, move || carries_audio_blocking(&placed, &source)).await
}

// Whether the file at the name of `source`'s landing is that song, whatever
// names it carries; two streams that hold no sound are one only byte for byte.
pub(super) async fn is_landed_as(landed: &Path, source: &Path) -> Result<bool, FileOpError> {
    let (landed, source) = (landed.to_path_buf(), source.to_path_buf());
    fs::blocking(&landed.clone(), move || {
        if holds_audio_blocking(&source) {
            carries_audio_blocking(&landed, &source)
        } else {
            fs::compare::same_bytes_blocking(&landed, &source)
        }
    })
    .await
}

// Whether `copy` holds `held`'s audio under any tags; a file whose audio holds
// no byte has no content to share, and one that does not read shares none.
pub(super) async fn same_payload(copy: &Path, held: &Path) -> Result<bool, FileOpError> {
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
pub fn retaggable_type_blocking(path: &Path) -> Result<FileType, RetagError> {
    // The probe looks for the sound behind one tag alone, and takes a picture in
    // the next one for it.
    let probed = || {
        let mut file = File::open(path)?;
        let last_tag = last_tag_blocking(&mut file)?.map_or(0, |tag| tag.whole.start);
        file.seek(SeekFrom::Start(last_tag))?;
        Probe::new(BufReader::new(file)).guess_file_type()
    };
    probed()
        .map_err(|err| RetagError::Audio(LoftyError::from(err)))?
        .file_type()
        .or_else(|| FileType::from_path(path))
        .filter(|file_type| matches!(file_type, FileType::Flac | FileType::Mpeg | FileType::Mp4))
        .ok_or(RetagError::Unsupported)
}

// The last of the ID3v2 tags at the start; `None` as well when they do not end.
fn last_tag_blocking(file: &mut File) -> io::Result<Option<Id3v2Place>> {
    let end = file.metadata()?.len();
    id3v2_tags_blocking(file, end).map(|tags| tags.and_then(|mut tags| tags.pop()))
}

// The copy's audio must be the source's byte for byte, and read as long.
pub fn verify_audio_blocking(source: &Path, copy: &Path) -> Result<(), RetagError> {
    let file_type = retaggable_type_blocking(source)?;
    // The copy is read as a player reads it, the tags before its sound
    // included, unless one of them is refused.
    let length_of_copy = || {
        length_from_blocking(copy, file_type, 0, ParseOptions::new())
            .or_else(|_err| sound_length_blocking(copy, file_type))
    };
    let same = same_audio_blocking(file_type, source, copy).map_err(RetagError::Check)?
        && sound_length_blocking(source, file_type).map_err(RetagError::Audio)?
            == length_of_copy().map_err(RetagError::Audio)?;
    if same {
        Ok(())
    } else {
        Err(RetagError::AudioChanged)
    }
}

// How long the sound is, read from behind the ID3v2 tags: a reader can lose its
// way in one it refuses or passes over, and then finds the sound elsewhere.
fn sound_length_blocking(path: &Path, file_type: FileType) -> Result<Duration, LoftyError> {
    let sound = last_tag_blocking(&mut File::open(path)?)?.map_or(0, |tag| tag.whole.end);
    let options = ParseOptions::new().read_tags(false);
    length_from_blocking(path, file_type, sound, options)
}

// The length a reader finds from `start` on. It is not shown the tags behind an
// MP3's sound: passing over an APE tag, it ends the sound that much too early.
fn length_from_blocking(
    path: &Path,
    file_type: FileType,
    start: u64,
    options: ParseOptions,
) -> Result<Duration, LoftyError> {
    let mut file = File::open(path)?;
    let end = file.metadata()?.len();
    let stop = match file_type {
        FileType::Mpeg => mpeg_trailer_start_blocking(&mut file, end)?.unwrap_or(end),
        _ => end,
    };
    let shown = span_reader_blocking(&mut file, &(start..stop.max(start)))?;
    Probe::with_file_type(BufReader::new(shown), file_type)
        .options(options)
        .read()
        .map(|tagged| tagged.properties().duration())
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
    let lengths = |spans: &[Range<u64>]| spans.iter().map(length).collect::<Vec<_>>();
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
        .map(|_at| file.take(length(span)))
}

// Where the audio lies: FLAC frames after the metadata blocks, the MP4 `mdat`
// atoms, MPEG frames between the ID3v2 tags and an APE or ID3v1 trailer. `None`
// when the file is not laid out as its type says, which fails the check.
fn audio_spans_blocking(
    file: &mut File,
    file_type: FileType,
) -> io::Result<Option<Vec<Range<u64>>>> {
    let end = file.metadata()?.len();
    let tags_end =
        id3v2_tags_blocking(file, end)?.map(|tags| tags.last().map_or(0, |tag| tag.whole.end));
    match (file_type, tags_end) {
        (_, None) => Ok(None),
        (FileType::Flac, Some(from)) => flac_blocks_blocking(file, from, end).map(|blocks| {
            blocks.and_then(|blocks| {
                blocks.last().map(|last| {
                    let frames = last.body.end..end;
                    vec![frames]
                })
            })
        }),
        (FileType::Mpeg, Some(from)) => mpeg_trailer_start_blocking(file, end).map(|stop| {
            stop.filter(|stop| from < *stop).map(|stop| {
                let frames = from..stop;
                vec![frames]
            })
        }),
        (_, Some(_from)) => mp4_media_spans_blocking(file, end),
    }
}

// The ID3v2 tags standing one behind the other at the start; `None` when one
// runs past `end` or closes on a footer its version does not know, or they are
// too many.
pub(super) fn id3v2_tags_blocking(
    file: &mut File,
    end: u64,
) -> io::Result<Option<Vec<Id3v2Place>>> {
    let mut tags: Vec<Id3v2Place> = Vec::new();
    while tags.len() < ID3V2_MAX_TAGS {
        let start = tags.last().map_or(0, |tag| tag.whole.end);
        match id3v2_tag_blocking(file, start, end)? {
            Id3v2At::Tag(tag) => tags.push(tag),
            Id3v2At::Nothing => return Ok(Some(tags)),
            Id3v2At::OutOfPlace => return Ok(None),
        }
    }
    Ok(None)
}

enum Id3v2At {
    Tag(Id3v2Place),
    Nothing,
    OutOfPlace,
}

fn id3v2_tag_blocking(file: &mut File, at: u64, end: u64) -> io::Result<Id3v2At> {
    let header = at
        .checked_add(ID3V2_HEADER_BYTES)
        .filter(|header_end| *header_end <= end)
        .map(|_header_end| read_at_blocking(file, at, ID3V2_HEADER_BYTES))
        .transpose()?
        .filter(|header| header.starts_with(ID3V2_MAGIC));
    Ok(header.map_or(Id3v2At::Nothing, |header| {
        id3v2_place(&header, at)
            .filter(|tag| tag.whole.end <= end)
            .map_or(Id3v2At::OutOfPlace, Id3v2At::Tag)
    }))
}

fn id3v2_place(header: &[u8], at: u64) -> Option<Id3v2Place> {
    let (version, flags) = (header[ID3V2_VERSION_AT], header[ID3V2_FLAGS_AT]);
    let size = octets::from_synchsafe_masked(*header[ID3V2_SIZE_AT..].first_chunk()?);
    let footer = match (flags & ID3V2_FOOTER_FLAG, version) {
        (0, _) => Some(0),
        (_, ID3V2_FOOTER_VERSION) => Some(ID3V2_HEADER_BYTES),
        _ => None,
    }?;
    let start = at.checked_add(ID3V2_HEADER_BYTES)?;
    let end = start.checked_add(size)?;
    Some(Id3v2Place {
        version,
        flags,
        whole: at..end.checked_add(footer)?,
        body: start..end,
    })
}

// Every metadata block of the FLAC stream at `start`, at least one; `None` when
// the chain does not end within `end`.
pub(super) fn flac_blocks_blocking(
    file: &mut File,
    start: u64,
    end: u64,
) -> io::Result<Option<Vec<FlacBlock>>> {
    let first = start
        .checked_add(FLAC_MAGIC_BYTES)
        .filter(|first| *first <= end);
    let Some(first) = first else {
        return Ok(None);
    };
    if read_at_blocking(file, start, FLAC_MAGIC_BYTES)? != FLAC_MAGIC {
        return Ok(None);
    }
    let mut blocks: Vec<FlacBlock> = Vec::new();
    while blocks.len() < FLAC_MAX_METADATA_BLOCKS {
        let at = blocks.last().map_or(first, |block| block.body.end);
        match flac_block_blocking(file, at, end)? {
            Some(block) => {
                let last = block.last;
                blocks.push(block);
                if last {
                    return Ok(Some(blocks));
                }
            }
            None => return Ok(None),
        }
    }
    Ok(None)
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
                kind: header[FLAC_BLOCK_FLAGS_AT] & !FLAC_LAST_BLOCK_FLAG,
                start: at,
                body: header_end..next,
                last: header[FLAC_BLOCK_FLAGS_AT] & FLAC_LAST_BLOCK_FLAG != 0,
            })
    }))
}

// Where the frames end; `None` when an APE tag claims more than the file holds.
pub(super) fn mpeg_trailer_start_blocking(file: &mut File, end: u64) -> io::Result<Option<u64>> {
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
pub(super) fn atoms_blocking(
    file: &mut File,
    within: &Range<u64>,
) -> io::Result<Option<Vec<Atom>>> {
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
                start: at,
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

// The entries of one table of chunk offsets, each `width` bytes long.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChunkOffsets {
    pub(super) entries: Range<u64>,
    pub(super) width: usize,
}

// The tables of every track of a `moov` atom's body, in file order; `None` when
// an atom on the way cannot be read, or a table does not hold the entries it
// states or is longer than any song's.
pub(super) fn chunk_offsets_blocking(
    file: &mut File,
    movie: &Range<u64>,
) -> io::Result<Option<Vec<ChunkOffsets>>> {
    let mut within = vec![movie.clone()];
    for kind in MP4_SAMPLE_TABLE_PATH {
        match children_blocking(file, &within)? {
            Some(atoms) => {
                within = atoms
                    .into_iter()
                    .filter(|atom| atom.kind == *kind)
                    .map(|atom| atom.body)
                    .collect();
            }
            None => return Ok(None),
        }
    }
    let Some(atoms) = children_blocking(file, &within)? else {
        return Ok(None);
    };
    let mut tables = Vec::new();
    for atom in atoms {
        let width = match &atom.kind {
            MP4_CHUNK_OFFSETS => MP4_CHUNK_OFFSET_BYTES,
            MP4_LARGE_CHUNK_OFFSETS => MP4_LARGE_CHUNK_OFFSET_BYTES,
            _ => continue,
        };
        match entries_blocking(file, &atom.body, width)? {
            Some(entries) => tables.push(ChunkOffsets { entries, width }),
            None => return Ok(None),
        }
    }
    Ok(Some(tables))
}

// The atoms inside all of `parents`, no more of them than one level holds.
fn children_blocking(file: &mut File, parents: &[Range<u64>]) -> io::Result<Option<Vec<Atom>>> {
    let mut children = Vec::new();
    for parent in parents {
        match atoms_blocking(file, parent)? {
            Some(atoms) if children.len().strict_add(atoms.len()) <= MP4_MAX_ATOMS_PER_LEVEL => {
                children.extend(atoms);
            }
            _ => return Ok(None),
        }
    }
    Ok(Some(children))
}

fn entries_blocking(
    file: &mut File,
    table: &Range<u64>,
    width: usize,
) -> io::Result<Option<Range<u64>>> {
    let Some(start) = table
        .start
        .checked_add(MP4_OFFSETS_AT)
        .filter(|start| *start <= table.end)
    else {
        return Ok(None);
    };
    let count = read_at_blocking(
        file,
        table.start.strict_add(MP4_OFFSET_COUNT_AT),
        MP4_OFFSET_COUNT_BYTES,
    )?;
    let stated = u64::try_from(width)
        .ok()
        .and_then(|width| big_endian(&count).checked_mul(width));
    let len = table.end.strict_sub(start);
    Ok((stated == Some(len) && len <= MP4_MAX_OFFSETS_BYTES).then_some(start..table.end))
}

// Each chunk offset must have moved with the media data, which a tag write
// that grows the `moov` before it shifts.
fn mp4_offsets_follow_blocking(
    source: &mut File,
    copy: &mut File,
    shift: i128,
) -> io::Result<bool> {
    let (Some(before), Some(after)) = (
        mp4_chunk_offsets_blocking(source)?,
        mp4_chunk_offsets_blocking(copy)?,
    ) else {
        return Ok(false);
    };
    if before.len() != after.len() {
        return Ok(false);
    }
    for (before, after) in before.iter().zip(&after) {
        let (left, right) = (
            offsets_blocking(source, before)?,
            offsets_blocking(copy, after)?,
        );
        let follow = left.len().checked_mul(after.width) == right.len().checked_mul(before.width)
            && left
                .chunks(before.width)
                .zip(right.chunks(after.width))
                .all(|(before, after)| {
                    i128::from(big_endian(after)) - i128::from(big_endian(before)) == shift
                });
        if !follow {
            return Ok(false);
        }
    }
    Ok(true)
}

fn mp4_chunk_offsets_blocking(file: &mut File) -> io::Result<Option<Vec<ChunkOffsets>>> {
    let whole = 0..file.metadata()?.len();
    let movie = atoms_blocking(file, &whole)?
        .and_then(|atoms| atoms.into_iter().find(|atom| atom.kind == *MP4_MOVIE));
    movie.map_or(Ok(None), |movie| chunk_offsets_blocking(file, &movie.body))
}

fn offsets_blocking(file: &mut File, table: &ChunkOffsets) -> io::Result<Vec<u8>> {
    read_at_blocking(file, table.entries.start, length(&table.entries))
}

#[cfg(test)]
mod test {
    use cider_test_support::media_files;
    use lofty::config::WriteOptions;
    use lofty::file::FileType;
    use lofty::prelude::{Accessor as _, TagExt as _};
    use lofty::tag::{ItemKey, Tag, TagType};
    use tempfile::TempDir;

    use crate::audio_fixtures::{self, RECORDING, atom, flac_with_extras};

    use super::{RetagError, retaggable_type_blocking, same_payload, verify_audio_blocking};

    #[test]
    fn a_changed_audio_byte_fails_the_audio_check() {
        let dir = TempDir::new().expect("tempdir");
        let source = flac_with_extras(&dir);
        let copy = dir.path().join("copy.flac");
        let mut bytes = std::fs::read(&source).expect("bytes");
        *bytes.last_mut().expect("audio") ^= 0x01;
        std::fs::write(&copy, bytes).expect("copy");

        assert!(
            matches!(
                verify_audio_blocking(&source, &copy),
                Err(RetagError::AudioChanged)
            ),
            "one flipped audio byte is caught",
        );
    }

    #[test]
    fn an_mp3_holds_its_own_sound_whatever_stands_behind_it() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("01.mp3");
        let older = [b"TAG".as_slice(), &[b' '; 125]].concat();
        let longer_than_a_frame = audio_fixtures::ape_tag(1500);

        let verdicts = [
            Vec::new(),
            older.clone(),
            longer_than_a_frame.clone(),
            [longer_than_a_frame, older].concat(),
        ]
        .map(|behind| {
            let song = [media_files::bare_mp3().repeat(4), behind].concat();
            std::fs::write(&path, song).expect("mp3");
            verify_audio_blocking(&path, &path).map_err(|err| err.to_string())
        });

        assert_eq!(
            [const { Ok::<(), String>(()) }; 4],
            verdicts,
            "with nothing, an ID3v1 tag, an APE tag and both behind the sound",
        );
    }

    #[test]
    fn a_64_bit_atom_size_near_the_top_of_u64_fails_the_check() {
        let atom = [
            1_u32.to_be_bytes().as_slice(),
            b"mdat",
            &(u64::MAX - 3).to_be_bytes(),
            b"audio",
        ]
        .concat();

        assert!(
            refused_as_mp4(&atom),
            "a size whose end would wrap is refused, never walked",
        );
    }

    #[test]
    fn a_zero_length_atom_fails_the_check() {
        let atom = [
            1_u32.to_be_bytes().as_slice(),
            b"free",
            &0_u64.to_be_bytes(),
            &atom(b"mdat", b"audio"),
        ]
        .concat();

        assert!(
            refused_as_mp4(&atom),
            "an atom shorter than its own header would stall the walk and is refused",
        );
    }

    #[test]
    fn an_atom_running_past_the_file_end_fails_the_check() {
        let atom = [1_000_u32.to_be_bytes().as_slice(), b"mdat", b"audio"].concat();

        assert!(
            refused_as_mp4(&atom),
            "a size past the end of the file is refused",
        );
    }

    #[test]
    fn a_flac_block_running_past_the_file_end_fails_the_check() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("01.flac");
        std::fs::write(&path, b"fLaC\x80\xFF\xFF\xFFfar too short").expect("flac");

        assert!(
            matches!(
                verify_audio_blocking(&path, &path),
                Err(RetagError::AudioChanged)
            ),
            "a metadata block longer than the file is refused",
        );
    }

    #[test]
    fn chunk_offsets_that_stay_behind_the_media_data_fail_the_check() {
        let dir = TempDir::new().expect("tempdir");
        let source = dir.path().join("01.m4a");
        let copy = dir.path().join("copy.m4a");
        let song = audio_fixtures::minimal_m4a(&[b"first chunk", b"second chunk"], false);
        let media = atom(b"mdat", b"first chunksecond chunk");
        let before = &song[..song.len() - media.len()];
        std::fs::write(&source, &song).expect("m4a");
        std::fs::write(&copy, [before, &atom(b"free", b""), &media].concat()).expect("copy");

        assert!(
            matches!(
                verify_audio_blocking(&source, &copy),
                Err(RetagError::AudioChanged)
            ),
            "the media data moved and the offsets did not follow",
        );
    }

    #[test]
    fn audio_behind_two_id3v2_tags_is_found_whatever_they_hold() {
        let dir = TempDir::new().expect("tempdir");
        let tag = |len: u8| {
            [
                b"ID3\x04\0\0\0\0\0".as_slice(),
                &[len],
                &vec![0; len.into()],
            ]
            .concat()
        };
        let written = |name: &str, tags: &[u8]| {
            let path = dir.path().join(name);
            let song = [tags, &media_files::bare_mp3()].concat();
            std::fs::write(&path, song).expect("mp3");
            path
        };
        let source = written("01.mp3", &[tag(20), tag(30)].concat());
        let copy = written("copy.mp3", &[tag(90), tag(10)].concat());

        assert_eq!(
            Ok(()),
            verify_audio_blocking(&source, &copy).map_err(|err| err.to_string()),
            "the frames begin behind the last of the tags",
        );
    }

    #[test]
    fn a_song_is_as_long_as_its_sound_whatever_a_reader_makes_of_the_tags_before_it() {
        let dir = TempDir::new().expect("tempdir");
        let written = |name: &str, tags: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, [tags, &media_files::bare_mp3()].concat()).expect("mp3");
            path
        };
        let not_packed = b"XYZ1\0\0\0\x0E\0\x09\0\0\0\x0Anot packed";
        let copy = written("copy.mp3", b"");

        let verdicts = [
            [
                b"ID3\x04\0\x40\0\0\0\x1E\0\0\0\x06\x01\0".as_slice(),
                not_packed,
            ]
            .concat(),
            [
                b"ID3\x02\0\0\0\0\0\0ID3\x04\0\x10\0\0\0\x003DI\x04\0\x10\0\0\0\0".as_slice(),
                b"ID3\x02\0\0\0\0\0\x11PIC\0\0\x0B\0JPG\x03\0\xFF\0\0\0\xFF",
            ]
            .concat(),
        ]
        .map(|tags| {
            verify_audio_blocking(&written("01.mp3", &tags), &copy).map_err(|err| err.to_string())
        });

        assert_eq!(
            [Ok(()), Ok(())],
            verdicts,
            "behind an extended header beside a frame that does not read, and behind the footer \
             of a second tag",
        );
    }

    #[test]
    fn a_song_behind_two_tags_is_told_by_its_sound_and_not_by_a_picture_in_the_second() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("song");
        let picture = b"PIC\0\0\x08\0JPG\x03\0\xFF\xF1";
        let tags = [
            b"ID3\x04\0\0\0\0\0\0ID3\x02\0\0\0\0\0\x0E".as_slice(),
            picture,
        ]
        .concat();
        std::fs::write(&path, [tags, media_files::bare_mp3()].concat()).expect("mp3");

        assert_eq!(
            Ok(FileType::Mpeg),
            retaggable_type_blocking(&path).map_err(|err| err.to_string()),
        );
    }

    #[tokio::test]
    async fn only_a_file_holding_audio_shares_its_payload_with_another() {
        let dir = TempDir::new().expect("tempdir");
        let tagged = |name: &str, stream: &[u8], title: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, stream).expect("flac");
            let mut tag = Tag::new(TagType::VorbisComments);
            tag.set_title(title.to_owned());
            tag.insert_text(ItemKey::MusicBrainzRecordingId, RECORDING.to_owned());
            tag.save_to_path(&path, WriteOptions::default())
                .expect("flac tags");
            path
        };
        let frameless = &audio_fixtures::flac_stream()[..42];
        let other_audio = [frameless, b"\xFF\xF8 other audio frames".as_slice()].concat();
        let held = tagged("held.flac", &audio_fixtures::flac_stream(), "Live at 2:37");
        let retagged = tagged("copy.flac", &audio_fixtures::flac_stream(), "Live at 2-37");
        let other = tagged("other.flac", &other_audio, "Live at 2:37");
        let empty_held = tagged("empty-held.flac", frameless, "Live at 2:37");
        let empty_copy = tagged("empty-copy.flac", frameless, "Live at 2-37");

        let mut shared = Vec::new();
        for (copy, of) in [
            (&retagged, &held),
            (&other, &held),
            (&empty_copy, &empty_held),
        ] {
            shared.push(same_payload(copy, of).await.expect("the comparison"));
        }

        assert_eq!(
            vec![true, false, false],
            shared,
            "a copy holds the held file's audio under other tags; other frames do not, and two \
             streams holding no audio share no content",
        );
    }

    // An MP4 of `ftyp` and `atoms`, checked against itself: a layout the walk
    // refuses fails the check even between identical files.
    fn refused_as_mp4(atoms: &[u8]) -> bool {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("01.m4a");
        let ftyp = atom(b"ftyp", b"M4A \0\0\0\0M4A isom");
        std::fs::write(&path, [ftyp.as_slice(), atoms].concat()).expect("m4a");
        matches!(
            verify_audio_blocking(&path, &path),
            Err(RetagError::AudioChanged)
        )
    }
}
