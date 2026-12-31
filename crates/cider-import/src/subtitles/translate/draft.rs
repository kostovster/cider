//! The translation of a video into one language, as far as it is done.

use std::collections::BTreeMap;

use cider_core::SubtitleLanguage;
use cider_models::{ModelError, Translator};
use serde::{Deserialize, Serialize};

use crate::subtitles::rows;
use crate::subtitles::shown::{self, Shown};

use super::TranslateError;
use super::address::Form;
use super::checks::{self, Lack};
use super::divide;
use super::fill::{self, Limits};
use super::lines::{self, Key, Line, Piece, Sentence};
use super::prompts;
use super::script::Script;

#[cfg(test)]
mod test;

const TRANSLATION_LIMITS: Limits = Limits {
    tokens_at_least: 600,
    tokens_per_text: 85,
    text_chars: None,
};
const NOTES: &str = " In square brackets before some lines stands who speaks to whom, and the form of address between them; the brackets are not translated.";
const BRACKETS: (char, char) = ('[', ']');
const SLASH: &str = "/";
const OPENING_SIGNS: [char; 5] = ['-', '–', '—', ':', ' '];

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
    doubts: Vec<Doubt>,
}

impl Said {
    /// What a program can still see wrong in it.
    #[must_use]
    pub fn doubts(&self) -> &[Doubt] {
        &self.doubts
    }
}

/// A line that stands as it is though something seems wrong with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Doubt {
    pub key: Key,
    pub about: DoubtAbout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoubtAbout {
    /// It fits the English of a line beside it better.
    Slipped,
    /// It holds none of the numbers of its English.
    Number,
    TooShort,
    /// It holds letters or words of another language.
    Foreign,
    /// It has another form of address than its people use.
    Address,
    /// It cannot be read in its time.
    TooLong,
}

impl From<Lack> for DoubtAbout {
    fn from(lack: Lack) -> Self {
        match lack {
            Lack::Number => Self::Number,
            Lack::Length => Self::TooShort,
            Lack::Language => Self::Foreign,
        }
    }
}

/// `piece` of `script` in `language`, any but English. What a program can see
/// wrong is asked for again once; what is left is among the doubts and fails
/// nothing.
///
/// # Errors
/// What the model failed with; [`TranslateError::Form`] when it never gave a
/// first translation of a line.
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
    debug_assert!(
        !matches!(language, SubtitleLanguage::English),
        "a script holds its English already"
    );
    let request = Request {
        model,
        language,
        lines: script.lines_of(piece),
    };
    let texts = request.translated().await?;
    let texts = request.without_slips(texts).await?;
    let texts = request.with_what_lacked(texts).await?;
    let texts = request.in_the_form(Form::Familiar, texts).await?;
    let texts = request.in_the_form(Form::Polite, texts).await?;
    let texts = request.shortened(texts).await?;
    Ok(Said {
        doubts: request.doubts(&texts),
        texts,
    })
}

// A piece on its way into one language.
struct Request<'model> {
    model: &'model dyn Translator,
    language: SubtitleLanguage,
    lines: BTreeMap<Key, Line>,
}

