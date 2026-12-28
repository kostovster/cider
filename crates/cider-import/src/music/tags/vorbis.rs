//! A FLAC file's Vorbis comments, entry by entry as they are written.

use std::fs::File;
use std::ops::Range;

use lofty::tag::TagType;

use crate::music::octets::{length, read_at_blocking};
use crate::music::payload::{self, FLAC_LAST_BLOCK_FLAG, FlacBlock};

use super::edit::{Edit, Splice};
use super::head::{self, Head, Spellings};
use super::{RetagError, TitleTags};

const STREAMINFO: u8 = 0;
pub const PADDING: u8 = 1;
pub const COMMENTS: u8 = 4;
const BLOCK_HEADER_BYTES: usize = 4;
// A block states its length in three bytes.
pub const MAX_BLOCK_BYTES: usize = 0x00FF_FFFF;
// Room for the next change of a song that had none left.
const NEW_PADDING_BYTES: usize = 1024;
const LENGTH_BYTES: usize = 4;
// Far more than any song holds; each costs memory of its own.
const MAX_ENTRIES: usize = 100_000;
pub const VENDOR: &[u8] = b"cider";
const KEY_END: u8 = b'=';
const TOO_LONG: RetagError = RetagError::Layout("comments over the 16 MB a block holds");
const NOT_FILLED: RetagError = RetagError::Layout("comments that do not fill their block");

pub struct Comments {
    vendor: Vec<u8>,
    entries: Vec<Vec<u8>>,
}

impl Comments {
    fn new() -> Self {
        Self {
            vendor: VENDOR.to_vec(),
            entries: Vec::new(),
        }
    }

    // Players differ in which of two blocks they read, so a song keeps one: the
    // first one's vendor and every entry in file order.
    fn parse_blocking(file: &mut File, blocks: &[&FlacBlock]) -> Result<Option<Self>, RetagError> {
        let mut comments: Option<Self> = None;
        for block in blocks {
            let bytes = read_at_blocking(file, block.body.start, length(&block.body))
                .map_err(RetagError::Read)?;
            let (vendor, entries) = sized(&bytes).ok_or(NOT_FILLED)?;
            comments
                .get_or_insert_with(|| Self {
                    vendor: vendor.to_vec(),
                    entries: Vec::new(),
                })
                .append(entries)?;
        }
        Ok(comments)
    }

    // Takes the counted entries of one block, whose lengths fill it exactly.
    fn append(&mut self, counted_entries: &[u8]) -> Result<(), RetagError> {
        let (count, mut rest) = counted(counted_entries).ok_or(NOT_FILLED)?;
        if MAX_ENTRIES < self.entries.len().strict_add(count) {
            return Err(RetagError::Layout("more comments than a song holds"));
        }
        for _entry in 0..count {
            let (entry, behind) = sized(rest).ok_or(NOT_FILLED)?;
            self.entries.push(entry.to_vec());
            rest = behind;
        }
        if rest.is_empty() {
            Ok(())
        } else {
            Err(NOT_FILLED)
        }
    }

    // `None` when they are more than one block can hold.
    fn to_block(&self) -> Option<Vec<u8>> {
        let count = u32::try_from(self.entries.len()).ok()?;
        let held = |bytes: &Vec<u8>| LENGTH_BYTES.strict_add(bytes.len());
        let len = self
            .entries
            .iter()
            .map(held)
            .sum::<usize>()
            .strict_add(held(&self.vendor))
            .strict_add(LENGTH_BYTES);
        if MAX_BLOCK_BYTES < len {
            return None;
        }
        let mut block = Vec::with_capacity(BLOCK_HEADER_BYTES.strict_add(len));
        block.extend(header(COMMENTS, len));
        push_sized(&mut block, &self.vendor)?;
        block.extend(count.to_le_bytes());
        for entry in &self.entries {
            push_sized(&mut block, entry)?;
        }
        Some(block)
    }

