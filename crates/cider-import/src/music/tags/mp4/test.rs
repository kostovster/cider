use lofty::file::FileType;

use crate::audio_fixtures::atom;
use crate::music::tags::test::{
    Part, RELEASE_GROUP, mbid, named, put_into_holes, song_tags, title_tags,
};
use crate::music::tags::{SongTags, TitleTags};

const RECORDING: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const CHUNKS: [&[u8]; 2] = [b"first chunk", b"second chunk"];
const TEXT: u8 = 1;
const JPEG: u8 = 13;
const INTEGER: u8 = 21;
const BINARY: u8 = 0;

#[test]
fn a_field_takes_the_place_of_its_first_and_every_other_atom_stays() {
    let tempo = field(*b"tmpo", INTEGER, &[0, 124]);
    let empty = free_form("EMPTY", b"");
    let cover = field(*b"covr", JPEG, b"\xFF\xD8 a cover");
    let gains = [
        free_form("replaygain_track_gain", b"-7.5 dB"),
        free_form("REPLAYGAIN_TRACK_GAIN", b"-7.6 dB"),
    ];
    let song = Song {
        list: [
            field(*b"\xA9nam", TEXT, b"Own Title"),
            field(*b"\xA9alb", TEXT, b"Old"),
            tempo.clone(),
            empty.clone(),
            field(*b"soal", TEXT, b"Old, The"),
            gains.concat(),
            cover.clone(),
            free_form("ALBUM ARTIST", b"Various"),
            field(*b"trkn", BINARY, &[0, 0, 0, 7, 0, 9, 0, 0]),
            field(*b"\xA9day", TEXT, b"2003-05-06"),
        ]
        .concat(),
        free: Some(600),
        ..Song::default()
    };

    let written = names(&song, &title_tags());

    let list = [
        field(*b"\xA9nam", TEXT, b"Own Title"),
        field(*b"\xA9alb", TEXT, b"The Six Million Names Of God"),
        tempo,
        empty,
        gains.concat(),
        cover,
        field(*b"trkn", BINARY, &[0, 0, 0, 2, 0, 12, 0, 0]),
        field(*b"\xA9day", TEXT, b"2003-05-06"),
        field(*b"aART", TEXT, b"Blu Mar Ten"),
        free_form("MusicBrainz Release Group Id", RELEASE_GROUP.as_bytes()),
        field(*b"disk", BINARY, &[0, 0, 0, 1, 0, 1]),
    ]
    .concat();
    let free = song.list.len() + 600 - list.len();
    let expected = Song {
        list,
        free: Some(free),
        ..song
    };
    assert_eq!(expected.bytes(), written);
}

#[test]
fn a_song_without_room_grows_and_every_offset_behind_the_change_follows() {
    let songs = [
        Song::default(),
        Song {
            wide_offsets: true,
            ..Song::default()
        },
        Song {
            media_first: true,
            ..Song::default()
        },
        Song {
            free: Some(3),
            ..Song::default()
        },
    ];

    let written = songs.clone().map(|song| names(&song, &album_only()));

    let expected = songs.map(|song| {
        Song {
            list: [
                field(*b"\xA9alb", TEXT, b"The Six Million Names Of God"),
                field(*b"aART", TEXT, b"Blu Mar Ten"),
            ]
            .concat(),
            free: Some(1024),
            ..song
        }
        .bytes()
    });
    assert_eq!(expected, written);
}

#[test]
fn a_rest_too_small_for_a_free_atom_makes_the_song_grow() {
    let list = [
        field(*b"\xA9alb", TEXT, b"The Six Million Names Of God"),
        field(*b"aART", TEXT, b"Blu Mar Ten"),
    ]
    .concat();
    let song = |shorter: usize| Song {
        list: field(*b"\xA9lyr", TEXT, &vec![b'x'; list.len()]),
        free: Some(list.len() - shorter),
        ..Song::default()
    };

    let left = [8, 7, 1, 0].map(|left| {
        let song = song(8 - left);
        let written = names(&song, &album_only());
        written.len() - song.bytes().len()
    });

    assert_eq!(
        [0, 1025, 1031, 0],
        left,
        "eight bytes left are an empty free atom, none at all need none, and what lies between \
         cannot be one",
    );
}

