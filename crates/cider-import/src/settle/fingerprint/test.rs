#![allow(
    clippy::expect_used,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use std::ops::ControlFlow;

use cider_core::{MbId, MediaType, ProfileLanguage, QualityProfile, QualityTier};
use cider_test_support::media_files::{self, melody};
use proptest::prelude::{ProptestConfig, any, prop_assert_eq, proptest};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration as Ticks, Timestamp};

use crate::audio_fixtures;
use crate::settle::{Claim, Heard, Judgement, SlotCopy, judge};

use super::{
    AnswerError, Decode, Fingerprint, ITEM, LEAD_STEPS, LONGEST, Listener, Program, SAMPLE_RATE,
    Stated, Unprinted, answer, decoded, of, to_f64,
};

const WARM_AND_EASY: &str = "8df2716b-3c5e-4b6a-9d7f-1e2a3b4c5d6e";
const WARM_AND_EASY_CD: &str = "f1e2d3c4-b5a6-4978-8877-665544332211";
const CD_RATE: u32 = 44_100;
const STUDIO_RATE: u32 = 48_000;
const FLAC_BLOCK: usize = 4096;
const SAME: f64 = 0.12;
const APART: f64 = 0.3;
const SECOND: Duration = Duration::from_secs(1);
const WHOLE: Duration = Duration::from_mins(10);
const STUB: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/fingerprint-child.sh"
);
const ASKED: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/fingerprint-asked.sh"
);

// Sascha Braemer 'Nitro': the held 25 s MP3 is the first 25 s of the 40 s FLAC.
#[tokio::test]
async fn a_prefix_prints_as_the_start_of_the_whole_recording() {
    let dir = tempfile::tempdir().expect("tempdir");
    let whole = stereo(&melody(7, CD_RATE, 40.0));
    let prefix = &whole[..whole.len() * 25 / 40];
    let flac = write(dir.path(), "Nitro.flac", &flac_bytes(CD_RATE, 2, &whole));
    let mp3 = write(dir.path(), "Nitro.wav", &wav(CD_RATE, 2, prefix));
    let full = print(&flac, WHOLE).await;
    let cut = print(&mp3, WHOLE).await;
    assert!(
        near(cut.covers(), 25),
        "the 25 s prefix covers about 25 s: {:?}",
        cut.covers()
    );
    assert!(
        near(full.covers(), 40),
        "the 40 s recording covers about 40 s: {:?}",
        full.covers()
    );
    let rate = full.bit_error_rate_at(&cut, 0).expect("an overlap");
    assert!(
        rate < 0.01,
        "the prefix prints as the recording's start: {rate}"
    );
}

// Netsky 'Moving With You': the held 270 s file is the first 270 s of the
// 314 s copy, cut off as a stopped download leaves it.
#[tokio::test]
async fn a_truncated_download_prints_the_audio_before_its_cut() {
    let dir = tempfile::tempdir().expect("tempdir");
    let whole = flac_bytes(SAMPLE_RATE, 1, &melody(11, SAMPLE_RATE, 314.0));
    let cut_at = whole.len() * 270 / 314;
    let full = write(dir.path(), "Moving With You.flac", &whole);
    let cut = write(dir.path(), "Moving With You (1).flac", &whole[..cut_at]);
    let full = print(&full, WHOLE).await;
    let cut = print(&cut, WHOLE).await;
    assert!(
        near(cut.covers(), 270),
        "the cut copy covers about 270 s: {:?}",
        cut.covers()
    );
    let rate = full.bit_error_rate_at(&cut, 0).expect("an overlap");
    assert!(
        rate < 0.01,
        "the cut copy prints as the recording's start: {rate}"
    );
}

