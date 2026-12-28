//! MP3s with one to three ID3v2 tags, in every form a tag writer left them.

use cider_test_support::media_files;
use proptest::prelude::*;
use proptest::sample::select;

use crate::audio_fixtures;

use super::{OTHER_ID, bytes};

const UNSYNCHRONISED: u8 = 0x80;
const EXTENDED: u8 = 0x40;
const FOOTER: u8 = 0x10;
const OF_THE_FRAME: u8 = 0x02;

#[derive(Debug, Clone)]
pub(super) struct Song {
    tags: Vec<Tag>,
    behind: Vec<u8>,
}

#[derive(Debug, Clone)]
struct Tag {
    version: u8,
    // 2.4 with the sizes old writers left plain.
    is_plain: bool,
    mark: Mark,
    is_extended: bool,
    // With a footer behind it and no padding, or with so much of it.
    padding: Option<usize>,
    frames: Vec<Frame>,
}

// What a tag says of its unsynchronisation as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    None,
    True,
    False,
}

#[derive(Debug, Clone)]
struct Frame {
    id: &'static str,
    flags: [u8; 2],
    body: Vec<u8>,
    is_own: bool,
}

pub(super) fn song() -> impl Strategy<Value = Song> {
    let older = [b"TAG".to_vec(), vec![b' '; 125]].concat();
    // Shorter than a frame of the sound, and longer.
    let [short, long] = [40, 1500].map(audio_fixtures::ape_tag);
    let behind = select(vec![
        Vec::new(),
        older.clone(),
        short,
        long.clone(),
        [long, older].concat(),
    ]);
    (proptest::collection::vec(tag(), 1..=3), behind)
        .prop_map(|(tags, behind)| Song { tags, behind })
}

fn tag() -> impl Strategy<Value = Tag> {
    let frames = |version| proptest::collection::vec(frame(version), 0..9);
    (2_u8..=4)
        .prop_flat_map(move |version| {
            (
                Just(version),
                any::<bool>(),
                select(vec![Mark::None, Mark::None, Mark::True, Mark::False]),
                any::<bool>(),
                proptest::option::weighted(0.8, 0_usize..900),
                frames(version),
            )
        })
        .prop_map(
            |(version, is_plain, mark, is_extended, padding, mut frames)| {
                let mark = if version == 4 && mark == Mark::False {
                    Mark::None
                } else {
                    mark
                };
                if mark == Mark::False {
                    // What shows that the mark is not true.
                    frames.insert(
                        0,
                        Frame {
                            id: if version == 2 { "XYZ" } else { "XYZW" },
                            flags: [0; 2],
                            body: b"\xFF\xD8\xFF\xE0 \xFF\0 as it stands".to_vec(),
                            is_own: false,
                        },
                    );
                }
                let mut tag = Tag {
                    version,
                    is_plain: version == 4 && is_plain,
                    mark,
                    is_extended: version != 2 && is_extended,
                    padding: if version == 4 {
                        padding
                    } else {
                        Some(padding.unwrap_or_default())
                    },
                    frames,
                };
                // Zeros at the end of the last frame are padding to either reading
                // of a plain size.
                if let Some(last) = tag.frames.last_mut().filter(|_last| tag.is_plain) {
                    last.body.push(b'.');
                }
                tag
            },
        )
        // Such a tag is `left_out`.
        .prop_filter("a tag that reads two ways", |tag| !tag.reads_two_ways())
}

// By plain sizes one frame, by synchsafe ones two: before the names are written,
// and only once they take the place of the album's title. Then one frame that
// ends in zeros behind a byte of ones, which reads to an end undone and as it
// stands.
pub(super) fn left_out() -> [Vec<u8>; 3] {
    let frame = |id, body| Frame {
        id,
        flags: [0; 2],
        body,
        is_own: id == "TALB",
    };
    let of = |id, len| frame(id, vec![b'x'; len]);
    [
        (4, Mark::None, vec![of("PRIV", 128), of("XYZ1", 118)]),
        (
            4,
            Mark::None,
            vec![of("PRIV", 128), of("TALB", 30), of("XYZ1", 118)],
        ),
        (3, Mark::True, vec![frame("PRIV", b"x\xFF\0x\0\0".to_vec())]),
    ]
    .map(|(version, mark, frames)| {
        let tag = Tag {
            version,
            is_plain: false,
            mark,
            is_extended: false,
            padding: Some(0),
            frames,
        };
        let song = Song {
            tags: vec![tag],
            behind: Vec::new(),
        };
        song.bytes()
    })
}

