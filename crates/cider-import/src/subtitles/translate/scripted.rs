use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use cider_core::{CastMember, Sex, SubtitleLanguage};
use cider_models::{AnswerForm, ModelError, Question, Translator};
use serde_json::{Map, Value, json};

use crate::subtitles::rows::{At, Cue, Origin, Rows};

use super::cast::Cast;
use super::script::{self, About, Script};
use super::{Draft, draft};

const ROW_EVERY: Duration = Duration::from_secs(3);
const ROW_LASTS: Duration = Duration::from_millis(2_500);

type Answers = dyn Fn(&Question, usize) -> Result<String, ModelError> + Send + Sync;

// A model that answers by the question and by how many it was asked before.
pub struct Scripted {
    answers: Box<Answers>,
    asked: Mutex<Vec<Question>>,
}

impl Scripted {
    pub fn new<A>(answers: A) -> Self
    where
        A: Fn(&Question, usize) -> Result<String, ModelError> + Send + Sync + 'static,
    {
        Self {
            answers: Box::new(answers),
            asked: Mutex::new(Vec::new()),
        }
    }

    // One that has a text for each key it is asked for.
    pub fn with_texts<T>(text: T) -> Self
    where
        T: Fn(&str, usize) -> String + Send + Sync + 'static,
    {
        Self::new(move |question, turn| Ok(texts(question, |key| text(key, turn))))
    }

    pub fn asked(&self) -> Vec<Question> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn prompts(&self) -> Vec<String> {
        self.asked()
            .into_iter()
            .map(|question| question.prompt)
            .collect()
    }

    // How many texts each question asked for, in their order.
    pub fn sizes(&self) -> Vec<usize> {
        self.asked()
            .iter()
            .map(|question| keys(question).len())
            .collect()
    }
}

#[async_trait]
impl Translator for Scripted {
    async fn answer(&self, question: &Question) -> Result<String, ModelError> {
        let turn = {
            let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
            asked.push(question.clone());
            asked.len() - 1
        };
        (self.answers)(question, turn)
    }
}

// An answer with a text for each key of `question`.
pub fn texts<T>(question: &Question, text: T) -> String
where
    T: Fn(&str) -> String,
{
    let texts: Map<String, Value> = keys(question)
        .into_iter()
        .map(|key| {
            let text = text(&key);
            (key, text.into())
        })
        .collect();
    Value::from(texts).to_string()
}

pub fn keys(question: &Question) -> Vec<String> {
    match &question.form {
        AnswerForm::Fields(fields) => fields.iter().map(|(name, _form)| name.clone()).collect(),
        other => panic!("every question asks for fields: {other:?}"),
    }
}

pub fn about() -> About {
    About {
        name: "Harbor Lights (2020)".to_owned(),
        overview: Some("A keeper and her brother look after a lighthouse.".to_owned()),
    }
}

// A woman, two men, and one the film database says nothing about.
pub fn cast() -> Cast {
    Cast::new(
        [
            ("Mara", Some(Sex::Woman)),
            ("Tom", Some(Sex::Man)),
            ("Captain Vale", Some(Sex::Man)),
            ("The Voice", None),
        ]
        .map(|(name, sex)| CastMember {
            name: name.to_owned(),
            sex,
        })
        .to_vec(),
    )
}

// One row for each text, its lines parted by `\n`: a row every three seconds, half a second between them.
pub fn rows(texts: &[&str]) -> Rows {
    let cues = (0..)
        .zip(texts)
        .map(|(row, text)| {
            let start = ROW_EVERY * row;
            Cue {
                start: at(start),
                end: at(start + ROW_LASTS),
                lines: text.lines().map(ToOwned::to_owned).collect(),
            }
        })
        .collect();
    Rows::try_new(cues, Origin::Written).expect("something is said")
}

pub fn at(from_start: Duration) -> At {
    At::try_from(from_start).expect("a time within the video")
}

pub fn documentary(texts: &[&str]) -> Script {
    Script::new(rows(texts), Cast::new(Vec::new()))
}

// A script whose people are known: the forms between them, and `speaker > listener` for each row.
pub async fn known(
    texts: &[&str],
    forms: &[(&str, &str, &str)],
    speakers: &'static [&'static str],
) -> Script {
    let story = story("They meet at the pier.", forms);
    let model = Scripted::new(move |question, _turn| {
        Ok(if is_about_the_story(question) {
            story.clone()
        } else {
            self::texts(question, |row| {
                let row: usize = row.parse().expect("a row is named by its number");
                speakers[row - 1].to_owned()
            })
        })
    });
    let mut script = Script::new(rows(texts), cast());
    read_whole(&model, &mut script, 4).await;
    script
}

pub fn story(story: &str, forms: &[(&str, &str, &str)]) -> String {
    let pairs: Vec<Value> = forms
        .iter()
        .map(|(one, to, form)| json!({"one": one, "to": to, "form": form}))
        .collect();
    json!({"story": story, "pairs": pairs}).to_string()
}

pub fn is_about_the_story(question: &Question) -> bool {
    keys(question).iter().any(|name| name == "story")
}

pub async fn read_whole(model: &Scripted, script: &mut Script, at_once: usize) {
    loop {
        let parts = script.unread(at_once);
        if parts.is_empty() {
            break;
        }
        let mut learned = Vec::new();
        for part in &parts {
            learned.push(
                script::read(model, &about(), script, part)
                    .await
                    .expect("the script is read"),
            );
        }
        for learned in learned {
            script.learn(learned);
        }
    }
}

// The whole of `script` in `language`, and what is doubtful in it.
pub async fn translated(
    model: &Scripted,
    script: &Script,
    language: SubtitleLanguage,
) -> (Draft, Vec<String>) {
    let mut translation = Draft::new(language);
    let mut doubts = Vec::new();
    for piece in translation.missing(script) {
        let said = draft::say(model, script, language, &piece)
            .await
            .expect("the piece is translated");
        doubts.extend(
            said.doubts()
                .iter()
                .map(|doubt| format!("{} {:?}", doubt.key, doubt.about)),
        );
        translation.take(said);
    }
    (translation, doubts)
}

// The lines a request lists, without the words above them.
pub fn listed(prompt: &str) -> Vec<&str> {
    prompt
        .rsplit_once("\n\n")
        .expect("the lines stand below the words")
        .1
        .lines()
        .collect()
}
