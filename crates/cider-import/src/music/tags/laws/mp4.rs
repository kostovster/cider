//! MP4s with their atoms before and behind the sound, and with, with too little
//! and without room behind the list.

use proptest::prelude::*;
use proptest::sample::select;

use crate::audio_fixtures::atom;

use super::{OTHER_ID, bytes};

const CHUNKS: [&[u8]; 3] = [b"first chunk", b"second chunk, a longer one", b"third"];
const TEXT: u8 = 1;
const INTEGER: u8 = 21;
const AROUND: [&[u8; 4]; 8] = [
    b"moov", b"trak", b"mdia", b"minf", b"stbl", b"udta", b"meta", b"ilst",
];

#[derive(Debug, Clone)]
pub(super) struct Song {
    before_the_movie: Vec<Vec<u8>>,
    behind_the_movie: Vec<Vec<u8>>,
    is_sound_first: bool,
    sound_size: Stated,
    has_wide_offsets: bool,
    user_data: Option<UserData>,
}

// How the sound's atom states its size.
#[derive(Debug, Clone, Copy)]
enum Stated {
    Plain,
    In64Bits,
    // Not at all: it runs to the end.
    Open,
}

#[derive(Debug, Clone)]
struct UserData {
    others: Vec<Vec<u8>>,
    metadata: Option<Metadata>,
}

#[derive(Debug, Clone)]
struct Metadata {
    free_before: Option<usize>,
    list: Option<Vec<Item>>,
    free_behind: Option<usize>,
    behind: Vec<Vec<u8>>,
}

#[derive(Debug, Clone)]
struct Item {
    atom: Vec<u8>,
    is_own: bool,
}

pub(super) fn song() -> impl Strategy<Value = Song> {
    let others = || {
        proptest::collection::vec(
            (select(vec![b"uuid", b"free", b"wide"]), bytes(0..60))
                .prop_map(|(kind, body)| atom(kind, &body)),
            0..3,
        )
    };
    let of_the_user = proptest::collection::vec(
        (select(vec![b"chpl", b"Xtra"]), bytes(0..60)).prop_map(|(kind, body)| atom(kind, &body)),
        0..3,
    );
    let user_data = (of_the_user, proptest::option::weighted(0.9, metadata()))
        .prop_map(|(others, metadata)| UserData { others, metadata });
    (
        others(),
        others(),
        any::<bool>(),
        select(vec![Stated::Plain, Stated::In64Bits, Stated::Open]),
        any::<bool>(),
        proptest::option::weighted(0.9, user_data),
    )
        .prop_map(
            |(before, behind, is_sound_first, sound_size, has_wide_offsets, user_data)| Song {
                before_the_movie: before,
                behind_the_movie: behind,
                is_sound_first,
                // Any other size before the movie is `left_out`.
                sound_size: if is_sound_first {
                    Stated::Plain
                } else {
                    sound_size
                },
                has_wide_offsets,
                user_data,
            },
        )
}

// The reader finds no movie behind a sound of these sizes.
pub(super) fn left_out() -> [Vec<u8>; 2] {
    [Stated::In64Bits, Stated::Open].map(|sound_size| {
        let song = Song {
            before_the_movie: Vec::new(),
            behind_the_movie: Vec::new(),
            is_sound_first: true,
            sound_size,
            has_wide_offsets: false,
            user_data: None,
        };
        song.bytes()
    })
}

fn metadata() -> impl Strategy<Value = Metadata> {
    let free = || proptest::option::of(prop_oneof![0_usize..30, 0_usize..900]);
    (
        free(),
        proptest::option::weighted(0.9, proptest::collection::vec(item(), 0..10)),
        free(),
        proptest::collection::vec(bytes(0..40).prop_map(|body| atom(b"xml ", &body)), 0..2),
    )
        .prop_map(|(free_before, list, free_behind, behind)| Metadata {
            free_before,
            list,
            free_behind,
            behind,
        })
}

