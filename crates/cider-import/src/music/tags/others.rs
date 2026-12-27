//! What a song says beside cider's names, read apart from the writer, so that a
//! copy takes the song's name only with all of it.

use std::fs::File;
use std::io::{self, Cursor, Read, Seek as _, SeekFrom};
use std::ops::Range;
use std::path::Path;

use lofty::file::FileType;

use crate::fs::FileOpError;
use crate::fs::compare;
use crate::music::octets::length;

use super::head;
use super::{RetagError, TitleTags};

mod id3v2;

// One thing a song holds beside cider's names: what it is, and its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Part {
    what: Vec<u8>,
    bytes: Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Bytes {
    // Where the file holds them.
    At(Range<u64>),
    Held(Vec<u8>),
}

impl Bytes {
    fn len(&self) -> Option<u64> {
        match self {
            Self::At(at) => Some(length(at)),
            Self::Held(bytes) => u64::try_from(bytes.len()).ok(),
        }
    }

    fn reader_blocking<'part>(
        &'part self,
        file: &'part mut File,
    ) -> io::Result<Box<dyn Read + 'part>> {
        Ok(match self {
            Self::At(at) => {
                file.seek(SeekFrom::Start(at.start))?;
                Box::new(file.take(length(at)))
            }
            Self::Held(bytes) => Box::new(Cursor::new(bytes.as_slice())),
        })
    }
}

// Everything of `source` that is none of cider's names is in `copy` as it was,
// byte for byte and in its order.
pub(super) fn verify_blocking(
    source: &Path,
    copy: &Path,
    file_type: FileType,
    wanted: &TitleTags,
) -> Result<(), RetagError> {
    let open = |path: &Path| File::open(path).map_err(RetagError::Read);
    let (mut song, mut written) = (open(source)?, open(copy)?);
    let seen = match file_type {
        FileType::Mpeg => {
            let keys = head::own_keys::<super::id3v2::Id3v2>(wanted);
            let held = id3v2::parts_blocking(&mut song, &keys)?;
            let kept = if held.has_tag {
                id3v2::parts_blocking(&mut written, &keys)
            } else {
                id3v2::first_parts_blocking(&mut written, &keys)
            }
            .map_err(of_the_copy)?;
            same_blocking(
                &held.parts,
                (&mut song, source),
                &kept.parts,
                (&mut written, copy),
            )?
        }
        _ => true,
    };
    if seen {
        Ok(())
    } else {
        Err(RetagError::OthersChanged)
    }
}

// A copy whose head no longer reads is not what the song had.
fn of_the_copy(err: RetagError) -> RetagError {
    match err {
        RetagError::Layout(_) => RetagError::OthersChanged,
        err => err,
    }
}

fn same_blocking(
    held: &[Part],
    (song, source): (&mut File, &Path),
    kept: &[Part],
    (written, copy): (&mut File, &Path),
) -> Result<bool, RetagError> {
    let named = held.len() == kept.len()
        && held
            .iter()
            .zip(kept)
            .all(|(held, kept)| held.what == kept.what && held.bytes.len() == kept.bytes.len());
    let failed = |path: &Path, err: io::Error| RetagError::Check(FileOpError::from_io(path, err));
    held.iter().zip(kept).try_fold(named, |same, (held, kept)| {
        if same {
            let mut held = held
                .bytes
                .reader_blocking(song)
                .map_err(|err| failed(source, err))?;
            let mut kept = kept
                .bytes
                .reader_blocking(written)
                .map_err(|err| failed(copy, err))?;
            compare::same_streams_blocking(&mut held, source, &mut kept, copy)
                .map_err(RetagError::Check)
        } else {
            Ok(false)
        }
    })
}
