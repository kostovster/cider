use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use cider_models::Spoken;
use cider_test_support::media_files;
use tempfile::TempDir;

use super::{English, NoEnglish, TextSource, english, heard};
use crate::subtitles::media::MediaTools;
use crate::subtitles::rows::{NoRows, Row};
use crate::subtitles::sound::Sound;

const PICTURE: &str = r#"{"index":0,"codec_name":"h264","codec_type":"video"}"#;
const DEAF: &str = r#"{"index":2,"codec_name":"subrip","codec_type":"subtitle","tags":{"language":"eng","title":"SDH"}}"#;
const PLAIN: &str =
    r#"{"index":3,"codec_name":"subrip","codec_type":"subtitle","tags":{"language":"eng"}}"#;
const SOUND: &str =
    r#"{"index":1,"codec_name":"aac","codec_type":"audio","channels":2,"tags":{"language":"eng"}}"#;
const CAPTIONED: &str =
    r#"{"frames":[{"side_data_list":[{"side_data_type":"ATSC A53 Part 4 Closed Captions"}]}]}"#;
const SILENT: &str = "1\n00:00:01,000 --> 00:00:02,000\n[a horn blows]\n";

#[tokio::test]
async fn plain_text_goes_before_text_for_the_deaf() {
    let film = Film::with(&[PICTURE, DEAF, PLAIN, SOUND]);
    film.answer("srt.out", &says("The boat leaves at nine."));
    film.answer("asked", "");

    let found = film.english(true).await.expect("the film's text");

    assert_eq!(
        (TextSource::Track, "The boat leaves at nine.".to_owned()),
        first_line(found)
    );
    let asked = film.read("asked");
    assert_eq!(
        (true, false),
        (asked.contains("\n0:3\n"), asked.contains("\n0:2\n")),
        "the plain track alone is read: {asked}",
    );
}

#[tokio::test]
async fn a_silent_source_gives_way_to_the_next() {
    let film = Film::with(&[PICTURE, PLAIN, SOUND]);
    let beside = film.put("Harbor Lights.en.srt");
    film.answer("srt.out", SILENT);
    std::fs::write(
        format!("{}.srt.out", beside.display()),
        says("From beside."),
    )
    .expect("the text beside");
    film.answer("frames.json", CAPTIONED);
    film.answer("captions.out", &says("From the picture."));
    film.answer("mp3.out", "sound");
    film.answer(
        "pauses.out",
        "lavfi.silence_start=4.5\nlavfi.silence_end=5.5\n",
    );

    let found = film.english(true).await.expect("the text beside");
    assert_eq!(
        (TextSource::File, "From beside.".to_owned()),
        first_line(found)
    );

    std::fs::remove_file(beside).expect("the text beside goes");
    let found = film.english(true).await.expect("the captions");
    assert_eq!(
        (TextSource::Captions, "From the picture.".to_owned()),
        first_line(found)
    );

    film.answer("captions.out", SILENT);
    let found = film.english(true).await.expect("the sound");
    let sound = Sound::new("sound".into(), &[Duration::from_secs(5)]);
    assert_eq!(English::Sound(sound), found);
}

#[tokio::test]
async fn more_rows_than_a_subtitle_has_give_way_to_the_next_source() {
    let film = Film::with(&[PICTURE, PLAIN]);
    let beside = film.put("Harbor Lights.en.srt");
    std::fs::write(
        format!("{}.srt.out", beside.display()),
        says("From beside."),
    )
    .expect("the text beside");
    film.answer("frames.json", "{}");
    film.answer("srt.out", &says_so_often(20_000));

    let found = film.english(true).await.expect("the text of the film");
    assert_eq!((TextSource::Track, "Yes.".to_owned()), first_line(found));

    film.answer("srt.out", &says_so_often(20_001));
    let found = film.english(true).await.expect("the text beside");
    assert_eq!(
        (TextSource::File, "From beside.".to_owned()),
        first_line(found)
    );

    std::fs::remove_file(beside).expect("the text beside goes");
    let none = film.english(true).await.expect_err("no source is left");
    assert_eq!(
        "the English of the video has more than 20000 rows, so it is no subtitle",
        none.to_string(),
    );
}

