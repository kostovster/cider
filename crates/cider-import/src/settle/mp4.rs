//! The length an MP4 file's movie header states, read from its atoms' headers
//! alone: no media data is read and nothing is decoded.

use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::time::Duration;

use super::matroska::{MAX_LENGTH, Unread};

const MOVIE: [u8; 4] = *b"moov";
const MOVIE_HEADER: [u8; 4] = *b"mvhd";
const MOVIE_EXTENDS: [u8; 4] = *b"mvex";
const EXTENDS_HEADER: [u8; 4] = *b"mehd";
// The bytes an atom's size counts for itself: the short size and the kind, then
// a long size where the short one says so.
const HEADER_BYTES: u64 = 8;
const LONG_HEADER_BYTES: u64 = 16;
const SIZE_TO_THE_END: u32 = 0;
const SIZE_IS_LONG: u32 = 1;
// A file whose movie header lies past this many atoms has no length.
const MAX_ATOMS: usize = 64;
const MILLIS_PER_SECOND: u128 = 1_000;

/// The duration the movie header of the MP4 file `reader`, `len` bytes long,
/// states, to the millisecond; for a fragmented file, whose movie header may
/// state its first fragment's alone, the one its fragments' header does.
///
/// # Errors
/// [`Unread`] when the headers do not read or state no length.
pub fn stated_length_blocking<R>(reader: &mut R, len: u64) -> Result<Duration, Unread>
where
    R: Read + Seek,
{
    let movie = find(reader, 0..len, MOVIE)?.ok_or(Unread::Malformed)?;
    let header = find(reader, movie.clone(), MOVIE_HEADER)?.ok_or(Unread::Malformed)?;
    let mut header = Body::open(reader, &header)?;
    let width = header.version()?;
    // When the file was made and changed.
    header.number(width)?;
    header.number(width)?;
    let timescale = header.number(Width::Four)?;
    let whole = header.duration(width)?;
    let units = match find(reader, movie, MOVIE_EXTENDS)? {
        Some(extends) => fragments_duration(reader, extends)?,
        None => whole,
    };
    length_of(units.ok_or(Unread::Malformed)?, timescale)
}

fn fragments_duration<R>(reader: &mut R, extends: Range<u64>) -> Result<Option<u64>, Unread>
where
    R: Read + Seek,
{
    let header = find(reader, extends, EXTENDS_HEADER)?.ok_or(Unread::Malformed)?;
    let mut header = Body::open(reader, &header)?;
    let width = header.version()?;
    header.duration(width)
}

fn length_of(units: u64, timescale: u64) -> Result<Duration, Unread> {
    let timescale = u128::from(timescale);
    u128::from(units)
        .checked_mul(MILLIS_PER_SECOND)
        .and_then(|millis| millis.checked_add(timescale / 2))
        .and_then(|rounded| rounded.checked_div(timescale))
        .and_then(|millis| u64::try_from(millis).ok())
        .map(Duration::from_millis)
        .filter(|length| !length.is_zero() && *length <= MAX_LENGTH)
        .ok_or(Unread::Malformed)
}

// Where the data of the first `kind` among the atoms of `within` lies; `None`
// when they end without one, before too little for another atom.
fn find<R>(reader: &mut R, within: Range<u64>, kind: [u8; 4]) -> Result<Option<Range<u64>>, Unread>
where
    R: Read + Seek,
{
    let mut at = within.start;
    let is_over = |at: u64| within.end.saturating_sub(at) < HEADER_BYTES;
    for _atom in 0..MAX_ATOMS {
        if is_over(at) {
            break;
        }
        let atom = Atom::read(reader, at, within.end)?;
        if atom.kind == kind {
            return Ok(Some(atom.data));
        }
        at = atom.data.end;
    }
    is_over(at).then_some(None).ok_or(Unread::Malformed)
}

struct Atom {
    kind: [u8; 4],
    data: Range<u64>,
}

impl Atom {
    // The atom at `at`, which ends within `limit`.
    fn read<R>(reader: &mut R, at: u64, limit: u64) -> Result<Self, Unread>
    where
        R: Read + Seek,
    {
        let room = limit.checked_sub(at).ok_or(Unread::Malformed)?;
        if room < HEADER_BYTES {
            return Err(Unread::Malformed);
        }
        reader.seek(SeekFrom::Start(at)).map_err(Unread::Seek)?;
        let short_size = u32::from_be_bytes(bytes(reader)?);
        let kind = bytes(reader)?;
        let (header, size) = match short_size {
            SIZE_TO_THE_END => (HEADER_BYTES, room),
            SIZE_IS_LONG if room < LONG_HEADER_BYTES => return Err(Unread::Malformed),
            SIZE_IS_LONG => (LONG_HEADER_BYTES, u64::from_be_bytes(bytes(reader)?)),
            size => (HEADER_BYTES, u64::from(size)),
        };
        if size < header || room < size {
            return Err(Unread::Malformed);
        }
        at.checked_add(header)
            .zip(at.checked_add(size))
            .map(|(from, to)| Self {
                kind,
                data: from..to,
            })
            .ok_or(Unread::Malformed)
    }
}

#[derive(Clone, Copy)]
enum Width {
    Four,
    Eight,
}

// The fields of one atom, in order and never past its end.
struct Body<'reader, R> {
    reader: &'reader mut R,
    left: u64,
}

impl<'reader, R> Body<'reader, R>
where
    R: Read + Seek,
{
    fn open(reader: &'reader mut R, data: &Range<u64>) -> Result<Self, Unread> {
        let left = data.end.checked_sub(data.start).ok_or(Unread::Malformed)?;
        reader
            .seek(SeekFrom::Start(data.start))
            .map_err(Unread::Seek)?;
        Ok(Self { reader, left })
    }

    // How wide the version makes the fields that grew with it.
    fn version(&mut self) -> Result<Width, Unread> {
        let [version, _flags @ ..] = self.take::<4>()?;
        match version {
            0 => Ok(Width::Four),
            1 => Ok(Width::Eight),
            _ => Err(Unread::Malformed),
        }
    }

    fn number(&mut self, width: Width) -> Result<u64, Unread> {
        match width {
            Width::Four => self.take().map(u32::from_be_bytes).map(u64::from),
            Width::Eight => self.take().map(u64::from_be_bytes),
        }
    }

    // `None` for zero and for all ones, which stands for an unknown duration.
    fn duration(&mut self, width: Width) -> Result<Option<u64>, Unread> {
        let unknown = match width {
            Width::Four => u64::from(u32::MAX),
            Width::Eight => u64::MAX,
        };
        self.number(width)
            .map(|units| Some(units).filter(|units| *units != 0 && *units != unknown))
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], Unread> {
        self.left = u64::try_from(N)
            .ok()
            .and_then(|taken| self.left.checked_sub(taken))
            .ok_or(Unread::Malformed)?;
        bytes(self.reader)
    }
}

fn bytes<R, const N: usize>(reader: &mut R) -> Result<[u8; N], Unread>
where
    R: Read,
{
    let mut read = [0; N];
    reader.read_exact(&mut read).map_err(Unread::Read)?;
    Ok(read)
}

#[cfg(test)]
mod test;
