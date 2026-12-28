use cider_test_support::media_files;
use lofty::file::FileType;

use crate::music::tags::test::{
    Part, RELEASE_GROUP, grown_with_holes, mbid, named, song_tags, title_tags,
};
use crate::music::tags::{SongTags, TitleTags};

const RECORDING: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const OTHER: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const PICTURE: &[u8] = b"\0image/jpeg\0\x03front\0\xFF\xD8 a cover \xFF\0\xE0";

#[test]
fn the_names_come_first_and_every_other_frame_stays_in_its_order() {
    let song = tagged(&[Tag::new(4)
        .frame("TIT2", b"\x03Own Title")
        .frame("TPE2", b"\x01\xFF\xFEO\0l\0d\0")
        .frame("APIC", PICTURE)
        .frame("COMM", b"\x03\0\0\0d\0a comment without a language")
        .frame("TPE2", b"\x03Second\0Third")
        .frame("TSO2", b"\x03Old, The")
        .frame("TXXX", b"\x03album artist\0Various")
        .frame("TXXX", b"\x03REPLAYGAIN_TRACK_GAIN\0-7.5 dB")
        .frame("TXXX", b"\x03replaygain_track_gain\0-7.6 dB")
        .frame("TXXX", b"\x03TOTALTRACKS\x00012")
        .frame("TRCK", b"\x037/12")
        .frame("UFID", b"http://other.example\0abc")
        .padding(600)]);

    let written = names(&song, &title_tags());

    let group = [
        b"\x03MusicBrainz Release Group Id\0",
        RELEASE_GROUP.as_bytes(),
    ]
    .concat();
    let expected = tagged(&[Tag::new(4)
        .frame("TIT2", b"\x03Own Title")
        .frame("TPE2", b"\x03Blu Mar Ten")
        .frame("TRCK", b"\x032/12")
        .frame("TALB", b"\x03The Six Million Names Of God")
        .frame("TXXX", &group)
        .frame("TDRC", b"\x032003")
        .frame("TPOS", b"\x031/1")
        .frame("APIC", PICTURE)
        .frame("COMM", b"\x03\0\0\0d\0a comment without a language")
        .frame("TXXX", b"\x03REPLAYGAIN_TRACK_GAIN\0-7.5 dB")
        .frame("TXXX", b"\x03replaygain_track_gain\0-7.6 dB")
        .frame("TXXX", b"\x03TOTALTRACKS\x00012")
        .frame("UFID", b"http://other.example\0abc")
        .filling(&song)]);
    assert_eq!(expected, written);
}

#[test]
fn a_title_that_is_not_written_comes_first_as_well() {
    let song = tagged(&[Tag::new(4)
        .frame("APIC", PICTURE)
        .frame("COMM", b"\x03eng\0a comment")
        .frame("TIT2", b"\x03Own Title")
        .padding(600)]);

    let written = names(&song, &album_only());

    let expected = Tag::new(4)
        .frame("TIT2", b"\x03Own Title")
        .frame("TALB", b"\x03The Six Million Names Of God")
        .frame("TPE2", b"\x03Blu Mar Ten")
        .frame("APIC", PICTURE)
        .frame("COMM", b"\x03eng\0a comment")
        .filling(&song);
    assert_eq!(tagged(&[expected]), written);
}

#[test]
fn the_older_versions_stay_and_take_utf_16_where_latin_1_does_not_fit() {
    let wanted = |album: &str| TitleTags {
        album: album.to_owned(),
        release_group: None,
        ..title_tags()
    };
    let v2_3 = tagged(&[Tag::new(3)
        .frame("TYER", b"\x002011")
        .frame("TDAT", b"\x000605")
        .frame("TIME", b"\x001200")
        .padding(300)]);
    let v2_2 = tagged(&[Tag::new(2)
        .frame("TYE", b"\x002011")
        .frame("TDA", b"\x000605")
        .frame("PIC", b"\0JPG\x03\0a cover")
        .padding(300)]);

    let written = [
        names(&v2_3, &wanted("Caf\u{e9}")),
        names(&v2_2, &wanted("\u{416}")),
    ];

    let expected = [
        tagged(&[Tag::new(3)
            .frame("TYER", b"\x002003")
            .frame("TALB", b"\0Caf\xE9")
            .frame("TPE2", b"\0Blu Mar Ten")
            .frame("TPOS", b"\x001/1")
            .frame("TRCK", b"\x002/12")
            .filling(&v2_3)]),
        tagged(&[Tag::new(2)
            .frame("TYE", b"\x002003")
            .frame("TAL", b"\x01\xFF\xFE\x16\x04")
            .frame("TP2", b"\0Blu Mar Ten")
            .frame("TPA", b"\x001/1")
            .frame("TRK", b"\x002/12")
            .frame("PIC", b"\0JPG\x03\0a cover")
            .filling(&v2_2)]),
    ];
    assert_eq!(expected, written);
}

