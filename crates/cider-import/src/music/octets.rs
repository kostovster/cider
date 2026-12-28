//! Reading and stating the numbers and stretches a song's head is made of.

use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;

/// The size bytes of an ID3v2 tag or frame.
pub const SYNCHSAFE_BYTES: usize = 4;
// Seven bits of each byte of a synchsafe size count.
const SYNCHSAFE_BITS: u32 = 7;
const SYNCHSAFE_MASK: u8 = 0x7F;
const MAX_SYNCHSAFE: u64 = 0x0FFF_FFFF;
const ZEROS_READ_BYTES: u64 = 64 * 1024;

pub const fn length(range: &Range<u64>) -> u64 {
    range.end.strict_sub(range.start)
}

pub fn big_endian(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0, |value, byte| (value << u8::BITS) | u64::from(*byte))
}

/// `None` for a size with a high bit set, which no synchsafe one has.
pub fn from_synchsafe(size: [u8; SYNCHSAFE_BYTES]) -> Option<u64> {
    size.iter()
        .all(|byte| *byte <= SYNCHSAFE_MASK)
        .then(|| from_synchsafe_masked(size))
}

/// A size read by its seven low bits a byte, whatever the high ones say.
pub fn from_synchsafe_masked(size: [u8; SYNCHSAFE_BYTES]) -> u64 {
    size.iter().fold(0, |value, byte| {
        (value << SYNCHSAFE_BITS) | u64::from(byte & SYNCHSAFE_MASK)
    })
}

/// `None` for a size over the 28 bits it holds.
pub fn to_synchsafe(size: u64) -> Option<[u8; SYNCHSAFE_BYTES]> {
    (size <= MAX_SYNCHSAFE).then(|| {
        [3, 2, 1, 0].map(|place| {
            let [.., byte] = (size >> (place * SYNCHSAFE_BITS)).to_be_bytes();
            byte & SYNCHSAFE_MASK
        })
    })
}

/// Where the zeros at the start of `within` end.
///
/// # Errors
/// Any failure to read the song.
pub fn zeros_end_blocking<S>(source: &mut S, within: &Range<u64>) -> io::Result<u64>
where
    S: Read + Seek,
{
    let mut at = within.start;
    while at < within.end {
        let len = within.end.strict_sub(at).min(ZEROS_READ_BYTES);
        let bytes = read_at_blocking(source, at, len)?;
        let zeros = bytes.iter().take_while(|byte| **byte == 0).count();
        at = at.strict_add(u64::try_from(zeros).unwrap_or(len));
        if zeros < bytes.len() {
            break;
        }
    }
    Ok(at)
}

/// The `len` bytes at `at`.
///
/// # Errors
/// [`io::ErrorKind::UnexpectedEof`] when they are not all there, and any other
/// failure to read the song.
pub fn read_at_blocking<S>(source: &mut S, at: u64, len: u64) -> io::Result<Vec<u8>>
where
    S: Read + Seek,
{
    let mut bytes = Vec::new();
    source.seek(SeekFrom::Start(at))?;
    source.by_ref().take(len).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).ok() == Some(len) {
        Ok(bytes)
    } else {
        Err(io::Error::from(io::ErrorKind::UnexpectedEof))
    }
}

#[cfg(test)]
mod test {
    use proptest::prelude::*;

    use super::{from_synchsafe, to_synchsafe};

    proptest! {
        #[test]
        fn a_synchsafe_size_reads_back_and_none_has_a_high_bit(size in 0_u64..0x1000_0000) {
            let stated = to_synchsafe(size);
            prop_assert!(stated.is_some_and(|stated| stated.iter().all(|byte| *byte < 0x80)));
            prop_assert_eq!(Some(size), stated.and_then(from_synchsafe));
        }

        #[test]
        fn a_size_over_28_bits_has_no_synchsafe_form(size in 0x1000_0000_u64..) {
            prop_assert_eq!(None, to_synchsafe(size));
        }
    }
}
