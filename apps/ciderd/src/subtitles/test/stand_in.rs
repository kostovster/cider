use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use cider_api::{EventHub, SubtitlesLive, SubtitlesView};
use cider_common::settings_validation::EgressPolicy;
use cider_core::{MediaType, QualityTier, SubtitleLanguage};
use cider_import::AdoptionLock;
use cider_mediaserver::{LibraryNotifier, RefreshError, RefreshOutcome};
use cider_metadata::tmdb::TmdbProvider;
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{
    NewEpisode, NewMovie, NewSeason, Storage, SubtitleChoices, SubtitleTask, Video, VideoFile,
};
use cider_test_support::media_files;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use crate::model_turn::ModelTurn;
use crate::stopping::StopSignal;
use crate::subtitles::{SubtitleMaker, Work};

pub const TRANSLATING_MODEL: &str = "translator";
pub const LISTENING_MODEL: &str = "listener";
pub const PICTURE: &str = r#"{"index":0,"codec_name":"mpeg4","codec_type":"video"}"#;
pub const ENGLISH_TEXT: &str =
    r#"{"index":1,"codec_name":"subrip","codec_type":"subtitle","tags":{"language":"eng"}}"#;
pub const ENGLISH_SOUND: &str =
    r#"{"index":2,"codec_name":"aac","codec_type":"audio","channels":2,"tags":{"language":"eng"}}"#;
pub const AN_HOUR: Duration = Duration::from_hours(1);

// A library on a real disk, its database, and stand-ins for the models and the media server.
pub struct Library {
    pub storage: Storage,
    movies: Placement,
    shows: Placement,
    pub models: Models,
    pub server: Arc<MediaServer>,
    live: SubtitlesLive,
    tmdb: Option<Arc<TmdbProvider>>,
    next_tmdb_id: AtomicU32,
    pub folder: TempDir,
    _database: TempDir,
}

impl Library {
    pub async fn new() -> Self {
        let TestStorage { storage, dir } = storage().await;
        let folder = TempDir::new().expect("the library's folder");
        let root = |name| {
            let root = folder.path().join(name);
            std::fs::create_dir(&root).expect("a root folder");
            root.to_string_lossy().into_owned()
        };
        let movies =
            Placement::on_seeded_profile(&storage, MediaType::Movies, &root("movies")).await;
        let shows = Placement::on_seeded_profile(&storage, MediaType::Tv, &root("tv")).await;
        Self {
            storage,
            movies,
            shows,
            models: Models::start().await,
            server: Arc::default(),
            live: SubtitlesLive::default(),
            tmdb: None,
            next_tmdb_id: AtomicU32::new(1),
            folder,
            _database: dir,
        }
    }

    pub fn with_tmdb(self, tmdb: Arc<TmdbProvider>) -> Self {
        Self {
            tmdb: Some(tmdb),
            ..self
        }
    }

    pub fn maker(&self) -> SubtitleMaker {
        let server: Arc<dyn LibraryNotifier> = self.server.clone();
        SubtitleMaker {
            storage: self.storage.clone(),
            hub: EventHub::new(),
            live: self.live.clone(),
            turn: ModelTurn::default(),
            egress: EgressPolicy::new(true),
            adoptions: AdoptionLock::default(),
            notifiers: vec![server],
            tmdb: self.tmdb.clone(),
            stop: StopSignal::default(),
            program_folders: vec![media_files::media_tools()],
        }
    }

    // As after a start: nothing is remembered but what is stored.
    pub fn work(&self) -> Work {
        Work::new(self.maker())
    }

    pub async fn view(&self, work: &Work) -> SubtitlesView {
        SubtitlesView::read(&self.storage, &work.maker.live)
            .await
            .expect("the counts read")
    }

    pub fn choices(&self, languages: &[SubtitleLanguage]) -> SubtitleChoices {
        SubtitleChoices {
            make_subtitles: true,
            languages: languages.iter().copied().collect(),
            url: Some(self.models.url()),
            api_key: None,
            translating_model: Some(TRANSLATING_MODEL.to_owned()),
            listening_model: None,
        }
    }

    pub async fn choose(&self, languages: &[SubtitleLanguage]) {
        self.store(self.choices(languages)).await;
    }

    pub async fn store(&self, choices: SubtitleChoices) {
        self.storage
            .subtitle_settings()
            .put(&choices, 1)
            .await
            .expect("the settings are stored");
    }