#[tokio::test]
async fn what_was_wrong_with_the_last_source_is_told() {
    let film = Film::with(&[PICTURE, PLAIN, SOUND]);
    film.answer("srt.out", SILENT);
    film.answer("frames.json", "{}");

    let silent = film.english(false).await;
    assert!(
        matches!(silent, Err(NoEnglish::Rows(NoRows::Silent))),
        "a picture without captions is no source: {silent:?}",
    );
    let unread = film.english(true).await;
    assert!(
        matches!(unread, Err(NoEnglish::Unread(_))),
        "the sound does not come out: {unread:?}",
    );

    let bare = Film::with(&[SOUND]);
    let none = bare.english(false).await;
    assert!(
        matches!(none, Err(NoEnglish::None)),
        "nobody is to listen: {none:?}",
    );
}

#[tokio::test]
async fn cider_s_own_english_is_no_source() {
    let film = Film::with(&[PICTURE]);
    let own = film.put("Harbor Lights.cider.en.srt");
    std::fs::write(
        format!("{}.srt.out", own.display()),
        says("Made of itself."),
    )
    .expect("the text of cider's file");
    film.answer("frames.json", "{}");

    let none = film.english(true).await;

    assert!(matches!(none, Err(NoEnglish::None)), "{none:?}");
}

#[test]
fn what_was_heard_becomes_rows_by_its_ends() {
    let spoken = |from, until, text: &str| Spoken {
        from: Duration::from_secs(from),
        until: Duration::from_secs(until),
        text: text.to_owned(),
    };
    let rows = heard(vec![
        spoken(1, 30, " The boat leaves."),
        spoken(5_000_000, 5_000_001, "Past every time."),
    ])
    .expect("something is said");

    assert_eq!(
        serde_json::json!([[28_370, 30_000, ["The boat leaves."], ["The boat leaves."]]]),
        serde_json::to_value(rows).expect("rows write"),
        "a row starts only as long before its end as its text needs",
    );
    assert_eq!(
        Err(NoRows::Silent),
        heard(vec![spoken(1, 2, "[a horn blows]")]),
    );
    assert_eq!(
        Err(NoRows::TooMany),
        heard(vec![spoken(1, 2, "Yes."); 20_001]),
    );
}

struct Film {
    video: PathBuf,
    _dir: TempDir,
}

impl Film {
    fn with(streams: &[&str]) -> Self {
        let dir = TempDir::new().expect("a folder");
        let film = Self {
            video: dir.path().join("Harbor Lights.mkv"),
            _dir: dir,
        };
        film.put("Harbor Lights.mkv");
        let streams = streams.join(",");
        film.answer(
            "ffprobe.json",
            &format!(r#"{{"streams":[{streams}],"format":{{"duration":"60"}}}}"#),
        );
        film
    }

    fn put(&self, name: &str) -> PathBuf {
        let path = self.video.with_file_name(name);
        std::fs::write(&path, b"").expect("a file in the film's folder");
        path
    }

    fn answer(&self, ending: &str, text: &str) {
        std::fs::write(format!("{}.{ending}", self.video.display()), text)
            .expect("an answer beside the film");
    }

    fn read(&self, ending: &str) -> String {
        std::fs::read_to_string(format!("{}.{ending}", self.video.display()))
            .expect("what lies beside the film")
    }

    async fn english(&self, listening: bool) -> Result<English, NoEnglish> {
        let tools = MediaTools::find(&[media_files::media_tools()])
            .await
            .expect("the stand-ins");
        english(&tools, &self.video, listening).await
    }
}

fn says(text: &str) -> String {
    format!("1\n00:00:01,000 --> 00:00:03,000\n{text}\n")
}

fn says_so_often(rows: usize) -> String {
    let mut srt = String::new();
    for row in 0..rows {
        let time = |second| {
            format!(
                "{:02}:{:02}:{:02},000",
                second / 3600,
                second / 60 % 60,
                second % 60
            )
        };
        writeln!(
            srt,
            "{}\n{} --> {}\nYes.\n",
            row + 1,
            time(row),
            time(row + 1)
        )
        .expect("a text takes a line");
    }
    srt
}

fn first_line(found: English) -> (TextSource, String) {
    match found {
        English::Text { rows, source } => (
            source,
            rows.all()
                .first()
                .map(Row::written)
                .expect("rows hold one at least"),
        ),
        English::Sound(_) => panic!("expected a text, got sound"),
    }
}
