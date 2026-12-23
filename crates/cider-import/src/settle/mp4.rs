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
mod test {
    #![allow(clippy::expect_used)]
    use std::io::{self, Cursor, Read, Seek, SeekFrom, Write as _};
    use std::slice;
    use std::time::{Duration, Instant};

    use cider_test_support::media_files::{FILM_MP4, FRAGMENT_PER_KEY_MP4, FRAGMENT_PER_TIME_MP4};
    use proptest::prelude::{ProptestConfig, any, prop_assert, proptest};

    use super::stated_length_blocking;

    const PROMPT: Duration = Duration::from_secs(1);
    const MINUTE: Option<Duration> = Some(Duration::from_mins(1));
    // More seeks than any file can ask for: four walks of 64 atoms.
    const SEEKS: usize = 300;

    #[test]
    fn the_movie_header_is_found_before_and_after_the_media_data() {
        let movie = movie(&[header(1_000, 60_000)]);
        let media = atom(b"mdat", &[0xFF; 100]);

        assert_eq!(
            (MINUTE, MINUTE),
            (
                read(&[file_type(), movie.clone(), media.clone()].concat()),
                read(&[file_type(), media, movie].concat()),
            ),
        );
    }

    #[test]
    fn both_versions_of_the_movie_header_are_read_to_the_millisecond() {
        let short = header(90_000, 551_111_050);
        let long = long_header(90_000, 551_111_050);

        assert_eq!(
            [Some(Duration::from_millis(6_123_456)); 2],
            [short, long].map(|header| read(&movie(&[header]))),
        );
    }

    #[test]
    fn a_long_sized_atom_is_passed_over() {
        let media = long_atom(b"mdat", &[0xFF; 100]);

        assert_eq!(
            MINUTE,
            read(&[media, movie(&[header(1_000, 60_000)])].concat())
        );
    }

    #[test]
    fn gigabytes_of_media_data_are_passed_over_unread() {
        const MEDIA: u64 = 6 * 1024 * 1024 * 1024;
        let mut file = tempfile::tempfile().expect("a file");
        let size = [
            1_u32.to_be_bytes().as_slice(),
            b"mdat",
            &MEDIA.to_be_bytes(),
        ]
        .concat();
        file.write_all(&size).expect("the media data's header");
        file.seek(SeekFrom::Start(MEDIA)).expect("past the data");
        file.write_all(&movie(&[header(1_000, 60_000)]))
            .expect("the movie");
        let len = file.metadata().expect("the file's length").len();
        let mut counted = Counted::new(file);

        let length = stated_length_blocking(&mut counted, len).ok();

        assert_eq!(MINUTE, length);
        assert!(counted.read < 256, "{} bytes read", counted.read);
    }

    #[test]
    fn a_fragmented_file_states_its_length_in_its_fragments_header_alone() {
        // None, an unknown one, and the first fragment's.
        for unknown in [0, u32::MAX, 5_000] {
            for fragments in [
                [[0; 4].as_slice(), &60_000_u32.to_be_bytes()].concat(),
                [[1, 0, 0, 0].as_slice(), &60_000_u64.to_be_bytes()].concat(),
            ] {
                let extends = atom(b"mvex", &atom(b"mehd", &fragments));

                assert_eq!(
                    MINUTE,
                    read(&movie(&[header(1_000, unknown), extends])),
                    "{unknown}, {fragments:?}",
                );
            }
        }
    }

    #[test]
    fn a_fragmented_file_whose_fragments_header_states_none_has_none() {
        let empty = atom(b"mvex", &atom(b"mehd", &[0; 8]));
        let missing = atom(b"mvex", &atom(b"trex", &[0; 24]));
        for units in [0, 60_000] {
            for extends in [&empty, &missing] {
                assert_eq!(
                    [None; 2],
                    [
                        read(&movie(&[header(1_000, units), extends.clone()])),
                        read(&movie(&[extends.clone(), header(1_000, units)])),
                    ],
                    "{units}",
                );
            }
        }
        assert_eq!(None, read(&movie(&[header(1_000, 0)])));
    }

    #[test]
    fn a_file_an_encoder_wrote_in_fragments_is_not_as_long_as_its_first() {
        assert_eq!(
            (None, None),
            (read(FRAGMENT_PER_KEY_MP4), read(FRAGMENT_PER_TIME_MP4)),
        );
    }