    // The title to work on now, for every language and with a listening model.
    pub async fn task(&self) -> Option<SubtitleTask> {
        self.task_in(SignedDuration::ZERO).await
    }

    pub async fn task_in(&self, later: SignedDuration) -> Option<SubtitleTask> {
        self.storage
            .subtitle_work()
            .next(
                Timestamp::now() + later,
                &SubtitleLanguage::ALL.into(),
                true,
            )
            .await
            .expect("the next title reads")
    }

    // A film with an English text of two rows.
    pub async fn film(&self, title: &str, added_at: i64) -> Film {
        let film = self.recorded_film(title, added_at).await;
        film.lists(&[PICTURE, ENGLISH_TEXT, ENGLISH_SOUND]);
        film.says(&["Who left the lamp on?", "The keeper did."]);
        film
    }

    // One whose text makes so many pieces.
    pub async fn long_film(&self, title: &str, pieces: usize) -> Film {
        let film = self.film(title, 10).await;
        let rows: Vec<String> = (1..=pieces * 40)
            .map(|row| format!("The lamp of the harbor is lit, row {row}."))
            .collect();
        film.says(&rows.iter().map(String::as_str).collect::<Vec<_>>());
        film
    }

    pub async fn recorded_film(&self, title: &str, added_at: i64) -> Film {
        let path = self.video("movies", title);
        let tmdb = self.next_tmdb_id.fetch_add(1, Ordering::SeqCst);
        let movie = self
            .storage
            .movies()
            .create(&NewMovie {
                year: Some(2020),
                overview: Some("A keeper looks for his brother.".to_owned()),
                ..test_util::new_movie(tmdb, title, self.movies)
            })
            .await
            .expect("the movie is stored");
        let file = self
            .storage
            .movie_files()
            .insert(&test_util::movie_file(
                movie.id,
                path.to_string_lossy().into_owned(),
                1,
                QualityTier::WebDl1080p,
                at(added_at),
            ))
            .await
            .expect("its file is stored");
        Film {
            path,
            file: VideoFile::Movie(file.id),
        }
    }

    pub async fn episode(&self, series: &str, number: u16, added_at: i64) -> Film {
        let path = self.video("tv", &format!("{series} S01E{number:02}"));
        let file = seed_episode(&self.storage, self.shows, series, number, &path, added_at).await;
        let episode = Film { path, file };
        episode.lists(&[PICTURE, ENGLISH_TEXT]);
        episode.says(&["Who left the lamp on?", "The keeper did."]);
        episode
    }

    pub fn video(&self, root: &str, title: &str) -> PathBuf {
        let folder = self.folder.path().join(root).join(title);
        std::fs::create_dir(&folder).expect("the title's folder");
        let video = folder.join(format!("{title}.mkv"));
        std::fs::write(&video, title).expect("the video");
        video
    }
}

