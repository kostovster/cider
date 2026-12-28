//! What holds for every song the names go into, tried on songs built byte by
//! byte, apart from the writer and from the readers that check it.

use std::path::Path;

use lofty::file::TaggedFileExt as _;
use lofty::tag::{Accessor as _, ItemKey};
use proptest::prelude::*;
use proptest::sample::Index;
use tempfile::TempDir;

use crate::fs::moves::{self, Move};

use super::test::{RELEASE_GROUP, mbid, song_tags, title_tags};
use super::{SongTags, TitleTags};

mod id3v2;
mod mp4;
mod vorbis;

const CASES: u32 = 192;
const RECORDING: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const OTHER_ID: &str = "aaaaaaaa-0000-4000-8000-000000000001";

// Bytes that opened a frame, a size or the padding for a careless reader.
fn bytes(len: std::ops::Range<usize>) -> impl Strategy<Value = Vec<u8>> {
    let byte = prop_oneof![
        3 => any::<u8>(),
        3 => Just(0_u8),
        2 => Just(u8::MAX),
        1 => Just(0xE0_u8),
        1 => b'A'..=b'Z',
    ];
    proptest::collection::vec(byte, len)
}

fn wanted() -> TitleTags {
    TitleTags {
        song: Some(SongTags {
            title: Some("Sonic Bloom".to_owned()),
            recording: Some(mbid(RECORDING)),
            ..song_tags()
        }),
        ..title_tags()
    }
}

struct Written {
    outcome: Result<(), String>,
    song: Vec<u8>,
    files: usize,
}

// The song in `folder` once the names were written into it where it lies.
fn write_blocking(folder: &Path, name: &str) -> Written {
    let song = folder.join(name);
    let outcome = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a runtime")
        .block_on(async {
            let seen = moves::seen(&song).await?.expect("the song is there");
            let write = Move::in_place(song.clone(), seen).retagged(wanted());
            let pending = moves::stage_moves(vec![folder.to_path_buf()], vec![write]).await?;
            moves::commit_replacements(pending).await
        })
        .map_err(|err| {
            format!(
                "{err}: {}",
                std::error::Error::source(&err)
                    .map(ToString::to_string)
                    .unwrap_or_default()
            )
        });
    Written {
        outcome,
        song: std::fs::read(&song).expect("the song reads"),
        files: std::fs::read_dir(folder).expect("the folder reads").count(),
    }
}

// The bytes of `song` with the names in it, which it takes and gives back to a
// reader, and which a second write leaves as they are.
fn named(song: &[u8], name: &str) -> Result<Vec<u8>, TestCaseError> {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join(name), song).expect("the song is written");

    let first = write_blocking(dir.path(), name);
    prop_assert_eq!((Ok(()), 1), (first.outcome, first.files));
    let tagged = lofty::read_from_path(dir.path().join(name)).expect("the song reads as audio");
    let tag = tagged.primary_tag().expect("the song has its tag");
    prop_assert_eq!(
        (
            Some("The Six Million Names Of God"),
            Some("Blu Mar Ten"),
            Some("Sonic Bloom"),
            Some(RELEASE_GROUP),
            (Some(1), Some(2)),
        ),
        (
            tag.get_string(ItemKey::AlbumTitle),
            tag.get_string(ItemKey::AlbumArtist),
            tag.get_string(ItemKey::TrackTitle),
            tag.get_string(ItemKey::MusicBrainzReleaseGroupId),
            (tag.disk(), tag.track()),
        )
    );

    let second = write_blocking(dir.path(), name);
    prop_assert_eq!((Ok(()), 1), (second.outcome, second.files));
    prop_assert!(first.song == second.song, "a second write changed the song");
    Ok(first.song)
}

#[test]
fn a_layout_the_laws_leave_out_is_refused_and_stays_as_it_was() {
    let [wide, open] = mp4::left_out();
    let [before, after, marked] = id3v2::left_out();
    let songs = [
        ("song.flac", vorbis::left_out()),
        ("song.m4a", wide),
        ("song.m4a", open),
        ("song.mp3", before),
        ("song.mp3", after),
        ("song.mp3", marked),
    ];

    let refused = songs.map(|(name, song)| {
        let dir = TempDir::new().expect("tempdir");
        std::fs::write(dir.path().join(name), &song).expect("the song is written");
        let written = write_blocking(dir.path(), name);
        let reason = written.outcome.expect_err("cider does not write it");
        assert_eq!((true, 1), (written.song == song, written.files), "{reason}");
        reason
            .split_once("could not be retagged: ")
            .map(|(_song, why)| why.to_owned())
    });

    let unread = Some("the file could not be read as audio");
    let two_ways = Some("the file's tag cannot be written: ID3v2 frames that read two ways");
    assert_eq!(
        [
            unread,
            unread,
            Some("the file's tag cannot be written: an MP4 without a movie"),
            two_ways,
            two_ways,
            Some(
                "the file's tag cannot be written: an ID3v2 tag that may or may not be \
                 unsynchronised"
            ),
        ],
        refused.each_ref().map(Option::as_deref),
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    #[test]
    fn an_mp3_keeps_every_other_frame_and_its_sound(song in id3v2::song()) {
        let written = named(&song.bytes(), "song.mp3")?;
        song.is_kept_in(&written)?;
    }

    #[test]
    fn a_flac_keeps_every_other_block_and_entry_and_its_sound(song in vorbis::song()) {
        let written = named(&song.bytes(), "song.flac")?;
        song.is_kept_in(&written)?;
    }

    #[test]
    fn an_mp4_keeps_every_other_atom_and_its_chunks(song in mp4::song()) {
        let written = named(&song.bytes(), "song.m4a")?;
        song.is_kept_in(&written)?;
    }

    #[test]
    fn a_broken_song_stays_as_it_was_or_takes_the_names_for_good(
        (name, song) in prop_oneof![
            id3v2::song().prop_map(|song| ("song.mp3", song.bytes())),
            vorbis::song().prop_map(|song| ("song.flac", song.bytes())),
            mp4::song().prop_map(|song| ("song.m4a", song.bytes())),
        ],
        breaks in proptest::collection::vec((any::<Index>(), any::<u8>()), 0..4),
        cut in proptest::option::weighted(0.3, any::<Index>()),
    ) {
        let mut broken = song;
        for (at, byte) in &breaks {
            let at = at.index(broken.len());
            broken[at] = *byte;
        }
        if let Some(cut) = cut {
            broken.truncate(cut.index(broken.len()));
        }
        let dir = TempDir::new().expect("tempdir");
        std::fs::write(dir.path().join(name), &broken).expect("the song is written");

        let first = write_blocking(dir.path(), name);

        prop_assert_eq!(1, first.files);
        if first.outcome.is_ok() {
            let second = write_blocking(dir.path(), name);
            prop_assert_eq!((Ok(()), 1), (second.outcome, second.files));
            prop_assert!(first.song == second.song, "a second write changed the song");
        } else {
            prop_assert!(first.song == broken, "a song that is refused changed");
        }
    }
}
