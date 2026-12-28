use lofty::file::FileType;

use crate::audio_fixtures;
use crate::music::tags::test::{
    Part, RELEASE_GROUP, grown_with_holes, named, song_tags, title_tags,
};
use crate::music::tags::{SongTags, TitleTags};

const OTHER_GROUP: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const RECORDING: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const STREAMINFO: u8 = 0;
const PADDING: u8 = 1;
const APPLICATION: u8 = 2;
const COMMENTS: u8 = 4;
const PICTURE: u8 = 6;

#[test]
fn a_field_takes_the_place_of_its_first_entry_and_every_other_byte_stays() {
    let song = flac(&[
        comments(
            b"a vendor",
            &[
                b"title=Own Title",
                b"Album=Old",
                b"REPLAYGAIN_TRACK_GAIN=-7.5 dB",
                b"replaygain_track_gain=-7.6 dB",
                b"ALBUM=Older",
                b"ALBUMSORT=Old, The",
                b"BROKEN=\xFF\xFE\x00bytes",
                b"no equals sign",
                b"ALBUM ARTIST=Various",
                b"ALBUMARTIST=Blu Mar Ten",
                b"ALBUMARTISTSORT=Ten, Blu Mar",
                b"DATE=2003-05-06",
                b"TRACKNUMBER=2/9",
                b"DISCNUMBER=1",
                b"TOTALTRACKS=012",
                b"DISCC=3",
            ],
        ),
        (PICTURE, b"a cover".to_vec()),
        (APPLICATION, b"riff\x00\x01".to_vec()),
        (PADDING, vec![0; 400]),
    ]);

    let written = named(&song, FileType::Flac, &title_tags()).expect("the names are written");

    let group = format!("MUSICBRAINZ_RELEASEGROUPID={RELEASE_GROUP}");
    let expected = flac(&[
        comments(
            b"a vendor",
            &[
                b"title=Own Title",
                b"ALBUM=The Six Million Names Of God",
                b"REPLAYGAIN_TRACK_GAIN=-7.5 dB",
                b"replaygain_track_gain=-7.6 dB",
                b"BROKEN=\xFF\xFE\x00bytes",
                b"no equals sign",
                b"ALBUMARTIST=Blu Mar Ten",
                b"ALBUMARTISTSORT=Ten, Blu Mar",
                b"DATE=2003-05-06",
                b"TRACKNUMBER=2",
                b"DISCNUMBER=1",
                b"TOTALTRACKS=012",
                group.as_bytes(),
                b"DISCTOTAL=1",
                b"TRACKTOTAL=12",
            ],
        ),
        (PICTURE, b"a cover".to_vec()),
        (APPLICATION, b"riff\x00\x01".to_vec()),
        (PADDING, Vec::new()),
    ]);
    let written = written.expect("the song differed");
    assert_eq!(
        (song.len(), without_padding(&expected)),
        (written.len(), without_padding(&written)),
        "the names stand where they stood, and the padding keeps the sound in its place",
    );
}

#[test]
fn two_comment_blocks_become_one_that_holds_every_entry() {
    let front = b"ID3\x04\0\0\0\0\0\x05front";
    let song = |blocks: &[Block]| [front.as_slice(), &flac(blocks)].concat();
    let two = song(&[
        comments(b"first", &[b"MOOD=Dark", b"ALBUM=One"]),
        (PICTURE, b"a cover".to_vec()),
        comments(b"second", &[b"MOOD=Calm", b"ALBUM=Two"]),
    ]);

    let written = named(&two, FileType::Flac, &album_only()).expect("the names are written");

    let one = song(&[
        comments(
            b"first",
            &[
                b"MOOD=Dark",
                b"ALBUM=The Six Million Names Of God",
                b"MOOD=Calm",
                b"ALBUMARTIST=Blu Mar Ten",
            ],
        ),
        (PICTURE, b"a cover".to_vec()),
    ]);
    assert_eq!(
        without_padding(&one),
        without_padding(&written.expect("the song differed")),
        "players that read the first block, the last or both read the same names",
    );
}

#[test]
fn a_song_without_comments_gets_them_behind_the_stream_s_facts() {
    let song = flac(&[(PICTURE, b"a cover".to_vec())]);

    let written = named(&song, FileType::Flac, &album_only()).expect("the names are written");

    let expected = flac(&[
        comments(
            b"cider",
            &[
                b"ALBUM=The Six Million Names Of God",
                b"ALBUMARTIST=Blu Mar Ten",
            ],
        ),
        (PICTURE, b"a cover".to_vec()),
        (PADDING, vec![0; 1024]),
    ]);
    assert_eq!(Some(expected), written);
}