#[test]
fn a_date_goes_into_an_older_version_s_year_with_four_digits() {
    let song = tagged(&[Tag::new(3)
        .frame("TYER", b"\x001999")
        .frame("TDRC", b"\x002003-05-01")
        .padding(300)]);
    let wanted = TitleTags {
        year: Some(2003),
        ..album_only()
    };

    let written = names(&song, &wanted);

    let expected = Tag::new(3)
        .frame("TYER", b"\x002003")
        .frame("TALB", b"\0The Six Million Names Of God")
        .frame("TPE2", b"\0Blu Mar Ten")
        .filling(&song);
    assert_eq!(tagged(&[expected]), written);
}

#[test]
fn a_year_an_older_version_s_frame_says_goes_with_the_date_written() {
    let wanted = TitleTags {
        year: Some(2003),
        ..album_only()
    };
    let expected = Tag::new(4)
        .frame("TDRC", b"\x032003")
        .frame("TALB", b"\x03The Six Million Names Of God")
        .frame("TPE2", b"\x03Blu Mar Ten");

    for years in [&[b"\x001999"][..], &[b"\x002003", b"\x002003"]] {
        let song = tagged(&[years
            .iter()
            .fold(Tag::new(4), |tag, year| tag.frame("TYER", *year))
            .padding(300)]);

        let written = names(&song, &wanted);

        assert_eq!(tagged(&[expected.clone().filling(&song)]), written);
    }
}

#[test]
fn a_tag_unsynchronised_as_a_whole_is_undone_and_its_extended_header_goes() {
    let extended = b"\0\0\0\x06\0\0\0\0\0\0";
    let plain = Tag::new(3).frame("APIC", PICTURE).padding(400);
    let body = [extended.as_slice(), &plain.body].concat();
    let body: Vec<u8> = body
        .iter()
        .flat_map(|byte| {
            if *byte == 0xFF {
                vec![0xFF, 0]
            } else {
                vec![*byte]
            }
        })
        .collect();
    let song = tagged(&[Tag {
        flags: 0x80 | 0x40,
        body,
        ..Tag::new(3)
    }]);

    let written = names(&song, &album_only());

    let expected = tagged(&[Tag::new(3)
        .frame("TALB", b"\0The Six Million Names Of God")
        .frame("TPE2", b"\0Blu Mar Ten")
        .frame("APIC", PICTURE)
        .filling(&song)]);
    assert_eq!(expected, written);
}

#[test]
fn a_mark_for_every_frame_moves_to_each_and_cider_s_are_read_through_theirs() {
    let grouped_and_unsynchronised = [0, 0x40 | 0x02 | 0x01];
    let song = tagged(&[Tag {
        flags: 0x80,
        ..Tag::new(4)
            .flagged(
                "TALB",
                grouped_and_unsynchronised,
                b"\x07\0\0\0\x1D\x03The Six Million Names Of God",
            )
            .frame("PRIV", b"x\0\xFF\0\xE0\xFF\0\0")
            .flagged("TPE2", [0, 0x08 | 0x01], b"\0\0\0\x0Bpacked")
            .padding(100)
    }]);

    let written = names(&song, &album_only());

    let expected = tagged(&[Tag::new(4)
        .flagged(
            "TALB",
            grouped_and_unsynchronised,
            b"\x07\0\0\0\x1D\x03The Six Million Names Of God",
        )
        .frame("TPE2", b"\x03Blu Mar Ten")
        .flagged("PRIV", [0, 0x02], b"x\0\xFF\0\xE0\xFF\0\0")
        .filling(&song)]);
    assert_eq!(expected, written);
}

