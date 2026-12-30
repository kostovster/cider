//! From a video's English rows to the same rows in another language.

use std::collections::{BTreeMap, BTreeSet};

use cider_core::SubtitleLanguage;
use cider_models::{ModelError, Translator};
use thiserror::Error;

use crate::subtitles::rows;

use self::fill::{Limits, OtherForm};

mod address;
mod cast;
mod checks;
mod divide;
mod draft;
mod fill;
mod lines;
mod prompts;
mod script;
#[cfg(test)]
mod scripted;
#[cfg(test)]
mod test;

pub use self::cast::Cast;
pub use self::draft::{Doubt, DoubtAbout, Draft, Said, say};
pub use self::lines::{Key, Piece};
pub use self::script::{About, Learned, Part, Script, read};

const SAMPLE_ENGLISH: &str = "Did you miss me?";
const SAMPLE_LIMITS: Limits = Limits {
    tokens_at_least: 200,
    tokens_per_text: 50,
    text_chars: None,
};

/// Why the model gave no usable answer to a question about a script.
#[derive(Debug, Error)]
pub enum TranslateError {
    #[error(transparent)]
    Model(#[from] ModelError),
    /// The lines are named as the request names them.
    #[error("the model's answer for the lines {first} to {last} never had the asked form")]
    Form { first: String, last: String },
    #[error("the model's answer about the story never had the asked form")]
    Story(#[source] OtherForm),
}

/// One short sentence in each of `languages`, to see whether the model
/// translates. With English alone it is not asked.
///
/// # Errors
/// What the model failed with; [`TranslateError::Form`] when a language never
/// came.
pub async fn sample(
    model: &dyn Translator,
    languages: &BTreeSet<SubtitleLanguage>,
) -> Result<BTreeMap<SubtitleLanguage, String>, TranslateError> {
    let asked: Vec<SubtitleLanguage> = languages
        .iter()
        .copied()
        .filter(|language| !matches!(language, SubtitleLanguage::English))
        .collect();
    let codes: Vec<&str> = asked.iter().map(|language| language.code()).collect();
    let mut sentences = fill::all_texts(
        model,
        &codes,
        SAMPLE_LIMITS,
        rows::folded,
        |_codes: &[&str]| prompts::sample(&asked),
    )
    .await?;
    sentences.insert(SubtitleLanguage::English.code(), SAMPLE_ENGLISH.to_owned());
    Ok(languages
        .iter()
        .filter_map(|language| Some((*language, sentences.remove(language.code())?)))
        .collect())
}