#[test]
fn a_recording_id_in_any_spelling_keeps_cider_s_out() {
    let wanted = TitleTags {
        song: Some(SongTags {
            recording: Some(mbid(RECORDING)),
            ..song_tags()
        }),
        ..title_tags()
    };
    let names_cider_s = |list: Vec<u8>| {
        let song = Song {
            list,
            ..Song::default()
        };
        names(&song, &wanted)
            .windows(RECORDING.len())
            .any(|window| window == RECORDING.as_bytes())
    };

    assert_eq!(
        [true, false, false],
        [
            names_cider_s(Vec::new()),
            names_cider_s(free_form("MusicBrainz Track Id", RELEASE_GROUP.as_bytes())),
            names_cider_s(free_form("musicbrainz_trackid", RELEASE_GROUP.as_bytes())),
        ],
    );
}

#[test]
fn a_layout_cider_does_not_know_is_refused() {
    let whole = Song::default().bytes();
    let songs = [
        [whole.clone(), atom(b"moof", b"")].concat(),
        [whole.clone(), atom(b"moov", b"")].concat(),
        [whole.clone(), atom(b"meta", b"")].concat(),
        [whole, b"\0\0\0\x20odd!".to_vec()].concat(),
        Song {
            metadata: [atom(b"hdlr", b"mdir"), atom(b"iloc", b"")].concat(),
            ..Song::default()
        }
        .bytes(),
        Song {
            version: [0, 0, 0, 1],
            ..Song::default()
        }
        .bytes(),
        Song {
            list: b"\0\0\0\x20odd!".to_vec(),
            ..Song::default()
        }
        .bytes(),
        Song {
            wide_offsets: false,
            far: true,
            ..Song::default()
        }
        .bytes(),
    ];

    let refused = songs.map(|song| {
        named(&song, FileType::Mp4, &title_tags()).expect_err("cider does not write it")
    });

    assert_eq!(
        [
            "an MP4 cut into fragments",
            "an MP4 with two metadata places",
            "an MP4 with metadata beside its movie",
            "MP4 atoms that do not fill their place",
            "an MP4 that states where its items lie",
            "an MP4 metadata atom without a version",
            "MP4 atoms that do not fill their place",
            "an MP4 whose chunks would pass 4 GB",
        ]
        .map(|why| format!("the file's tag cannot be written: {why}")),
        refused,
    );
}

#[test]
fn what_an_mp4_makes_cider_hold_is_bounded() {
    const LARGE: u32 = 200 * 1024 * 1024;
    let metadata = |list: &[u8]| [&[0; 4], &Song::default().metadata[..], list].concat();
    let in_metadata = |before: &[u8], inner: &[([u8; 4], Vec<u8>)]| {
        let around = [
            (*b"moov", Vec::new()),
            (*b"udta", Vec::new()),
            (*b"meta", metadata(before)),
        ];
        [&around, inner].concat()
    };
    let in_list = |field: [u8; 4], before: Vec<u8>| {
        in_metadata(&[], &[(*b"ilst", before), (field, Vec::new())])
    };
    let in_table = |stated: u32| {
        let empty = atom(b"meta", &metadata(&atom(b"ilst", &[])));
        vec![
            (*b"moov", atom(b"udta", &empty)),
            (*b"trak", Vec::new()),
            (*b"mdia", Vec::new()),
            (*b"minf", Vec::new()),
            (*b"stbl", Vec::new()),
            (*b"stco", [[0; 4], stated.to_be_bytes()].concat()),
        ]
    };
    let free = in_metadata(&atom(b"ilst", &[]), &[(*b"free", Vec::new())]);
    let crowd = atom(b"----", &vec![b'x'; 1_000_000]).repeat(9);

    let put = [
        (free, LARGE),
        (in_list(*b"covr", Vec::new()), LARGE),
        (in_table(2), 8),
        (in_list(*b"aART", Vec::new()), 2 * 1024 * 1024),
        (in_list(*b"covr", crowd), 0),
        (in_table(3), 8),
        (in_table(5 * 1024 * 1024), 20 * 1024 * 1024),
    ]
    .map(|(around, hole)| {
        let song = [Part::Bytes(opened(&around, hole)), Part::Hole(hole.into())];
        put_into_holes(&song, FileType::Mp4, &album_only())
    });

    let names = (8 + 16 + 28) + (8 + 16 + 11);
    let grown = names + 4 + (8 + 1024) + 3 * 4;
    let too_long = "the file's tag cannot be written: more than the metadata of a song holds";
    let runs_past = "the file's tag cannot be written: MP4 atoms that do not fill their place";
    assert_eq!(
        [
            Ok(names + 4 + 8),
            Ok(grown),
            Ok(grown + 2 * 4),
            Err(too_long),
            Err(too_long),
            Err(runs_past),
            Err(runs_past),
        ],
        put.each_ref()
            .map(|put| put.as_ref().copied().map_err(String::as_str)),
        "what is not cider's is copied from where it lies, whatever its size",
    );
}