    #[test]
    fn a_movie_of_more_atoms_than_are_walked_has_no_length() {
        let tracks = |count: usize| {
            let tracks = atom(b"trak", &[]).repeat(count);
            read(&movie(&[header(1_000, 60_000), tracks]))
        };

        assert_eq!((MINUTE, None), (tracks(63), tracks(64)));
    }

    #[test]
    fn a_movie_that_ends_in_a_terminator_has_its_length() {
        assert_eq!(MINUTE, read(&movie(&[header(1_000, 60_000), vec![0; 4]])),);
    }

    #[test]
    fn a_file_cut_anywhere_before_its_movie_ends_has_no_length() {
        let whole = [
            file_type(),
            atom(b"mdat", &[0xFF; 16]),
            movie(&[header(1_000, 60_000), atom(b"udta", &[0; 8])]),
        ]
        .concat();

        let read_at_each_cut: Vec<Option<Duration>> =
            (0..whole.len()).map(|cut| read(&whole[..cut])).collect();

        assert_eq!(vec![None; whole.len()], read_at_each_cut);
        assert_eq!(MINUTE, read(&whole));
    }

    #[test]
    fn an_encoders_file_reads_whole_and_has_no_length_once_its_movie_is_cut() {
        assert_eq!(
            (Some(Duration::from_mins(100)), None),
            (read(FILM_MP4), read(&FILM_MP4[..FILM_MP4.len() - 1])),
        );
    }

    #[test]
    fn an_atom_larger_than_its_parent_or_the_file_has_no_length() {
        let sized = |size: u32, kind: &[u8; 4], body: &[u8]| {
            [size.to_be_bytes().as_slice(), kind, body].concat()
        };
        let header = header(1_000, 60_000);
        let past_the_movie = [
            movie(&[sized(0x0001_0000, b"udta", &[]), header.clone()]),
            atom(b"free", &vec![0; 0x0001_0000]),
        ]
        .concat();
        let past_the_file = sized(0x7FFF_FFFF, b"moov", &header);
        let overflowing = [
            1_u32.to_be_bytes().as_slice(),
            b"mdat",
            &u64::MAX.to_be_bytes(),
            &movie(&[header]),
        ]
        .concat();
        let short_header = movie(&[atom(b"mvhd", &[0; 12])]);

        assert_eq!(
            [None; 4],
            [past_the_movie, past_the_file, overflowing, short_header].map(|file| read(&file)),
        );
    }

    #[test]
    fn an_atom_of_size_0_reaches_to_the_end_and_a_size_below_its_header_has_no_length() {
        let header = header(1_000, 60_000);
        let sized = |size: u32, kind: &[u8; 4]| [size.to_be_bytes().as_slice(), kind].concat();
        let movie_to_the_end = [file_type(), sized(0, b"moov"), header.clone()].concat();
        let media_to_the_end = [sized(0, b"mdat"), movie(slice::from_ref(&header))].concat();
        let below: Vec<Option<Duration>> = (2..8)
            .map(|size| read(&[sized(size, b"free"), movie(slice::from_ref(&header))].concat()))
            .collect();
        let long_below = [
            sized(1, b"free"),
            15_u64.to_be_bytes().to_vec(),
            movie(&[header]),
        ]
        .concat();

        assert_eq!(
            (MINUTE, None, vec![None; 6], None),
            (
                read(&movie_to_the_end),
                read(&media_to_the_end),
                below,
                read(&long_below)
            ),
        );
    }

    #[test]
    fn thousands_of_tiny_atoms_state_no_length_after_a_bounded_walk() {
        let tiny = atom(b"free", &[]).repeat(100_000);
        let header = header(1_000, 60_000);
        let unknown = [atom(b"free", &[]).repeat(63), self::header(1_000, 0)].concat();
        for bytes in [
            [tiny.clone(), movie(slice::from_ref(&header))].concat(),
            movie(&[tiny.clone(), header]),
            movie(&[self::header(1_000, 0), atom(b"mvex", &tiny)]),
            [atom(b"free", &[]).repeat(63), movie(&[unknown, tiny])].concat(),
        ] {
            let len = u64::try_from(bytes.len()).expect("a small file");
            let mut counted = Counted::new(Cursor::new(bytes));

            let length = stated_length_blocking(&mut counted, len).ok();

            assert_eq!(None, length);
            assert!(counted.seeks < SEEKS, "{} seeks", counted.seeks);
        }
    }

