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
use super::mp4::Fields;
use super::vorbis::Comments;
use super::{RetagError, TitleTags};

mod id3v2;
mod lofty_view;
mod mp4;
mod vorbis;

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
// byte for byte and in its order, and what the other reader saw in the one it
// sees in the other.
pub(super) fn verify_blocking(
    source: &Path,
    copy: &Path,
    file_type: FileType,
    wanted: &TitleTags,
) -> Result<(), RetagError> {
    let open = |path: &Path| File::open(path).map_err(RetagError::Read);
    let (mut song, mut written) = (open(source)?, open(copy)?);
    let seen = match file_type {
        FileType::Flac => {
            let keys = head::own_keys::<Comments>(wanted);
            let held = vorbis::parts_blocking(&mut song, &keys)?;
            let kept = vorbis::parts_blocking(&mut written, &keys).map_err(of_the_copy)?;
            same_blocking(&held, (&mut song, source), &kept, (&mut written, copy))?
                && lofty_view::keeps_blocking(source, copy, lofty_view::Of::Comments(&keys))?
        }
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
            )? && (held.is_read_otherwise
                || lofty_view::keeps_blocking(source, copy, lofty_view::Of::Id3v2(&keys))?)
        }
        FileType::Mp4 => {
            let keys = head::own_keys::<Fields>(wanted);
            let held = mp4::parts_blocking(&mut song, &keys)?;
            let kept = mp4::parts_blocking(&mut written, &keys).map_err(of_the_copy)?;
            same_blocking(&held, (&mut song, source), &kept, (&mut written, copy))?
                && lofty_view::keeps_blocking(source, copy, lofty_view::Of::Ilst(&keys))?
        }
        _ => return Err(RetagError::Unsupported),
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

#[cfg(test)]
mod test;
