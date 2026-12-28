//! The other blocks and entries of a FLAC file's head, and what stands before it.

use std::fs::File;

use crate::music::octets::{length, read_at_blocking};
use crate::music::payload;
use crate::music::tags::RetagError;
use crate::music::tags::vorbis::{COMMENTS, Comments, MAX_BLOCK_BYTES, PADDING, VENDOR};

use super::{Bytes, Part};

const COUNT_BYTES: usize = 4;
const UNREAD: RetagError = RetagError::Layout("comments that do not fill their block");

pub(super) fn parts_blocking(
    file: &mut File,
    keys: &[&'static str],
) -> Result<Vec<Part>, RetagError> {
    let end = file.metadata().map_err(RetagError::Read)?.len();
    let start = payload::id3v2_tags_blocking(file, end)
        .map_err(RetagError::Read)?
        .ok_or(UNREAD)?
        .last()
        .map_or(0, |tag| tag.whole.end);
    let blocks = payload::flac_blocks_blocking(file, start, end)
        .map_err(RetagError::Read)?
        .ok_or(UNREAD)?;
    let mut parts = vec![Part {
        what: b"before the stream".to_vec(),
        bytes: Bytes::At(0..start),
    }];
    let mut commented = Vec::new();
    let mut vendor = None;
    let mut left = MAX_BLOCK_BYTES;
    for block in blocks {
        match block.kind {
            PADDING => {}
            COMMENTS => {
                left = usize::try_from(length(&block.body))
                    .ok()
                    .and_then(|len| left.checked_sub(len))
                    .ok_or(UNREAD)?;
                let body = read_at_blocking(file, block.body.start, length(&block.body))
                    .map_err(RetagError::Read)?;
                let (said, entries) = entries(&body).ok_or(UNREAD)?;
                vendor.get_or_insert_with(|| said.to_vec());
                commented.extend(
                    entries
                        .into_iter()
                        .filter(|entry| keys.iter().all(|key| Comments::keeps(entry, key)))
                        .map(|entry| Part {
                            what: b"comment".to_vec(),
                            bytes: Bytes::Held(entry.to_vec()),
                        }),
                );
            }
            kind => parts.push(Part {
                what: vec![kind],
                bytes: Bytes::At(block.body),
            }),
        }
    }
    parts.push(Part {
        what: b"vendor".to_vec(),
        bytes: Bytes::Held(vendor.unwrap_or_else(|| VENDOR.to_vec())),
    });
    parts.append(&mut commented);
    Ok(parts)
}

// The vendor and every entry; `None` when they do not fill the block.
fn entries(block: &[u8]) -> Option<(&[u8], Vec<&[u8]>)> {
    let (vendor, rest) = counted(block)?;
    let (count, mut rest) = rest.split_first_chunk::<COUNT_BYTES>()?;
    let mut entries = Vec::new();
    for _entry in 0..u32::from_le_bytes(*count) {
        let (entry, behind) = counted(rest)?;
        entries.push(entry);
        rest = behind;
    }
    rest.is_empty().then_some((vendor, entries))
}

fn counted(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (count, rest) = bytes.split_first_chunk::<COUNT_BYTES>()?;
    rest.split_at_checked(usize::try_from(u32::from_le_bytes(*count)).ok()?)
}