// Scuba 'Personality': the CD-length MP3 lies inside the digital edition's
// FLAC, which runs a 38 s lead-in first.
#[tokio::test]
async fn a_longer_lead_in_puts_the_shorter_copy_at_its_offset() {
    let dir = tempfile::tempdir().expect("tempdir");
    let longer = [melody(3, STUDIO_RATE, 38.0), melody(5, STUDIO_RATE, 90.0)].concat();
    let shorter = stereo(&melody(5, CD_RATE, 90.0));
    let flac = write(
        dir.path(),
        "Personality.flac",
        &flac_bytes(STUDIO_RATE, 1, &longer),
    );
    let mp3 = write(dir.path(), "Personality.wav", &wav(CD_RATE, 2, &shorter));
    let longer = print(&flac, WHOLE).await;
    let shorter = print(&mp3, WHOLE).await;
    let offset = (38.0 / ITEM.as_secs_f64()).round() as usize;
    let at_offset = longer
        .bit_error_rate_at(&shorter, offset)
        .expect("an overlap");
    let at_start = longer.bit_error_rate_at(&shorter, 0).expect("an overlap");
    assert!(
        at_offset < SAME,
        "the shorter copy prints alike at the lead-in's end: {at_offset}"
    );
    assert!(
        APART < at_start,
        "the shorter copy prints apart at the start: {at_start}"
    );
}

// Skeewiff 'Smash & Grab': one recording held at 44.1 kHz stereo and found
// again at 48 kHz mono.
#[tokio::test]
async fn one_recording_at_another_rate_and_channel_count_prints_alike() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cd = stereo(&melody(9, CD_RATE, 30.0));
    let cd = write(dir.path(), "cd.wav", &wav(CD_RATE, 2, &cd));
    let studio = melody(9, STUDIO_RATE, 30.0);
    let studio = write(dir.path(), "studio.wav", &wav(STUDIO_RATE, 1, &studio));
    let cd = print(&cd, WHOLE).await;
    let studio = print(&studio, WHOLE).await;
    let rate = cd.bit_error_rate_at(&studio, 0).expect("an overlap");
    assert!(rate < SAME, "the two copies print alike: {rate}");
}

// Landslide: another take of the track, 21 s longer, is another recording.
#[tokio::test]
async fn another_recording_prints_apart_at_every_shift() {
    let dir = tempfile::tempdir().expect("tempdir");
    let take = write(
        dir.path(),
        "take.wav",
        &wav(CD_RATE, 1, &melody(21, CD_RATE, 60.0)),
    );
    let other = melody(22, CD_RATE, 81.0);
    let other = write(dir.path(), "other.wav", &wav(CD_RATE, 1, &other));
    let take = print(&take, WHOLE).await;
    let other = print(&other, WHOLE).await;
    let longest = (21.0 / ITEM.as_secs_f64()).ceil() as usize;
    let closest = (0..=longest)
        .filter_map(|shift| other.bit_error_rate_at(&take, shift))
        .fold(1.0_f64, f64::min);
    assert!(
        APART < closest,
        "another recording prints apart at every shift: {closest}"
    );
}

// Layo & Bushwacka! 'Night Works': a 70-minute image is printed over the
// span asked for, never further.
#[tokio::test]
async fn the_span_bounds_the_audio_printed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = wav(SAMPLE_RATE, 1, &melody(4, SAMPLE_RATE, 90.0));
    let image = write(dir.path(), "Night Works.wav", &image);
    let first = print(&image, Duration::from_secs(20)).await;
    assert!(
        first.covers() <= Duration::from_secs(20),
        "a 20 s span covers at most 20 s: {:?}",
        first.covers()
    );
    assert!(
        near(first.covers(), 20),
        "a 20 s span covers about 20 s: {:?}",
        first.covers()
    );
}

// Netsky 'Moving With You': the held 270 s file is the first 270 s of the
// 314 s copy, which agrees with its 313 s track, at one tier.
#[tokio::test]
async fn a_whole_copy_at_its_tracks_length_replaces_the_cut_it_holds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let whole = flac_bytes(SAMPLE_RATE, 1, &melody(11, SAMPLE_RATE, 314.0));
    let cut_at = whole.len() * 270 / 314;
    let full = write(dir.path(), "Moving With You.flac", &whole);
    let cut = write(dir.path(), "03 Moving With You.flac", &whole[..cut_at]);
    let heard = heard((&full, 314), (&cut, 270)).await;
    assert_eq!(Some(Heard::Holds), heard, "the copy holds the cut");
    let held = copy(&cut, QualityTier::Flac, 270, Claim::NumberAndTitle);
    let candidate = SlotCopy {
        heard: BTreeMap::from([(cut.clone(), Heard::Holds)]),
        ..copy(&full, QualityTier::Flac, 314, Claim::NumberAndTitle)
    };
    let at_its_length = SlotCopy {
        at_slot_length: true,
        ..candidate.clone()
    };
    assert_eq!(
        (vec![Judgement::Replaces], vec![Judgement::Distinct]),
        (verdicts(&held, at_its_length), verdicts(&held, candidate)),
        "the copy replaces the cut once it agrees with its track's length, else both stay",
    );
}