    #[test]
    fn a_zero_timescale_another_version_and_a_length_beyond_a_week_have_no_length() {
        const WEEK: u32 = 7 * 24 * 60 * 60;
        let mut third_version = header(1_000, 60_000);
        third_version[8] = 2;

        assert_eq!(
            [None, None, None, Some(Duration::from_hours(7 * 24))],
            [
                header(0, 60_000),
                third_version,
                header(1, WEEK + 1),
                header(1, WEEK),
            ]
            .map(|header| read(&movie(&[header]))),
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2_000))]

        #[test]
        fn any_bytes_return_promptly_without_panicking(
            body in proptest::collection::vec(any::<u8>(), 0..512),
            inside in any::<bool>(),
        ) {
            let bytes = if inside { movie(&[body]) } else { body };
            let started = Instant::now();
            let _length = read(&bytes);
            prop_assert!(started.elapsed() < PROMPT);
        }

        #[test]
        fn a_mutated_file_returns_promptly_without_panicking(
            flips in proptest::collection::vec((any::<usize>(), any::<u8>()), 1..8),
        ) {
            let extends = atom(b"mvex", &atom(b"mehd", &[0, 0, 0, 0, 0, 0, 0xEA, 0x60]));
            let mut bytes = [
                file_type(),
                long_atom(b"mdat", &[0xFF; 16]),
                movie(&[header(1_000, 0), extends]),
            ]
            .concat();
            for (at, value) in flips {
                let index = at % bytes.len();
                bytes[index] = value;
            }
            let started = Instant::now();
            let _length = read(&bytes);
            prop_assert!(started.elapsed() < PROMPT);
        }
    }

    // A reader that counts what is asked of it.
    struct Counted<R> {
        inner: R,
        read: usize,
        seeks: usize,
    }

    impl<R> Counted<R> {
        const fn new(inner: R) -> Self {
            Self {
                inner,
                read: 0,
                seeks: 0,
            }
        }
    }

    impl<R> Read for Counted<R>
    where
        R: Read,
    {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let read = self.inner.read(buf)?;
            self.read = self.read.saturating_add(read);
            Ok(read)
        }
    }

    impl<R> Seek for Counted<R>
    where
        R: Seek,
    {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.seeks = self.seeks.saturating_add(1);
            self.inner.seek(pos)
        }
    }

    fn read(bytes: &[u8]) -> Option<Duration> {
        let len = u64::try_from(bytes.len()).expect("a small file");
        stated_length_blocking(&mut Cursor::new(bytes), len).ok()
    }

    fn file_type() -> Vec<u8> {
        atom(b"ftyp", b"isom\0\0\x02\0isom")
    }

    fn movie(children: &[Vec<u8>]) -> Vec<u8> {
        atom(b"moov", &children.concat())
    }

    fn header(timescale: u32, duration: u32) -> Vec<u8> {
        let body = [
            [0; 12].as_slice(),
            &timescale.to_be_bytes(),
            &duration.to_be_bytes(),
            &[0; 80],
        ];
        atom(b"mvhd", &body.concat())
    }

    fn long_header(timescale: u32, duration: u64) -> Vec<u8> {
        let body = [
            [1, 0, 0, 0].as_slice(),
            &[0; 16],
            &timescale.to_be_bytes(),
            &duration.to_be_bytes(),
            &[0; 80],
        ];
        atom(b"mvhd", &body.concat())
    }

    fn atom(kind: &[u8], body: &[u8]) -> Vec<u8> {
        let size = u32::try_from(body.len() + 8).expect("a small atom");
        [size.to_be_bytes().as_slice(), kind, body].concat()
    }

    fn long_atom(kind: &[u8], body: &[u8]) -> Vec<u8> {
        let size = u64::try_from(body.len() + 16).expect("a small atom");
        let short_size = 1_u32.to_be_bytes();
        [short_size.as_slice(), kind, &size.to_be_bytes(), body].concat()
    }
}
