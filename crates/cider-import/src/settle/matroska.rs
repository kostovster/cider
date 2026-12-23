//! The length a Matroska or WebM file's segment states, read from its header
//! alone: no index is followed and nothing is decoded.

use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::time::Duration;

/// The first four bytes of a Matroska or WebM file, its EBML header's id.
pub const EBML_MAGIC: [u8; 4] = EBML.to_be_bytes();

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x002A_D7B1;
const DURATION: u32 = 0x4489;
const DEFAULT_SCALE_NANOS: u64 = 1_000_000;
const MAX_ID_BYTES: u32 = 4;
const MAX_SIZE_BYTES: u32 = 8;
const SIZE_BITS_PER_BYTE: u64 = 7;
// A 16-bit mask, so the shift by the eight bytes a size may take is in range.
const FIRST_BYTE_MASK: u16 = 0x00FF;
// The Info leads the segment after a few header elements; a file whose Info
// lies past these bounds has no length.
const MAX_ELEMENTS: usize = 64;
const MAX_SKIPPED_BYTES: u64 = 256 * 1024 * 1024;
const MAX_INFO_BYTES: u64 = 64 * 1024;
/// The longest length believed of a video file's header.
pub const MAX_LENGTH: Duration = Duration::from_hours(7 * 24);
const HALF_A_MILLISECOND: Duration = Duration::from_micros(500);
const SHORT_FLOAT_BYTES: u64 = 4;
const LONG_FLOAT_BYTES: u64 = 8;