// Sascha Braemer 'Nitro': the held 25 s MP3 is the first 25 s of the 40 s
// FLAC, which carries the track's recording id; MusicBrainz lists 24 s.
#[tokio::test]
async fn a_better_copy_of_the_tracks_recording_holding_the_held_prefix_replaces_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let whole = stereo(&melody(7, CD_RATE, 40.0));
    let prefix = &whole[..whole.len() * 25 / 40];
    let flac = write(
        dir.path(),
        "14 - Nitro.flac",
        &flac_bytes(CD_RATE, 2, &whole),
    );
    let mp3 = write(dir.path(), "14 - Nitro.wav", &wav(CD_RATE, 2, prefix));
    let heard = heard((&mp3, 25), (&flac, 40)).await;
    assert_eq!(Some(Heard::HeldIn), heard, "the FLAC holds the prefix");
    let held = copy(&mp3, QualityTier::Mp3_320, 25, Claim::RecordingId);
    let candidate = SlotCopy {
        heard: BTreeMap::from([(mp3.clone(), Heard::Holds)]),
        ..copy(&flac, QualityTier::Flac, 40, Claim::RecordingId)
    };
    assert_eq!(
        vec![Judgement::Replaces],
        verdicts(&held, candidate),
        "the better FLAC of the track's recording replaces the prefix it holds"
    );
}

// Scuba 'Personality': the CD-length MP3 lies inside the digital
// edition's FLAC, whose 38 s longer lead-in agrees with the stored track.
#[tokio::test]
async fn a_copy_with_a_longer_lead_in_at_its_tracks_length_replaces_the_shorter_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let longer = [melody(3, STUDIO_RATE, 38.0), melody(5, STUDIO_RATE, 90.0)].concat();
    let shorter = stereo(&melody(5, CD_RATE, 90.0));
    let flac = write(
        dir.path(),
        "Personality.flac",
        &flac_bytes(STUDIO_RATE, 1, &longer),
    );
    let mp3 = write(dir.path(), "Personality.wav", &wav(CD_RATE, 2, &shorter));
    let heard = heard((&flac, 128), (&mp3, 90)).await;
    assert_eq!(Some(Heard::Holds), heard, "the FLAC holds the MP3");
    let held = copy(&mp3, QualityTier::Mp3_320, 90, Claim::NumberAndTitle);
    let candidate = SlotCopy {
        at_slot_length: true,
        heard: BTreeMap::from([(mp3.clone(), Heard::Holds)]),
        ..copy(&flac, QualityTier::Flac, 128, Claim::NumberAndTitle)
    };
    assert_eq!(
        vec![Judgement::Replaces],
        verdicts(&held, candidate),
        "the FLAC at the track's length replaces the MP3 it holds"
    );
}

// The 2 Bears 'Work': the held 263 s file holds the folder's 252 s copy of
// its recording.
#[tokio::test]
async fn a_copy_inside_the_held_file_of_its_recording_is_redundant() {
    let dir = tempfile::tempdir().expect("tempdir");
    let whole = melody(12, SAMPLE_RATE, 263.0);
    let shorter = &whole[..whole.len() * 252 / 263];
    let held_path = write(dir.path(), "04 - Work.wav", &wav(SAMPLE_RATE, 1, &whole));
    let copy_path = write(
        dir.path(),
        "01-04 - Work.wav",
        &wav(SAMPLE_RATE, 1, shorter),
    );
    let heard = heard((&copy_path, 252), (&held_path, 263)).await;
    assert_eq!(Some(Heard::HeldIn), heard, "the held file holds the copy");
    let held = copy(&held_path, QualityTier::Mp3_320, 263, Claim::RecordingId);
    let candidate = SlotCopy {
        heard: BTreeMap::from([(held_path.clone(), Heard::HeldIn)]),
        ..copy(&copy_path, QualityTier::Mp3_320, 252, Claim::RecordingId)
    };
    assert_eq!(
        vec![Judgement::Redundant],
        verdicts(&held, candidate),
        "the copy the held file holds is redundant"
    );
}

