// What the real `ffprobe` and `ffmpeg` say of small videos made for this. The
// programs come from the folder `CIDER_MEDIA_TOOLS` names, else from the PATH.

#![allow(clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use bytes::Bytes;
use cider_core::{EnglishSource, SubtitleLanguage, SubtitlesInFile};
use cider_import::subtitles::{self, English, Judged, MediaTools, NoEnglish, Sound};
use cider_models::Spoken;
use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use tempfile::TempDir;

use SubtitleLanguage::{Bulgarian, English as InEnglish};

const FOLDER_VARIABLE: &str = "CIDER_MEDIA_TOOLS";
const SOUND_RATE: u32 = 16_000;
const TONE: f32 = 440.0;

// The size of a frame of the sound, what each begins with, and where it says how much of itself lies in those before.
const FRAME_BYTES: usize = 216;
const FRAME_BEGINS: [u8; 2] = [0xFF, 0xF3];
const LIES_BEFORE: usize = 4;

// Every format a video of a library is read from or written to, and every
// filter it goes through, by the names `ffmpeg` gives them.
const FORMATS: [(&str, &[&str]); 5] = [
    (
        "-demuxers",
        &[
            "matroska,webm",
            "mov,mp4,m4a,3gp,3g2,mj2",
            "srt",
            "ass",
            "webvtt",
            "lavfi",
        ],
    ),
    ("-muxers", &["srt", "mp3", "null"]),
    (
        "-decoders",
        &[
            "subrip",
            "ass",
            "ssa",
            "mov_text",
            "webvtt",
            "cc_dec",
            "h264",
            "hevc",
            "eac3",
            "ac3",
            "aac",
            "dca",
            "truehd",
            "mlp",
            "flac",
            "opus",
            "vorbis",
            "mp3",
            "pcm_s16le",
            "pcm_s24le",
            "pcm_s16be",
            "alac",
        ],
    ),
    ("-encoders", &["libmp3lame", "pcm_s16le"]),
    (
        "-filters",
        &["movie", "pan", "aformat", "silencedetect", "ametadata"],
    ),
];

#[tokio::test]
#[ignore = "needs ffmpeg and ffprobe: cargo xtask test:media"]
async fn a_look_tells_languages_and_the_source_of_english() {
    for (name, languages, english) in [
        (
            "text.mkv",
            &[InEnglish, Bulgarian][..],
            Some(EnglishSource::Track),
        ),
        ("sdh.mkv", &[InEnglish], Some(EnglishSource::Track)),
        ("movtext.mp4", &[InEnglish], Some(EnglishSource::Track)),
        ("packed.mkv", &[InEnglish], Some(EnglishSource::Track)),
        ("captions.mkv", &[InEnglish], Some(EnglishSource::Captions)),
        ("surround.mkv", &[], Some(EnglishSource::Sound)),
        ("nothing.mkv", &[], Some(EnglishSource::Sound)),
    ] {
        let looked = subtitles::look_into(&tools().await, &sample(name))
            .await
            .expect("the sample reads");

        assert_eq!(
            SubtitlesInFile::new(languages.iter().copied().collect(), english),
            looked,
            "{name}",
        );
    }
}

#[tokio::test]
#[ignore = "needs ffmpeg and ffprobe: cargo xtask test:media"]
async fn a_plain_track_reads_with_its_times() {
    assert_eq!(
        plain_rows(),
        rows_of(&sample("text.mkv")).await,
        "the track that is not for the deaf, though it stands behind it",
    );
}

#[tokio::test]
#[ignore = "needs ffmpeg and ffprobe: cargo xtask test:media"]
async fn a_track_for_the_deaf_reads_where_it_is_the_only_one() {
    assert_eq!(
        serde_json::json!([
            [
                1_000,
                3_500,
                ["MARA: The ferry leaves at nine."],
                ["The ferry leaves at nine."],
            ],
            [
                5_000,
                8_000,
                ["[a horn blows]", "Then we have an hour."],
                ["Then we have an hour."],
            ],
        ]),
        rows_of(&sample("sdh.mkv")).await,
    );
}

#[tokio::test]
#[ignore = "needs ffmpeg and ffprobe: cargo xtask test:media"]
async fn a_track_of_an_mp4_reads() {
    assert_eq!(plain_rows(), rows_of(&sample("movtext.mp4")).await);
}

#[tokio::test]
#[ignore = "needs ffmpeg and ffprobe: cargo xtask test:media"]
async fn a_packed_track_reads() {
    assert_eq!(plain_rows(), rows_of(&sample("packed.mkv")).await);
}

// The reader keeps a caption until the next one is shown.
#[tokio::test]
#[ignore = "needs ffmpeg and ffprobe: cargo xtask test:media"]
async fn captions_in_the_picture_read_with_their_times() {
    assert_eq!(
        serde_json::json!([
            [
                2_000,
                5_000,
                ["THE FERRY LEAVES AT NINE."],
                ["THE FERRY LEAVES AT NINE."],
            ],
            [
                5_000,
                8_000,
                ["[a horn blows]", "Then we have an hour."],
                ["Then we have an hour."],
            ],
        ]),
        rows_of(&sample("captions.mkv")).await,
    );
}

