//! A request with one text per key, asked until each is there or given up.

use std::collections::BTreeMap;
use std::fmt::Display;

use cider_models::{ModelError, Question, Translator};
use serde::de::Error as _;
use serde_json::{Error as JsonError, Map, Value, json};
use tracing::debug;

use crate::subtitles::rows;

use super::TranslateError;

// Fewer texts than this are not asked for in halves any more.
const FEWEST_TO_HALVE: usize = 8;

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
    Form(#[source] JsonError),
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
    R: Fn(&str) -> Result<T, JsonError> + Sync,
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
    R: Fn(&str) -> Result<T, JsonError> + Sync,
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

/// The texts that came for `keys`, none of them empty. `prompt` words the
/// request for some of the keys.
pub async fn texts<K, P>(
    model: &dyn Translator,
    keys: &[K],
    limits: Limits,
    prompt: P,
) -> Result<BTreeMap<K, String>, ModelError>
where
    K: Copy + Ord + Display + Send + Sync,
    P: Fn(&[K]) -> String + Send + Sync,
{
    let mut texts = BTreeMap::new();
    let mut waiting: Vec<&[K]> = Some(keys)
        .filter(|keys| !keys.is_empty())
        .into_iter()
        .collect();
    while let Some(keys) = waiting.pop() {
        let question = Question {
            prompt: prompt(keys),
            schema: schema(keys, limits.text_chars),
            answer_tokens: limits
                .tokens_at_least
                .max(keys.iter().map(|_key| limits.tokens_per_text).sum()),
        };
        match answer(model, &question, |answer| read(answer, keys)).await {
            Ok(came) => texts.extend(came),
            Err(Unanswered::Model(error)) => return Err(error),
            Err(error) => {
                debug!(%error, texts = keys.len(), "a request never had an answer of its form");
                if FEWEST_TO_HALVE <= keys.len() {
                    let (first, second) = keys.split_at(keys.len() / 2);
                    waiting.extend([second, first]);
                }
            }
        }
    }
    Ok(texts)
}

/// The texts for all of `keys`.
pub async fn all_texts<K, P>(
    model: &dyn Translator,
    keys: &[K],
    limits: Limits,
    prompt: P,
) -> Result<BTreeMap<K, String>, TranslateError>
where
    K: Copy + Ord + Display + Send + Sync,
    P: Fn(&[K]) -> String + Send + Sync,
{
    let texts = texts(model, keys, limits, prompt).await?;
    let mut given_up = keys.iter().filter(|key| !texts.contains_key(key));
    match (given_up.next(), given_up.next_back()) {
        (None, _) => Ok(texts),
        (Some(first), last) => Err(TranslateError::Form {
            first: first.to_string(),
            last: last.unwrap_or(first).to_string(),
        }),
    }
}

fn schema<K>(keys: &[K], text_chars: Option<u32>) -> Value
where
    K: Display,
{
    let text = text_chars.map_or_else(
        || json!({"type": "string"}),
        |chars| json!({"type": "string", "maxLength": chars}),
    );
    let names: Vec<String> = keys.iter().map(ToString::to_string).collect();
    let texts: Map<String, Value> = names
        .iter()
        .map(|name| (name.clone(), text.clone()))
        .collect();
    json!({
        "type": "object",
        "required": names,
        "properties": texts,
        "additionalProperties": false,
    })
}

fn read<K>(answer: &str, keys: &[K]) -> Result<BTreeMap<K, String>, JsonError>
where
    K: Copy + Ord + Display,
{
    let answered: BTreeMap<String, String> = serde_json::from_str(answer)?;
    keys.iter()
        .map(|key| {
            answered
                .get(&key.to_string())
                .map(|text| rows::folded(text))
                .filter(|text| !text.is_empty())
                .map(|text| (*key, text))
                .ok_or_else(|| JsonError::custom(format_args!("no text for {key}")))
        })
        .collect()
}