// The 2 Bears 'Warm & Easy': one audio under two recording ids.
#[tokio::test]
async fn one_audio_under_two_recording_ids_stays_two_contents() {
    let dir = tempfile::tempdir().expect("tempdir");
    let audio = wav(SAMPLE_RATE, 1, &melody(13, SAMPLE_RATE, 183.0));
    let first = write(dir.path(), "05 - Warm & Easy.wav", &audio);
    let second = write(dir.path(), "01-05 - Warm & Easy.wav", &audio);
    assert_eq!(
        Some(Heard::Alike),
        heard((&second, 183), (&first, 183)).await,
        "the two print alike"
    );
    let held = SlotCopy {
        recording: Some(mbid(WARM_AND_EASY)),
        ..copy(&first, QualityTier::Mp3_320, 183, Claim::RecordingId)
    };
    let candidate = SlotCopy {
        recording: Some(mbid(WARM_AND_EASY_CD)),
        ..copy(&second, QualityTier::Mp3_320, 183, Claim::Loose)
    };
    let heard_alike = SlotCopy {
        heard: BTreeMap::from([(first.clone(), Heard::Alike)]),
        ..candidate.clone()
    };
    assert_eq!(
        (false, vec![Judgement::Distinct]),
        (
            candidate.needs_hearing(&held, &music()),
            verdicts(&held, heard_alike)
        ),
        "unequal recording ids are never heard, and alike prints never join them",
    );
}

// Landslide 'Drum and Bossa': another take, 21 s longer.
#[tokio::test]
async fn another_take_21_s_longer_is_not_heard_inside_the_held_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let take = write(
        dir.path(),
        "take.wav",
        &wav(CD_RATE, 1, &melody(21, CD_RATE, 60.0)),
    );
    let other = write(
        dir.path(),
        "other.wav",
        &wav(CD_RATE, 1, &melody(22, CD_RATE, 81.0)),
    );
    assert_eq!(
        None,
        heard((&other, 81), (&take, 60)).await,
        "another take relates to nothing"
    );
}

// A truncated file whose header still states the whole length, and one
// whose header states more than its audio, print too little to decide.
#[tokio::test]
async fn a_print_shorter_than_its_files_stated_length_relates_to_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let whole = melody(11, SAMPLE_RATE, 314.0);
    let full = write(dir.path(), "full.wav", &wav(SAMPLE_RATE, 1, &whole));
    let cut = &whole[..whole.len() * 270 / 314];
    let cut = write(dir.path(), "cut.wav", &wav(SAMPLE_RATE, 1, cut));
    let prefix = &whole[..whole.len() * 25 / 314];
    let prefix = write(dir.path(), "prefix.wav", &wav(SAMPLE_RATE, 1, prefix));
    let short = &whole[..whole.len() * 5 / 314];
    let short = write(dir.path(), "short.wav", &wav(SAMPLE_RATE, 1, short));
    assert_eq!(
        [Some(Heard::HeldIn), None, None, None, None],
        [
            heard((&cut, 270), (&full, 314)).await,
            heard((&cut, 300), (&full, 314)).await,
            heard((&prefix, 312), (&full, 314)).await,
            heard((&prefix, 300), (&full, 314)).await,
            heard((&short, 25), (&full, 314)).await,
        ],
        "only a print covering its file's stated length within 3 s is heard",
    );
}

