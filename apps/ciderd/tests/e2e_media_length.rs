#![allow(clippy::expect_used)]

use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

use cider_import::length::{self, Unmeasured};
use cider_import::settle::fingerprint::Program;
use cider_test_support::media_files::{
    FILM_MKV, FILM_MP4, FRAGMENT_PER_KEY_MP4, FRAGMENT_PER_TIME_MP4, SHORT_MKV,
};
use proptest::prelude::{ProptestConfig, any, prop_assert, proptest};

const FILM: Duration = Duration::from_mins(100);
// Each file with where the header that states its length lies: the MKV's leads
// it, the MP4's follows the media data.
const FILES: [(&str, &[u8], Range<usize>); 2] = [
    ("film.mkv", FILM_MKV, 0..1_024),
    ("film.mp4", FILM_MP4, 11_013..11_129),
];

#[tokio::test]
async fn the_child_answers_the_length_of_an_encoders_file() {
    for (name, bytes, expected) in [
        ("film.mkv", FILM_MKV, Some(FILM)),
        ("film.mp4", FILM_MP4, Some(FILM)),
        ("film.m4v", FILM_MP4, Some(FILM)),
        ("short.mkv", SHORT_MKV, Some(Duration::from_mins(6))),
        ("cut.mp4", &FILM_MP4[..128], None),
        ("fragment-per-key.mp4", FRAGMENT_PER_KEY_MP4, None),
        ("fragment-per-time.mp4", FRAGMENT_PER_TIME_MP4, None),
        ("other.avi", b"RIFF\x08\0\0\0AVI LIST".as_slice(), None),
    ] {
        let answered = length_of(name, bytes).await.expect("the child answers");
        assert_eq!(expected, answered, "{name}");
    }
}

#[tokio::test]
async fn a_file_whose_bytes_do_not_read_and_a_missing_binary_are_no_answer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let film = dir.path().join("film.mkv");
    std::fs::write(&film, FILM_MKV).expect("write the film");
    // A folder opens like a file and reads as an I/O error.
    let folder = dir.path().join("folder.mkv");
    std::fs::create_dir(&folder).expect("mkdir");
    for (program, file) in [
        (ciderd(), dir.path().join("gone.mkv")),
        (ciderd(), folder),
        (Program::new(dir.path().join("no-such-ciderd")), film),
    ] {
        let answered = length::of(&program, &file).await;

        assert!(
            matches!(answered, Err(Unmeasured::Child(_))),
            "{}: {answered:?}",
            file.display(),
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn a_mutated_or_cut_file_ends_at_most_the_child(
        file in 0..FILES.len(),
        flips in proptest::collection::vec((any::<usize>(), any::<u8>()), 1..8),
        cut in any::<Option<usize>>(),
    ) {
        let (name, bytes, header) = &FILES[file];
        let mut bytes = bytes.to_vec();
        for (at, value) in flips {
            bytes[header.start + at % header.len()] = value;
        }
        if let Some(cut) = cut {
            bytes.truncate(bytes.len() - cut % (bytes.len() / 2));
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let answered = runtime
            .block_on(length_of(name, &bytes))
            .expect("a file that breaks its reader states no length");
        prop_assert!(
            answered.is_none_or(|length| !length.is_zero()),
            "a mutated file gives no length or a real one: {answered:?}"
        );
    }
}

async fn length_of(name: &str, bytes: &[u8]) -> Result<Option<Duration>, Unmeasured> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).expect("write the video");
    length::of(&ciderd(), &path).await
}

fn ciderd() -> Program {
    Program::new(PathBuf::from(env!("CARGO_BIN_EXE_ciderd")))
}