#[test]
fn a_footer_leaves_the_names_room() {
    let footer = [&b"3DI\x04\0\x10"[..], &[0, 0, 0, 0]].concat();
    let mut closed = tagged(&[Tag {
        flags: 0x10,
        ..Tag::new(4).frame("TIT2", b"\x03Own Title")
    }]);
    let tag_end = 10 + 10 + 10;
    closed.splice(tag_end..tag_end, footer);

    let written = names(&closed, &album_only());

    let expected = Tag::new(4)
        .frame("TIT2", b"\x03Own Title")
        .frame("TALB", b"\x03The Six Million Names Of God")
        .frame("TPE2", b"\x03Blu Mar Ten")
        .padding(1024);
    assert_eq!(tagged(&[expected]), written);
}

#[test]
fn a_tag_of_plain_frame_sizes_is_read_as_its_walk_ends() {
    let owned = [b"owner\0".as_slice(), &[b'c'; 294]].concat();
    let plain = [
        b"TALB\0\0\0\x05\0\0\x03Old\0".as_slice(),
        b"PRIV\0\0\x01\x2C\0\0",
        &owned,
        b"TPE2\0\0\0\x04\0\0\x03Old",
    ]
    .concat();
    let song = tagged(&[Tag {
        body: plain,
        ..Tag::new(4)
    }
    .padding(200)]);

    let written = names(&song, &album_only());

    let expected = tagged(&[Tag::new(4)
        .frame("TALB", b"\x03The Six Million Names Of God")
        .frame("TPE2", b"\x03Blu Mar Ten")
        .frame("PRIV", &owned)
        .filling(&song)]);
    assert_eq!(expected, written);
}

// A picture whose plain size reads as a smaller synchsafe one, that ends before
// a zero of its own.
fn with_a_picture_of_a_plain_size() -> Song {
    let picture = [PICTURE, &[b'p'; 130], &[0], &[b'q'; 127]].concat();
    let size = u32::try_from(picture.len()).expect("length").to_be_bytes();
    let song = tagged(&[Tag::new(4)
        .raw(b"APIC")
        .raw(&size)
        .raw(&[0; 2])
        .raw(&picture)
        .raw(b"TCON\0\0\0\x0B\0\0\x03Tech House")
        .padding(300)]);
    (song, picture)
}

// A picture in a tag that says of itself that it is unsynchronised, and is not.
fn with_a_mark_that_is_not_true() -> Song {
    let picture = [PICTURE, b"\xFF\xE0\0\x10JFIF \xFF\0 scan \xFF\0\xFF\xD9"].concat();
    let song = tagged(&[Tag {
        flags: 0x80,
        ..Tag::new(3).frame("APIC", &picture).padding(300)
    }]);
    (song, picture)
}

#[test]
fn a_picture_stays_whole_in_a_tag_that_reads_two_ways() {
    let (plain, picture_of_plain) = with_a_picture_of_a_plain_size();
    let (marked, picture_of_marked) = with_a_mark_that_is_not_true();

    let written = [&plain, &marked].map(|song| names(song, &album_only()));

    let expected = [
        tagged(&[Tag::new(4)
            .frame("TALB", b"\x03The Six Million Names Of God")
            .frame("TPE2", b"\x03Blu Mar Ten")
            .frame("APIC", &picture_of_plain)
            .frame("TCON", b"\x03Tech House")
            .filling(&plain)]),
        tagged(&[Tag::new(3)
            .frame("TALB", b"\0The Six Million Names Of God")
            .frame("TPE2", b"\0Blu Mar Ten")
            .frame("APIC", &picture_of_marked)
            .filling(&marked)]),
    ];
    assert_eq!(expected, written);
}