/// Why a video file states no length.
#[derive(Debug, thiserror::Error)]
pub enum Unread {
    /// A seek to an element of the header failed.
    #[error("a seek in the header failed")]
    Seek(#[source] io::Error),
    /// A read of the header failed, a short file included.
    #[error("a read of the header failed")]
    Read(#[source] io::Error),
    /// The header is not of the container, or states no length within bounds.
    #[error("the header states no length within bounds")]
    Malformed,
}

/// The duration the one segment of the Matroska file `reader`, `len` bytes
/// long, states, to the millisecond; a file of several states none, but where
/// the first is of unknown size, which cannot be told from one that ends the
/// file.
///
/// # Errors
/// [`Unread`] when the header does not read or states no length.
pub fn stated_length_blocking<R>(reader: &mut R, len: u64) -> Result<Duration, Unread>
where
    R: Read + Seek,
{
    let header = Element::read(reader, 0, len)?;
    let segment_at = header
        .end()
        .filter(|_end| header.id == EBML)
        .ok_or(Unread::Malformed)?;
    let segment = Element::read(reader, segment_at, len)?;
    let segment_end = segment
        .size
        .map_or(Some(len), |_size| segment.end())
        .filter(|_end| segment.id == SEGMENT)
        .ok_or(Unread::Malformed)?;
    if starts_a_segment(reader, segment_end)? {
        return Err(Unread::Malformed);
    }
    info_of(reader, segment.data_at, segment_end).and_then(|info| length_of(&info))
}

// Whether another segment, or the file it leads, follows at `at`. Too little for
// an id, or no id at all, is no segment.
fn starts_a_segment<R>(reader: &mut R, at: u64) -> Result<bool, Unread>
where
    R: Read + Seek,
{
    reader.seek(SeekFrom::Start(at)).map_err(Unread::Seek)?;
    Ok(vint(reader, MAX_ID_BYTES, true)
        .is_ok_and(|next| [EBML, SEGMENT].map(u64::from).contains(&next.value)))
}

struct Element {
    id: u32,
    size: Option<u64>,
    data_at: u64,
}

impl Element {
    fn read<R>(reader: &mut R, at: u64, limit: u64) -> Result<Self, Unread>
    where
        R: Read + Seek,
    {
        reader.seek(SeekFrom::Start(at)).map_err(Unread::Seek)?;
        let id = vint(reader, MAX_ID_BYTES, true)?;
        let size = vint(reader, MAX_SIZE_BYTES, false)?;
        let data_at = at
            .checked_add(id.width)
            .and_then(|end| end.checked_add(size.width))
            .ok_or(Unread::Malformed)?;
        let unknown = size
            .width
            .checked_mul(SIZE_BITS_PER_BYTE)
            .and_then(|bits| 1_u64.checked_shl(u32::try_from(bits).ok()?))
            .and_then(|all| all.checked_sub(1))
            .is_some_and(|all_ones| size.value == all_ones);
        u32::try_from(id.value)
            .ok()
            .map(|id| Self {
                id,
                size: (!unknown).then_some(size.value),
                data_at,
            })
            .filter(|element| data_at <= limit && element.end().is_none_or(|end| end <= limit))
            .ok_or(Unread::Malformed)
    }

    fn end(&self) -> Option<u64> {
        self.size.and_then(|size| self.data_at.checked_add(size))
    }
}

struct VarInt {
    value: u64,
    width: u64,
}

// An id keeps its marker bit, a size does not.
fn vint<R>(reader: &mut R, max_bytes: u32, keep_marker: bool) -> Result<VarInt, Unread>
where
    R: Read,
{
    let mut first = [0_u8; 1];
    reader.read_exact(&mut first).map_err(Unread::Read)?;
    let width = first[0]
        .leading_zeros()
        .checked_add(1)
        .filter(|width| *width <= max_bytes)
        .ok_or(Unread::Malformed)?;
    let marker_free = if keep_marker {
        u16::from(first[0])
    } else {
        u16::from(first[0]) & (FIRST_BYTE_MASK >> width)
    };
    let mut value = u64::from(marker_free);
    for _byte in 1..width {
        let mut next = [0_u8; 1];
        reader.read_exact(&mut next).map_err(Unread::Read)?;
        value = value.checked_shl(u8::BITS).ok_or(Unread::Malformed)? | u64::from(next[0]);
    }
    Ok(VarInt {
        value,
        width: u64::from(width),
    })
}

fn info_of<R>(reader: &mut R, from: u64, segment_end: u64) -> Result<Vec<u8>, Unread>
where
    R: Read + Seek,
{
    let mut at = from;
    let mut skipped: u64 = 0;
    let mut info = None;
    for _element in 0..MAX_ELEMENTS {
        let child = Element::read(reader, at, segment_end)?;
        let size = child.size.ok_or(Unread::Malformed)?;
        if child.id == INFO {
            info = Some((child, size));
            break;
        }
        skipped = skipped
            .checked_add(size)
            .filter(|skipped| *skipped <= MAX_SKIPPED_BYTES)
            .ok_or(Unread::Malformed)?;
        at = child.end().ok_or(Unread::Malformed)?;
    }
    let (info, size) = info
        .filter(|(_info, size)| *size <= MAX_INFO_BYTES)
        .ok_or(Unread::Malformed)?;
    let mut data = vec![0_u8; usize::try_from(size).map_err(|_too_large| Unread::Malformed)?];
    reader
        .seek(SeekFrom::Start(info.data_at))
        .map_err(Unread::Seek)?;
    reader.read_exact(&mut data).map_err(Unread::Read)?;
    Ok(data)
}

fn length_of(info: &[u8]) -> Result<Duration, Unread> {
    let len = u64::try_from(info.len()).map_err(|_too_large| Unread::Malformed)?;
    let mut reader = Cursor::new(info);
    let mut at = 0;
    let mut scale = DEFAULT_SCALE_NANOS;
    let mut duration = None;
    for _element in 0..MAX_ELEMENTS {
        if len <= at {
            break;
        }
        let child = Element::read(&mut reader, at, len)?;
        let size = child.size.ok_or(Unread::Malformed)?;
        let end = child.end().ok_or(Unread::Malformed)?;
        let data = usize::try_from(child.data_at)
            .ok()
            .zip(usize::try_from(end).ok())
            .and_then(|(from, to)| info.get(from..to))
            .ok_or(Unread::Malformed)?;
        match child.id {
            TIMESTAMP_SCALE => scale = unsigned(data).ok_or(Unread::Malformed)?,
            DURATION => duration = Some(float(data, size).ok_or(Unread::Malformed)?),
            _ => {}
        }
        at = end;
    }
    let unit = Duration::from_nanos(scale).as_secs_f64();
    duration
        .and_then(|duration| Duration::try_from_secs_f64(duration * unit).ok())
        .filter(|length| !length.is_zero() && *length <= MAX_LENGTH)
        .and_then(|stated| stated.checked_add(HALF_A_MILLISECOND))
        .and_then(|rounded| u64::try_from(rounded.as_millis()).ok())
        .map(Duration::from_millis)
        .filter(|length| !length.is_zero())
        .ok_or(Unread::Malformed)
}

fn unsigned(data: &[u8]) -> Option<u64> {
    let fits = !data.is_empty() && u32::try_from(data.len()).ok()? <= MAX_SIZE_BYTES;
    fits.then(|| {
        data.iter()
            .fold(0_u64, |value, byte| (value << u8::BITS) | u64::from(*byte))
    })
    .filter(|scale| *scale != 0)
}

fn float(data: &[u8], size: u64) -> Option<f64> {
    match size {
        SHORT_FLOAT_BYTES => <[u8; 4]>::try_from(data)
            .ok()
            .map(|bytes| f64::from(f32::from_be_bytes(bytes))),
        LONG_FLOAT_BYTES => <[u8; 8]>::try_from(data).ok().map(f64::from_be_bytes),
        _ => None,
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used)]
    use std::io::Cursor;
    use std::time::{Duration, Instant};

    use cider_test_support::media_files::FILM_MKV;
    use proptest::prelude::{ProptestConfig, any, prop_assert, proptest};

    use super::stated_length_blocking;

    const SEEK_HEAD: [u8; 4] = [0x11, 0x4D, 0x9B, 0x74];
    const SEEK: [u8; 2] = [0x4D, 0xBB];
    const SEEK_ID: [u8; 2] = [0x53, 0xAB];
    const SEEK_POSITION: [u8; 2] = [0x53, 0xAC];
    const EBML: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];
    const DOC_TYPE: [u8; 2] = [0x42, 0x82];
    const SEGMENT: [u8; 4] = [0x18, 0x53, 0x80, 0x67];
    const INFO: [u8; 4] = [0x15, 0x49, 0xA9, 0x66];
    const TIMESTAMP_SCALE: [u8; 3] = [0x2A, 0xD7, 0xB1];
    const DURATION: [u8; 2] = [0x44, 0x89];
    const VOID: [u8; 1] = [0xEC];
    const PROMPT: Duration = Duration::from_secs(1);

