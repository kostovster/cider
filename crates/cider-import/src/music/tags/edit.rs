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