// A file shorter than the floor is compared whole, never in part.
#[tokio::test]
async fn a_short_file_is_heard_only_over_its_whole_length() {
    let dir = tempfile::tempdir().expect("tempdir");
    let whole = melody(7, SAMPLE_RATE, 40.0);
    let full = write(dir.path(), "full.wav", &wav(SAMPLE_RATE, 1, &whole));
    let start = whole.len() * 15 / 40;
    let inner = write(
        dir.path(),
        "inner.wav",
        &wav(SAMPLE_RATE, 1, &whole[start..start + whole.len() * 20 / 40]),
    );
    let beyond = write(
        dir.path(),
        "beyond.wav",
        &wav(
            SAMPLE_RATE,
            1,
            &[
                &whole[whole.len() * 30 / 40..],
                &melody(8, SAMPLE_RATE, 10.0)[..],
            ]
            .concat(),
        ),
    );
    assert_eq!(
        [Some(Heard::HeldIn), None],
        [
            heard((&inner, 20), (&full, 40)).await,
            heard((&beyond, 20), (&full, 40)).await,
        ],
        "a 20 s file inside the 40 s one is heard; one half of which runs past it is not",
    );
}

// A FLAC whose frames in the middle are damaged decodes with a gap.
#[tokio::test]
async fn a_file_damaged_in_the_middle_answers_no_fingerprint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut damaged = flac_bytes(SAMPLE_RATE, 1, &melody(14, SAMPLE_RATE, 60.0));
    let middle = damaged.len() / 2;
    for byte in &mut damaged[middle..middle + 20_000] {
        *byte ^= 0x5A;
    }
    let damaged = write(dir.path(), "damaged.flac", &damaged);
    let mut out = Vec::new();
    answer(&damaged, WHOLE, &mut out)
        .await
        .expect("a damaged file still answers");
    assert!(out.is_empty(), "a decode with a gap gives no fingerprint");
}

// Layo & Bushwacka! 'Night Works': an image holding the track's audio
// agrees with no track's length, so it keeps no claim from the track's file.
#[tokio::test]
async fn an_image_holding_the_track_does_not_take_its_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = [
        melody(30, SAMPLE_RATE, 31.0),
        melody(31, SAMPLE_RATE, 20.0),
        melody(32, SAMPLE_RATE, 40.0),
    ]
    .concat();
    let image = write(dir.path(), "Night Works.wav", &wav(SAMPLE_RATE, 1, &image));
    let track = write(
        dir.path(),
        "02 - Ladies and Gentlemen.wav",
        &wav(SAMPLE_RATE, 1, &melody(31, SAMPLE_RATE, 20.0)),
    );
    let heard = heard((&image, 91), (&track, 20)).await;
    assert_eq!(Some(Heard::Holds), heard, "the image holds the track");
    let held = SlotCopy {
        heard: BTreeMap::from([(track.clone(), Heard::Holds)]),
        ..copy(&image, QualityTier::Flac, 91, Claim::NumberAndTitle)
    };
    let candidate = SlotCopy {
        at_slot_length: true,
        ..copy(&track, QualityTier::Mp3_320, 20, Claim::NumberAndTitle)
    };
    assert_eq!(
        vec![Judgement::Distinct],
        verdicts(&held, candidate),
        "the image keeps no claim from the track's file"
    );
}

// A packet an untrusted file states to end past the last timestamp.
#[test]
fn a_packet_ending_past_the_last_timestamp_cuts_the_decode() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tone = write(
        dir.path(),
        "tone.wav",
        &wav(CD_RATE, 1, &melody(6, CD_RATE, 5.0)),
    );
    let stream = MediaSourceStream::new(
        Box::new(std::fs::File::open(&tone).expect("open the tone")),
        MediaSourceStreamOptions::default(),
    );
    let format = symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .expect("the tone probes");
    let track = format
        .default_track(TrackType::Audio)
        .expect("an audio track");
    let params = track
        .codec_params
        .as_ref()
        .and_then(CodecParameters::audio)
        .expect("audio parameters");
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .expect("a decoder");
    let packet = Packet::new(
        track.id,
        Timestamp::new(i64::MAX - 10),
        Ticks::from(100_u64),
        Vec::<u8>::new(),
    );
    let mut decode = Decode::new(track.id, WHOLE);
    assert!(
        matches!(
            decode.take(Ok(Some(packet)), decoder.as_mut()),
            ControlFlow::Break(Err(Unprinted::Cut))
        ),
        "a packet whose end overflows stops the decode as a cut one, with no print"
    );
}

