use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use cider_core::{EnglishSource, Stamp, SubtitleLanguage, SubtitlesBeside, SubtitlesInFile};
use cider_test_support::media_files;
use tempfile::TempDir;

use super::{beside, look_into, stamp};
use crate::fs::FileOpError;
use crate::subtitles::media::{MediaError, MediaTools};

use SubtitleLanguage::{Bulgarian, English, German, Spanish};

const PICTURE: &str = r#"{"index":0,"codec_name":"h264","codec_type":"video"}"#;
const ENGLISH_TEXT: &str =
    r#"{"index":1,"codec_name":"subrip","codec_type":"subtitle","tags":{"language":"eng"}}"#;
const BULGARIAN_TEXT: &str =
    r#"{"index":2,"codec_name":"subrip","codec_type":"subtitle","tags":{"language":"bul"}}"#;
const SOUND: &str =
    r#"{"index":3,"codec_name":"aac","codec_type":"audio","channels":2,"tags":{"language":"eng"}}"#;
const CAPTIONED: &str = r#"{"frames":[{},{"side_data_list":[{"side_data_type":"H.26[45] User Data Unregistered SEI message"},{"side_data_type":"ATSC A53 Part 4 Closed Captions"}]}]}"#;
const UNCAPTIONED: &str = r#"{"frames":[{"side_data_list":[{"side_data_type":"H.26[45] User Data Unregistered SEI message"}]},{}]}"#;

#[tokio::test]
async fn captions_are_sought_only_where_no_english_text_is() {
    let film = Film::new();
    film.list(&[PICTURE, ENGLISH_TEXT, SOUND]);
    // A question about the pictures would fail here.
    assert_eq!(
        SubtitlesInFile::new(BTreeSet::from([English]), Some(EnglishSource::Track)),
        film.look().await.expect("a look at a film with a text"),
    );

    film.list(&[PICTURE, BULGARIAN_TEXT, SOUND]);
    film.answer("frames.json", CAPTIONED);
    assert_eq!(
        SubtitlesInFile::new(BTreeSet::from([Bulgarian]), Some(EnglishSource::Captions)),
        film.look().await.expect("a look at a captioned film"),
    );

    film.answer("frames.json", UNCAPTIONED);
    assert_eq!(
        SubtitlesInFile::new(BTreeSet::from([Bulgarian]), Some(EnglishSource::Sound)),
        film.look()
            .await
            .expect("a look at a film without captions"),
    );

    film.list(&[BULGARIAN_TEXT]);
    assert_eq!(
        SubtitlesInFile::new(BTreeSet::from([Bulgarian]), None),
        film.look().await.expect("a look at a film without English"),
    );
}

#[tokio::test]
async fn a_failed_program_is_an_error_not_an_empty_look() {
    let film = Film::new();

    let failed = film.look().await;
    assert!(matches!(failed, Err(MediaError::Child(_))), "{failed:?}");

    film.answer("ffprobe.json", "{\"streams\":");
    let garbled = film.look().await;
    assert!(matches!(garbled, Err(MediaError::Answer(_))), "{garbled:?}");

    film.list(&[PICTURE, SOUND]);
    let unseen = film.look().await;
    assert!(
        matches!(unseen, Err(MediaError::Child(_))),
        "whether there are captions is not known: {unseen:?}",
    );

    std::fs::remove_file(&film.video).expect("the film goes");
    let gone = film.look().await;
    assert!(matches!(gone, Err(MediaError::Open(_))), "{gone:?}");
}

#[tokio::test]
async fn a_name_belongs_to_the_longest_stem() {
    let film = Film::new();
    film.put("Harbor Lights.en.srt");
    film.put("Harbor Lights.Extended.de.srt");
    film.put("Harbor Lights.Extended.cider.bg.srt");
    film.put("Harbor Lights 2.es.srt");
    film.put("Harbor Lights.Extended.MKV");

    assert_eq!(
        (
            of(&[English], true, &[]),
            of(&[German], false, &[Bulgarian]),
        ),
        (
            beside(&film.video).await.expect("the short name"),
            beside(&film.folder().join("Harbor Lights.Extended.MKV"))
                .await
                .expect("the long name"),
        ),
    );
}

