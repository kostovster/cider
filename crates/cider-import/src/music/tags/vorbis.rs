//! A FLAC file's Vorbis comments, entry by entry as they are written.

use std::fs::File;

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

    // `None` unless the lengths it states fill `block` exactly.
    fn parse(block: &[u8]) -> Option<Self> {
        let (vendor, rest) = sized(block)?;
        let (count, mut rest) = counted(rest)?;
        if MAX_ENTRIES < count {
            return None;
        }
        let mut entries = Vec::new();
        for _entry in 0..count {
            let (entry, behind) = sized(rest)?;
            entries.push(entry.to_vec());
            rest = behind;
        }
        rest.is_empty().then(|| Self {
            vendor: vendor.to_vec(),
            entries,
        })
    }

    // Players differ in which of two blocks they read, so a song keeps one: the
    // first one's vendor and every entry in file order.
    fn join(self, later: Self) -> Self {
        Self {
            entries: [self.entries, later.entries].concat(),
            ..self
        }
    }

    // `None` when they are more than one block can hold.
    fn to_block(&self) -> Option<Vec<u8>> {
        let count = u32::try_from(self.entries.len()).ok()?;
        let mut body = prefixed(&self.vendor)?;
        body.extend_from_slice(&count.to_le_bytes());
        for entry in &self.entries {
            body.extend(prefixed(entry)?);
        }
        block(COMMENTS, &body)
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
    let stated = held
        .iter()
        .fold(0, |sum: u64, block| sum.saturating_add(length(&block.body)));
    if usize::try_from(stated).map_or(true, |stated| MAX_BLOCK_BYTES < stated) {
        return Err(TOO_LONG);
    }
    let mut comments = held
        .iter()
        .try_fold(None, |joined: Option<Comments>, block| {
            let read = read_at_blocking(file, block.body.start, length(&block.body))
                .map_err(RetagError::Read)?;
            let read = Comments::parse(&read)
                .ok_or(RetagError::Layout("comments that do not fill their block"))?;
            Ok(Some(match joined {
                Some(joined) => joined.join(read),
                None => read,
            }))
        })?
        .unwrap_or_else(Comments::new);
    if head::name(wanted, std::slice::from_mut(&mut comments)) {
        comments
            .to_block()
            .map(|written| lay(&blocks, &written))
            .ok_or(TOO_LONG)
    } else {
        Ok(Edit::default())
    }
}

// The new head: the comments where the first ones stood or behind the stream's
// facts, and one padding that keeps the sound where it lies when it can.
fn lay(blocks: &[FlacBlock], comments: &[u8]) -> Edit {
    let commented = blocks.iter().position(|block| block.kind == COMMENTS);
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
    let (first, sound) = blocks
        .first()
        .zip(blocks.last())
        .map_or((0, 0), |(first, last)| (first.start, last.body.end));
    let kept = laid.iter().fold(0, |sum: u64, laid| {
        sum.saturating_add(match laid {
            Laid::Kept(block) => length(&(block.start..block.body.end)),
            Laid::Comments => u64::try_from(comments.len()).unwrap_or(u64::MAX),
        })
    });
    let padding = padding(sound.strict_sub(first).checked_sub(kept));

    let last = laid
        .len()
        .strict_sub(1)
        .strict_add(usize::from(padding.is_some()));
    let flagged = |at: usize, kind: u8| kind | if at == last { FLAC_LAST_BLOCK_FLAG } else { 0 };
    let gone = blocks
        .iter()
        .filter(|block| matches!(block.kind, COMMENTS | PADDING))
        .map(|block| Splice {
            at: block.start..block.body.end,
            bytes: Vec::new(),
        });
    let comments_at = commented.map_or_else(
        || blocks.first().map_or(first, |block| block.body.end),
        |at| blocks[at].start,
    );
    let changed = laid.iter().enumerate().filter_map(|(at, laid)| match laid {
        Laid::Kept(block) => (block.last != (at == last)).then(|| Splice {
            at: block.start..block.start.strict_add(1),
            bytes: vec![flagged(at, block.kind)],
        }),
        Laid::Comments => {
            let mut bytes = comments.to_vec();
            bytes[0] = flagged(at, COMMENTS);
            Some(Splice {
                at: comments_at..comments_at,
                bytes,
            })
        }
    });
    let padded = padding.map(|padding| Splice {
        at: sound..sound,
        bytes: [
            &header(flagged(last, PADDING), padding)[..],
            &vec![0; padding],
        ]
        .concat(),
    });
    Edit::new(gone.chain(changed).chain(padded).collect())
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

fn block(kind: u8, body: &[u8]) -> Option<Vec<u8>> {
    (body.len() <= MAX_BLOCK_BYTES).then(|| [&header(kind, body.len())[..], body].concat())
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

fn prefixed(bytes: &[u8]) -> Option<Vec<u8>> {
    let len = u32::try_from(bytes.len()).ok()?;
    Some([&len.to_le_bytes()[..], bytes].concat())
}

#[cfg(test)]
mod test;
