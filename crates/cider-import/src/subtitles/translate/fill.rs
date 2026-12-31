//! A request with one text per key, asked until each is there or given up.

use std::collections::BTreeMap;
use std::fmt::Display;

use cider_models::{AnswerForm, ModelError, Question, Translator};
use serde_json::Error as JsonError;
use tracing::debug;

use super::TranslateError;

// Ten times what a line needs. Only the model's server holds an answer to its length, and a text is divided in a
// time that grows with the square of its words.
const MOST_CHARS: usize = 2_000;

/// How long an answer and each of its texts may get.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub tokens_at_least: u32,
    pub tokens_per_text: u32,
    pub text_chars: Option<u32>,
}

/// Why a question has no usable answer.
#[derive(Debug, thiserror::Error)]
pub enum Unanswered {
    #[error(transparent)]
    Model(ModelError),
    #[error("the model's answer has no end")]
    CutOff,
    #[error("the model's answer has another form: {0}")]
    Form(#[source] OtherForm),
}

/// What of an answer is not in its form. No word of the answer is in it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OtherForm {
    #[error("unexpected JSON at line {line} column {column}")]
    Json { line: usize, column: usize },
    #[error("no text for {0}")]
    NoText(String),
    #[error("a text without end for {0}")]
    TooLong(String),
}

impl From<JsonError> for OtherForm {
    // serde's own message quotes the answer, so only the position is kept.
    fn from(unexpected: JsonError) -> Self {
        Self::Json {
            line: unexpected.line(),
            column: unexpected.column(),
        }
    }
}

/// The answer to `question` as `read` takes it, asked for once more when the
/// first one has no end or another form.
pub async fn answer<T, R>(
    model: &dyn Translator,
    question: &Question,
    read: R,
) -> Result<T, Unanswered>
where
    T: Send,
    R: Fn(&str) -> Result<T, OtherForm> + Sync,
{
    match answer_once(model, question, &read).await {
        Err(error @ (Unanswered::CutOff | Unanswered::Form(_))) => {
            debug!(%error, "a request is asked once more");
            answer_once(model, question, &read).await
        }
        answered => answered,
    }
}

async fn answer_once<T, R>(
    model: &dyn Translator,
    question: &Question,
    read: &R,
) -> Result<T, Unanswered>
where
    T: Send,
    R: Fn(&str) -> Result<T, OtherForm> + Sync,
{
    model
        .answer(question)
        .await
        .map_err(|error| match error {
            ModelError::CutOff => Unanswered::CutOff,
            error => Unanswered::Model(error),
        })
        .and_then(|answer| read(&answer).map_err(Unanswered::Form))
}

/// The texts that came for `keys`, each as `tidy` leaves it and none of them
/// empty then. `prompt` words the request for some of the keys.
pub async fn texts<K, P>(
    model: &dyn Translator,
    keys: &[K],
    limits: Limits,
    tidy: fn(&str) -> String,
    prompt: P,
) -> Result<BTreeMap<K, String>, ModelError>
where
    K: Copy + Ord + Display + Send + Sync,
    P: Fn(&[K]) -> String + Send + Sync,
{
    filled(model, keys, limits, tidy, prompt, |_key| Ok(())).await
}

/// The texts for all of `keys`; the first that has none even alone fails them
/// all.
pub async fn all_texts<K, P>(
    model: &dyn Translator,
    keys: &[K],
    limits: Limits,
    tidy: fn(&str) -> String,
    prompt: P,
) -> Result<BTreeMap<K, String>, TranslateError>
where
    K: Copy + Ord + Display + Send + Sync,
    P: Fn(&[K]) -> String + Send + Sync,
{
    filled(model, keys, limits, tidy, prompt, |key| {
        Err(TranslateError::Form {
            line: key.to_string(),
        })
    })
    .await
}

// `without_a_text` is told of each key that has none even alone; its error ends the asking.
async fn filled<K, P, W, E>(
    model: &dyn Translator,
    keys: &[K],
    limits: Limits,
    tidy: fn(&str) -> String,
    prompt: P,
    without_a_text: W,
) -> Result<BTreeMap<K, String>, E>
where
    K: Copy + Ord + Display + Send + Sync,
    P: Fn(&[K]) -> String + Send + Sync,
    W: Fn(K) -> Result<(), E> + Send + Sync,
    E: From<ModelError> + Send,
{
    let mut texts = BTreeMap::new();
    let mut waiting: Vec<&[K]> = Some(keys)
        .filter(|keys| !keys.is_empty())
        .into_iter()
        .collect();
    while let Some(keys) = waiting.pop() {
        let question = Question {
            prompt: prompt(keys),
            form: form(keys, limits.text_chars),
            answer_tokens: limits
                .tokens_at_least
                .max(keys.iter().map(|_key| limits.tokens_per_text).sum()),
        };
        match answer(model, &question, |answer| read(answer, keys, tidy)).await {
            Ok(came) => texts.extend(came),
            Err(Unanswered::Model(error)) => return Err(error.into()),
            Err(error) => {
                debug!(%error, texts = keys.len(), "a request never had an answer of its form");
                // A model can take a sentence over two lines for one; a request for each keeps them apart.
                if let [key] = keys {
                    without_a_text(*key)?;
                } else {
                    let (first, second) = keys.split_at(keys.len() / 2);
                    waiting.extend([second, first]);
                }
            }
        }
    }
    Ok(texts)
}

fn form<K>(keys: &[K], most_chars: Option<u32>) -> AnswerForm
where
    K: Display,
{
    AnswerForm::Fields(
        keys.iter()
            .map(|key| (key.to_string(), AnswerForm::Text { most_chars }))
            .collect(),
    )
}

fn read<K>(
    answer: &str,
    keys: &[K],
    tidy: fn(&str) -> String,
) -> Result<BTreeMap<K, String>, OtherForm>
where
    K: Copy + Ord + Display,
{
    let answered: BTreeMap<String, String> = serde_json::from_str(answer)?;
    keys.iter()
        .map(|key| {
            answered
                .get(&key.to_string())
                .map(|text| tidy(text))
                .filter(|text| !text.is_empty())
                .ok_or_else(|| OtherForm::NoText(key.to_string()))
                .and_then(|text| {
                    if text.chars().count() <= MOST_CHARS {
                        Ok((*key, text))
                    } else {
                        Err(OtherForm::TooLong(key.to_string()))
                    }
                })
        })
        .collect()
}