// Read by plain sizes the last frame would take the padding for its own.
#[test]
fn a_size_that_reaches_into_the_padding_is_the_smaller_one() {
    let long = [b"\x03eng\0", [b'x'; 200].as_slice()].concat();
    let song = tagged(&[Tag::new(4).frame("USLT", &long).padding(600)]);

    let written = names(&song, &album_only());

    let expected = Tag::new(4)
        .frame("TALB", b"\x03The Six Million Names Of God")
        .frame("TPE2", b"\x03Blu Mar Ten")
        .frame("USLT", &long)
        .filling(&song);
    assert_eq!(tagged(&[expected]), written);
}

#[test]
fn a_reader_that_stops_at_a_frame_it_cannot_read_has_the_names_by_then() {
    let group = [
        b"\x03MusicBrainz Release Group Id\0",
        RELEASE_GROUP.as_bytes(),
    ]
    .concat();
    let comment_of_no_language = b"\0\0\0\0\0a comment";
    let song = tagged(&[Tag::new(4)
        .frame("COMM", comment_of_no_language)
        .frame("TXXX", &group)
        .padding(400)]);

    assert!(
        named(&song, FileType::Mpeg, &title_tags()).is_ok_and(|written| written.is_some()),
        "the names read back through the other reader too",
    );
}

#[test]
fn a_tag_the_other_reader_does_not_see_takes_the_names_as_well() {
    let id = |id: &[u8]| [b"http://other.example\0", id].concat();
    let extended = Tag {
        flags: 0x40,
        ..Tag::new(3)
            .raw(b"\0\0\0\x06\0\0\0\0\0\0")
            .frame("UFID", &id(b"0"))
    };
    let closed = Tag {
        flags: 0x10,
        ..Tag::new(4)
    };
    let footer = b"3DI\x04\0\x10\0\0\0\0".to_vec();
    let songs = [
        vec![
            Tag::new(4).frame("UFID", &id(b"A")).bytes(),
            extended.bytes(),
        ],
        vec![
            Tag::new(4).bytes(),
            closed.frame("UFID", &id(b"A")).bytes(),
            footer,
            Tag::new(4).frame("UFID", &id(b"0")).bytes(),
        ],
    ];

    let written = songs.map(|tags| {
        let song = [tags.concat(), media_files::bare_mp3()].concat();
        named(&song, FileType::Mpeg, &album_only()).map(|written| written.is_some())
    });

    assert_eq!(
        [Ok(true), Ok(true)],
        written,
        "it reads nothing behind a 2.3 extended header, nor behind a second tag's footer",
    );
}

#[test]
fn both_of_two_tags_take_the_names() {
    let first = Tag::new(4).frame("TIT2", b"\x03Own Title");
    let second = Tag::new(3).frame("TALB", b"\0Other").padding(100);
    let song = tagged(&[first.clone(), second.clone()]);

    let written = names(&song, &album_only());

    let expected = tagged(&[
        first
            .frame("TALB", b"\x03The Six Million Names Of God")
            .frame("TPE2", b"\x03Blu Mar Ten")
            .padding(1024),
        Tag::new(3)
            .frame("TALB", b"\0The Six Million Names Of God")
            .frame("TPE2", b"\0Blu Mar Ten")
            .filling(&tagged(&[second])),
    ]);
    assert_eq!(expected, written);
}

#[test]
fn a_song_with_an_older_tag_alone_takes_its_own_title_and_artist_along() {
    let field = |text: &str, len: usize| {
        let mut field = text.as_bytes().to_vec();
        field.resize(len, 0);
        field
    };
    let older = [
        b"TAG".to_vec(),
        field("Own Title", 30),
        field("Camo & Krooked", 30),
        field("Old", 30),
        field("2011", 4),
        field("", 31),
    ]
    .concat();
    let song = [media_files::bare_mp3(), older.clone()].concat();

    let written = names(&song, &album_only());

    let expected = [
        Tag::new(4)
            .frame("TIT2", b"\x03Own Title")
            .frame("TALB", b"\x03The Six Million Names Of God")
            .frame("TPE2", b"\x03Blu Mar Ten")
            .frame("TPE1", b"\x03Camo & Krooked")
            .padding(1024)
            .bytes(),
        media_files::bare_mp3(),
        older,
    ]
    .concat();
    assert_eq!(expected, written);
}