    /// Whether `entry` is another field than `key`.
    pub fn keeps(entry: &[u8], key: &str) -> bool {
        !entry
            .iter()
            .position(|byte| *byte == KEY_END)
            .is_some_and(|end| entry[..end].eq_ignore_ascii_case(key.as_bytes()))
    }
}

impl Head for Comments {
    const TYPE: TagType = TagType::VorbisComments;
    const SPELLINGS: Spellings = Spellings {
        album_artists: &["ALBUM ARTIST", "ALBUM_ARTIST", "ALBUMARTISTS"],
        disc_totals: &["TOTALDISCS", "DISCC"],
        track_totals: &["TOTALTRACKS", "TRACKC"],
        recordings: &["MUSICBRAINZ_RECORDINGID"],
        releases: &[],
        release_tracks: &[],
        source_release: &["ORGANIZATION", "ORIGINALYEAR"],
    };

    fn values(&self, key: &'static str) -> Vec<String> {
        self.entries
            .iter()
            .filter(|entry| !Self::keeps(entry, key))
            .map(|entry| String::from_utf8_lossy(&entry[key.len().strict_add(1)..]).into_owned())
            .collect()
    }

    fn put(&mut self, key: &'static str, value: &str) {
        let at = self
            .entries
            .iter()
            .position(|entry| !Self::keeps(entry, key))
            .unwrap_or(self.entries.len());
        self.remove(key);
        self.entries
            .insert(at, [key.as_bytes(), &[KEY_END], value.as_bytes()].concat());
    }

    fn remove(&mut self, key: &'static str) {
        self.entries.retain(|entry| Self::keeps(entry, key));
    }

    // The total has a field of its own.
    fn put_number(&mut self, key: &'static str, number: u16, _total: u16) {
        self.put(key, &number.to_string());
    }
}

// A block of the new head: one of the song's own, or the comments.
enum Laid<'song> {
    Kept(&'song FlacBlock),
    Comments,
}

pub fn edit_blocking(
    file: &mut File,
    path_end: u64,
    wanted: &TitleTags,
) -> Result<Edit, RetagError> {
    let start = payload::id3v2_tags_blocking(file, path_end)
        .map_err(RetagError::Read)?
        .ok_or(RetagError::Layout("an ID3v2 tag that does not end"))?
        .last()
        .map_or(0, |tag| tag.whole.end);
    let blocks = payload::flac_blocks_blocking(file, start, path_end)
        .map_err(RetagError::Read)?
        .filter(|blocks| blocks.first().is_some_and(|block| block.kind == STREAMINFO))
        .ok_or(RetagError::Layout("FLAC blocks that do not end"))?;
    let held: Vec<&FlacBlock> = blocks
        .iter()
        .filter(|block| block.kind == COMMENTS)
        .collect();
    let stated = held.iter().map(|block| length(&block.body)).sum::<u64>();
    if usize::try_from(stated).map_or(true, |stated| MAX_BLOCK_BYTES < stated) {
        return Err(TOO_LONG);
    }
    let mut comments = Comments::parse_blocking(file, &held)?.unwrap_or_else(Comments::new);
    if head::name(wanted, std::slice::from_mut(&mut comments)) {
        comments
            .to_block()
            .map(|written| lay(&blocks, written))
            .ok_or(TOO_LONG)
    } else {
        Ok(Edit::default())
    }
}