#[tokio::test]
async fn a_file_stated_longer_than_the_longest_compared_is_never_printed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let over = copy(
        &dir.path().join("mix.flac"),
        QualityTier::Flac,
        LONGEST.as_secs() + 1,
        Claim::NumberAndTitle,
    );
    let under = copy(
        &dir.path().join("cut.flac"),
        QualityTier::Flac,
        60,
        Claim::NumberAndTitle,
    );
    let program = Program::new(PathBuf::from(ASKED));
    let heard = Listener::new(&program).hear(&over, &under).await;
    let asked = |copy: &SlotCopy| PathBuf::from(format!("{}.asked", copy.path.display())).exists();
    assert_eq!(
        (None, false, false),
        (heard, asked(&over), asked(&under)),
        "a pair holding a file past 15 minutes is never printed and relates to nothing"
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn the_relation_read_from_the_other_file_is_reversed(
        longer in proptest::collection::vec(any::<u32>(), 300..700),
        start in 0_usize..100,
        short in 250_usize..300,
        flips in proptest::collection::vec((any::<usize>(), 0_u32..32), 0..400),
        jitter in 0_u64..2_000,
    ) {
        let mut shorter: Vec<u32> = longer.iter().skip(start).take(short).copied().collect();
        for (at, bit) in flips {
            let len = shorter.len();
            shorter[at % len] ^= 1 << bit;
        }
        let first = Fingerprint { items: longer };
        let second = Fingerprint { items: shorter };
        let stated = |print: &Fingerprint| {
            ITEM.mul_f64(to_f64(print.items.len() + LEAD_STEPS))
                + Duration::from_millis(jitter)
        };
        let (a, b) = (
            Stated { print: &first, length: stated(&first) },
            Stated { print: &second, length: stated(&second) },
        );
        prop_assert_eq!(
            a.heard_against(b),
            b.heard_against(a).map(Heard::reversed),
            "the relation read from the other file is the reverse"
        );
    }
}

// OXP 'Swing Convention': '.m4a' partials with no moov atom, and other
// files that hold no audio to decode.
#[tokio::test]
async fn a_file_with_no_audio_to_decode_answers_no_fingerprint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let partial = [
        audio_fixtures::atom(b"ftyp", b"M4A \0\0\0\0M4A isom"),
        audio_fixtures::atom(b"mdat", &noise(4096)),
    ]
    .concat();
    let tone = melody(1, CD_RATE, 2.0);
    let cases: [(&str, Vec<u8>); 10] = [
        ("01 - Swing Convention.m4a", partial),
        ("empty.flac", Vec::new()),
        ("noise.mp3", noise(64 * 1024)),
        ("text.m4a", b"not audio at all".to_vec()),
        ("header-only.wav", wav(CD_RATE, 2, &[])[..20].to_vec()),
        ("no-channels.wav", wav(CD_RATE, 0, &[])),
        ("too-slow.wav", wav(4_000, 1, &tone)),
        ("too-fast.wav", wav(384_000, 1, &tone)),
        ("pretend-frames.flac", audio_fixtures::flac_stream()),
        ("three-frames.mp3", media_files::bare_mp3()),
    ];
    for (name, bytes) in cases {
        let path = write(dir.path(), name, &bytes);
        let mut out = Vec::new();
        answer(&path, WHOLE, &mut out)
            .await
            .expect("a file with no audio still answers");
        assert!(out.is_empty(), "{name} answers no fingerprint: {out:?}");
    }
}

#[tokio::test]
async fn a_file_that_does_not_open_or_read_answers_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gone = answer(&dir.path().join("gone.flac"), WHOLE, Vec::new()).await;
    assert!(
        matches!(gone, Err(AnswerError::Open(_))),
        "a missing file does not open: {gone:?}"
    );
    let folder = answer(dir.path(), WHOLE, Vec::new()).await;
    assert!(
        matches!(folder, Err(AnswerError::Read(_))),
        "a folder opens but does not read: {folder:?}"
    );
}