impl Request<'_> {
    async fn translated(&self) -> Result<Texts, TranslateError> {
        fill::all_texts(self.model, &self.keys(), TRANSLATION_LIMITS, tidy, |keys| {
            self.prompt(keys)
        })
        .await
    }

    async fn without_slips(&self, texts: Texts) -> Result<Texts, ModelError> {
        let slips = self.slipped(&texts).len();
        if slips == 0 {
            return Ok(texts);
        }
        let keys = self.keys();
        let (first, second) = keys.split_at(keys.len() / 2);
        let mut again = texts.clone();
        again.extend(self.asked_again(first, |keys| self.prompt(keys)).await?);
        again.extend(self.asked_again(second, |keys| self.prompt(keys)).await?);
        Ok(if self.slipped(&again).len() < slips {
            again
        } else {
            texts
        })
    }

    async fn with_what_lacked(&self, texts: Texts) -> Result<Texts, ModelError> {
        self.mended(
            texts,
            |line, text| self.lack(line, text).is_some(),
            |keys, _texts| self.prompt(keys),
            |line, _old, new| self.lack(line, &new).is_none().then_some(new),
        )
        .await
    }

    async fn in_the_form(&self, form: Form, texts: Texts) -> Result<Texts, ModelError> {
        let notes = format!(
            " The speaker addresses the listener {}.",
            form.described(self.language)
        );
        self.mended(
            texts,
            |line, text| line.form() == Some(form) && self.breaks_form(line, text),
            |keys, _texts| {
                let lines = self.listed(keys, |key, line| format!("{key}|{}", line.english));
                prompts::translate(self.language, &notes, &lines)
            },
            |line, _old, new| {
                (!self.breaks_form(line, &new) && self.lack(line, &new).is_none()).then_some(new)
            },
        )
        .await
    }

    async fn shortened(&self, texts: Texts) -> Result<Texts, ModelError> {
        self.mended(
            texts,
            Line::is_too_long,
            |keys, texts| {
                let lines = self.listed(keys, |key, line| {
                    let text = texts.get(key).map_or("", String::as_str);
                    format!("{key} | {} | {} | {text}", line.room, line.english)
                });
                prompts::shorten(self.language, &lines)
            },
            |line, old, new| {
                // Asked for a number of characters, the model at times writes behind a text how many it has.
                let new = checks::without_count(&new, [&line.english, old]);
                let (before, after) = (old.chars().count(), new.chars().count());
                (before < 2 * after && after < before).then(|| new.to_owned())
            },
        )
        .await
    }

    // The lines whose text has a fault are asked for once more; `better` gives what is taken of a new text, if any.
    async fn mended<F, P, B>(
        &self,
        mut texts: Texts,
        has_the_fault: F,
        prompt: P,
        better: B,
    ) -> Result<Texts, ModelError>
    where
        F: Fn(&Line, &str) -> bool + Send,
        P: Fn(&[Key], &Texts) -> String + Send + Sync,
        B: Fn(&Line, &str, String) -> Option<String> + Send,
    {
        let faulty: Vec<Key> = self
            .with_texts(&texts)
            .filter(|(_key, line, text)| has_the_fault(line, text))
            .map(|(key, _line, _text)| key)
            .collect();
        let again = self
            .asked_again(&faulty, |keys| prompt(keys, &texts))
            .await?;
        for (key, new) in again {
            if let (Some(line), Some(text)) = (self.lines.get(&key), texts.get_mut(&key))
                && let Some(new) = better(line, text, new)
            {
                *text = new;
            }
        }
        Ok(texts)
    }

    // The new texts of these lines, without those the model never gave.
    async fn asked_again<P>(&self, keys: &[Key], prompt: P) -> Result<Texts, ModelError>
    where
        P: Fn(&[Key]) -> String + Send + Sync,
    {
        fill::texts(self.model, keys, TRANSLATION_LIMITS, tidy, prompt).await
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

    fn doubts(&self, texts: &Texts) -> Vec<Doubt> {
        let slipped = self.slipped(texts);
        self.with_texts(texts)
            .flat_map(|(key, line, text)| {
                [
                    slipped.contains(&key).then_some(DoubtAbout::Slipped),
                    self.lack(line, text).map(DoubtAbout::from),
                    self.breaks_form(line, text).then_some(DoubtAbout::Address),
                    line.is_too_long(text).then_some(DoubtAbout::TooLong),
                ]
                .into_iter()
                .flatten()
                .map(move |about| Doubt { key, about })
            })
            .collect()
    }

    fn slipped(&self, texts: &Texts) -> Vec<Key> {
        let (keys, (english, texts)): (Vec<Key>, (Vec<&str>, Vec<&str>)) = self
            .with_texts(texts)
            .map(|(key, line, text)| (key, (line.english.as_str(), text)))
            .unzip();
        checks::slipped(&english, &texts)
            .into_iter()
            .map(|at| keys[at])
            .collect()
    }

    fn lack(&self, line: &Line, text: &str) -> Option<Lack> {
        checks::lack(&line.english, text, self.language)
    }

    fn breaks_form(&self, line: &Line, text: &str) -> bool {
        line.form()
            .is_some_and(|form| checks::breaks_form(text, form, self.language))
    }

    fn with_texts<'texts>(
        &'texts self,
        texts: &'texts Texts,
    ) -> impl Iterator<Item = (Key, &'texts Line, &'texts str)> {
        self.lines
            .iter()
            .filter_map(|(key, line)| Some((*key, line, texts.get(key)?.as_str())))
    }

    fn keys(&self) -> Vec<Key> {
        self.lines.keys().copied().collect()
    }
}

// What a request shows beside a line and the model at times copies: brackets, the slash and the dash of a second
// speaker. Behind a bracket it at times puts a colon of its own.
fn tidy(text: &str) -> String {
    let text = rows::without(text, BRACKETS);
    let words: Vec<&str> = text.split_whitespace().collect();
    words
        .split(|word| *word == SLASH)
        .map(|words| words.join(" "))
        .map(|part| part.trim_start_matches(OPENING_SIGNS).to_owned())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