#[tokio::test]
#[ignore = "needs ffmpeg and ffprobe: cargo xtask test:media"]
async fn a_text_file_beside_reads_in_every_format() {
    for (ending, text) in [
        (
            "en.srt",
            "1\n00:00:01,000 --> 00:00:03,500\nThe ferry leaves at <i>nine</i>.\n\n\
             2\n00:00:05,000 --> 00:00:08,000\nThen we have an hour.\n",
        ),
        (
            "en.vtt",
            "WEBVTT\n\n00:01.000 --> 00:03.500\nThe ferry leaves at <i>nine</i>.\n\n\
             00:05.000 --> 00:08.000\nThen we have an hour.\n",
        ),
        (
            "en.ass",
            "[Script Info]\nScriptType: v4.00+\n\n[Events]\n\
             Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
             Dialogue: 0,0:00:01.00,0:00:03.50,Default,,0,0,0,,The ferry leaves at {\\i1}nine{\\i0}.\n\
             Dialogue: 0,0:00:05.00,0:00:08.00,Default,,0,0,0,,Then we have an hour.\n",
        ),
    ] {
        let folder = TempDir::new().expect("a folder");
        let video = folder.path().join("Harbor Lights.mkv");
        std::fs::copy(sample("nothing.mkv"), &video).expect("the video");
        std::fs::write(video.with_extension(ending), text).expect("the text beside it");

        assert_eq!(plain_rows(), rows_of(&video).await, "{ending}");
    }
}

#[tokio::test]
#[ignore = "needs ffmpeg and ffprobe: cargo xtask test:media"]
async fn the_centre_alone_is_heard() {
    let samples = sound_of(&sample("surround.mkv")).await;

    assert!(
        (0.9..=1.0).contains(&share_of_the_tone(&samples)),
        "the centre's tone is nearly all there is, the noise of the others is not: {}",
        share_of_the_tone(&samples),
    );
    assert_length(Duration::from_secs(4), &samples);
}

#[tokio::test]
#[ignore = "needs ffmpeg and ffprobe: cargo xtask test:media"]
async fn a_sound_without_a_language_is_heard_whole() {
    let samples = sound_of(&sample("nothing.mkv")).await;

    assert!(
        0.9 < share_of_the_tone(&samples),
        "its one channel is the tone: {}",
        share_of_the_tone(&samples),
    );
    assert_length(Duration::from_secs(10), &samples);
}

#[tokio::test]
#[ignore = "needs ffmpeg and ffprobe: cargo xtask test:media"]
async fn a_sound_can_be_cut_in_its_pause_and_each_part_is_heard_by_itself() {
    let sound = to_hear(&sample("paused.mkv")).await;
    let pieces = sound.pieces();
    let [whole] = &*pieces else {
        panic!("twenty seconds are one piece: {}", pieces.len());
    };
    assert!(
        whole.mp3().chunks(FRAME_BYTES).all(|frame| {
            frame.len() == FRAME_BYTES
                && frame.starts_with(&FRAME_BEGINS)
                && frame[LIES_BEFORE] == 0
        }),
        "all frames have one size and none needs the one before it",
    );

    let stuck = Spoken {
        from: Duration::ZERO,
        until: Duration::from_secs(1),
        text: "The ferry leaves.".to_owned(),
    };
    let Judged::Stuck(halves) = Judged::of(whole, vec![stuck; 4]) else {
        panic!("a model that repeats itself is to hear twenty seconds in two");
    };

    // The pause lies between the twelfth second and the thirteenth, the middle at ten.
    for (half, millis) in halves.iter().zip([12_500, 7_500]) {
        let samples = decoded(half.mp3());

        assert_length(Duration::from_millis(millis), &samples);
        assert!(
            0.9 < share_of_the_tone(&samples),
            "the part holds the tone: {}",
            share_of_the_tone(&samples),
        );
    }
}

#[tokio::test]
#[ignore = "needs ffmpeg and ffprobe: cargo xtask test:media"]
async fn a_file_that_is_no_video_is_an_error() {
    let folder = TempDir::new().expect("a folder");
    let video = folder.path().join("Harbor Lights.mkv");
    let playlist = format!(
        "ffconcat version 1.0\nfile {}\n",
        sample("text.mkv").display(),
    );
    for content in ["no video at all", &playlist] {
        std::fs::write(&video, content).expect("the file");

        let looked = subtitles::look_into(&tools().await, &video).await;

        assert!(looked.is_err(), "{content:?}: {looked:?}");
    }
}

