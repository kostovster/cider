//! The translation of a video into one language, as far as it is done.

use std::collections::BTreeMap;

use cider_core::SubtitleLanguage;
use cider_models::Translator;
use serde::{Deserialize, Serialize};

use crate::subtitles::rows;
use crate::subtitles::shown::{self, Shown};

use super::TranslateError;
use super::divide;
use super::fill::{self, Limits};
use super::lines::{self, Key, Line, Piece, Sentence};
use super::prompts;
use super::script::Script;

const TRANSLATION_LIMITS: Limits = Limits {
    tokens_at_least: 600,
    tokens_per_text: 85,
    text_chars: None,
};
const NOTES: &str = " In square brackets before some lines stands who speaks to whom, and the form of address between them; the brackets are not translated.";
const BRACKETS: (char, char) = ('[', ']');
const SLASH: &str = "/";
const DASHES: [char; 3] = ['-', '–', '—'];

type Texts = BTreeMap<Key, String>;

/// A translation at hand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    language: SubtitleLanguage,
    said: Texts,
}

impl Draft {
    #[must_use]
    pub const fn new(language: SubtitleLanguage) -> Self {
        Self {
            language,
            said: Texts::new(),
        }
    }

    /// The spoken rows of `script` it covers.
    #[must_use]
    pub fn done(&self, script: &Script) -> usize {
        lines::sentences(script.rows().spoken())
            .iter()
            .filter(|sentence| self.covers(sentence))
            .map(|sentence| sentence.rows().count())
            .sum()
    }

    /// The pieces of `script` it still lacks, in their order; none needs
    /// another.
    #[must_use]
    pub fn missing(&self, script: &Script) -> Vec<Piece> {
        Piece::all(script.rows())
            .into_iter()
            .filter(|piece| {
                !piece
                    .sentences(script.rows())
                    .iter()
                    .all(|sentence| self.covers(sentence))
            })
            .collect()
    }

    pub fn take(&mut self, said: Said) {
        self.said.extend(said.texts);
    }

    /// The `.srt` of the translation; [`None`] until every line of `script` is
    /// said.
    #[must_use]
    pub fn subtitle(&self, script: &Script) -> Option<String> {
        lines::sentences(script.rows().spoken())
            .iter()
            .map(|sentence| self.shown(sentence))
            .collect::<Option<Vec<_>>>()
            .map(|shown| shown::write(&shown.concat()))
    }

    fn covers(&self, sentence: &Sentence<'_>) -> bool {
        self.texts_of(sentence).is_some()
    }

    fn texts_of(&self, sentence: &Sentence<'_>) -> Option<Vec<&str>> {
        sentence
            .said()
            .iter()
            .map(|(key, _english)| self.said.get(key).map(String::as_str))
            .collect()
    }

    fn shown(&self, sentence: &Sentence<'_>) -> Option<Vec<Shown>> {
        let rows: Vec<_> = sentence.rows().collect();
        self.texts_of(sentence).map(|texts| match texts.as_slice() {
            [text] => rows
                .iter()
                .zip(divide::over(text, &rows, self.language))
                .filter_map(|(row, part)| Shown::of(*row, &[part]))
                .collect(),
            voices => rows
                .into_iter()
                .filter_map(|row| Shown::of(row, voices))
                .collect(),
        })
    }
}

/// A piece in another language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    texts: Texts,
}

/// `piece` of `script` in `language`. English is not translated.
///
/// # Errors
/// What the model failed with; [`TranslateError::Form`] when it never gave a
/// first translation of some lines.
pub async fn say(
    model: &dyn Translator,
    script: &Script,
    language: SubtitleLanguage,
    piece: &Piece,
) -> Result<Said, TranslateError> {
    debug_assert!(
        script.is_read_for(piece),
        "who speaks to whom is known first"
    );
    let request = Request {
        model,
        language,
        lines: script.lines_of(piece),
    };
    request.translated().await.map(|texts| Said { texts })
}

// A piece on its way into one language.
struct Request<'model> {
    model: &'model dyn Translator,
    language: SubtitleLanguage,
    lines: BTreeMap<Key, Line>,
}

impl Request<'_> {
    async fn translated(&self) -> Result<Texts, TranslateError> {
        fill::all_texts(self.model, &self.keys(), TRANSLATION_LIMITS, |keys| {
            self.prompt(keys)
        })
        .await
        .map(tidied)
    }

    // The way of asking the whole piece is told in every part of it.
    fn prompt(&self, keys: &[Key]) -> String {
        let noted = self.lines.values().any(|line| line.address.is_some());
        let lines = self.listed(keys, |key, line| {
            let note = line.address.map_or_else(String::new, |address| {
                format!("[{}] ", address.note(self.language))
            });
            format!("{key}|{note}{}", line.english)
        });
        prompts::translate(self.language, if noted { NOTES } else { "" }, &lines)
    }

    fn listed<L>(&self, keys: &[Key], listed: L) -> String
    where
        L: Fn(&Key, &Line) -> String,
    {
        keys.iter()
            .filter_map(|key| self.lines.get(key).map(|line| listed(key, line)))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn keys(&self) -> Vec<Key> {
        self.lines.keys().copied().collect()
    }
}

fn tidied(texts: Texts) -> Texts {
    texts
        .into_iter()
        .map(|(key, text)| (key, tidy(&text)))
        .collect()
}

// What a request shows beside a line and the model at times copies: brackets, the slash and the dash of a second speaker.
fn tidy(text: &str) -> String {
    let text = rows::without(text, BRACKETS);
    let words: Vec<&str> = text.split_whitespace().collect();
    words
        .split(|word| *word == SLASH)
        .map(|words| words.join(" "))
        .map(|part| part.strip_prefix(DASHES).unwrap_or(&part).trim().to_owned())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
