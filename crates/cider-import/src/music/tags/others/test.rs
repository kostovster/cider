use std::path::{Path, PathBuf};

use cider_test_support::media_files;
use lofty::config::WriteOptions;
use lofty::file::FileType;
use lofty::prelude::{Accessor as _, TagExt as _};
use lofty::tag::{ItemKey, Tag, TagType};
use tempfile::TempDir;

use crate::audio_fixtures::{self, minimal_m4a};
use crate::music::tags::head;
use crate::music::tags::id3v2::Id3v2;
use crate::music::tags::mp4::Fields;
use crate::music::tags::test::title_tags;
use crate::music::tags::vorbis::Comments;

use super::lofty_view::{self, Of};
use super::{RetagError, verify_blocking};

const KEPT: &[u8] = b"ripped from the CD";

// Songs of each format that say `KEPT` beside an album title.
fn songs(dir: &TempDir) -> [(PathBuf, FileType); 3] {
    [
        (
            "01.flac",
            audio_fixtures::flac_stream(),
            FileType::Flac,
            TagType::VorbisComments,
        ),
        (
            "01.mp3",
            media_files::bare_mp3(),
            FileType::Mpeg,
            TagType::Id3v2,
        ),
        (
            "01.m4a",
            minimal_m4a(&[b"only chunk"], true),
            FileType::Mp4,
            TagType::Mp4Ilst,
        ),
    ]
    .map(|(name, song, file_type, tag_type)| {
        let path = dir.path().join(name);
        std::fs::write(&path, song).expect("the song is written");
        let mut tag = Tag::new(tag_type);
        tag.set_album("Kaili".to_owned());
        tag.insert_text(ItemKey::Comment, String::from_utf8_lossy(KEPT).into_owned());
        tag.save_to_path(&path, WriteOptions::default())
            .expect("the tag is written");
        (path, file_type)
    })
}

fn with(song: &Path, held: &[u8], other: &[u8]) -> PathBuf {
    let bytes = std::fs::read(song).expect("the song reads");
    let at = bytes
        .windows(held.len())
        .position(|window| window == held)
        .expect("the song says it");
    let changed = [&bytes[..at], other, &bytes[at + held.len()..]].concat();
    let copy = song.with_extension("copy");
    std::fs::write(&copy, changed).expect("the copy is written");
    copy
}

#[test]
fn a_copy_may_differ_in_cider_s_names_and_in_nothing_else() {
    let dir = TempDir::new().expect("tempdir");

    let verdicts = songs(&dir).map(|(song, file_type)| {
        let judged = |copy: &Path| {
            verify_blocking(&song, copy, file_type, &title_tags()).map_err(|err| err.to_string())
        };
        (
            judged(&with(&song, b"Kaili", b"Other")),
            judged(&with(&song, KEPT, b"ripped from the cD")),
        )
    });

    let changed = "the tag write changed more than the names".to_owned();
    assert_eq!(
        [0; 3].map(|_format| (Ok(()), Err(changed.clone()))),
        verdicts
    );
}

#[test]
fn the_other_reader_sees_a_value_that_changed() {
    let dir = TempDir::new().expect("tempdir");

    let kept = songs(&dir).map(|(song, file_type)| {
        let wanted = title_tags();
        let (comments, frames, fields) = (
            head::own_keys::<Comments>(&wanted),
            head::own_keys::<Id3v2>(&wanted),
            head::own_keys::<Fields>(&wanted),
        );
        let of = match file_type {
            FileType::Flac => Of::Comments(&comments),
            FileType::Mpeg => Of::Id3v2(&frames),
            _ => Of::Ilst(&fields),
        };
        [
            (b"Kaili".as_slice(), b"Other".as_slice()),
            (KEPT, b"ripped from the cD"),
        ]
        .map(|(held, other)| {
            lofty_view::keeps_blocking(&song, &with(&song, held, other), of)
                .expect("both songs read")
        })
    });

    assert_eq!([[true, false]; 3], kept);
}

#[test]
fn a_song_or_a_copy_that_is_gone_says_nothing_of_the_song() {
    let dir = TempDir::new().expect("tempdir");
    let [(song, _type), ..] = songs(&dir);
    let gone = dir.path().join("gone.flac");

    let judged = [(&gone, &song), (&song, &gone)].map(|(source, copy)| {
        lofty_view::keeps_blocking(source, copy, Of::Comments(&[]))
            .map_err(|err| err.is_of_the_file())
    });

    assert_eq!(
        [Err(false), Err(false)],
        judged,
        "the song, then its copy, is gone: no fault of its own that another try would meet again",
    );
}

#[test]
fn a_mark_that_may_be_true_or_false_leaves_nothing_to_compare() {
    let dir = TempDir::new().expect("tempdir");
    let song = dir.path().join("01.mp3");
    let frame = |id: &[u8], body: &[u8]| {
        let len = u32::try_from(body.len()).expect("length").to_be_bytes();
        [id, &len, &[0; 2], body].concat()
    };
    let bodies = [
        // Each size is of the bytes as stored.
        [
            frame(b"APIC", b"\0image/jpeg\0\x03\0\xFF\xD8\xFF\0\xE0 a cover"),
            frame(b"TCON", b"\0Drum"),
        ]
        .concat(),
        // Undone, the frame takes the byte it lacks from the padding.
        [
            frame(b"APIC", b"\0image/jpeg\0\x03\0\xFF\xD8 \xFF\0 a cover"),
            vec![0; 60],
        ]
        .concat(),
    ];

    let judged = bodies.map(|body| {
        let len = u8::try_from(body.len()).expect("a short tag");
        let bytes = [
            &[b'I', b'D', b'3', 3, 0, 0x80, 0, 0, 0, len][..],
            &body,
            &media_files::bare_mp3(),
        ]
        .concat();
        std::fs::write(&song, bytes).expect("the song is written");
        verify_blocking(&song, &song, FileType::Mpeg, &title_tags())
    });

    assert!(
        judged
            .iter()
            .all(|judged| matches!(judged, Err(RetagError::Layout(_)))),
        "{judged:?}",
    );
}