#[test]
fn a_total_that_differs_alone_is_no_reason_to_write() {
    let song = |extra: &[u8]| {
        flac(&[comments(
            b"a vendor",
            &[
                b"ALBUM=The Six Million Names Of God",
                b"ALBUMARTIST=Blu Mar Ten",
                b"DATE=2003",
                b"TRACKNUMBER=02",
                b"DISCNUMBER=1",
                format!("MUSICBRAINZ_RELEASEGROUPID={RELEASE_GROUP}").as_bytes(),
                extra,
            ],
        )])
    };

    let written = [
        b"TRACKTOTAL=9".as_slice(),
        b"ALBUM_ARTIST=Blu Mar Ten",
        b"ALBUM_ARTIST=Various",
        b"DATE=2003-05-06",
    ]
    .map(|extra| {
        named(&song(extra), FileType::Flac, &title_tags())
            .expect("the head reads")
            .is_some()
    });

    assert_eq!(
        [false, false, true, true],
        written,
        "another spelling that says something else and a second value are reasons",
    );
}

#[test]
fn of_two_dates_of_the_year_the_longer_one_stays() {
    let song = flac(&[comments(
        b"a vendor",
        &[b"DATE=2003", b"DATE=2003-05-06", b"DATE=2011-01-02-03"],
    )]);

    let written = named(&song, FileType::Flac, &title_tags())
        .expect("the names are written")
        .expect("the song differed");

    assert_eq!(
        vec!["DATE=2003-05-06".to_owned()],
        entries(&written)
            .into_iter()
            .filter(|entry| entry.starts_with("DATE="))
            .collect::<Vec<String>>(),
    );
}

#[test]
fn a_recording_id_is_filled_in_and_never_replaced() {
    let wanted = TitleTags {
        song: Some(SongTags {
            recording: Some(super::super::test::mbid(RECORDING)),
            ..song_tags()
        }),
        ..title_tags()
    };
    let recordings = |held: &[&[u8]]| {
        let song = flac(&[comments(b"a vendor", held)]);
        let written = named(&song, FileType::Flac, &wanted)
            .expect("the names are written")
            .expect("the song differed");
        entries(&written)
            .into_iter()
            .filter(|entry| entry.starts_with("MUSICBRAINZ_TRACKID="))
            .collect::<Vec<String>>()
    };

    assert_eq!(
        [
            vec![format!("MUSICBRAINZ_TRACKID={RECORDING}")],
            vec![format!("MUSICBRAINZ_TRACKID={OTHER_GROUP}")],
        ],
        [
            recordings(&[]),
            recordings(&[format!("MUSICBRAINZ_TRACKID={OTHER_GROUP}").as_bytes()]),
        ],
    );
}

#[test]
fn the_ids_of_another_release_go_once_the_release_group_says_so() {
    let release = format!("MUSICBRAINZ_ALBUMID={OTHER_GROUP}");
    let track = format!("MUSICBRAINZ_RELEASETRACKID={OTHER_GROUP}");
    let kept = |group: &str, wanted: &TitleTags| {
        let group = format!("MUSICBRAINZ_RELEASEGROUPID={group}");
        let song = flac(&[comments(
            b"a vendor",
            &[group.as_bytes(), release.as_bytes(), track.as_bytes()],
        )]);
        let written = named(&song, FileType::Flac, wanted)
            .expect("the names are written")
            .expect("the song differed");
        entries(&written)
            .into_iter()
            .filter(|entry| {
                entry.starts_with("MUSICBRAINZ_ALBUMID=")
                    || entry.starts_with("MUSICBRAINZ_RELEASETRACKID=")
            })
            .collect::<Vec<String>>()
    };
    let of_an_edition = |id: &str| TitleTags {
        release: Some(super::super::test::mbid(id)),
        ..title_tags()
    };

    assert_eq!(
        [
            vec![release.clone(), track.clone()],
            Vec::new(),
            vec![format!("MUSICBRAINZ_ALBUMID={RECORDING}")],
            vec![release.clone(), track.clone()],
        ],
        [
            kept(RELEASE_GROUP, &title_tags()),
            kept(OTHER_GROUP, &title_tags()),
            kept(RELEASE_GROUP, &of_an_edition(RECORDING)),
            kept(OTHER_GROUP, &of_an_edition(OTHER_GROUP)),
        ],
        "the ids stay with their own release group, go with another one's, and a release that \
         changed takes its track's id with it",
    );
}

#[test]
fn a_head_cider_would_not_write_is_refused() {
    let overrun = [&5_u32.to_le_bytes()[..], b"short"].concat();
    let songs = [
        flac(&[(COMMENTS, overrun)]),
        flac(&[(COMMENTS, [comments(b"v", &[]).1, vec![1]].concat())]),
        flac(&[comments(b"v", &[&vec![b'x'; 0x00FF_FFF0 - 100]])]),
    ];

    let refused = songs.map(|song| {
        named(&song, FileType::Flac, &title_tags()).expect_err("cider does not write it")
    });

    assert_eq!(
        [
            "the file's tag cannot be written: comments that do not fill their block",
            "the file's tag cannot be written: comments that do not fill their block",
            "the file's tag cannot be written: comments over the 16 MB a block holds",
        ],
        refused.each_ref().map(String::as_str),
    );
}

