//! `ffprobe` and `ffmpeg`, each asked about one video in a bounded child
//! process.

use std::fs::File;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use tokio::process::Command;

use super::tracks::{SoundTrack, Tracks};
use crate::fs::{self, FileOpError};
use crate::settle::child::{self, Bounds};

const FFPROBE: &str = "ffprobe";
const FFMPEG: &str = "ffmpeg";
const ANYONE_RUNS: u32 = 0o111;

// The video is the child's standard input, opened anew under this name: no
// title ever stands in an argument, and what is opened here can be sought in.
const VIDEO: &str = "/proc/self/fd/0";
// A download can call a playlist a video, and a program that knew the format
// would read what files it names.
const READ: [&str; 4] = [
    "-format_whitelist",
    "matroska,mov,srt,ass,webvtt",
    "-i",
    VIDEO,
];

const MEBIBYTE: u64 = 1 << 20;
// 4K pictures decoded for their captions take about 1 GiB.
const ADDRESS_SPACE: u64 = 2 << 30;
// Each thread of a decoder holds pictures of its own, so its count is what
// bounds the memory.
const DECODER_THREADS: u8 = 4;
const MOST_LISTED: u64 = 4 * MEBIBYTE;
const MOST_TEXT: u64 = 16 * MEBIBYTE;
const MOST_SOUND: u64 = 32 * MEBIBYTE;

// What reads the head of a file, or a file of text, is done at once.
const SHORT: Duration = Duration::from_secs(30);
// What reads a whole video takes the time a slow disk needs for its bytes, and
// decodes its pictures no slower than they play.
const LONG_AT_LEAST: Duration = Duration::from_mins(1);
const SLOW_DISK_BYTES_A_MILLISECOND: u64 = 20_000;

const CAPTIONS: &str = "Closed Captions";
// The first pictures tell whether all have captions.
const FIRST_SECONDS: &str = "%+5";

const QUIETLY: [&str; 3] = ["-nostdin", "-v", "error"];
const FIVE_POINT_ONE: u16 = 6;
const CENTRE_ALONE: [&str; 2] = ["-af", "pan=mono|c0=c2"];
const MIXED_DOWN: [&str; 2] = ["-ac", "1"];
// Hosted services take 25 MB of sound.
const MOST_SENT: u64 = 24_000_000;
// In kbit/s; the first that keeps a video's sound small enough is taken.
const SOUND_RATES: [u16; 5] = [48, 40, 32, 24, 16];
const BYTES_A_KILOBIT: u64 = 125;

/// The two programs that read videos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaTools {
    ffprobe: PathBuf,
    ffmpeg: PathBuf,
}

