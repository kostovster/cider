#![allow(clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use cider_import::settle::fingerprint::{self, Program};
use cider_test_support::media_files;
use proptest::prelude::{ProptestConfig, any, prop_assert, proptest};

const SPAN: Duration = Duration::from_mins(1);
const RATE: u32 = 44_100;
const SEEDS: [&str; 4] = ["seed.wav", "seed.m4a", "seed.mp3", "seed.flac"];
const HEADER_REACH: usize = 1024;

// An MP4 whose sound sample entry reads `lpcm` instead of `mp4a`: four bytes
// that make symphonia 0.6.1 panic while it reads the sample table.
#[tokio::test]
async fn a_file_that_crashes_the_decoder_ends_only_the_child() {
    let dir = tempfile::tempdir().expect("tempdir");
    let crashing = dir.path().join("01 - Swing Convention.m4a");
    std::fs::write(&crashing, lpcm_entry()).expect("write the crashing file");
    let status = child(&crashing)
        .stdout(Stdio::null())
        .status()
        .expect("the child runs");
    assert!(!status.success(), "the child fails on the file: {status:?}");
    assert_eq!(
        None,
        fingerprint::of(&ciderd(), &crashing, SPAN).await,
        "the caller reads the child's crash as no fingerprint"
    );
}

#[tokio::test]
async fn a_file_that_does_not_open_ends_the_child_with_a_failure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gone = dir.path().join("gone.flac");
    let status = child(&gone)
        .stdout(Stdio::null())
        .status()
        .expect("the child runs");
    assert!(
        !status.success(),
        "the child fails on a file that does not open: {status:?}"
    );
    assert_eq!(
        None,
        fingerprint::of(&ciderd(), &gone, SPAN).await,
        "the caller reads the child's failure as no fingerprint"
    );
}

#[tokio::test]
async fn the_child_answers_as_the_decode_in_this_process() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tone = dir.path().join("tone.wav");
    std::fs::write(&tone, tone_wav()).expect("write the tone");
    let output = child(&tone).output().expect("the child runs");
    assert!(
        output.status.success(),
        "the child answers the tone: {output:?}"
    );
    let mut in_process = Vec::new();
    fingerprint::answer(&tone, SPAN, &mut in_process)
        .await
        .expect("the tone answers in this process");
    assert!(!in_process.is_empty(), "the tone has a fingerprint");
    assert_eq!(
        in_process, output.stdout,
        "the child writes the answer this process gives"
    );
    assert!(
        fingerprint::of(&ciderd(), &tone, SPAN).await.is_some(),
        "the caller reads the child's answer as a fingerprint"
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn a_mutated_or_cut_audio_file_gives_a_fingerprint_of_its_span_or_none(
        seed in 0..SEEDS.len(),
        flips in proptest::collection::vec((any::<usize>(), any::<u8>()), 1..8),
        cut in any::<usize>(),
    ) {
        let mut bytes = seed_bytes(seed);
        for (at, value) in flips {
            let index = at % bytes.len().min(HEADER_REACH);
            bytes[index] = value;
        }
        bytes.truncate(bytes.len() - cut % (bytes.len() / 2));
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(SEEDS[seed]);
        std::fs::write(&path, &bytes).expect("write the mutated file");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let printed = runtime.block_on(fingerprint::of(&ciderd(), &path, SPAN));
        prop_assert!(
            printed.as_ref().is_none_or(|print| print.covers() <= SPAN),
            "a mutated file gives no fingerprint or one of at most the span: {printed:?}"
        );
    }
}

fn ciderd() -> Program {
    Program::new(PathBuf::from(env!("CARGO_BIN_EXE_ciderd")))
}

fn child(file: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ciderd"));
    command
        .arg(fingerprint::SUBCOMMAND)
        .arg(format!("--{}", fingerprint::SPAN_FLAG))
        .arg(SPAN.as_millis().to_string())
        .arg("--")
        .arg(file)
        .stderr(Stdio::null());
    command
}

fn seed_bytes(seed: usize) -> Vec<u8> {
    match seed {
        0 => tone_wav(),
        1 => media_files::SILENT_M4A.to_vec(),
        2 => media_files::bare_mp3(),
        _ => media_files::flac(Duration::from_secs(1), 16, RATE).expect("a FLAC header"),
    }
}

fn lpcm_entry() -> Vec<u8> {
    let at = media_files::SILENT_M4A
        .windows(4)
        .position(|window| window == b"mp4a")
        .expect("the fixture's sound sample entry");
    [
        &media_files::SILENT_M4A[..at],
        b"lpcm",
        &media_files::SILENT_M4A[at + 4..],
    ]
    .concat()
}

// Five seconds of a tone stepping up a semitone every quarter second.
fn tone_wav() -> Vec<u8> {
    let samples: Vec<f64> = (0..5 * RATE)
        .map(|at| {
            let step = f64::from(at / (RATE / 4));
            let freq = 220.0 * (step / 12.0).exp2();
            (std::f64::consts::TAU * freq * f64::from(at) / f64::from(RATE)).sin() * 0.5
        })
        .collect();
    media_files::wav(RATE, 1, &samples).expect("a WAV file")
}