pub async fn seed_episode(
    storage: &Storage,
    placement: Placement,
    series: &str,
    number: u16,
    path: &Path,
    added_at: i64,
) -> VideoFile {
    let series_id = storage
        .series()
        .create(&test_util::new_series(7, series, placement))
        .await
        .expect("the series is stored")
        .id;
    let season_id = storage
        .seasons()
        .create(&NewSeason {
            series_id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("the season is stored")
        .id;
    let episode = storage
        .episodes()
        .create(&NewEpisode {
            series_id,
            season_id,
            number,
            absolute_number: None,
            title: None,
            aired_at: None,
            monitored: true,
        })
        .await
        .expect("the episode is stored");
    let file = storage
        .episode_files()
        .create(&test_util::episode_file(
            path.to_string_lossy().into_owned(),
            1,
            None,
            None,
            at(added_at),
        ))
        .await
        .expect("its file is stored");
    storage
        .episode_files()
        .attach(file.id, &[episode.id])
        .await
        .expect("the file backs the episode");
    VideoFile::Episode(file.id)
}

// A video in a folder of its own, and beside it what the stand-in programs answer about it.
pub struct Film {
    pub path: PathBuf,
    pub file: VideoFile,
}

impl Film {
    pub fn video(&self) -> Video {
        Video {
            file: self.file,
            path: self.path.to_string_lossy().into_owned(),
        }
    }

    pub fn lists(&self, tracks: &[&str]) {
        self.answers(
            "ffprobe.json",
            format!(
                r#"{{"streams":[{}],"format":{{"duration":"600.0"}}}}"#,
                tracks.join(",")
            ),
        );
    }

    pub fn says(&self, rows: &[&str]) {
        let mut srt = String::new();
        for (index, row) in rows.iter().enumerate() {
            let start = 4 * index + 1;
            let time = |seconds: usize| {
                format!(
                    "{:02}:{:02}:{:02},000",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                )
            };
            writeln!(
                srt,
                "{}\n{} --> {}\n{row}\n",
                index + 1,
                time(start),
                time(start + 3)
            )
            .expect("a text takes a line");
        }
        self.answers("srt.out", &srt);
    }

    // Its only English is a sound of so many frames, 36 ms each, with a pause of a second around each of `pauses`, in
    // seconds.
    pub fn sounds(&self, frames: usize, pauses: &[f64]) {
        self.lists(&[PICTURE, ENGLISH_SOUND]);
        self.answers("mp3.out", media_files::numbered_sound(frames));
        let pauses: Vec<String> = pauses
            .iter()
            .map(|middle| {
                format!(
                    "lavfi.silence_start={}\nlavfi.silence_end={}\n",
                    middle - 0.5,
                    middle + 0.5,
                )
            })
            .collect();
        self.answers("pauses.out", pauses.concat());
    }

    pub fn answers<A>(&self, question: &str, answer: A)
    where
        A: AsRef<[u8]>,
    {
        std::fs::write(self.answer_file(question), answer).expect("a program's answer");
    }

    pub fn answer_file(&self, question: &str) -> PathBuf {
        PathBuf::from(format!("{}.{question}", self.path.display()))
    }

    // What the names of the subtitles beside it say behind its own.
    pub fn subtitles(&self) -> Vec<String> {
        let stem = self.path.file_stem().expect("a stem").to_string_lossy();
        let mut names: Vec<String> = std::fs::read_dir(self.folder())
            .expect("the folder reads")
            .filter_map(|entry| {
                let name = entry.expect("an entry").file_name();
                let name = name.to_string_lossy();
                name.strip_prefix(&*stem)
                    .and_then(|rest| rest.strip_prefix('.'))
                    .filter(|rest| rest.strip_suffix(".srt").is_some())
                    .map(ToOwned::to_owned)
            })
            .collect();
        names.sort_unstable();
        names
    }

    pub fn puts(&self, name: &str, text: &str) {
        std::fs::write(self.subtitle(name), text).expect("a subtitle beside the video");
    }

    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.subtitle(name)).expect("the subtitle reads")
    }

    pub fn subtitle(&self, name: &str) -> PathBuf {
        self.path.with_extension(name)
    }

    pub fn folder(&self) -> &Path {
        self.path.parent().expect("a folder")
    }
}

#[derive(Default)]
pub struct MediaServer(Mutex<Vec<MediaType>>);

impl MediaServer {
    pub fn refreshes(&self) -> Vec<MediaType> {
        locked(&self.0).clone()
    }
}

#[async_trait]
impl LibraryNotifier for MediaServer {
    fn provider(&self) -> &'static str {
        "Plex"
    }

    async fn refresh(&self, media: MediaType) -> Result<RefreshOutcome, RefreshError> {
        locked(&self.0).push(media);
        Ok(RefreshOutcome::Refreshed)
    }
}

// What a request is for, told by a sentence only its prompt has.
pub const STORY: &str = "in at most five sentences";
pub const SPEAKERS: &str = "who speaks and to whom";
pub const TRANSLATION: &str = "The text is film dialogue.";
pub const SAMPLE: &str = "into each of these languages";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    // From 0.
    pub nth: usize,
    // Empty for a hearing.
    pub prompt: String,
    pub schema: Value,
    pub body: String,
}

impl Asked {
    // The first and the last frame of the sound that was sent.
    pub fn frames(&self) -> Option<(usize, usize)> {
        const DIGITS: usize = 6;
        let mut numbers = self
            .body
            .split('#')
            .skip(1)
            .filter_map(|frame| frame.get(..DIGITS)?.parse().ok());
        let first = numbers.next()?;
        Some((first, numbers.last().unwrap_or(first)))
    }
}