/// Why a video file gave no answer.
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("the file could not be opened")]
    Open(#[source] FileOpError),
    #[error("the program that reads the file gave no answer")]
    Child(#[source] child::Failure),
    #[error("the answer about the file could not be read")]
    Answer(#[source] serde_json::Error),
}

impl MediaTools {
    /// Both programs, each in the first of `folders` that holds it; [`None`]
    /// when one is missing.
    pub async fn find(folders: &[PathBuf]) -> Option<Self> {
        let folders = folders.to_vec();
        let found: Result<_, FileOpError> = fs::blocking(Path::new(FFMPEG), move || {
            let first = |program| {
                folders
                    .iter()
                    .map(|folder| folder.join(program))
                    .find(|path| is_program_blocking(path))
            };
            Ok(first(FFPROBE).zip(first(FFMPEG)))
        })
        .await;
        found
            .inspect_err(|err| {
                tracing::debug!(error = %err, "the programs that read videos could not be looked for");
            })
            .ok()
            .flatten()
            .map(|(ffprobe, ffmpeg)| Self { ffprobe, ffmpeg })
    }

    pub(super) async fn tracks(&self, video: &Path) -> Result<Tracks, MediaError> {
        const ENTRIES: &str = "format=duration\
            :stream=index,codec_name,codec_type,channels\
            :stream_disposition=forced,hearing_impaired,comment,visual_impaired,attached_pic\
            :stream_tags=language,title";
        let args = ["-v", "error", "-show_entries", ENTRIES, "-of", "json"];
        let args = args.into_iter().chain(READ).collect();
        let video = Opened::open(video).await?;
        let answer = ask(&self.ffprobe, args, video, SHORT, MOST_LISTED).await?;
        Tracks::parse(&answer).map_err(MediaError::Answer)
    }

    // Whether the pictures of `video` carry captions.
    pub(super) async fn holds_captions(&self, video: &Path) -> Result<bool, MediaError> {
        let args = [
            "-v",
            "error",
            "-select_streams",
            "V:0",
            "-read_intervals",
            FIRST_SECONDS,
            "-show_entries",
            "frame_side_data=side_data_type",
            "-of",
            "json",
        ];
        let args = args.into_iter().chain(READ).collect();
        let video = Opened::open(video).await?;
        let answer = ask(&self.ffprobe, args, video, SHORT, MOST_LISTED).await?;
        serde_json::from_slice::<Pictures>(&answer)
            .map(|pictures| pictures.hold_captions())
            .map_err(MediaError::Answer)
    }

    // The text track `index` of `video`, which is `length` long, as SubRip.
    pub(super) async fn text(
        &self,
        video: &Path,
        index: u32,
        length: Duration,
    ) -> Result<String, MediaError> {
        let video = Opened::open(video).await?;
        let limit = video.long(length);
        self.subrip(video, limit, index).await
    }

    // The text file `file`, as SubRip.
    pub(super) async fn text_file(&self, file: &Path) -> Result<String, MediaError> {
        const ITS_ONE_TRACK: u32 = 0;
        self.subrip(Opened::open(file).await?, SHORT, ITS_ONE_TRACK)
            .await
    }

    async fn subrip(
        &self,
        file: Opened,
        limit: Duration,
        index: u32,
    ) -> Result<String, MediaError> {
        let track = format!("0:{index}");
        let input = READ.into_iter().chain(["-map", &track]).collect();
        self.written(file, limit, input).await
    }

    // The captions in the pictures of `video`, which is `length` long, as SubRip.
    pub(super) async fn captions(
        &self,
        video: &Path,
        length: Duration,
    ) -> Result<String, MediaError> {
        let graph = format!("movie=filename={VIDEO}:dec_threads={DECODER_THREADS}[out0+subcc]");
        let video = Opened::open(video).await?;
        let limit = video.long(length);
        let input = vec!["-f", "lavfi", "-i", &graph, "-map", "0:s:0"];
        self.written(video, limit, input).await
    }

    async fn written(
        &self,
        file: Opened,
        limit: Duration,
        input: Vec<&str>,
    ) -> Result<String, MediaError> {
        let output = ["-c:s", "srt", "-f", "srt", "pipe:1"];
        let args = QUIETLY.into_iter().chain(input).chain(output).collect();
        ask(&self.ffmpeg, args, file, limit, MOST_TEXT)
            .await
            .map(|text| String::from_utf8_lossy(&text).into_owned())
    }

    // The speech of `track` of `video`, which is `length` long, as an MP3 of
    // one channel that a model server takes in one piece.
    pub(super) async fn sound(
        &self,
        video: &Path,
        track: SoundTrack,
        length: Duration,
    ) -> Result<Vec<u8>, MediaError> {
        let index = format!("0:{}", track.index);
        let rate = format!("{}k", rate_of(length));
        let video = Opened::open(video).await?;
        let limit = video.long(length);
        // A film's speech is on the centre channel, its noise on all the others.
        let mix = if FIVE_POINT_ONE <= track.channels {
            CENTRE_ALONE
        } else {
            MIXED_DOWN
        };
        let args = QUIETLY
            .into_iter()
            .chain(READ)
            .chain(["-map", &index])
            .chain(mix)
            .chain(["-ar", "16000", "-c:a", "libmp3lame", "-b:a", &rate])
            .chain(["-map_metadata", "-1", "-write_xing", "0"])
            .chain(["-id3v2_version", "0", "-f", "mp3", "pipe:1"])
            .collect();
        ask(&self.ffmpeg, args, video, limit, MOST_SOUND).await
    }
}

struct Opened {
    file: File,
    size: u64,
}

impl Opened {
    async fn open(path: &Path) -> Result<Self, MediaError> {
        let target = path.to_path_buf();
        fs::blocking(path, move || {
            File::open(&target)
                .and_then(|file| {
                    file.metadata().map(|meta| Self {
                        size: meta.len(),
                        file,
                    })
                })
                .map_err(|err| FileOpError::from_io(&target, err))
        })
        .await
        .map_err(MediaError::Open)
    }

    // The time to read all of it in, `length` being what it plays for.
    fn long(&self, length: Duration) -> Duration {
        LONG_AT_LEAST + Duration::from_millis(self.size / SLOW_DISK_BYTES_A_MILLISECOND) + length
    }
}

#[derive(Deserialize)]
struct Pictures {
    #[serde(default)]
    frames: Vec<Picture>,
}

#[derive(Deserialize)]
struct Picture {
    #[serde(default)]
    side_data_list: Vec<SideData>,
}

#[derive(Deserialize)]
struct SideData {
    #[serde(default)]
    side_data_type: String,
}

impl Pictures {
    fn hold_captions(&self) -> bool {
        self.frames
            .iter()
            .flat_map(|picture| &picture.side_data_list)
            .any(|data| data.side_data_type.contains(CAPTIONS))
    }
}

// What `program` writes about `file` within `limit`: at most `most` bytes. Its arguments come in a list, since a
// future that holds a chain of borrowed ones cannot move between threads.
async fn ask(
    program: &Path,
    args: Vec<&str>,
    file: Opened,
    limit: Duration,
    most: u64,
) -> Result<Vec<u8>, MediaError> {
    let mut command = Command::new(program);
    command.env_clear().args(args).stdin(Stdio::from(file.file));
    let bounds = Bounds {
        time: limit,
        answer: most,
        memory: Some(ADDRESS_SPACE),
    };
    child::run(command, bounds).await.map_err(MediaError::Child)
}

fn is_program_blocking(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & ANYONE_RUNS != 0)
}

// The least of them for a video too long for any.
fn rate_of(length: Duration) -> u16 {
    let fits = |rate: &u16| length.as_secs() * u64::from(*rate) * BYTES_A_KILOBIT <= MOST_SENT;
    let [.., least] = SOUND_RATES;
    SOUND_RATES.into_iter().find(fits).unwrap_or(least)
}

#[cfg(test)]
mod test;
