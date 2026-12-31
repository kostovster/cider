//! One step of the work on one title: its English, who speaks to whom, a few
//! pieces in another language, or a finished subtitle beside its video.

use std::error::Error;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use cider_api::{SubtitleStageView, SubtitlesNow};
use cider_core::{CastMember, SubtitleLanguage, SubtitlesBeside};
use cider_import::subtitles::translate::{
    self, About, Cast, Doubt, DoubtAbout, Draft, Script, TranslateError,
};
use cider_import::subtitles::{self, English, Judged, MediaTools, NoEnglish, Rows, Sound};
use cider_import::{FileOpError, write_own_subtitle};
use cider_metadata::MetadataError;
use cider_models::{ModelError, ModelsClient, Question, Spoken, Translator};
use cider_storage::{StorageError, StoredDraft, SubtitleTask, SubtitleTitle, WorkOrder};
use futures_util::future;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::model_turn::ModelTurn;
use crate::{adapters, again_in, credential_probe};

use super::address::Unanswered;
use super::looking::LookBefore;
use super::{Begun, SubtitleMaker, Work, excerpt};

// A server with four places gives three times the tokens a second for four requests as for one; one with a single
// place answers them one after the other, within the limit of each.
const AT_ONCE: usize = 4;
// The language of the short question that tells a silent server from a title it cannot take. English asks nothing.
const SAMPLE: SubtitleLanguage = SubtitleLanguage::Spanish;
const SECONDS_A_MINUTE: u64 = 60;
const SECONDS_AN_HOUR: u64 = 60 * SECONDS_A_MINUTE;
// The one source of English that is no text.
const SOUND: &str = "sound";

// Why a step was not done, by who has to wait.
enum Failure {
    Models(ModelError),
    Tmdb(MetadataError),
    Title(Box<dyn Error + Send + Sync>),
    Storage(StorageError),
}

impl Failure {
    fn of_the_title<E>(error: E) -> Self
    where
        E: Error + Send + Sync + 'static,
    {
        Self::Title(Box::new(error))
    }
}

impl From<StorageError> for Failure {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

impl From<ModelError> for Failure {
    fn from(error: ModelError) -> Self {
        if error.is_of_the_address() {
            Self::Models(error)
        } else {
            Self::of_the_title(error)
        }
    }
}

impl From<TranslateError> for Failure {
    fn from(error: TranslateError) -> Self {
        match error {
            TranslateError::Model(error) => error.into(),
            TranslateError::Form { .. } | TranslateError::Story(_) => Self::of_the_title(error),
        }
    }
}

// The script as it is stored, with where its English came from, for the log alone.
#[derive(Serialize, Deserialize)]
struct Kept {
    source: String,
    script: Script,
}

#[derive(Debug, thiserror::Error)]
#[error("the library names no title for the file")]
struct NoTitle;

// What a step works with.
struct Job<'round> {
    order: &'round WorkOrder,
    tools: &'round MediaTools,
    task: &'round SubtitleTask,
    title: &'round SubtitleTitle,
    // As the page and the log show it.
    name: &'round str,
}

impl Job<'_> {
    fn video(&self) -> &Path {
        Path::new(&self.task.video.path)
    }

    // The chosen languages the video has not, the one begun first.
    fn lacking(&self) -> Vec<SubtitleLanguage> {
        let begun = self.task.draft.as_ref().map(|draft| draft.language);
        let mut lacking: Vec<_> = self
            .order
            .languages
            .difference(&self.task.held)
            .copied()
            .collect();
        lacking.sort_by_key(|language| Some(*language) != begun);
        lacking
    }
}

enum Placed {
    Written,
    // Somebody else's came meanwhile.
    HadIt,
    // The video was deleted or renamed meanwhile, which drops the work or starts the next round with the new name.
    Elsewhere,
    // The file is not the one the subtitle was made of.
    Replaced,
}

impl Work {
    // One step of the title. What it cannot do is noted with who has to wait for it.
    pub async fn go_on_with(
        &mut self,
        order: &WorkOrder,
        tools: &MediaTools,
        task: &SubtitleTask,
    ) -> Result<(), StorageError> {
        let work = self.maker.storage.subtitle_work();
        let Some(title) = work.title(task.video.file).await? else {
            return self.charge(task, &task.video.path, excerpt(&NoTitle)).await;
        };
        if self.begun.as_ref().is_none_or(|begun| begun.id != task.id) {
            self.begin(task.id);
        }
        let name = shown(&title);
        let job = Job {
            order,
            tools,
            task,
            title: &title,
            name: &name,
        };
        match self.do_next(&job).await {
            Ok(()) => Ok(()),
            Err(Failure::Storage(err)) => Err(err),
            Err(Failure::Models(err)) => self.models_failed(&job, err).await,
            Err(Failure::Tmdb(err)) => {
                if self.addresses.tmdb_failed(Instant::now()) {
                    tracing::warn!(error = %excerpt(&err), "TMDB does not answer; the subtitles wait for the characters of the next title");
                }
                Ok(())
            }
            Err(Failure::Title(err)) => self.charge(task, &name, excerpt(err.as_ref())).await,
        }
    }

