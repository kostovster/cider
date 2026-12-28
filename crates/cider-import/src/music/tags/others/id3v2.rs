//! The frames of an MP3's ID3v2 tags beside cider's, walked in memory of their
//! heads alone, and what lies behind the sound.

use std::fs::File;
use std::io::{self, Cursor, Read, Seek};
use std::ops::Range;

use crate::music::octets::{
    big_endian, from_synchsafe, length, read_at_blocking, zeros_end_blocking,
};
use crate::music::payload::{self, ID3V2_FOOTER_FLAG, Id3v2Place};
use crate::music::tags::RetagError;
use crate::music::tags::id3v2::{Id3v2, Role};

use super::{Bytes, Part};

const UNSYNCHRONISED: u8 = 0x80;
const EXTENDED: u8 = 0x40;
const FRAME_UNSYNCHRONISED: u8 = 0x02;
const MAX_FRAMES: usize = 10_000;
// A tag that has to be undone is read whole; a song's together no more.
const MAX_UNDONE_BYTES: u64 = 32 * 1024 * 1024;
// A description that says whose a frame is opens it.
const NAMED_BYTES: u64 = 1024 * 1024;
const UNREAD: RetagError = RetagError::Layout("ID3v2 frames that do not end");
// What a first tag takes from the older one a player no longer reads beside it.
const FROM_AN_OLDER_TAG: [&[u8]; 3] = [b"TPE1", b"TIT2", b"UFID"];

pub(super) struct TagsRead {
    pub(super) parts: Vec<Part>,
    pub(super) has_tag: bool,
    // The other reader takes its frames for something they are not.
    pub(super) is_read_otherwise: bool,
}

struct FrameAt {
    id: Vec<u8>,
    flags: [u8; 2],
    body: Range<u64>,
}

struct Walk {
    frames: Vec<FrameAt>,
    end: u64,
}

struct Reading {
    frames: Vec<FrameAt>,
    // Its sizes are plain where 2.4 states them synchsafe.
    is_plain: bool,
}

impl Reading {
    // The bytes of `body`, which it was read from, up to its last frame's end.
    fn held<'body>(&self, body: &'body [u8]) -> Option<&'body [u8]> {
        let end = self.frames.last().map_or(0, |frame| frame.body.end);
        body.get(..usize::try_from(end).ok()?)
    }
}

