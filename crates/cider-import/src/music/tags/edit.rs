//! What a tag write changes of a song, as stretches of the file replaced; every
//! byte outside them is copied as it is.

use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::ops::Range;

/// A stretch of a file and the bytes that stand in its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Splice {
    pub at: Range<u64>,
    pub bytes: Vec<u8>,
}

/// A part of a new head: bytes the song has already, or new ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Kept(Range<u64>),
    New(Vec<u8>),
}

/// The splices that put `pieces` in the place of `whole`, in which the kept
/// ones lie in the order of the file.
pub fn in_place_of(whole: &Range<u64>, pieces: Vec<Piece>) -> Vec<Splice> {
    let mut splices = Vec::new();
    let mut taken = whole.start;
    let mut pending = Vec::new();
    let mut put = |at: Range<u64>, bytes: Vec<u8>| {
        if !at.is_empty() || !bytes.is_empty() {
            splices.push(Splice { at, bytes });
        }
    };
    for piece in pieces {
        match piece {
            Piece::New(bytes) => pending.extend(bytes),
            Piece::Kept(kept) if kept.is_empty() => {}
            Piece::Kept(kept) => {
                debug_assert!(
                    taken <= kept.start && kept.end <= whole.end,
                    "precondition: kept pieces follow each other in the stretch",
                );
                put(taken..kept.start, std::mem::take(&mut pending));
                taken = kept.end;
            }
        }
    }
    put(taken..whole.end, pending);
    splices
}

/// The stretches of a song a tag write replaces, in file order; none when the
/// song carries every name already.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Edit {
    splices: Vec<Splice>,
}

impl Edit {
    pub fn new(mut splices: Vec<Splice>) -> Self {
        splices.sort_by_key(|splice| (splice.at.start, splice.at.end));
        debug_assert!(
            splices.is_sorted_by(|before, after| before.at.end <= after.at.start),
            "precondition: no two splices replace the same byte",
        );
        Self { splices }
    }

    pub const fn is_empty(&self) -> bool {
        self.splices.is_empty()
    }

    /// How many bytes it holds that the song does not have.
    #[cfg(test)]
    pub fn new_bytes(&self) -> usize {
        self.splices.iter().map(|splice| splice.bytes.len()).sum()
    }

    pub fn copy_blocking(&self, source: &mut File, copy: &mut File) -> io::Result<()> {
        let end = source.metadata()?.len();
        let kept = self.splices.iter().try_fold(0, |from, splice| {
            copy_range_blocking(source, copy, from..splice.at.start)?;
            copy.write_all(&splice.bytes).map(|()| splice.at.end)
        })?;
        copy_range_blocking(source, copy, kept..end)
    }
}

// From file to file, so a song is never read into memory.
fn copy_range_blocking(source: &mut File, copy: &mut File, range: Range<u64>) -> io::Result<()> {
    let wanted = range.end.saturating_sub(range.start);
    source.seek(SeekFrom::Start(range.start))?;
    if io::copy(&mut io::Read::by_ref(source).take(wanted), copy)? == wanted {
        Ok(())
    } else {
        Err(io::Error::from(io::ErrorKind::UnexpectedEof))
    }
}