    fn begin(&mut self, id: i64) {
        self.begun = Some(Begun {
            id,
            at: Instant::now(),
        });
    }

    async fn do_next(&mut self, job: &Job<'_>) -> Result<(), Failure> {
        let Some(language) = job.lacking().first().copied() else {
            return Ok(());
        };
        let Some(script) = &job.task.script else {
            return self.read_english(job).await;
        };
        let Ok(kept) = serde_json::from_str::<Kept>(script) else {
            return self.start_over(job).await;
        };
        if matches!(language, SubtitleLanguage::English) {
            let text = kept.script.english();
            return self.finish(job, &kept, language, text).await;
        }
        let unread = kept.script.unread(AT_ONCE);
        if !unread.is_empty() {
            return self.read_people(job, kept, &unread).await;
        }
        let stored = job.task.draft.as_ref();
        let draft = stored
            .filter(|draft| draft.language == language)
            .map_or_else(
                || Ok(Draft::new(language)),
                |draft| serde_json::from_str(&draft.text),
            );
        let Ok(draft) = draft else {
            return self.start_over(job).await;
        };
        match draft.subtitle(&kept.script) {
            Some(text) => self.finish(job, &kept, language, text).await,
            None => self.translate(job, &kept.script, language, draft).await,
        }
    }

    // An older cider may have stored it by other rules.
    async fn start_over(&self, job: &Job<'_>) -> Result<(), Failure> {
        tracing::info!(
            title = job.name,
            "the saved work on a title does not read any more, so it starts over"
        );
        self.maker
            .storage
            .subtitle_work()
            .start_over(job.task.id)
            .await?;
        Ok(())
    }

    // The characters come first: a film takes long to read, and without an answer about them it is not opened.
    // English needs none, but another language can be chosen until it is made.
    async fn read_english(&mut self, job: &Job<'_>) -> Result<(), Failure> {
        self.maker.show(job, SubtitleStageView::Reading).await;
        let cast = self.cast(job.title).await?;
        let listening_model = job.order.listening_model.as_deref();
        let english = subtitles::english(job.tools, job.video(), listening_model.is_some())
            .await
            .map_err(Failure::of_the_title)?;
        let (rows, source) = match (english, listening_model) {
            (English::Text { rows, source }, _) => (rows, source.as_str()),
            (English::Sound(sound), Some(model)) => (self.hear(job, model, &sound).await?, SOUND),
            (English::Sound(_), None) => return Err(Failure::of_the_title(NoEnglish::None)),
        };
        let kept = Kept {
            source: source.to_owned(),
            script: Script::new(rows, Cast::new(cast)),
        };
        tracing::info!(
            title = job.name,
            source,
            rows = kept.script.lines(),
            "the English of a video is read"
        );
        self.save_script(job, &kept).await
    }

    async fn cast(&mut self, title: &SubtitleTitle) -> Result<Vec<CastMember>, Failure> {
        let Some(tmdb) = &self.maker.tmdb else {
            return Ok(Vec::new());
        };
        let cast = match title {
            SubtitleTitle::Movie { tmdb_id, .. } => tmdb.movie_cast(*tmdb_id).await,
            SubtitleTitle::Episode { tvdb_id, .. } => tmdb.series_cast(*tvdb_id).await,
        };
        match cast {
            Ok(cast) => {
                self.said_that_tmdb_refuses = false;
                if self.addresses.tmdb_answered() {
                    tracing::info!("TMDB answers again, so the subtitles go on");
                }
                Ok(cast)
            }
            // Left out now, the characters would be missing for good.
            Err(err) if err.is_retryable() => Err(Failure::Tmdb(err)),
            Err(err) => {
                if !std::mem::replace(&mut self.said_that_tmdb_refuses, true) {
                    tracing::warn!(error = %excerpt(&err), "TMDB does not give the characters of a title; subtitles are made without them");
                }
                Ok(Vec::new())
            }
        }
    }