fn frame(version: u8) -> impl Strategy<Value = Frame> {
    let flags: &[u8] = match version {
        2 => &[0],
        3 => &[0, 0, 0x20],
        _ => &[0, 0, 0x40, 0x01, OF_THE_FRAME],
    };
    (
        prop_oneof![
            3 => other(version).prop_map(|(id, body)| (id, body, false)),
            2 => own(version).prop_map(|(id, body)| (id, body, true)),
        ],
        select(flags),
    )
        .prop_map(move |((id, body, is_own), flag)| Frame {
            id,
            flags: [0, flag],
            body: match (version, flag) {
                (_, 0x20 | 0x40) => [b"\x07", body.as_slice()].concat(),
                (_, 0x01) => [&synchsafe(body.len())[..], &body].concat(),
                (_, OF_THE_FRAME) => unsynchronised(&body),
                _ => body,
            },
            is_own,
        })
}

fn other(version: u8) -> impl Strategy<Value = (&'static str, Vec<u8>)> {
    let [
        picture,
        private,
        unknown,
        comment,
        genre,
        artist,
        user_text,
        unique,
    ] = match version {
        2 => ["PIC", "XYZ", "GEO", "COM", "TCO", "TP1", "TXX", "UFI"],
        _ => [
            "APIC", "PRIV", "XYZ1", "COMM", "TCON", "TPE1", "TXXX", "UFID",
        ],
    };
    let raw =
        |opening: &'static [u8]| bytes(1..700).prop_map(move |body| [opening, &body].concat());
    let text = |opening: &'static [u8]| {
        "[a-zA-Z0-9 ]{1,200}".prop_map(move |body| [opening, body.as_bytes()].concat())
    };
    let opens_a_picture: &[u8] = if version == 2 {
        b"\0JPG\x03\0"
    } else {
        b"\0image/jpeg\0\x03\0"
    };
    prop_oneof![
        (Just(picture), raw(opens_a_picture)),
        (Just(private), raw(b"owner\0")),
        (Just(unknown), raw(b"")),
        (Just(comment), text(b"\0engd\0")),
        (Just(genre), text(b"\0")),
        (Just(artist), text(b"\0")),
        (Just(user_text), text(b"\0TRACKTOTALS\0")),
        (Just(unique), text(b"http://other.example\0")),
    ]
}

fn own(version: u8) -> impl Strategy<Value = (&'static str, Vec<u8>)> {
    let [
        album,
        band,
        title,
        track,
        disc,
        year,
        date,
        sorted,
        user_text,
        unique,
    ] = match version {
        2 => [
            "TAL", "TP2", "TT2", "TRK", "TPA", "TYE", "TDA", "TSA", "TXX", "UFI",
        ],
        _ => [
            "TALB", "TPE2", "TIT2", "TRCK", "TPOS", "TYER", "TDRC", "TSOA", "TXXX", "UFID",
        ],
    };
    let with_id = |opening: &[u8]| [opening, OTHER_ID.as_bytes()].concat();
    select(vec![
        (album, b"\0Old Album".to_vec()),
        (album, b"\x01\xFF\xFEO\0l\0d\0".to_vec()),
        (band, b"\0Old Band".to_vec()),
        (title, b"\0Old Title".to_vec()),
        (track, b"\x007/9".to_vec()),
        (disc, b"\x002".to_vec()),
        (year, b"\x002003".to_vec()),
        (year, b"\x001999".to_vec()),
        (date, b"\x002003-05-06".to_vec()),
        (sorted, b"\0Album, Old".to_vec()),
        (user_text, b"\0Album Artist\0Various".to_vec()),
        (user_text, b"\0TOTALTRACKS\x0099".to_vec()),
        (user_text, with_id(b"\0MusicBrainz Release Group Id\0")),
        (unique, with_id(b"http://musicbrainz.org\0")),
    ])
}

impl Song {
    pub(super) fn bytes(&self) -> Vec<u8> {
        [
            self.tags.iter().flat_map(Tag::bytes).collect(),
            media_files::bare_mp3(),
            self.behind.clone(),
        ]
        .concat()
    }

    pub(super) fn is_kept_in(&self, written: &[u8]) -> Result<(), TestCaseError> {
        let mut rest = written;
        for tag in &self.tags {
            let (header, behind) = rest.split_at(10);
            let size = header[6..]
                .iter()
                .fold(0, |size, byte| (size << 7) | usize::from(*byte));
            let (body, behind) = behind.split_at(size);
            rest = behind;
            let others = tag.others();
            prop_assert_eq!(&[b'I', b'D', b'3', tag.version, 0, 0][..], &header[..6]);
            let ends_with_them = (0..=body.len() - others.len()).any(|at| {
                let (_names, held) = body.split_at(at);
                held.starts_with(&others) && held[others.len()..].iter().all(|byte| *byte == 0)
            });
            prop_assert!(ends_with_them, "the other frames are not all there");
        }
        prop_assert!(
            rest == [media_files::bare_mp3(), self.behind.clone()].concat(),
            "the sound changed, or what lies behind it"
        );
        Ok(())
    }
}

