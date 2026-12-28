//! FLACs whose blocks and entries stand in any order, some of them no text.

use proptest::prelude::*;
use proptest::sample::select;

use crate::audio_fixtures;

use super::{OTHER_ID, bytes};

const PADDING: u8 = 1;
const COMMENTS: u8 = 4;
const LAST: u8 = 0x80;
// Where the stream's facts and the sound of the fixture lie.
const FACTS: std::ops::Range<usize> = 8..42;

#[derive(Debug, Clone)]
pub(super) struct Song {
    front: Vec<u8>,
    blocks: Vec<Block>,
}

#[derive(Debug, Clone)]
enum Block {
    Padding(usize),
    Comments {
        vendor: Vec<u8>,
        entries: Vec<Entry>,
    },
    Other(u8, Vec<u8>),
}

#[derive(Debug, Clone)]
struct Entry {
    bytes: Vec<u8>,
    is_own: bool,
}

// The reader knows one such tag before the stream, so two are `left_out`.
const FRONT: &[u8] = b"ID3\x04\0\0\0\0\0\x05front";

pub(super) fn left_out() -> Vec<u8> {
    let song = Song {
        front: FRONT.repeat(2),
        blocks: Vec::new(),
    };
    song.bytes()
}

pub(super) fn song() -> impl Strategy<Value = Song> {
    let front = select(vec![Vec::new(), FRONT.to_vec()]);
    let block = prop_oneof![
        2 => (0_usize..600).prop_map(Block::Padding),
        3 => (bytes(0..20), proptest::collection::vec(entry(), 0..12))
            .prop_map(|(vendor, entries)| Block::Comments { vendor, entries }),
        2 => (select(vec![2_u8, 9, 126]), bytes(4..300))
            .prop_map(|(kind, body)| Block::Other(kind, body)),
        1 => bytes(0..300).prop_map(|picture| {
            let len = u32::try_from(picture.len()).expect("length").to_be_bytes();
            let facts = [
                b"\0\0\0\x03\0\0\0\x0Aimage/jpeg\0\0\0\0".as_slice(),
                &[0; 16],
                &len,
                &picture,
            ];
            Block::Other(6, facts.concat())
        }),
    ];
    (front, proptest::collection::vec(block, 0..7))
        .prop_map(|(front, blocks)| Song { front, blocks })
}

fn entry() -> impl Strategy<Value = Entry> {
    let other = prop_oneof![
        "(MOOD|mood|GENRE|TITLES|XALBUM|REPLAYGAIN_TRACK_GAIN)=[a-zA-Z0-9 =]{0,40}"
            .prop_map(String::into_bytes),
        bytes(0..60).prop_map(|value| [b"PRIVATE=", value.as_slice()].concat()),
        select(vec![
            b"".to_vec(),
            b"no equals sign".to_vec(),
            b"=no key".to_vec(),
            b"ALBUM".to_vec(),
        ]),
    ];
    let own = select(vec![
        "ALBUM=Old Album",
        "album=old album",
        "ALBUMARTIST=Old Band",
        "ALBUM ARTIST=Various",
        "TITLE=Old Title",
        "TITLE=",
        "TITLESORT=Title, Old",
        "TRACKNUMBER=7/9",
        "TRACKTOTAL=99",
        "DISCNUMBER=2",
        "DATE=2003",
        "DATE=2003-05-06",
        "DATE=1999",
        "MUSICBRAINZ_RELEASETRACKID=x",
        "MUSICBRAINZ_TRACKID=",
    ])
    .prop_map(|entry| entry.as_bytes().to_vec());
    let recording = Just(format!("MUSICBRAINZ_TRACKID={OTHER_ID}").into_bytes());
    prop_oneof![
        5 => other.prop_map(|bytes| Entry { bytes, is_own: false }),
        4 => own.prop_map(|bytes| Entry { bytes, is_own: true }),
        1 => recording.prop_map(|bytes| Entry { bytes, is_own: true }),
    ]
}