pub type Answers = dyn Fn(&Asked) -> Option<ResponseTemplate> + Send + Sync;

// A made-up model server: it answers every line with itself in capitals, unless a test says otherwise.
pub struct Models {
    pub server: MockServer,
    pub seen: Arc<Seen>,
    pub asks: UnboundedReceiver<()>,
}

pub struct Seen {
    pub asked: Mutex<Vec<Asked>>,
    pub answers: Mutex<Box<Answers>>,
    pub count: AtomicUsize,
    pub came: UnboundedSender<()>,
}

impl Models {
    pub async fn start() -> Self {
        let server = MockServer::start().await;
        let (came, asks) = mpsc::unbounded_channel();
        let seen = Arc::new(Seen {
            asked: Mutex::default(),
            answers: Mutex::new(Box::new(|_asked| None)),
            count: AtomicUsize::default(),
            came,
        });
        Mock::given(any())
            .respond_with(Answering(Arc::clone(&seen)))
            .mount(&server)
            .await;
        Self { server, seen, asks }
    }

    pub fn url(&self) -> String {
        format!("{}/v1", self.server.uri())
    }

    pub fn answers_with<A>(&self, answers: A)
    where
        A: Fn(&Asked) -> Option<ResponseTemplate> + Send + Sync + 'static,
    {
        *locked(&self.seen.answers) = Box::new(answers);
    }

    pub fn asked(&self) -> Vec<Asked> {
        locked(&self.seen.asked).clone()
    }

    pub fn asked_for(&self, sentence: &str) -> Vec<Asked> {
        self.asked()
            .into_iter()
            .filter(|asked| asked.prompt.contains(sentence))
            .collect()
    }

    pub async fn wait_for(&mut self, requests: usize) {
        for _request in 0..requests {
            self.asks.recv().await.expect("the server stands");
        }
    }
}

pub struct Answering(Arc<Seen>);

impl Respond for Answering {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let asked = Asked {
            nth: self.0.count.fetch_add(1, Ordering::SeqCst),
            prompt: body["messages"][0]["content"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            schema: body["response_format"]["json_schema"]["schema"].clone(),
            body: String::from_utf8_lossy(&request.body).into_owned(),
        };
        locked(&self.0.asked).push(asked.clone());
        let answer = (locked(&self.0.answers))(&asked).unwrap_or_else(|| {
            if asked.prompt.is_empty() {
                heard()
            } else {
                completion(&in_capitals(&asked))
            }
        });
        // A test that waits for no request has dropped the other end.
        let _ = self.0.came.send(());
        answer
    }
}

pub fn in_capitals(asked: &Asked) -> Value {
    let keys = asked.schema["properties"]
        .as_object()
        .expect("an answer of named texts");
    if keys.contains_key("story") {
        return json!({"story": "Ada looks for Ben.", "pairs": []});
    }
    let speakers = asked.prompt.contains(SPEAKERS);
    keys.keys()
        .map(|key| {
            let text = if speakers {
                "Ada > Ben".to_owned()
            } else {
                line(&asked.prompt, key).to_uppercase()
            };
            (key.clone(), Value::from(text))
        })
        .collect::<Map<_, _>>()
        .into()
}

pub fn line<'prompt>(prompt: &'prompt str, key: &str) -> &'prompt str {
    prompt
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('|'))
        .map_or("A text", |line| {
            line.rsplit_once("] ").map_or(line, |(_note, text)| text)
        })
}

pub fn completion(answer: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "index": 0,
            "finish_reason": "stop",
            "message": {"role": "assistant", "content": answer.to_string()},
        }],
    }))
}

pub fn heard() -> ResponseTemplate {
    transcript(&[(1.0, 3.0, "Who left the lamp on?")])
}

// Lines with their start and end, in seconds from the start of the sound.
pub fn transcript(lines: &[(f64, f64, &str)]) -> ResponseTemplate {
    let segments: Vec<Value> = lines
        .iter()
        .map(|(start, end, text)| json!({"start": start, "end": end, "text": format!(" {text}")}))
        .collect();
    ResponseTemplate::new(200).set_body_json(json!({ "segments": segments }))
}

pub fn busy() -> ResponseTemplate {
    ResponseTemplate::new(503)
}

pub fn never() -> ResponseTemplate {
    busy().set_delay(AN_HOUR)
}

pub fn locked<T: ?Sized>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}