impl Tag {
    fn bytes(&self) -> Vec<u8> {
        let extended: &[u8] = match (self.is_extended, self.version) {
            (false, _) => &[],
            (true, 3) => b"\0\0\0\x06\0\0\0\0\0\0",
            (true, _) => b"\0\0\0\x06\x01\0",
        };
        let body = [extended, &self.padded_frames()].concat();
        let body = if self.version != 4 && self.mark == Mark::True {
            unsynchronised(&body)
        } else {
            body
        };
        let flag = |is_set: bool, flag: u8| if is_set { flag } else { 0 };
        let flags = flag(self.mark != Mark::None, UNSYNCHRONISED)
            | flag(self.is_extended, EXTENDED)
            | flag(self.padding.is_none(), FOOTER);
        let stated = [&[self.version, 0, flags][..], &synchsafe(body.len())].concat();
        let footer = if self.padding.is_none() {
            [b"3DI", stated.as_slice()].concat()
        } else {
            Vec::new()
        };
        [b"ID3", &stated[..], &body, &footer].concat()
    }

    fn padded_frames(&self) -> Vec<u8> {
        let frames = self
            .frames
            .iter()
            .flat_map(|frame| self.stated(frame, false));
        frames
            .chain(vec![0; self.padding.unwrap_or_default()])
            .collect()
    }

    // As the names leave them, behind those.
    fn others(&self) -> Vec<u8> {
        self.frames
            .iter()
            .filter(|frame| !frame.is_own)
            .flat_map(|frame| self.stated(frame, true))
            .collect()
    }

    // By plain sizes the frames end where the tag does and by synchsafe ones
    // too, before the names are written or after, yet they are not the same. In
    // an older version they end so undone and as they stand.
    fn reads_two_ways(&self) -> bool {
        if self.version == 4 {
            return [self.padded_frames(), self.others()].iter().any(|frames| {
                let [plain, synchsafe] = [8, 7].map(|bits| ends(self.version, frames, bits));
                synchsafe.zip(plain).is_some_and(|(synchsafe, plain)| {
                    synchsafe != plain && plain.last() <= synchsafe.last()
                })
            });
        }
        let frames = self.padded_frames();
        let stored = unsynchronised(&frames);
        let upto = |bytes: &[u8]| {
            ends(self.version, bytes, 8)
                .map(|ends| bytes[..ends.last().copied().unwrap_or_default()].to_vec())
        };
        self.mark == Mark::True && upto(&stored).is_some_and(|stands| upto(&frames) != Some(stands))
    }

    // The frame as the song has it, or as it is once the names are written.
    fn stated(&self, frame: &Frame, is_written: bool) -> Vec<u8> {
        let len = u32::try_from(frame.body.len())
            .expect("length")
            .to_be_bytes();
        let [status, mut format] = frame.flags;
        if is_written && self.version == 4 && self.mark == Mark::True {
            format |= OF_THE_FRAME;
        }
        let header = match self.version {
            2 => len[1..].to_vec(),
            4 if is_written || !self.is_plain => {
                [&synchsafe(frame.body.len())[..], &[status, format]].concat()
            }
            _ => [&len[..], &[status, format]].concat(),
        };
        [frame.id.as_bytes(), &header, &frame.body].concat()
    }
}

// Where each frame ends when so many bits of a size's bytes count; `None` when
// something else than zeros is left.
fn ends(version: u8, frames: &[u8], bits: u32) -> Option<Vec<usize>> {
    let (id_bytes, size_bytes, header_bytes) = if version == 2 { (3, 3, 6) } else { (4, 4, 10) };
    let mut ends = Vec::new();
    let mut at = 0;
    while frames[at..].iter().any(|byte| *byte != 0) {
        let (header, body) = frames[at..].split_at_checked(header_bytes)?;
        let (id, behind) = header.split_at(id_bytes);
        let is_named = id
            .iter()
            .all(|letter| letter.is_ascii_uppercase() || letter.is_ascii_digit());
        let size = behind[..size_bytes].iter().try_fold(0, |size, byte| {
            (u32::from(*byte) >> bits == 0).then_some((size << bits) | usize::from(*byte))
        });
        let size = size.filter(|size| is_named && *size <= body.len())?;
        at += header.len() + size;
        ends.push(at);
    }
    Some(ends)
}

fn synchsafe(len: usize) -> [u8; 4] {
    [21, 14, 7, 0].map(|shift| u8::try_from((len >> shift) & 0x7F).expect("seven bits"))
}

fn unsynchronised(bytes: &[u8]) -> Vec<u8> {
    let mut made = Vec::new();
    for (at, byte) in bytes.iter().enumerate() {
        made.push(*byte);
        let is_sound = matches!(bytes.get(at + 1), None | Some(0 | 0xE0..));
        if *byte == u8::MAX && is_sound {
            made.push(0);
        }
    }
    made
}