#[test]
fn a_tag_behind_zeros_or_junk_is_refused_and_gets_no_other_before_it() {
    let song = tagged(&[Tag::new(4)
        .frame("TIT2", b"\x03Own Title")
        .frame("TCON", b"\x03Tech House")
        .padding(100)]);

    let refused = [vec![0; 40], b"junk in front".to_vec()].map(|front| {
        named(
            &[front, song.clone()].concat(),
            FileType::Mpeg,
            &title_tags(),
        )
        .map(|written| written.is_some())
    });

    let elsewhere =
        "the file's tag cannot be written: an ID3v2 tag that is not at the start".to_owned();
    assert_eq!([Err(elsewhere.clone()), Err(elsewhere)], refused);
}

#[test]
fn a_recording_id_in_any_spelling_or_tag_keeps_cider_s_out() {
    let wanted = TitleTags {
        song: Some(SongTags {
            recording: Some(mbid(RECORDING)),
            ..song_tags()
        }),
        ..title_tags()
    };
    let owner = b"http://musicbrainz.org\0";
    let unique = [owner, OTHER.as_bytes()].concat();
    let text = [b"\x03MusicBrainz Recording Id\0", OTHER.as_bytes()].concat();
    let names_cider_s = |tags: &[Tag]| {
        names(&tagged(tags), &wanted)
            .windows(RECORDING.len())
            .any(|window| window == RECORDING.as_bytes())
    };

    let stated = [b"\0\0\0\x3B".as_slice(), &unique].concat();
    let grouped = [b"\x07".as_slice(), &unique].concat();
    let encrypted = b"\x01\0\0\0\x3B not to be read";

    assert_eq!(
        [true, false, false, false, false, false, false, false],
        [
            names_cider_s(&[Tag::new(4)]),
            names_cider_s(&[Tag::new(4).frame("UFID", &unique)]),
            names_cider_s(&[Tag::new(4).frame("TXXX", &text)]),
            names_cider_s(&[Tag::new(4), Tag::new(3).frame("UFID", &unique)]),
            names_cider_s(&[Tag::new(4).flagged("UFID", [0, 0x01], &stated)]),
            names_cider_s(&[Tag::new(3).flagged("UFID", [0, 0x20], &grouped)]),
            names_cider_s(&[Tag::new(4).flagged("UFID", [0, 0x05], encrypted)]),
            names_cider_s(&[Tag::new(4).flagged("TXXX", [0, 0x05], encrypted)]),
        ],
        "one behind what its flags put before it, and one that is encrypted, are the song's too",
    );
}

#[test]
fn a_tag_whose_walk_does_not_end_is_refused() {
    let songs = [
        Tag::new(4).raw(b"TPE2\x2A\x6A\x2A\0\0\0\x03x"),
        Tag::new(3).raw(b"TPE2\0\0\x0F\0\0\0\0x"),
        Tag::new(3).raw(b"odd1\0\0\0\x01\0\0x"),
        Tag::new(4).padding(200).raw(b"left behind"),
        // One frame of 300 bytes, or one of 172 and another behind it.
        Tag::new(4)
            .raw(b"PRIV\0\0\x01\x2C\0\0")
            .raw(&[b'x'; 172])
            .raw(b"PRIV\0\0\0\x76\0\0")
            .raw(&[b'y'; 118]),
        Tag {
            flags: 0x40,
            ..Tag::new(2)
        },
        Tag::new(5),
        Tag {
            flags: 0x10,
            ..Tag::new(3).frame("TALB", b"\0Old")
        },
    ];

    let refused = songs.map(|tag| {
        named(&tagged(&[tag]), FileType::Mpeg, &title_tags())
            .map(|written| written.is_some())
            .expect_err("cider does not write it")
    });

    assert_eq!(
        [
            "the file's tag cannot be written: ID3v2 frames that do not end",
            "the file's tag cannot be written: ID3v2 frames that do not end",
            "the file's tag cannot be written: ID3v2 frames that do not end",
            "the file's tag cannot be written: ID3v2 frames that do not end",
            "the file's tag cannot be written: ID3v2 frames that read two ways",
            "the file's tag cannot be written: an ID3v2.2 tag that is packed",
            "the file's tag cannot be written: an unknown ID3v2 version",
            "the file's tag cannot be written: an ID3v2 tag that does not end",
        ],
        refused.each_ref().map(String::as_str),
    );
}