#[tokio::test]
async fn a_childs_answer_reaches_the_caller_as_it_was() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (tone, answered) = tone_and_answer(dir.path()).await;
    let child = child_script(dir.path(), &format!("cat '{}'", answered.display()));
    let crossed = of(&stub(), &child, WHOLE).await;
    assert_eq!(
        Some(print(&tone, WHOLE).await),
        crossed,
        "the child's answer reads as the fingerprint it wrote"
    );
}

#[tokio::test]
async fn a_child_that_fails_or_writes_past_a_fingerprint_gives_none() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_tone, answered) = tone_and_answer(dir.path()).await;
    let cat = format!("cat '{}'", answered.display());
    let cases = [
        (
            "a child that exits with a failure",
            format!("{cat}; exit 3"),
            WHOLE,
        ),
        (
            "a child killed by a signal",
            format!("{cat}; kill -SEGV $$"),
            WHOLE,
        ),
        (
            "a child writing past the span's fingerprint",
            cat.clone(),
            SECOND,
        ),
        (
            "a form cut inside an item",
            r"printf 'CFP1\001\002'".to_owned(),
            WHOLE,
        ),
        (
            "another form",
            r"printf 'XXXX\001\002\003\004'".to_owned(),
            WHOLE,
        ),
        ("a form of no item", "printf CFP1".to_owned(), WHOLE),
        ("a child writing nothing", "exit 0".to_owned(), WHOLE),
    ];
    for (case, script, span) in cases {
        let child = child_script(dir.path(), &script);
        assert_eq!(
            None,
            of(&stub(), &child, span).await,
            "{case} gives no fingerprint"
        );
    }
}

// The paused clock moves to the timeout while the child's output is pending.
#[tokio::test(start_paused = true)]
async fn a_child_still_running_at_its_timeout_gives_no_fingerprint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_tone, answered) = tone_and_answer(dir.path()).await;
    let child = child_script(
        dir.path(),
        &format!("cat '{}'; exec sleep 120", answered.display()),
    );
    assert_eq!(
        None,
        of(&stub(), &child, WHOLE).await,
        "a child that wrote a fingerprint but has not ended gives none"
    );
}

#[tokio::test]
async fn a_program_that_does_not_start_gives_no_fingerprint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tone = write(
        dir.path(),
        "tone.wav",
        &wav(CD_RATE, 1, &melody(6, CD_RATE, 5.0)),
    );
    let missing = Program::new(dir.path().join("no-such-ciderd"));
    assert_eq!(
        None,
        of(&missing, &tone, WHOLE).await,
        "a program that does not start gives no fingerprint"
    );
}

fn stub() -> Program {
    Program::new(PathBuf::from(STUB))
}

fn child_script(dir: &Path, script: &str) -> PathBuf {
    write(dir, "child.sh", script.as_bytes())
}

async fn tone_and_answer(dir: &Path) -> (PathBuf, PathBuf) {
    let tone = write(dir, "tone.wav", &wav(CD_RATE, 1, &melody(6, CD_RATE, 5.0)));
    let answered = dir.join("answer");
    let out = std::fs::File::create(&answered).expect("create the answer file");
    answer(&tone, WHOLE, out).await.expect("the tone answers");
    (tone, answered)
}

// Each file with the length in seconds its tags would state, decoded in
// this process.
async fn heard(first: (&Path, u64), second: (&Path, u64)) -> Option<Heard> {
    let (first_print, second_print) = (print(first.0, WHOLE).await, print(second.0, WHOLE).await);
    Stated {
        print: &first_print,
        length: Duration::from_secs(first.1),
    }
    .heard_against(Stated {
        print: &second_print,
        length: Duration::from_secs(second.1),
    })
}

fn copy(path: &Path, tier: QualityTier, seconds: u64, claim: Claim) -> SlotCopy {
    SlotCopy {
        path: path.to_path_buf(),
        tier,
        length: Some(Duration::from_secs(seconds)),
        audio: None,
        claim,
        recording: None,
        in_title_folder: true,
        size: 1_000,
        at_slot_length: false,
        image_of_slot: false,
        heard: BTreeMap::new(),
    }
}

fn verdicts(held: &SlotCopy, candidate: SlotCopy) -> Vec<Judgement> {
    judge(Some(held), vec![candidate], &music())
        .into_iter()
        .map(|judged| judged.judgement)
        .collect()
}