    async fn hear(&mut self, job: &Job<'_>, model: &str, sound: &Sound) -> Result<Rows, Failure> {
        self.maker.show(job, SubtitleStageView::Listening).await;
        let client = self.client(job.order)?;
        let heard = Turned::new(&client, &self.maker.turn)
            .hear_out(model, sound)
            .await
            .map_err(Failure::from);
        // Not noted after each piece: a title that fails at a later one every time would never be found out.
        if !matches!(heard, Err(Failure::Models(_))) {
            self.models_answered();
        }
        let HeardOut { lines, left_out } = heard?;
        log_left_out(job.name, &left_out);
        subtitles::heard(lines).map_err(Failure::of_the_title)
    }

    async fn read_people(
        &mut self,
        job: &Job<'_>,
        mut kept: Kept,
        unread: &[translate::Part],
    ) -> Result<(), Failure> {
        self.maker.show(job, SubtitleStageView::Reading).await;
        let client = self.client(job.order)?;
        let model = Turned::new(&client, &self.maker.turn);
        let about = about(job.title);
        let answers = future::join_all(
            unread
                .iter()
                .map(|part| translate::read(&model, &about, &kept.script, part)),
        )
        .await;
        let (learned, failure) = sorted(answers);
        self.note_answers(&learned, failure.as_ref());
        if !learned.is_empty() {
            for learned in learned {
                kept.script.learn(learned);
            }
            self.save_script(job, &kept).await?;
        }
        failure.map_or(Ok(()), Err)
    }

    async fn translate(
        &mut self,
        job: &Job<'_>,
        script: &Script,
        language: SubtitleLanguage,
        mut draft: Draft,
    ) -> Result<(), Failure> {
        let stage = |draft: &Draft| SubtitleStageView::Translating {
            language: language.into(),
            done: draft.done(script),
            total: script.lines(),
        };
        self.maker.show(job, stage(&draft)).await;
        let client = self.client(job.order)?;
        let model = Turned::new(&client, &self.maker.turn);
        let missing = draft.missing(script);
        let answers = future::join_all(
            missing
                .iter()
                .take(AT_ONCE)
                .map(|piece| translate::say(&model, script, language, piece)),
        )
        .await;
        let (said, failure) = sorted(answers);
        self.note_answers(&said, failure.as_ref());
        if !said.is_empty() {
            for said in said {
                log_doubts(job.name, language, said.doubts());
                draft.take(said);
            }
            let draft_text = serde_json::to_string(&draft).map_err(StorageError::from)?;
            self.maker
                .storage
                .subtitle_work()
                .save_draft(
                    job.task.id,
                    &StoredDraft {
                        language,
                        text: draft_text,
                    },
                )
                .await?;
            self.maker.show(job, stage(&draft)).await;
        }
        failure.map_or(Ok(()), Err)
    }

    async fn save_script(&self, job: &Job<'_>, kept: &Kept) -> Result<(), Failure> {
        let script = serde_json::to_string(kept).map_err(StorageError::from)?;
        self.maker
            .storage
            .subtitle_work()
            .save_script(job.task.id, &script)
            .await?;
        Ok(())
    }

    async fn finish(
        &mut self,
        job: &Job<'_>,
        kept: &Kept,
        language: SubtitleLanguage,
        text: String,
    ) -> Result<(), Failure> {
        match self.place(job, language, text).await? {
            Placed::Written => {
                let minutes = self
                    .begun
                    .as_ref()
                    .map(|begun| begun.at.elapsed().as_secs() / SECONDS_A_MINUTE);
                tracing::info!(
                    title = job.name,
                    language = language.name(),
                    source = kept.source,
                    rows = kept.script.lines(),
                    minutes,
                    "a subtitle is made"
                );
                self.begin(job.task.id);
            }
            Placed::HadIt => {
                tracing::info!(
                    title = job.name,
                    language = language.name(),
                    "a subtitle came meanwhile, so cider writes none"
                );
            }
            Placed::Elsewhere => {}
            Placed::Replaced => {
                let before = LookBefore::Saw(job.task.seen);
                self.maker
                    .look_at(job.tools, &job.task.video, before)
                    .await?;
            }
        }
        Ok(())
    }