impl Song {
    pub(super) fn bytes(&self) -> Vec<u8> {
        let stream = audio_fixtures::flac_stream();
        let mut song = [&self.front, b"fLaC".as_slice()].concat();
        let blocks: Vec<(u8, Vec<u8>)> = std::iter::once((0, stream[FACTS].to_vec()))
            .chain(self.blocks.iter().map(Block::body))
            .collect();
        for (at, (kind, body)) in blocks.iter().enumerate() {
            let last = if at + 1 == blocks.len() { LAST } else { 0 };
            let len = u32::try_from(body.len()).expect("length").to_be_bytes();
            song.extend([kind | last, len[1], len[2], len[3]]);
            song.extend(body);
        }
        song.extend(&stream[FACTS.end..]);
        song
    }

    pub(super) fn is_kept_in(&self, written: &[u8]) -> Result<(), TestCaseError> {
        let stream = audio_fixtures::flac_stream();
        prop_assert!(
            written.starts_with(&self.front),
            "what stood in front changed"
        );
        let (magic, mut rest) = written[self.front.len()..].split_at(4);
        prop_assert_eq!(b"fLaC".as_slice(), magic);
        let mut others = Vec::new();
        let mut comments = Vec::new();
        loop {
            let (header, behind) = rest.split_at(4);
            let len = u32::from_be_bytes([0, header[1], header[2], header[3]]);
            let (body, behind) = behind.split_at(usize::try_from(len).expect("length"));
            rest = behind;
            match header[0] & !LAST {
                PADDING => {}
                COMMENTS => comments.push(body.to_vec()),
                kind => others.push((kind, body.to_vec())),
            }
            if header[0] & LAST != 0 {
                break;
            }
        }
        let expected: Vec<(u8, Vec<u8>)> = std::iter::once((0, stream[FACTS].to_vec()))
            .chain(self.blocks.iter().filter_map(|block| match block {
                Block::Other(kind, body) => Some((*kind, body.clone())),
                Block::Padding(_) | Block::Comments { .. } => None,
            }))
            .collect();
        prop_assert_eq!(expected, others);
        prop_assert!(rest == &stream[FACTS.end..], "the sound changed");
        prop_assert_eq!(1, comments.len());
        self.entries_are_kept_in(&comments[0])
    }

    fn entries_are_kept_in(&self, comments: &[u8]) -> Result<(), TestCaseError> {
        let held = self.blocks.iter().filter_map(|block| match block {
            Block::Comments { vendor, entries } => Some((vendor, entries)),
            Block::Padding(_) | Block::Other(..) => None,
        });
        let vendor = held
            .clone()
            .next()
            .map_or_else(|| b"cider".to_vec(), |(vendor, _entries)| vendor.clone());
        let mut others = held
            .flat_map(|(_vendor, entries)| entries)
            .filter(|entry| !entry.is_own)
            .map(|entry| entry.bytes.clone())
            .peekable();
        let mut rest = comments;
        let mut sized = |is_counted: bool| {
            let (len, behind) = rest.split_at(4);
            let len = u32::from_le_bytes(len.try_into().expect("four bytes"));
            let len = usize::try_from(len).expect("length");
            let (bytes, behind) = behind.split_at(if is_counted { len } else { 0 });
            rest = behind;
            (len, bytes.to_vec())
        };
        prop_assert_eq!(vendor, sized(true).1);
        for _entry in 0..sized(false).0 {
            others.next_if_eq(&sized(true).1);
        }
        prop_assert_eq!(None, others.next(), "an entry is gone, or out of its order");
        prop_assert!(rest.is_empty());
        Ok(())
    }
}

impl Block {
    fn body(&self) -> (u8, Vec<u8>) {
        match self {
            Self::Padding(len) => (PADDING, vec![0; *len]),
            Self::Other(kind, body) => (*kind, body.clone()),
            Self::Comments { vendor, entries } => {
                let len = |len: usize| u32::try_from(len).expect("length").to_le_bytes();
                let mut body = [&len(vendor.len())[..], vendor, &len(entries.len())].concat();
                for entry in entries {
                    body.extend(len(entry.bytes.len()));
                    body.extend(&entry.bytes);
                }
                (COMMENTS, body)
            }
        }
    }
}