    #[test]
    fn a_real_mkv_header_reads_its_duration() {
        let length = Duration::from_millis(6_123_456);
        let mkv = cider_test_support::media_files::mkv(length).expect("mkv");
        let with_index = file(&[
            element(&SEEK_HEAD, &seek(&INFO, 0)),
            element(&VOID, &[0; 32]),
            info(1_000_000, &6_123_456_f64.to_be_bytes()),
        ]);

        assert_eq!(
            (Some(length), Some(length)),
            (read(&mkv), read(&with_index)),
            "the segment's Info states the length, after any index before it",
        );
    }

    #[test]
    fn a_file_of_several_segments_is_not_as_long_as_its_first() {
        let part = file(&[info(1_000_000, &6_000_000_f64.to_be_bytes())]);
        let bare_segment = element(&SEGMENT, &info(1_000_000, &1_000_f64.to_be_bytes()));

        assert_eq!(
            [None; 3],
            [
                [FILM_MKV, FILM_MKV].concat(),
                [part.clone(), part.clone()].concat(),
                [part.clone(), bare_segment].concat(),
            ]
            .map(|joined| read(&joined)),
        );
        for rest in [vec![0; 64], b"par2".to_vec(), element(&VOID, &[0; 8])] {
            assert_eq!(
                Some(Duration::from_mins(100)),
                read(&[part.clone(), rest.clone()].concat()),
                "what follows is no segment: {rest:?}",
            );
        }
    }

    #[test]
    fn a_timestamp_scale_and_a_four_byte_duration_are_read() {
        let file = file(&[info(1_000_000_000, &90_f32.to_be_bytes())]);

        assert_eq!(Some(Duration::from_secs(90)), read(&file));
    }

    #[test]
    fn a_seek_head_naming_itself_twice_returns_promptly() {
        let entry = seek(&SEEK_HEAD, 0);
        let file = file(&[
            element(&SEEK_HEAD, &[entry.clone(), entry].concat()),
            info(1_000_000, &6_000_000_f64.to_be_bytes()),
        ]);

        let started = Instant::now();
        let length = read(&file);

        assert_eq!(
            (Some(Duration::from_mins(100)), true),
            (length, started.elapsed() < PROMPT),
            "a SeekHead is never followed, so the Info after it is read at once",
        );
    }

    #[test]
    fn a_seek_head_naming_itself_once_returns_promptly() {
        let file = file(&[
            element(&SEEK_HEAD, &seek(&SEEK_HEAD, 0)),
            info(1_000_000, &6_000_000_f64.to_be_bytes()),
        ]);

        let started = Instant::now();
        let length = read(&file);

        assert_eq!(
            (Some(Duration::from_mins(100)), true),
            (length, started.elapsed() < PROMPT),
            "the Info's 100 minutes, read within a second past a self-naming SeekHead",
        );
    }