#[test]
fn a_mark_that_may_be_true_or_false_is_refused() {
    let picture = [PICTURE, b"\xFF\xE0\0\x10JFIF \xFF\0 scan \xFF\0\xFF\xD9"].concat();
    let stored = unsynchronised(&picture);
    // No byte of it shows that a mark over it is not true.
    let quiet = [PICTURE, b"\xFF\xDB\0\x04 scan \xFF\0\xFF\xD9"].concat();
    let songs = [
        // Unsynchronised frame by frame: each size is of the bytes as stored.
        Tag::new(2).frame("PIC", &stored).frame("TCO", b"\0Drum"),
        Tag::new(3).frame("APIC", &stored).frame("TCON", b"\0Drum"),
        // Undone, the last frame takes the bytes it lacks from the padding.
        Tag::new(3).frame("APIC", &quiet).padding(300),
        Tag::new(3).frame("APIC", &quiet).frame("TCON", b"\0Drum"),
    ];

    let refused = songs.map(|tag| {
        let song = tagged(&[Tag { flags: 0x80, ..tag }]);
        named(&song, FileType::Mpeg, &title_tags())
            .map(|written| written.is_some())
            .expect_err("cider does not write it")
    });

    assert_eq!(
        [const { "the file's tag cannot be written: an ID3v2 tag that may or may not be unsynchronised" };
            4],
        refused.each_ref().map(String::as_str),
    );
}

#[test]
fn a_mark_that_is_true_is_undone_also_where_a_frame_ends_in_ones_before_the_padding() {
    let ends_in_ones: (&str, &[u8]) = ("PRIV", b"owner\0 ends in \xFF");
    for frames in [vec![("APIC", PICTURE), ends_in_ones], vec![ends_in_ones]] {
        let holding = |tag| {
            frames
                .iter()
                .fold(tag, |tag: Tag, (id, body)| tag.frame(id, body))
        };
        let song = tagged(&[Tag {
            flags: 0x80,
            body: unsynchronised(&holding(Tag::new(3)).padding(300).body),
            ..Tag::new(3)
        }]);

        let written = names(&song, &album_only());

        let named = Tag::new(3)
            .frame("TALB", b"\0The Six Million Names Of God")
            .frame("TPE2", b"\0Blu Mar Ten");
        assert_eq!(tagged(&[holding(named).filling(&song)]), written);
    }
}

#[test]
fn what_an_mp3_makes_cider_hold_is_bounded() {
    const LARGE: u32 = 40 * 1024 * 1024;
    let tag = |flags: u8, version: u8, body: &[u8], hole: u32| {
        let len = u32::try_from(body.len()).expect("length") + hole;
        let opening = [
            &[b'I', b'D', b'3', version, 0, flags][..],
            &synchsafe(len),
            body,
        ]
        .concat();
        vec![Part::Bytes(opening), Part::Hole(hole.into())]
    };
    let frame = |id: &[u8], len: u32| [id, &synchsafe(len), &[0; 2]].concat();
    let long = 2 * 1024 * 1024;
    let crowd = |count: usize| frame(b"PRIV", 0).repeat(count);
    let texts = |count: usize| {
        [frame(b"TALB", 1_000_000), vec![b'x'; 1_000_000]]
            .concat()
            .repeat(count)
    };
    let twice = |tag: Vec<Part>| [tag.clone(), tag].concat();

    let grown = [
        tag(0, 4, &frame(b"APIC", LARGE), LARGE),
        tag(0, 4, &[], LARGE),
        tag(0, 4, &frame(b"TXXX", long), long),
        tag(0, 4, &frame(b"TALB", long), long),
        tag(0, 4, &texts(9), 0),
        tag(0, 4, &crowd(10_001), 0),
        tag(0x80, 3, &[], 33 * 1024 * 1024),
        twice(tag(0, 4, &texts(5), 0)),
        twice(tag(0, 4, &crowd(6_000), 0)),
        twice(tag(0x80, 3, &[], 20 * 1024 * 1024)),
    ]
    .map(|tags| {
        let song = [tags, vec![Part::Bytes(media_files::bare_mp3())]].concat();
        grown_with_holes(&song, FileType::Mpeg, &album_only())
    });

    let names = (10 + 29) + (10 + 12);
    let too_many = Err("the file's tag cannot be written: ID3v2 frames that do not end");
    let too_long = Err("the file's tag cannot be written: more than an ID3v2 tag of a song holds");
    assert_eq!(
        [
            Ok(names + 1024),
            Ok(0),
            Ok(names + 1024),
            too_long,
            too_long,
            too_many,
            too_long,
            too_long,
            too_many,
            too_long,
        ],
        grown
            .each_ref()
            .map(|grown| grown.as_ref().copied().map_err(String::as_str)),
        "what is not cider's is copied from where it lies, whatever its size, and what is held \
         counts over all of a song's tags",
    );
}

