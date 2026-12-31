use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cider_test_support::media_files;
use tempfile::TempDir;

use super::{MediaError, MediaTools};
use crate::settle::child::Failure;
use crate::subtitles::sound::Sound;
use crate::subtitles::tracks::SoundTrack;

const EPISODE: Duration = Duration::from_mins(50);
const SURROUND: SoundTrack = SoundTrack {
    index: 4,
    channels: 6,
};

#[tokio::test]
async fn a_child_past_its_limit_is_killed() {
    let video = Video::named("Harbor Lights.mkv");
    video.write("hangs", "");
    let tools = tools().await;
    tokio::time::pause();
    let hangs = video.beside("hangs");
    // The clock stands still while a blocking task runs.
    let stuck = tokio::task::spawn_blocking(move || {
        until(|| std::fs::read_to_string(&hangs).is_ok_and(|id| id.ends_with('\n')));
        std::fs::read_to_string(hangs).expect("the child's process id")
    });
    let step = async {
        let id = stuck.await.expect("the wait for the child");
        tokio::time::advance(Duration::from_secs(31)).await;
        id
    };

    let (answered, id) = tokio::join!(tools.tracks(&video.path), step);

    assert!(
        matches!(answered, Err(MediaError::Child(Failure::TimedOut(_)))),
        "{answered:?}",
    );
    let process = PathBuf::from(format!("/proc/{}/stat", id.trim()));
    until(|| is_ended(&process));
    assert!(is_ended(&process), "the child given up runs no longer");
}

#[tokio::test]
async fn a_title_never_stands_in_an_argument() {
    let video = Video::named("It's [a] 'film', isn't it? 50%:x.mkv");
    video.write("asked", "");
    video.write("srt.out", "");
    video.write("captions.out", "");
    video.write("mp3.out", "");
    video.write("pauses.out", "");
    video.write(
        "ffprobe.json",
        r#"{"streams":[],"format":{"duration":"60"}}"#,
    );
    video.write("frames.json", "{}");
    let tools = tools().await;

    tools.tracks(&video.path).await.expect("the tracks");
    tools.holds_captions(&video.path).await.expect("the frames");
    tools.text(&video.path, 3, EPISODE).await.expect("the text");
    tools.text_file(&video.path).await.expect("a text file");
    tools
        .captions(&video.path, EPISODE)
        .await
        .expect("captions");
    tools
        .sound(&video.path, SURROUND, EPISODE)
        .await
        .expect("the sound");

    let asked = std::fs::read_to_string(video.beside("asked")).expect("what was asked");
    assert_eq!(
        (7, None),
        (
            asked.matches("/proc/self/fd/0").count(),
            ["film", "x.mkv", "%:", "isn't"]
                .into_iter()
                .find(|part| asked.contains(part)),
        ),
        "every question names the child's own input and none the film: {asked}",
    );
}

#[tokio::test]
async fn a_program_is_found_in_the_first_folder_that_holds_it() {
    let (empty, plain) = (folder(), folder());
    std::fs::write(plain.path().join("ffprobe"), "no program").expect("a plain file");
    std::fs::create_dir(plain.path().join("ffmpeg")).expect("a folder");
    let real = media_files::media_tools();
    let folders = [empty.path(), plain.path(), &real].map(Path::to_path_buf);

    assert_eq!(
        (
            Some(MediaTools {
                ffprobe: real.join("ffprobe"),
                ffmpeg: real.join("ffmpeg"),
            }),
            None,
        ),
        (
            MediaTools::find(&folders).await,
            MediaTools::find(&folders[..2]).await,
        ),
    );
}

#[tokio::test]
async fn a_sound_has_the_middle_of_every_pause_it_is_told_of() {
    let video = Video::named("Harbor Lights.mkv");
    video.write("mp3.out", "the sound");
    let tools = tools().await;
    for (told, middles) in [
        ("", &[][..]),
        (
            "frame:10   pts:15360   pts_time:0.32\n\
             lavfi.silence_start=-0.02\n\
             frame:67   pts:102912  pts_time:2.144\n\
             lavfi.silence_end=2.5\n\
             lavfi.silence_duration=2.52\n",
            &[1_250],
        ),
        (
            "lavfi.silence_start=5.82485\nlavfi.silence_end=10.9304\n\
             lavfi.r128.M=-23.0\nlavfi.silence_start=2990\n",
            &[8_377, 2_995_000],
        ),
    ] {
        video.write("pauses.out", told);

        let sound = tools
            .sound(&video.path, SURROUND, EPISODE)
            .await
            .expect("the sound");

        let middles: Vec<Duration> = middles.iter().copied().map(Duration::from_millis).collect();
        assert_eq!(Sound::new("the sound".into(), &middles), sound, "{told:?}");
    }
}

struct Video {
    path: PathBuf,
    _dir: TempDir,
}

impl Video {
    fn named(name: &str) -> Self {
        let dir = folder();
        let path = dir.path().join(name);
        std::fs::write(&path, b"video").expect("the video");
        Self { path, _dir: dir }
    }

    fn beside(&self, ending: &str) -> PathBuf {
        PathBuf::from(format!("{}.{ending}", self.path.display()))
    }

    fn write(&self, ending: &str, text: &str) {
        std::fs::write(self.beside(ending), text).expect("an answer beside the video");
    }
}

fn folder() -> TempDir {
    TempDir::new().expect("a folder")
}

async fn tools() -> MediaTools {
    MediaTools::find(&[media_files::media_tools()])
        .await
        .expect("the stand-ins")
}

fn until(done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() && started.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(1));
    }
}

// Gone, or killed and not reaped yet.
fn is_ended(process: &Path) -> bool {
    std::fs::read_to_string(process)
        .ok()
        .and_then(|stat| {
            stat.rsplit_once(") ")
                .map(|(_name, rest)| rest.starts_with('Z'))
        })
        .unwrap_or(true)
}