    #[test]
    fn a_truncated_file_has_no_length() {
        let mkv = cider_test_support::media_files::mkv(Duration::from_mins(1)).expect("mkv");

        let read_at_each_cut: Vec<Option<Duration>> =
            (0..mkv.len()).map(|cut| read(&mkv[..cut])).collect();

        assert_eq!(vec![None; mkv.len()], read_at_each_cut);
    }

    #[test]
    fn an_element_larger_than_its_parent_or_the_file_has_no_length() {
        let oversized = [
            ebml_header(),
            SEGMENT.to_vec(),
            vec![0x01, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE],
        ]
        .concat();
        let overrunning_child =
            file(&[[INFO.as_slice(), &[0x01, 0, 0, 0, 0, 0, 0x10, 0]].concat()]);

        assert_eq!((None, None), (read(&oversized), read(&overrunning_child)));
    }

    #[test]
    fn an_unknown_size_segment_reads_to_the_end_and_an_unknown_size_child_stops() {
        let info = info(1_000_000, &5_000_f64.to_be_bytes());
        let unknown_segment = [
            ebml_header(),
            SEGMENT.to_vec(),
            vec![0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
            info.clone(),
        ]
        .concat();
        let unknown_child = file(&[[VOID.as_slice(), &[0xFF]].concat(), info]);

        assert_eq!(
            (Some(Duration::from_secs(5)), None),
            (read(&unknown_segment), read(&unknown_child)),
        );
    }

    #[test]
    fn a_duration_that_is_negative_not_finite_or_beyond_a_week_has_no_length() {
        let lengths: Vec<Option<Duration>> =
            [-1.0_f64, f64::NAN, f64::INFINITY, 8.0 * 86_400_000.0]
                .iter()
                .map(|duration| read(&file(&[info(1_000_000, &duration.to_be_bytes())])))
                .collect();

        assert_eq!(vec![None; 4], lengths);
    }

    #[test]
    fn a_zero_scale_or_a_missing_duration_has_no_length() {
        let zero_scale = file(&[info(0, &60_000_f64.to_be_bytes())]);
        let no_duration = file(&[element(
            &INFO,
            &element(&TIMESTAMP_SCALE, &1_000_000_u64.to_be_bytes()),
        )]);

        assert_eq!((None, None), (read(&zero_scale), read(&no_duration)));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2_000))]

        #[test]
        fn any_bytes_after_the_magic_return_without_panicking(
            body in proptest::collection::vec(any::<u8>(), 0..512),
        ) {
            let bytes = [EBML.as_slice(), &body].concat();
            let started = Instant::now();
            let _length = read(&bytes);
            prop_assert!(
                started.elapsed() < PROMPT,
                "any bytes after the magic return within a second",
            );
        }

        #[test]
        fn a_mutated_file_returns_without_panicking(
            flips in proptest::collection::vec((any::<usize>(), any::<u8>()), 1..8),
        ) {
            let mut bytes = file(&[
                element(&SEEK_HEAD, &seek(&INFO, 0)),
                info(1_000_000, &6_000_000_f64.to_be_bytes()),
            ]);
            for (at, value) in flips {
                let index = at % bytes.len();
                bytes[index] = value;
            }
            let started = Instant::now();
            let _length = read(&bytes);
            prop_assert!(
                started.elapsed() < PROMPT,
                "a mutated file returns within a second",
            );
        }
    }

    fn read(bytes: &[u8]) -> Option<Duration> {
        let len = u64::try_from(bytes.len()).expect("a small file");
        stated_length_blocking(&mut Cursor::new(bytes), len).ok()
    }

    fn file(children: &[Vec<u8>]) -> Vec<u8> {
        [ebml_header(), element(&SEGMENT, &children.concat())].concat()
    }

    fn ebml_header() -> Vec<u8> {
        element(&EBML, &element(&DOC_TYPE, b"matroska"))
    }

    fn info(scale: u64, duration: &[u8]) -> Vec<u8> {
        element(
            &INFO,
            &[
                element(&TIMESTAMP_SCALE, &scale.to_be_bytes()),
                element(&DURATION, duration),
            ]
            .concat(),
        )
    }

    fn seek(id: &[u8], position: u64) -> Vec<u8> {
        element(
            &SEEK,
            &[
                element(&SEEK_ID, id),
                element(&SEEK_POSITION, &position.to_be_bytes()),
            ]
            .concat(),
        )
    }

    fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
        let length = u64::try_from(body.len())
            .expect("a small element")
            .to_be_bytes();
        [id, &[0x01], &length[1..], body].concat()
    }
}