pub(super) fn parts_blocking(
    file: &mut File,
    keys: &[&'static str],
) -> Result<TagsRead, RetagError> {
    let end = file.metadata().map_err(RetagError::Read)?.len();
    let tags = payload::id3v2_tags_blocking(file, end)
        .map_err(RetagError::Read)?
        .ok_or(UNREAD)?;
    let mut read = TagsRead {
        parts: Vec::new(),
        has_tag: !tags.is_empty(),
        // It passes over the first tag's footer alone, and any other hides from
        // it the tag behind.
        is_read_otherwise: tags
            .iter()
            .skip(1)
            .any(|tag| tag.flags & ID3V2_FOOTER_FLAG != 0),
    };
    let mut undone = MAX_UNDONE_BYTES;
    for tag in &tags {
        read.parts.push(Part {
            what: vec![b't', b'a', b'g', tag.version],
            bytes: Bytes::Held(Vec::new()),
        });
        read.is_read_otherwise |= tag_blocking(file, tag, keys, &mut undone, &mut read.parts)?;
    }
    if tags.is_empty() {
        read.parts.push(Part {
            what: b"tag\x04".to_vec(),
            bytes: Bytes::Held(Vec::new()),
        });
    }
    let behind = payload::mpeg_trailer_start_blocking(file, end)
        .map_err(RetagError::Read)?
        .ok_or(UNREAD)?;
    read.parts.push(Part {
        what: b"behind the sound".to_vec(),
        bytes: Bytes::At(behind..end),
    });
    Ok(read)
}

// The copy of a song that had no tag, without what its first one took along.
pub(super) fn first_parts_blocking(
    file: &mut File,
    keys: &[&'static str],
) -> Result<TagsRead, RetagError> {
    parts_blocking(file, keys).map(|mut read| {
        read.parts
            .retain(|part| !FROM_AN_OLDER_TAG.iter().any(|id| part.what.starts_with(id)));
        read
    })
}

// `true` when the other reader reads the tag otherwise.
fn tag_blocking(
    file: &mut File,
    tag: &Id3v2Place,
    keys: &[&'static str],
    undone: &mut u64,
    parts: &mut Vec<Part>,
) -> Result<bool, RetagError> {
    let whole = tag.flags & UNSYNCHRONISED != 0;
    // It takes what an extended header holds past its flags for the padding.
    let is_extended = tag.flags & EXTENDED != 0;
    if whole && tag.version < 4 {
        *undone = undone.checked_sub(length(&tag.body)).ok_or(UNREAD)?;
        let stands =
            read_at_blocking(file, tag.body.start, length(&tag.body)).map_err(RetagError::Read)?;
        if let Some(plain) = undo(&stands) {
            let as_it_stands = held_blocking(&stands, tag)?;
            let reading = held_blocking(&plain, tag)?.ok_or(UNREAD)?;
            // It says two things, and nothing tells which.
            if as_it_stands.is_some_and(|other| other.held(&stands) != reading.held(&plain)) {
                return Err(UNREAD);
            }
            foreign_blocking(
                &mut Cursor::new(&plain),
                tag,
                reading.frames,
                keys,
                parts,
                |source, at| read_at_blocking(source, at.start, length(at)).map(Bytes::Held),
            )?;
            return Ok(is_extended);
        }
    }
    let reading = reading_blocking(file, tag, &tag.body)
        .map_err(RetagError::Read)?
        .ok_or(UNREAD)?;
    let is_plain = reading.is_plain;
    foreign_blocking(file, tag, reading.frames, keys, parts, |_file, at| {
        Ok(Bytes::At(at.clone()))
    })?;
    Ok(whole || is_plain || is_extended)
}

fn foreign_blocking<S, F>(
    source: &mut S,
    tag: &Id3v2Place,
    frames: Vec<FrameAt>,
    keys: &[&'static str],
    parts: &mut Vec<Part>,
    bytes_blocking: F,
) -> Result<(), RetagError>
where
    S: Read + Seek,
    F: Fn(&mut S, &Range<u64>) -> io::Result<Bytes>,
{
    let mut others = Vec::new();
    for FrameAt {
        id,
        mut flags,
        body,
    } in frames
    {
        let opening = if length(&body) <= NAMED_BYTES {
            read_at_blocking(source, body.start, length(&body)).map_err(RetagError::Read)?
        } else {
            Vec::new()
        };
        if tag.version == 4 && tag.flags & UNSYNCHRONISED != 0 {
            flags[1] |= FRAME_UNSYNCHRONISED;
        }
        // The names go first, whether or not they are written.
        let among = match Id3v2::role(tag.version, &id, flags, opening, keys) {
            Role::Written => continue,
            Role::Name => &mut *parts,
            Role::Other => &mut others,
        };
        among.push(Part {
            what: [&id[..], &flags].concat(),
            bytes: bytes_blocking(source, &body).map_err(RetagError::Read)?,
        });
    }
    parts.append(&mut others);
    Ok(())
}

fn held_blocking(body: &[u8], tag: &Id3v2Place) -> Result<Option<Reading>, RetagError> {
    let end = u64::try_from(body.len()).map_err(|_err| UNREAD)?;
    reading_blocking(&mut Cursor::new(body), tag, &(0..end)).map_err(RetagError::Read)
}

// The tag's frames, by the one way to read them that ends where nothing but
// zeros follows.
fn reading_blocking<S>(
    source: &mut S,
    tag: &Id3v2Place,
    body: &Range<u64>,
) -> io::Result<Option<Reading>>
where
    S: Read + Seek,
{
    let start = if tag.flags & EXTENDED == 0 {
        Some(body.start)
    } else {
        behind_extended_blocking(source, tag.version, body)?
    };
    let Some(within) = start
        .filter(|start| *start <= body.end)
        .map(|start| start..body.end)
    else {
        return Ok(None);
    };
    let plain = walk_blocking(source, tag.version, false, &within)?;
    let synchsafe = if tag.version == 4 {
        walk_blocking(source, tag.version, true, &within)?
    } else {
        None
    };
    Ok(match (synchsafe, plain) {
        // A plain walk that ends behind the other took padding for its last
        // frame's.
        (Some(synchsafe), Some(plain)) => (synchsafe.end < plain.end || synchsafe.is(&plain))
            .then_some(Reading {
                frames: synchsafe.frames,
                is_plain: false,
            }),
        (Some(walk), None) => Some(Reading {
            frames: walk.frames,
            is_plain: false,
        }),
        (None, Some(walk)) => Some(Reading {
            frames: walk.frames,
            is_plain: tag.version == 4,
        }),
        (None, None) => None,
    })
}

fn behind_extended_blocking<S>(
    source: &mut S,
    version: u8,
    body: &Range<u64>,
) -> io::Result<Option<u64>>
where
    S: Read + Seek,
{
    let size = read_at_blocking(source, body.start, length(body).min(4))?;
    // The size counts itself in 2.4 alone.
    let len = match size.first_chunk::<4>() {
        Some(size) if version == 4 => from_synchsafe(*size),
        Some(size) => big_endian(size).checked_add(4),
        None => None,
    };
    Ok(len.and_then(|len| body.start.checked_add(len)))
}

impl Walk {
    fn is(&self, other: &Self) -> bool {
        self.frames
            .iter()
            .map(|frame| &frame.body)
            .eq(other.frames.iter().map(|frame| &frame.body))
    }
}

fn walk_blocking<S>(
    source: &mut S,
    version: u8,
    synchsafe: bool,
    within: &Range<u64>,
) -> io::Result<Option<Walk>>
where
    S: Read + Seek,
{
    let (id_bytes, header_bytes) = if version == 2 { (3, 6) } else { (4, 10) };
    let mut frames = Vec::new();
    let mut at = within.start;
    while at < within.end && frames.len() < MAX_FRAMES {
        let header = read_at_blocking(source, at, within.end.strict_sub(at).min(header_bytes))?;
        if header.first() == Some(&0) {
            break;
        }
        let Some((id, rest)) = header.split_at_checked(id_bytes).filter(|(id, _rest)| {
            id.iter()
                .all(|letter| letter.is_ascii_uppercase() || letter.is_ascii_digit())
        }) else {
            return Ok(None);
        };
        let size = match rest {
            [_, _, _] => Some(big_endian(rest)),
            [size @ .., _, _] if synchsafe => {
                size.first_chunk().and_then(|size| from_synchsafe(*size))
            }
            [size @ .., _, _] => Some(big_endian(size)),
            _ => None,
        };
        let body = at.strict_add(header_bytes);
        let Some(end) = size
            .and_then(|size| body.checked_add(size))
            .filter(|end| *end <= within.end)
        else {
            return Ok(None);
        };
        frames.push(FrameAt {
            id: id.to_vec(),
            flags: match rest {
                [_, _, _, _, status, format] => [*status, *format],
                _ => [0; 2],
            },
            body: body..end,
        });
        at = end;
    }
    let is_ended = zeros_end_blocking(source, &(at..within.end))? == within.end;
    Ok(is_ended.then_some(Walk { frames, end: at }))
}

// `None` for a body that says itself that it was never unsynchronised.
fn undo(body: &[u8]) -> Option<Vec<u8>> {
    let mut plain = Vec::with_capacity(body.len());
    let mut bytes = body.iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        plain.push(byte);
        if byte == u8::MAX {
            if bytes.peek().is_some_and(|next| 0xE0 <= *next) {
                return None;
            }
            bytes.next_if_eq(&0);
        }
    }
    Some(plain)
}