// Atoms inside each other, each behind `before` of the one around it, the
// innermost with `hole` more bytes than given.
fn opened(around: &[([u8; 4], Vec<u8>)], hole: u32) -> Vec<u8> {
    let mut size = hole;
    let mut opened = Vec::new();
    for (kind, before) in around.iter().rev() {
        size += u32::try_from(8 + before.len()).expect("size");
        opened = [&size.to_be_bytes()[..], kind, before, &opened].concat();
    }
    opened
}

fn album_only() -> TitleTags {
    TitleTags {
        year: None,
        release_group: None,
        song: None,
        ..title_tags()
    }
}

fn names(song: &Song, wanted: &TitleTags) -> Vec<u8> {
    named(&song.bytes(), FileType::Mp4, wanted)
        .expect("the names are written")
        .expect("the song differed")
}

fn value(kind: u8, bytes: &[u8]) -> Vec<u8> {
    atom(b"data", &[&[0, 0, 0, kind, 0, 0, 0, 0], bytes].concat())
}

fn field(kind: [u8; 4], value_kind: u8, bytes: &[u8]) -> Vec<u8> {
    atom(&kind, &value(value_kind, bytes))
}

fn free_form(name: &str, bytes: &[u8]) -> Vec<u8> {
    let named = |kind: &[u8], text: &[u8]| atom(kind, &[&[0; 4], text].concat());
    let parts = [
        named(b"mean", b"com.apple.iTunes"),
        named(b"name", name.as_bytes()),
        value(TEXT, bytes),
    ];
    atom(b"----", &parts.concat())
}

// An MP4 of one sound track over `CHUNKS`, whose list and room are given.
#[derive(Clone)]
struct Song {
    list: Vec<u8>,
    // The body of the free atom behind the list.
    free: Option<usize>,
    metadata: Vec<u8>,
    version: [u8; 4],
    media_first: bool,
    wide_offsets: bool,
    // An offset at the end of what four bytes hold.
    far: bool,
}

impl Default for Song {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            free: None,
            metadata: atom(b"hdlr", b"\0\0\0\0\0\0\0\0mdirappl\0\0\0\0\0\0\0\0\0"),
            version: [0; 4],
            media_first: false,
            wide_offsets: false,
            far: false,
        }
    }
}

impl Song {
    fn bytes(&self) -> Vec<u8> {
        let kind = atom(b"ftyp", b"M4A \0\0\0\0M4A isom");
        let media = atom(b"mdat", &CHUNKS.concat());
        let before = if self.media_first {
            kind.len()
        } else {
            kind.len() + self.movie(&[0; 2]).len()
        };
        let first = before + 8;
        let second = if self.far {
            usize::try_from(u32::MAX).expect("offset")
        } else {
            first + CHUNKS[0].len()
        };
        let movie = self.movie(&[first, second]);
        if self.media_first {
            [kind, media, movie].concat()
        } else {
            [kind, movie, media].concat()
        }
    }

    fn movie(&self, offsets: &[usize; 2]) -> Vec<u8> {
        let header = [
            &[0_u8; 12][..],
            &44_100_u32.to_be_bytes(),
            &44_100_u32.to_be_bytes(),
            &[0x55, 0xC4, 0, 0],
        ]
        .concat();
        let table: Vec<u8> = offsets
            .iter()
            .flat_map(|offset| {
                let offset = u64::try_from(*offset).expect("offset").to_be_bytes();
                offset[if self.wide_offsets { 0 } else { 4 }..].to_vec()
            })
            .collect();
        let table = atom(
            if self.wide_offsets { b"co64" } else { b"stco" },
            &[&[0, 0, 0, 0, 0, 0, 0, 2], &table[..]].concat(),
        );
        let tables = atom(b"stbl", &[atom(b"stsd", &[0; 8]), table].concat());
        let track = [
            atom(b"mdhd", &header),
            atom(b"hdlr", &[&[0; 8][..], b"soun", &[0; 13]].concat()),
            atom(b"minf", &tables),
        ];
        let room = self
            .free
            .map(|free| atom(b"free", &vec![0; free]))
            .unwrap_or_default();
        let metadata = [
            &self.version[..],
            &self.metadata,
            &atom(b"ilst", &self.list),
            &room,
        ]
        .concat();
        let movie = [
            atom(b"trak", &atom(b"mdia", &track.concat())),
            atom(b"udta", &atom(b"meta", &metadata)),
        ];
        atom(b"moov", &movie.concat())
    }
}