fn item() -> impl Strategy<Value = Item> {
    let id = OTHER_ID.as_bytes();
    let others = prop_oneof![
        "[a-zA-Z0-9 ]{0,40}".prop_map(|text| field(*b"\xA9gen", TEXT, text.as_bytes())),
        bytes(1..200).prop_map(|body| field(*b"covr", 13, &body)),
        bytes(0..80).prop_map(|body| free_form("PRIVATE", 0, &body)),
        "[a-zA-Z0-9 ]{0,40}".prop_map(|text| free_form("ISRC", TEXT, text.as_bytes())),
        Just(field(*b"tmpo", INTEGER, &[0, 124])),
    ];
    let own = select(vec![
        field(*b"\xA9alb", TEXT, b"Old Album"),
        field(*b"aART", TEXT, b"Old Band"),
        field(*b"\xA9nam", TEXT, b"Old Title"),
        field(*b"soal", TEXT, b"Album, Old"),
        field(*b"\xA9day", TEXT, b"2003-05-06"),
        field(*b"\xA9day", TEXT, b"1999"),
        field(*b"trkn", 0, &[0, 0, 0, 7, 0, 9, 0, 0]),
        field(*b"disk", 0, &[0, 0, 0, 2, 0, 2]),
        free_form("ALBUM ARTIST", TEXT, b"Various"),
        free_form("TOTALTRACKS", TEXT, b"99"),
        free_form("MusicBrainz Release Group Id", TEXT, id),
        free_form("MusicBrainz Track Id", TEXT, id),
    ]);
    prop_oneof![
        others.prop_map(|atom| Item {
            atom,
            is_own: false
        }),
        own.prop_map(|atom| Item { atom, is_own: true }),
    ]
}

fn field(kind: [u8; 4], value_kind: u8, value: &[u8]) -> Vec<u8> {
    let value = [&[0, 0, 0, value_kind, 0, 0, 0, 0], value].concat();
    atom(&kind, &atom(b"data", &value))
}

fn free_form(name: &str, value_kind: u8, value: &[u8]) -> Vec<u8> {
    let named = |kind: &[u8], text: &[u8]| atom(kind, &[&[0; 4], text].concat());
    let value = [&[0, 0, 0, value_kind, 0, 0, 0, 0], value].concat();
    let parts = [
        named(b"mean", b"com.apple.iTunes"),
        named(b"name", name.as_bytes()),
        atom(b"data", &value),
    ];
    atom(b"----", &parts.concat())
}

impl Song {
    pub(super) fn bytes(&self) -> Vec<u8> {
        let kind = atom(b"ftyp", b"M4A \0\0\0\0M4A isom");
        let sound = CHUNKS.concat();
        let len = u32::try_from(sound.len()).expect("length");
        let opening = match self.sound_size {
            Stated::Plain => [(8 + len).to_be_bytes(), *b"mdat"].concat(),
            Stated::In64Bits => {
                let len = (16 + u64::from(len)).to_be_bytes();
                [b"\0\0\0\x01mdat".as_slice(), &len].concat()
            }
            Stated::Open => b"\0\0\0\0mdat".to_vec(),
        };
        let (before, behind) = (
            self.before_the_movie.concat(),
            self.behind_the_movie.concat(),
        );
        let ahead = kind.len()
            + if self.is_sound_first {
                0
            } else {
                before.len() + self.movie(0).len() + behind.len()
            }
            + opening.len();
        let movie = self.movie(ahead);
        let sound = [opening, sound].concat();
        if self.is_sound_first {
            [kind, sound, before, movie, behind].concat()
        } else {
            [kind, before, movie, behind, sound].concat()
        }
    }

    fn movie(&self, first_chunk: usize) -> Vec<u8> {
        let mut at = u32::try_from(first_chunk).expect("offset");
        let mut table = [0, 0, 0, 0, 0, 0, 0, 3].to_vec();
        for chunk in CHUNKS {
            if self.has_wide_offsets {
                table.extend([0; 4]);
            }
            table.extend(at.to_be_bytes());
            at += u32::try_from(chunk.len()).expect("length");
        }
        let table = atom(
            if self.has_wide_offsets {
                b"co64"
            } else {
                b"stco"
            },
            &table,
        );
        let tables = atom(b"stbl", &[atom(b"stsd", &[0; 8]), table].concat());
        let rate = 44_100_u32.to_be_bytes();
        let header = [&[0_u8; 12][..], &rate, &rate, &[0x55, 0xC4, 0, 0]].concat();
        let track = [
            atom(b"mdhd", &header),
            atom(b"hdlr", &[&[0; 8][..], b"soun", &[0; 13]].concat()),
            atom(b"minf", &tables),
        ];
        let user_data = self.user_data.as_ref().map(UserData::bytes);
        let movie = [
            atom(b"mvhd", &[7; 100]),
            atom(b"trak", &atom(b"mdia", &track.concat())),
            user_data.unwrap_or_default(),
        ];
        atom(b"moov", &movie.concat())
    }