#[test]
#[ignore = "needs ffmpeg and ffprobe: cargo xtask test:media"]
fn every_format_the_image_promises_opens() {
    let ffmpeg = folders()
        .into_iter()
        .map(|folder| folder.join("ffmpeg"))
        .find(|program| program.is_file())
        .expect("ffmpeg");
    for (question, promised) in FORMATS {
        let answer = Command::new(&ffmpeg)
            .args(["-hide_banner", question])
            .output()
            .expect("ffmpeg answers");
        let known = String::from_utf8(answer.stdout).expect("a list of names");
        // A line is a flag or two, the name and what it is.
        let known: BTreeSet<&str> = known
            .lines()
            .flat_map(|line| line.split_whitespace().take(3))
            .collect();
        let missing: Vec<&&str> = promised
            .iter()
            .filter(|name| !known.contains(**name))
            .collect();

        assert_eq!(Vec::<&&str>::new(), missing, "{question}");
    }
}

fn folders() -> Vec<PathBuf> {
    std::env::var_os(FOLDER_VARIABLE).map_or_else(
        || {
            let path = std::env::var_os("PATH").expect("a PATH");
            std::env::split_paths(&path).collect()
        },
        |folder| vec![PathBuf::from(folder)],
    )
}

async fn tools() -> MediaTools {
    MediaTools::find(&folders())
        .await
        .expect("ffprobe and ffmpeg")
}

fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cider-test-support/fixtures/subtitles")
        .join(name)
}

fn plain_rows() -> serde_json::Value {
    serde_json::json!([
        [
            1_000,
            3_500,
            ["The ferry leaves at nine."],
            ["The ferry leaves at nine."],
        ],
        [
            5_000,
            8_000,
            ["Then we have an hour."],
            ["Then we have an hour."],
        ],
    ])
}

async fn rows_of(video: &Path) -> serde_json::Value {
    match subtitles::english(&tools().await, video, false).await {
        Ok(English::Text { rows, .. }) => serde_json::to_value(rows).expect("rows write"),
        other => panic!("expected the rows of {}: {other:?}", video.display()),
    }
}

// The samples of the MP3 a listening model gets, checked to be one channel.
async fn sound_of(video: &Path) -> Vec<f32> {
    let sound = to_hear(video).await;
    let pieces = sound.pieces();
    decoded(pieces.first().expect("the sound is not empty").mp3())
}

async fn to_hear(video: &Path) -> Sound {
    let tools = tools().await;
    let unheard = subtitles::english(&tools, video, false).await;
    assert!(
        matches!(unheard, Err(NoEnglish::None)),
        "without a listening model there is no English: {unheard:?}",
    );
    match subtitles::english(&tools, video, true).await {
        Ok(English::Sound(sound)) => sound,
        other => panic!("expected the sound of {}: {other:?}", video.display()),
    }
}

fn decoded(mp3: Bytes) -> Vec<f32> {
    let stream = MediaSourceStream::new(
        Box::new(Cursor::new(mp3)),
        MediaSourceStreamOptions::default(),
    );
    let mut format = symphonia::default::get_probe()
        .probe(
            Hint::new().with_extension("mp3"),
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .expect("an MP3");
    let parameters = format
        .default_track(TrackType::Audio)
        .and_then(|track| track.codec_params.as_ref())
        .and_then(CodecParameters::audio)
        .expect("a track of sound")
        .clone();
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&parameters, &AudioDecoderOptions::default())
        .expect("a decoder of MP3");
    let mut samples = Vec::new();
    while let Some(packet) = format.next_packet().expect("the next packet") {
        let sound = decoder.decode(&packet).expect("a packet of sound");
        assert_eq!(
            (1, SOUND_RATE),
            (sound.spec().channels().count(), sound.spec().rate()),
        );
        let mut packet: Vec<f32> = Vec::new();
        sound.copy_to_vec_interleaved(&mut packet);
        samples.extend(packet);
    }
    samples
}

// How much of the sound's power lies within 10 Hz of the tone.
fn share_of_the_tone(samples: &[f32]) -> f32 {
    const WINDOW: u16 = 16_000;
    let start = samples.len() / 4;
    let mut spectrum: Vec<Complex<f32>> = samples[start..]
        .iter()
        .take(usize::from(WINDOW))
        .map(|sample| Complex::new(*sample, 0.0))
        .collect();
    assert_eq!(usize::from(WINDOW), spectrum.len(), "a second of sound");
    FftPlanner::new()
        .plan_fft_forward(spectrum.len())
        .process(&mut spectrum);
    // Over one second each place is one hertz.
    let power = |near_the_tone: bool| {
        (0..WINDOW / 2)
            .zip(&spectrum)
            .filter(|(hertz, _part)| !near_the_tone || (f32::from(*hertz) - TONE).abs() <= 10.0)
            .map(|(_hertz, part)| part.norm_sqr())
            .sum::<f32>()
    };
    power(true) / power(false)
}

fn assert_length(expected: Duration, samples: &[f32]) {
    let millis = u64::try_from(samples.len()).expect("a count") * 1_000 / u64::from(SOUND_RATE);
    let off = Duration::from_millis(millis).abs_diff(expected);
    assert!(
        off < Duration::from_millis(500),
        "{millis} ms of sound for {expected:?}",
    );
}