    // On one turn, so no import and no settle moves the video between the last look at it and the record.
    async fn place(
        &self,
        job: &Job<'_>,
        language: SubtitleLanguage,
        text: String,
    ) -> Result<Placed, Failure> {
        let work = self.maker.storage.subtitle_work();
        let _turn = self.maker.adoptions.turn().await;
        let _placing = self.placing.lock().await;
        if !work.is_at(job.task.id, &job.task.video.path).await? {
            return Ok(Placed::Elsewhere);
        }
        // A file that cannot be asked is looked at as well, which records why.
        if !matches!(subtitles::stamp(job.video()).await, Ok(Some(present)) if present == job.task.seen)
        {
            return Ok(Placed::Replaced);
        }
        let had_it = has(&beside(job.video()).await?, language);
        if !had_it {
            let roots = self
                .maker
                .storage
                .root_folders()
                .paths_for(job.task.video.file.media_type())
                .await?;
            write_own_subtitle(roots, PathBuf::from(&job.task.video.path), language, text)
                .await
                .map_err(Failure::of_the_title)?;
        }
        let now = beside(job.video()).await?;
        let lacks_another = job
            .lacking()
            .into_iter()
            .any(|other| other != language && !has(&now, other));
        work.finish_language(job.task.id, &now, lacks_another)
            .await?;
        Ok(if had_it {
            Placed::HadIt
        } else {
            Placed::Written
        })
    }

    fn client(&self, order: &WorkOrder) -> Result<ModelsClient, ModelError> {
        adapters::build_models(order, self.maker.egress.clone())
    }

    // An answer that costs its title is one as well.
    fn note_answers<T>(&mut self, came: &[T], failure: Option<&Failure>) {
        if !came.is_empty() || matches!(failure, Some(Failure::Title(_))) {
            self.models_answered();
        }
    }

    fn models_answered(&mut self) {
        self.maker.live.note_models(Ok(()), Timestamp::now());
        if self.addresses.models_answered() {
            tracing::info!("the subtitle models answer again");
        }
    }

    async fn models_failed(&mut self, job: &Job<'_>, err: ModelError) -> Result<(), StorageError> {
        let unanswered = self.addresses.models_failed(job.task.id, Instant::now());
        if matches!(unanswered, Unanswered::ByOneTitle)
            && self.a_sample_is_answered(job.order).await
        {
            self.models_answered();
            return self.charge(job.task, job.name, excerpt(&err)).await;
        }
        // Before there is a script nothing but a hearing asks a model.
        let asked = match job.task.script {
            None => job.order.listening_model.as_deref(),
            Some(_) => Some(job.order.translating_model.as_str()),
        };
        let failure = credential_probe::models_failure(&err.into(), job.order, asked);
        let reason = failure.message();
        if matches!(unanswered, Unanswered::First) {
            tracing::warn!(
                reason,
                "the subtitle models do not answer; everything waits"
            );
        }
        self.maker
            .live
            .note_models(Err(reason.to_owned()), Timestamp::now());
        Ok(())
    }

    // Whatever it answers, it is there for every other title.
    async fn a_sample_is_answered(&self, order: &WorkOrder) -> bool {
        let Ok(client) = self.client(order) else {
            return false;
        };
        let model = Turned::new(&client, &self.maker.turn);
        match translate::sample(&model, &[SAMPLE].into()).await {
            Err(TranslateError::Model(err)) => !err.is_of_the_address(),
            Ok(_) | Err(TranslateError::Form { .. } | TranslateError::Story(_)) => true,
        }
    }

    async fn charge(
        &self,
        task: &SubtitleTask,
        name: &str,
        reason: String,
    ) -> Result<(), StorageError> {
        let next_at = Timestamp::now() + again_in::again_in(task.failures);
        self.maker
            .storage
            .subtitle_work()
            .wait(task.id, next_at)
            .await?;
        tracing::warn!(
            title = name,
            path = task.video.path,
            reason,
            %next_at,
            "the subtitles of a title could not be made; it is tried again later",
        );
        Ok(())
    }
}

impl SubtitleMaker {
    async fn show(&self, job: &Job<'_>, stage: SubtitleStageView) {
        self.live.set_now(Some(SubtitlesNow {
            media_type: job.task.video.file.media_type().into(),
            title: job.name.to_owned(),
            stage,
        }));
        self.publish().await;
    }
}

// The models as this work asks them: a Test goes first, and what it cut is asked again.
struct Turned<'round> {
    client: &'round ModelsClient,
    turn: &'round ModelTurn,
}

impl<'round> Turned<'round> {
    const fn new(client: &'round ModelsClient, turn: &'round ModelTurn) -> Self {
        Self { client, turn }
    }