#[tokio::test]
async fn an_own_name_of_a_longer_stem_counts_for_nothing_without_its_film_too() {
    let film = Film::new();
    film.put("Harbor Lights.Extended.cider.en.srt");
    film.put("Harbor Lights.cider.bg.srt");
    film.put("Harbor Lights.cider.es.srt");

    assert_eq!(
        of(&[], false, &[Bulgarian, Spanish]),
        beside(&film.video).await.expect("the folder reads"),
    );
}

#[tokio::test]
async fn someone_s_forced_file_counts_for_nothing() {
    let film = Film::new();
    film.put("Harbor Lights.en.forced.srt");
    film.put("Harbor Lights.Forced.de.srt");
    film.put("Harbor Lights.srt");
    film.put("Harbor Lights.en.txt");
    std::fs::create_dir(film.folder().join("Harbor Lights.es.srt")).expect("a folder");

    assert_eq!(
        of(&[], false, &[]),
        beside(&film.video).await.expect("the folder reads"),
    );
}

#[tokio::test]
async fn every_spelling_of_a_language_reads() {
    for (name, expected) in [
        ("Harbor Lights.en.srt", of(&[English], true, &[])),
        ("Harbor Lights.eng.sdh.ASS", of(&[English], true, &[])),
        ("Harbor Lights.English.vtt", of(&[English], true, &[])),
        ("Harbor Lights.en-US.ssa", of(&[English], true, &[])),
        ("Harbor Lights.en.idx", of(&[English], false, &[])),
        ("Harbor Lights.es-419.srt", of(&[Spanish], false, &[])),
        ("Harbor Lights.SDH.ger.srt", of(&[German], false, &[])),
        ("Harbor Lights.bul.sup", of(&[Bulgarian], false, &[])),
        ("Harbor Lights.tr.srt", of(&[], false, &[])),
    ] {
        let film = Film::new();
        film.put(name);

        assert_eq!(
            expected,
            beside(&film.video).await.expect("the folder reads"),
            "{name}",
        );
    }
}

#[tokio::test]
async fn a_folder_that_does_not_read_is_an_error() {
    let unread = beside(Path::new("/no/such/folder/Harbor Lights.mkv")).await;

    assert!(
        matches!(unread, Err(FileOpError::Io { .. })),
        "nobody knows what lies there: {unread:?}",
    );
}

#[tokio::test]
async fn a_stamp_is_the_size_and_the_last_change() {
    let film = Film::new();
    std::fs::File::options()
        .write(true)
        .open(&film.video)
        .expect("the film opens")
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .expect("its time is set");

    assert_eq!(
        Some(Stamp::new(5, 1_700_000_000)),
        stamp(&film.video).await.expect("the film is there"),
    );
    assert_eq!(
        None,
        stamp(&film.folder().join("gone.mkv"))
            .await
            .expect("a film that is gone is no failure"),
    );
}

// A video whose tracks a test writes beside it.
struct Film {
    video: PathBuf,
    _dir: TempDir,
}

impl Film {
    fn new() -> Self {
        let dir = TempDir::new().expect("a folder");
        let video = dir.path().join("Harbor Lights.mkv");
        std::fs::write(&video, b"video").expect("the film");
        Self { video, _dir: dir }
    }

    fn folder(&self) -> &Path {
        self.video.parent().expect("the film's folder")
    }

    fn put(&self, name: &str) {
        std::fs::write(self.folder().join(name), b"").expect("a file beside the film");
    }

    fn list(&self, streams: &[&str]) {
        let streams = streams.join(",");
        self.answer(
            "ffprobe.json",
            &format!(r#"{{"streams":[{streams}],"format":{{"duration":"60"}}}}"#),
        );
    }

    fn answer(&self, ending: &str, text: &str) {
        let path = format!("{}.{ending}", self.video.display());
        std::fs::write(path, text).expect("an answer beside the film");
    }

    async fn look(&self) -> Result<SubtitlesInFile, MediaError> {
        let tools = MediaTools::find(&[media_files::media_tools()])
            .await
            .expect("the stand-ins");
        look_into(&tools, &self.video).await
    }
}

fn of(
    others: &[SubtitleLanguage],
    others_english_text: bool,
    own: &[SubtitleLanguage],
) -> SubtitlesBeside {
    SubtitlesBeside::new(
        others.iter().copied().collect(),
        others_english_text,
        own.iter().copied().collect(),
    )
}