#[test]
fn what_a_flac_makes_cider_hold_is_bounded() {
    const LARGEST: u32 = 0x00FF_FFFF;
    let stream = audio_fixtures::flac_stream();
    let opening = |blocks: &[Part]| -> Vec<Part> {
        let facts = Part::Bytes([b"fLaC\0\0\0\x22", &stream[8..42]].concat());
        let sound = Part::Bytes(stream[42..].to_vec());
        std::iter::once(facts)
            .chain(blocks.iter().cloned())
            .chain([sound])
            .collect()
    };
    let header = |kind: u8, len: u32| {
        let [_, high, middle, low] = len.to_be_bytes();
        Part::Bytes(vec![kind, high, middle, low])
    };
    let picture = opening(&[header(PICTURE | 0x80, LARGEST), Part::Hole(LARGEST.into())]);
    let half = LARGEST / 2 + 1;
    let two_long = opening(&[
        header(COMMENTS, half),
        Part::Hole(half.into()),
        header(COMMENTS | 0x80, half),
        Part::Hole(half.into()),
    ]);
    let many = |kind: u8, count: u32| {
        let empty = usize::try_from(count).expect("count").strict_mul(4);
        let body = [&[0; 4][..], &count.to_le_bytes(), &vec![0; empty]].concat();
        [
            header(kind, u32::try_from(body.len()).expect("length")),
            Part::Bytes(body),
        ]
    };
    let countless = opening(&many(COMMENTS | 0x80, 100_001));
    let countless_together =
        opening(&[many(COMMENTS, 60_000), many(COMMENTS | 0x80, 60_000)].concat());

    let grown = [&picture, &two_long, &countless, &countless_together]
        .map(|song| grown_with_holes(song, FileType::Flac, &album_only()));

    let over_a_block = "the file's tag cannot be written: comments over the 16 MB a block holds";
    let too_many = "the file's tag cannot be written: more comments than a song holds";
    assert_eq!(
        [
            Ok((4 + 9 + 4 + 38 + 27) + (4 + 1024)),
            Err(over_a_block),
            Err(too_many),
            Err(too_many),
        ],
        grown
            .each_ref()
            .map(|grown| grown.as_ref().copied().map_err(String::as_str)),
        "a picture is never held, and comments only so many",
    );
}

type Block = (u8, Vec<u8>);

fn album_only() -> TitleTags {
    TitleTags {
        year: None,
        release_group: None,
        song: None,
        ..title_tags()
    }
}

fn comments(vendor: &[u8], entries: &[&[u8]]) -> Block {
    let sized = |bytes: &[u8]| {
        [
            &u32::try_from(bytes.len()).expect("length").to_le_bytes()[..],
            bytes,
        ]
        .concat()
    };
    let count = u32::try_from(entries.len()).expect("count").to_le_bytes();
    let entries: Vec<u8> = entries.iter().flat_map(|entry| sized(entry)).collect();
    (COMMENTS, [&sized(vendor)[..], &count, &entries].concat())
}

// The fixture's stream with `blocks` behind its facts.
fn flac(blocks: &[Block]) -> Vec<u8> {
    let stream = audio_fixtures::flac_stream();
    let (facts, sound) = (stream[8..42].to_vec(), &stream[42..]);
    let blocks = [&[(STREAMINFO, facts)][..], blocks].concat();
    let last = blocks.len() - 1;
    let head: Vec<u8> = blocks
        .iter()
        .enumerate()
        .flat_map(|(at, (kind, body))| {
            let len = u32::try_from(body.len()).expect("length").to_be_bytes();
            let flag = if at == last { 0x80 } else { 0 };
            [&[kind | flag][..], &len[1..], body].concat()
        })
        .collect();
    [b"fLaC", &head[..], sound].concat()
}

fn blocks(song: &[u8]) -> Vec<Block> {
    let mut at = song
        .windows(4)
        .position(|window| window == b"fLaC")
        .expect("a FLAC stream")
        + 4;
    let mut blocks = Vec::new();
    loop {
        let len = u32::from_be_bytes([0, song[at + 1], song[at + 2], song[at + 3]]);
        let end = at + 4 + usize::try_from(len).expect("length");
        blocks.push((song[at] & 0x7F, song[at + 4..end].to_vec()));
        if song[at] & 0x80 != 0 {
            return blocks;
        }
        at = end;
    }
}

fn without_padding(song: &[u8]) -> Vec<Block> {
    blocks(song)
        .into_iter()
        .filter(|(kind, _body)| *kind != PADDING)
        .collect()
}

fn entries(song: &[u8]) -> Vec<String> {
    let (_kind, body) = blocks(song)
        .into_iter()
        .find(|(kind, _body)| *kind == COMMENTS)
        .expect("a comment block");
    let length = |at: usize| {
        usize::try_from(u32::from_le_bytes(
            body[at..at + 4].try_into().expect("four bytes"),
        ))
        .expect("length")
    };
    let mut at = 4 + length(0);
    let count = length(at);
    at += 4;
    (0..count)
        .map(|_entry| {
            let end = at + 4 + length(at);
            let entry = String::from_utf8_lossy(&body[at + 4..end]).into_owned();
            at = end;
            entry
        })
        .collect()
}