    // One piece after the other: on a server with one place each of several would wait for all of them within its limit.
    async fn hear_out(&self, model: &str, sound: &Sound) -> Result<HeardOut, ModelError> {
        let mut heard = HeardOut::default();
        let mut unheard = sound.pieces();
        unheard.reverse();
        while let Some(piece) = unheard.pop() {
            let answer = self.hear(model, &piece.mp3()).await?;
            match Judged::of(&piece, answer) {
                Judged::Stuck([first, second]) => unheard.extend([second, first]),
                Judged::Heard { lines, left_out } => {
                    heard.lines.extend(lines);
                    heard.left_out.extend(left_out);
                }
            }
        }
        Ok(heard)
    }

    async fn hear(&self, model: &str, mp3: &Bytes) -> Result<Vec<Spoken>, ModelError> {
        loop {
            let hearing = self.client.hear(model, mp3.clone());
            if let Some(spoken) = self.turn.for_a_piece(hearing).await {
                return spoken;
            }
        }
    }
}

// All that is said in a film, and from when to when the model only repeated itself.
#[derive(Default)]
struct HeardOut {
    lines: Vec<Spoken>,
    left_out: Vec<Range<Duration>>,
}

#[async_trait]
impl Translator for Turned<'_> {
    async fn answer(&self, question: &Question) -> Result<String, ModelError> {
        loop {
            let answering = self.client.answer(question);
            if let Some(answer) = self.turn.for_a_piece(answering).await {
                return answer;
            }
        }
    }
}

// What came, and of the failures the one to act on: the address's before a title's.
fn sorted<T>(answers: Vec<Result<T, TranslateError>>) -> (Vec<T>, Option<Failure>) {
    let mut came = Vec::new();
    let mut failures = Vec::new();
    for answer in answers {
        match answer {
            Ok(answer) => came.push(answer),
            Err(err) => failures.push(Failure::from(err)),
        }
    }
    let first = failures
        .into_iter()
        .min_by_key(|failure| !matches!(failure, Failure::Models(_)));
    (came, first)
}

async fn beside(video: &Path) -> Result<SubtitlesBeside, Failure> {
    subtitles::beside(video)
        .await
        .map_err(|err: FileOpError| Failure::of_the_title(err))
}

fn has(beside: &SubtitlesBeside, language: SubtitleLanguage) -> bool {
    beside.others().contains(&language) || beside.own().contains(&language)
}

fn shown(title: &SubtitleTitle) -> String {
    match title {
        SubtitleTitle::Movie { title, .. } => title.clone(),
        SubtitleTitle::Episode {
            series,
            season,
            episodes,
            ..
        } => {
            let episodes: Vec<String> = episodes
                .iter()
                .map(|episode| format!("E{episode:02}"))
                .collect();
            format!("{series} S{season:02}{}", episodes.concat())
        }
    }
}

fn about(title: &SubtitleTitle) -> About {
    let (SubtitleTitle::Movie {
        title: name,
        year,
        overview,
        ..
    }
    | SubtitleTitle::Episode {
        series: name,
        year,
        overview,
        ..
    }) = title;
    About {
        name: year.map_or_else(|| name.clone(), |year| format!("{name} ({year})")),
        overview: overview.clone(),
    }
}

fn log_doubts(title: &str, language: SubtitleLanguage, doubts: &[Doubt]) {
    if doubts.is_empty() {
        return;
    }
    let rows: Vec<String> = doubts
        .iter()
        .map(|doubt| format!("{} {}", doubt.key, wrong(doubt.about)))
        .collect();
    tracing::info!(
        title,
        language = language.name(),
        rows = rows.join(", "),
        "some lines of a translation look wrong and stay as they are"
    );
}

fn log_left_out(title: &str, stretches: &[Range<Duration>]) {
    if stretches.is_empty() {
        return;
    }
    let stretches: Vec<String> = stretches
        .iter()
        .map(|stretch| format!("{} to {}", clock(stretch.start), clock(stretch.end)))
        .collect();
    tracing::info!(
        title,
        stretches = stretches.join(", "),
        "the listening model only repeated itself in some stretches of a title, so they get no text"
    );
}

fn clock(time: Duration) -> String {
    let seconds = time.as_secs();
    format!(
        "{}:{:02}:{:02}",
        seconds / SECONDS_AN_HOUR,
        seconds % SECONDS_AN_HOUR / SECONDS_A_MINUTE,
        seconds % SECONDS_A_MINUTE,
    )
}

const fn wrong(about: DoubtAbout) -> &'static str {
    match about {
        DoubtAbout::Slipped => "fits a line beside it better",
        DoubtAbout::Number => "lost its number",
        DoubtAbout::TooShort => "far too short",
        DoubtAbout::Foreign => "words of another language",
        DoubtAbout::Address => "wrong form of address",
        DoubtAbout::TooLong => "too long for its time",
    }
}