fn album_only() -> TitleTags {
    TitleTags {
        year: None,
        release_group: None,
        song: None,
        ..title_tags()
    }
}

fn names(song: &[u8], wanted: &TitleTags) -> Vec<u8> {
    named(song, FileType::Mpeg, wanted)
        .expect("the names are written")
        .expect("the song differed")
}

// A song and the picture in it.
type Song = (Vec<u8>, Vec<u8>);

#[derive(Clone)]
struct Tag {
    version: u8,
    flags: u8,
    body: Vec<u8>,
}

impl Tag {
    const fn new(version: u8) -> Self {
        Self {
            version,
            flags: 0,
            body: Vec::new(),
        }
    }

    fn frame(self, id: &str, body: &[u8]) -> Self {
        self.flagged(id, [0; 2], body)
    }

    fn flagged(mut self, id: &str, flags: [u8; 2], body: &[u8]) -> Self {
        self.body.extend_from_slice(id.as_bytes());
        let len = u32::try_from(body.len()).expect("length");
        match self.version {
            2 => self.body.extend_from_slice(&len.to_be_bytes()[1..]),
            3 => self.body.extend_from_slice(&len.to_be_bytes()),
            _ => self.body.extend_from_slice(&synchsafe(len)),
        }
        if self.version != 2 {
            self.body.extend_from_slice(&flags);
        }
        self.raw(body)
    }

    fn raw(mut self, bytes: &[u8]) -> Self {
        self.body.extend_from_slice(bytes);
        self
    }

    fn padding(self, len: usize) -> Self {
        self.raw(&vec![0; len])
    }

    // Padded to the length of the first tag of `song`, its footer included.
    fn filling(mut self, song: &[u8]) -> Self {
        let held = song[6..10]
            .iter()
            .fold(0_usize, |len, byte| (len << 7) | usize::from(*byte));
        self.body.resize(held, 0);
        self
    }

    fn bytes(&self) -> Vec<u8> {
        let len = u32::try_from(self.body.len()).expect("length");
        [
            &[b'I', b'D', b'3', self.version, 0, self.flags][..],
            &synchsafe(len),
            &self.body,
        ]
        .concat()
    }
}

fn unsynchronised(bytes: &[u8]) -> Vec<u8> {
    let mut stored = Vec::new();
    for (at, byte) in bytes.iter().enumerate() {
        stored.push(*byte);
        if *byte == 0xFF && matches!(bytes.get(at + 1), None | Some(0 | 0xE0..)) {
            stored.push(0);
        }
    }
    stored
}

fn synchsafe(len: u32) -> [u8; 4] {
    [21, 14, 7, 0].map(|shift| u8::try_from((len >> shift) & 0x7F).expect("seven bits"))
}

fn tagged(tags: &[Tag]) -> Vec<u8> {
    [
        tags.iter().flat_map(Tag::bytes).collect(),
        media_files::bare_mp3(),
    ]
    .concat()
}