    pub(super) fn is_kept_in(&self, written: &[u8]) -> Result<(), TestCaseError> {
        let source = self.bytes();
        let (was, is) = (Seen::of(&source), Seen::of(written));
        prop_assert_eq!(was.chunks, is.chunks);
        prop_assert_eq!(was.others, is.others);
        let list = self
            .user_data
            .iter()
            .filter_map(|user_data| user_data.metadata.as_ref())
            .filter_map(|metadata| metadata.list.as_ref())
            .flatten();
        let mut others = list
            .filter(|item| !item.is_own)
            .map(|item| item.atom.clone())
            .peekable();
        for item in is.items {
            others.next_if_eq(&item);
        }
        prop_assert_eq!(None, others.next(), "a field is gone, or out of its order");
        Ok(())
    }
}

impl UserData {
    fn bytes(&self) -> Vec<u8> {
        let metadata = self.metadata.as_ref().map(Metadata::bytes);
        atom(
            b"udta",
            &[self.others.concat(), metadata.unwrap_or_default()].concat(),
        )
    }
}

impl Metadata {
    fn bytes(&self) -> Vec<u8> {
        let free = |len: Option<usize>| len.map(|len| atom(b"free", &vec![0; len]));
        let list = self.list.as_ref().map(|list| {
            let items: Vec<u8> = list.iter().flat_map(|item| item.atom.clone()).collect();
            atom(b"ilst", &items)
        });
        let parts = [
            vec![0; 4],
            atom(b"hdlr", b"\0\0\0\0\0\0\0\0mdirappl\0\0\0\0\0\0\0\0\0"),
            free(self.free_before).unwrap_or_default(),
            list.unwrap_or_default(),
            free(self.free_behind).unwrap_or_default(),
            self.behind.concat(),
        ];
        atom(b"meta", &parts.concat())
    }
}

// A song as a reader of my own sees it.
#[derive(Default)]
struct Seen {
    // What lies at each offset the song states.
    chunks: Vec<Vec<u8>>,
    // Every atom but the list's items, the free room around it and the atoms a
    // song without a list is given.
    others: Vec<(String, Vec<u8>)>,
    items: Vec<Vec<u8>>,
}

impl Seen {
    fn of(song: &[u8]) -> Self {
        let mut seen = Self::default();
        seen.look(song, song, "");
        seen
    }

    fn look(&mut self, song: &[u8], within: &[u8], path: &str) {
        let mut rest = within;
        while !rest.is_empty() {
            let kind: [u8; 4] = rest[4..8].try_into().expect("a kind");
            let number = |bytes: &[u8]| {
                bytes
                    .iter()
                    .fold(0, |number, byte| (number << 8) | usize::from(*byte))
            };
            let size = match number(&rest[..4]) {
                0 => rest.len(),
                1 => number(&rest[8..16]),
                size => size,
            };
            let (whole, behind) = rest.split_at(size);
            rest = behind;
            let body = &whole[8..];
            let at = format!("{path}/{}", String::from_utf8_lossy(&kind));
            if path == "/moov/udta/meta/ilst" {
                self.items.push(whole.to_vec());
            } else if AROUND.contains(&&kind) {
                self.look(song, &body[if &kind == b"meta" { 4 } else { 0 }..], &at);
            } else if &kind == b"stco" || &kind == b"co64" {
                let width = if &kind == b"stco" { 4 } else { 8 };
                for (offset, chunk) in body[8..].chunks(width).zip(CHUNKS) {
                    self.chunks
                        .push(song[number(offset)..][..chunk.len()].to_vec());
                }
            } else if at != "/moov/udta/meta/free" && at != "/moov/udta/meta/hdlr" {
                self.others.push((at, body.to_vec()));
            }
        }
    }
}