// The new head: the comments where the first ones stood or behind the stream's
// facts, and one padding that keeps the sound where it lies when it can.
fn lay(blocks: &[FlacBlock], mut comments: Vec<u8>) -> Edit {
    let commented = blocks.iter().position(|block| block.kind == COMMENTS);
    let laid = arranged(blocks, commented);
    let (first, sound) = blocks
        .first()
        .zip(blocks.last())
        .map_or((0, 0), |(first, last)| (first.start, last.body.end));
    let kept = laid
        .iter()
        .map(|laid| match laid {
            Laid::Kept(block) => length(&whole(block)),
            Laid::Comments => 0,
        })
        .sum::<u64>();
    let room = u64::try_from(comments.len())
        .ok()
        .and_then(|len| length(&(first..sound)).checked_sub(kept)?.checked_sub(len));
    let padding = padding(room);
    let last = laid
        .len()
        .strict_sub(1)
        .strict_add(usize::from(padding.is_some()));

    let mut splices: Vec<Splice> = blocks
        .iter()
        .filter(|block| matches!(block.kind, COMMENTS | PADDING))
        .map(|block| Splice {
            at: whole(block),
            bytes: Vec::new(),
        })
        .collect();
    splices.extend(laid.iter().enumerate().filter_map(|(at, laid)| match laid {
        Laid::Kept(block) if block.last != (at == last) => Some(Splice {
            at: block.start..block.start.strict_add(1),
            bytes: vec![flagged(block.kind, at == last)],
        }),
        Laid::Kept(_) => None,
        Laid::Comments => {
            comments[0] = flagged(COMMENTS, at == last);
            let at = commented.map_or(blocks[0].body.end, |at| blocks[at].start);
            Some(Splice {
                at: at..at,
                bytes: std::mem::take(&mut comments),
            })
        }
    }));
    splices.extend(padding.map(|padding| {
        let mut bytes = header(flagged(PADDING, true), padding).to_vec();
        bytes.resize(bytes.len().strict_add(padding), 0);
        Splice {
            at: sound..sound,
            bytes,
        }
    }));
    Edit::new(splices)
}

fn arranged(blocks: &[FlacBlock], commented: Option<usize>) -> Vec<Laid<'_>> {
    let mut laid = Vec::with_capacity(blocks.len());
    for (at, block) in blocks.iter().enumerate() {
        match block.kind {
            COMMENTS if commented == Some(at) => laid.push(Laid::Comments),
            COMMENTS | PADDING => {}
            _ => laid.push(Laid::Kept(block)),
        }
        if at == 0 && commented.is_none() {
            laid.push(Laid::Comments);
        }
    }
    laid
}

const fn whole(block: &FlacBlock) -> Range<u64> {
    block.start..block.body.end
}

const fn flagged(kind: u8, is_last: bool) -> u8 {
    if is_last {
        kind | FLAC_LAST_BLOCK_FLAG
    } else {
        kind
    }
}

// The length of the padding behind a head that leaves `room` in the old one's
// place, `None` with no padding at all.
fn padding(room: Option<u64>) -> Option<usize> {
    let room = room.and_then(|room| usize::try_from(room).ok());
    if room == Some(0) {
        None
    } else {
        Some(
            room.and_then(|room| room.checked_sub(BLOCK_HEADER_BYTES))
                .filter(|padding| *padding <= MAX_BLOCK_BYTES)
                .unwrap_or(NEW_PADDING_BYTES),
        )
    }
}

fn header(kind: u8, len: usize) -> [u8; BLOCK_HEADER_BYTES] {
    debug_assert!(
        len <= MAX_BLOCK_BYTES,
        "precondition: a block's length fits its header"
    );
    let [.., high, middle, low] = len.to_be_bytes();
    [kind, high, middle, low]
}

fn counted(bytes: &[u8]) -> Option<(usize, &[u8])> {
    let (length, rest) = bytes.split_first_chunk::<LENGTH_BYTES>()?;
    Some((usize::try_from(u32::from_le_bytes(*length)).ok()?, rest))
}

fn sized(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (len, rest) = counted(bytes)?;
    rest.split_at_checked(len)
}

fn push_sized(block: &mut Vec<u8>, bytes: &[u8]) -> Option<()> {
    block.extend(u32::try_from(bytes.len()).ok()?.to_le_bytes());
    block.extend_from_slice(bytes);
    Some(())
}

#[cfg(test)]
mod test;