fn music() -> QualityProfile {
    let preferred_order = vec![QualityTier::Flac, QualityTier::Mp3_320];
    QualityProfile {
        name: "Music".to_owned(),
        media_type: MediaType::Music,
        allowed: preferred_order.iter().copied().collect::<BTreeSet<_>>(),
        cutoff: QualityTier::Flac,
        preferred_order,
        upgrade_allowed: false,
        language: ProfileLanguage::Any,
    }
}

fn mbid(raw: &str) -> MbId {
    MbId::try_from(raw).expect("a valid mbid")
}

fn near(covered: Duration, seconds: u64) -> bool {
    covered.abs_diff(Duration::from_secs(seconds)) < Duration::from_secs(1)
}

// A library file is decoded only in the ciderd child, which this crate
// cannot spawn, so the fingerprints compared here are decoded in process.
async fn print(path: &Path, span: Duration) -> Fingerprint {
    decoded(path, span)
        .await
        .expect("the decode completes")
        .expect("a fingerprint")
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).expect("write the file");
    path
}

fn wav(rate: u32, channels: u16, interleaved: &[f64]) -> Vec<u8> {
    media_files::wav(rate, channels, interleaved).expect("a WAV file")
}

fn stereo(mono: &[f64]) -> Vec<f64> {
    mono.iter()
        .flat_map(|&sample| [sample, sample * 0.8])
        .collect()
}

fn noise(len: usize) -> Vec<u8> {
    (0..len)
        .scan(0x2545_f491_u32, |state, _at| {
            *state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            Some((*state >> 24) as u8)
        })
        .collect()
}

fn pcm(sample: f64) -> i16 {
    (sample * f64::from(i16::MAX)).round() as i16
}

// A 16-bit FLAC stream of verbatim subframes in fixed blocks.
fn flac_bytes(rate: u32, channels: usize, interleaved: &[f64]) -> Vec<u8> {
    let frames = interleaved.len() / channels;
    let info =
        (u64::from(rate) << 44) | (((channels - 1) as u64) << 41) | (15 << 36) | frames as u64;
    let block = (FLAC_BLOCK as u16).to_be_bytes();
    let streaminfo = [
        [0x80, 0, 0, 34].as_slice(),
        &block,
        &block,
        &[0; 6],
        &info.to_be_bytes(),
        &[0; 16],
    ];
    let frames = interleaved
        .chunks(FLAC_BLOCK * channels)
        .enumerate()
        .flat_map(|(number, block)| flac_frame(number, channels, block));
    b"fLaC"
        .iter()
        .copied()
        .chain(streaminfo.concat())
        .chain(frames)
        .collect()
}

fn flac_frame(number: usize, channels: usize, block: &[f64]) -> Vec<u8> {
    let len = block.len() / channels;
    let mut frame = vec![0xFF, 0xF8, 0x70, (((channels - 1) as u8) << 4) | 0x08];
    frame.extend(utf8_number(number as u32));
    frame.extend(((len - 1) as u16).to_be_bytes());
    frame.push(crc8(&frame));
    for channel in 0..channels {
        frame.push(0x02);
        frame.extend(
            block
                .iter()
                .skip(channel)
                .step_by(channels)
                .flat_map(|&sample| pcm(sample).to_be_bytes()),
        );
    }
    let crc = crc16(&frame);
    frame.extend(crc.to_be_bytes());
    frame
}

fn utf8_number(number: u32) -> Vec<u8> {
    let low = |shift: u32| 0x80 | ((number >> shift) & 0x3F) as u8;
    match number {
        0..0x80 => vec![number as u8],
        0x80..0x800 => vec![0xC0 | (number >> 6) as u8, low(0)],
        _ => vec![0xE0 | (number >> 12) as u8, low(6), low(0)],
    }
}

fn crc8(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0_u8, |crc, &byte| {
        (0..8).fold(crc ^ byte, |crc, _bit| {
            if crc & 0x80 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x07
            }
        })
    })
}

fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0_u16, |crc, &byte| {
        (0..8).fold(crc ^ (u16::from(byte) << 8), |crc, _bit| {
            if crc & 0x8000 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x8005
            }
        })
    })
}
