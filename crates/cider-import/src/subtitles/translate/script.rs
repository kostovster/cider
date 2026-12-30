//! A video's English with what is known of its people.

use std::collections::BTreeMap;

use cider_models::{AnswerForm, ModelError, Question, Translator};
use serde::{Deserialize, Serialize};

use crate::subtitles::rows::{self, RowNumber, Rows, SpokenRow};
use crate::subtitles::shown::{self, Shown};

use super::TranslateError;
use super::address::{Address, Form, Listener};
use super::cast::Cast;
use super::checks;
use super::fill::{self, Limits, OtherForm, Unanswered};
use super::lines::{Key, Line, Piece};
use super::prompts;

#[cfg(test)]
mod test;

const PART_CHARS: usize = 24_000;
const STORY_CHARS: usize = 900;
const STORY_TOKENS: u32 = 3_000;
// Without a limit the model lists every pair of a large cast and comes to no end.
const MOST_PAIRS: u32 = 20;
const ROWS_BEFORE: usize = 12;
const ROWS_AFTER: usize = 6;
const SPEAKERS_LIMITS: Limits = Limits {
    tokens_at_least: 600,
    tokens_per_text: 55,
    text_chars: Some(90),
};

// How an answer says who speaks to whom.
const BETWEEN_VOICES: &str = " / ";
const SPEAKS_TO: &str = " > ";
const SEVERAL: &str = "several";

// Who is called one of these is addressed politely.
const POLITE_WORDS: [&str; 12] = [
    "sir",
    "ma'am",
    "maam",
    "madam",
    "my lord",
    "my lady",
    "your grace",
    "your honour",
    "your honor",
    "your excellency",
    "your majesty",
    "your highness",
];

/// What a title is called in a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct About {
    /// The name with its year, the series' for an episode.
    pub name: String,
    pub overview: Option<String>,
}

/// A video's English with what is known of its people.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Script {
    rows: Rows,
    cast: Cast,
    told: Told,
}

impl Script {
    #[must_use]
    pub fn new(rows: Rows, cast: Cast) -> Self {
        Self {
            rows,
            cast,
            told: Told::default(),
        }
    }

    /// The rows in which something is said.
    #[must_use]
    pub fn lines(&self) -> usize {
        self.rows.spoken().count()
    }

    /// The `.srt` of the English itself.
    #[must_use]
    pub fn english(&self) -> String {
        let shown: Vec<Shown> = self
            .rows
            .spoken()
            .filter_map(|row| Shown::of(row, row.row().said()))
            .collect();
        shown::write(&shown)
    }

    /// What can be asked about its people now, at most `at_once` questions,
    /// which need not wait for each other. Empty once all is known, and for a
    /// script without two people who can talk to each other.
    #[must_use]
    pub fn unread(&self, at_once: usize) -> Vec<Part> {
        debug_assert!(0 < at_once, "at least one question goes out at a time");
        if !self.cast.is_dialogue() {
            return Vec::new();
        }
        let parts = self.parts();
        let read = self.told.stories.len();
        parts.get(read).map_or_else(
            || self.unread_pieces(at_once),
            |part| {
                vec![Part(Asked::Story(StoryPart {
                    number: read + 1,
                    of: parts.len(),
                    last: part.last,
                    text: part.text.clone(),
                }))]
            },
        )
    }

    /// Takes up what one of the questions brought.
    pub fn learn(&mut self, learned: Learned) {
        self.told.learn(learned);
    }

    pub(super) const fn rows(&self) -> &Rows {
        &self.rows
    }

    // Whether it is known who speaks to whom in `piece`, or nobody has to ask.
    pub(super) fn is_read_for(&self, piece: &Piece) -> bool {
        !self.cast.is_dialogue() || self.knows_speakers_of(piece)
    }

    // What is said in `piece`, with what is known of who says it to whom.
    pub(super) fn lines_of(&self, piece: &Piece) -> BTreeMap<Key, Line> {
        piece
            .sentences(&self.rows)
            .iter()
            .flat_map(|sentence| {
                let said = sentence.said();
                let told = sentence.rows().flat_map(|row| self.addresses(row));
                let addresses: Vec<Option<Address>> = if said.len() == 1 {
                    vec![told.flatten().next()]
                } else {
                    told.collect()
                };
                said.into_iter()
                    .zip(addresses)
                    .map(|((key, english), address)| (key, Line::new(english, address, sentence)))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    // Each piece wants the one before it, so every strand goes on for itself.
    fn unread_pieces(&self, strands: usize) -> Vec<Part> {
        let pieces = Piece::all(&self.rows);
        pieces
            .chunks(pieces.len().div_ceil(strands))
            .filter_map(|strand| strand.iter().find(|piece| !self.knows_speakers_of(piece)))
            .map(|piece| Part(Asked::Speakers(piece.clone())))
            .collect()
    }

    fn knows_speakers_of(&self, piece: &Piece) -> bool {
        piece
            .rows(&self.rows)
            .all(|row| self.told.speakers.contains_key(&row.number()))
    }

    // One for each speaker of the row, nothing known when the answer names another number of them.
    fn addresses(&self, row: SpokenRow<'_>) -> Vec<Option<Address>> {
        let said = row.row().said();
        let voices: Vec<&str> = self
            .told
            .speakers
            .get(&row.number())
            .map(|voices| voices.split(BETWEEN_VOICES).collect())
            .unwrap_or_default();
        if voices.len() == said.len() {
            voices
                .into_iter()
                .zip(said)
                .map(|(voice, said)| self.address(voice, said))
                .collect()
        } else {
            vec![None; said.len()]
        }
    }

    fn address(&self, voice: &str, said: &str) -> Option<Address> {
        let (speaker, listener) = voice
            .split_once(SPEAKS_TO)
            .map_or(("", ""), |(speaker, listener)| {
                (speaker.trim(), listener.trim())
            });
        let sex = self.cast.sex_of(speaker);
        if listener == SEVERAL {
            Address::try_new(sex, Some(Listener::Several), None)
        } else {
            let form = self
                .told
                .form(speaker, listener)
                .or_else(|| is_polite(said).then_some(Form::Polite));
            Address::try_new(sex, self.cast.sex_of(listener).map(Listener::One), form)
        }
    }

    fn parts(&self) -> Vec<TextPart> {
        let mut parts: Vec<TextPart> = Vec::new();
        let mut filled = 0;
        for (number, row) in self.rows.numbered() {
            let text = row.written();
            let length = text.chars().count();
            match parts.last_mut() {
                Some(part) if filled + length <= PART_CHARS => {
                    part.last = number;
                    part.text.push('\n');
                    part.text.push_str(&text);
                    filled += length + 1;
                }
                _ => {
                    parts.push(TextPart { last: number, text });
                    filled = length + 1;
                }
            }
        }
        parts
    }

    fn story_question(&self, about: &About, part: &StoryPart) -> Question {
        Question {
            prompt: prompts::Story {
                name: &about.name,
                about: about.overview.as_deref().unwrap_or_default(),
                cast: &self.cast.introduced(),
                so_far: self.told.story_so_far(),
                part: part.number,
                parts: part.of,
                text: &part.text,
            }
            .prompt(),
            form: self.story_form(),
            answer_tokens: STORY_TOKENS,
        }
    }

    // The model writes the story before the pairs, and so tells them from it.
    fn story_form(&self) -> AnswerForm {
        let name = AnswerForm::OneOf(self.cast.names().map(ToOwned::to_owned).collect());
        let form = AnswerForm::OneOf(Form::ALL.iter().map(ToString::to_string).collect());
        let pair = AnswerForm::Fields(vec![
            ("one".to_owned(), name.clone()),
            ("to".to_owned(), name),
            ("form".to_owned(), form),
        ]);
        AnswerForm::Fields(vec![
            ("story".to_owned(), AnswerForm::Text { most_chars: None }),
            (
                "pairs".to_owned(),
                AnswerForm::List {
                    each: Box::new(pair),
                    most: MOST_PAIRS,
                },
            ),
        ])
    }

    fn speakers_prompt(&self, about: &About, piece: &Piece, numbers: &[RowNumber]) -> String {
        let rows: Vec<String> = piece
            .rows(&self.rows)
            .filter(|row| numbers.contains(&row.number()))
            .map(|row| format!("{}|{}", row.number(), row.row().written()))
            .collect();
        let after: Vec<String> = piece
            .rows_after(&self.rows)
            .take(ROWS_AFTER)
            .map(|row| row.row().written())
            .collect();
        prompts::Speakers {
            name: &about.name,
            story: self.told.story_at(piece.first()),
            cast: &self.cast.introduced(),
            before: &self.told_before(piece).join("\n"),
            after: &after.join(" "),
            rows: &rows.join("\n"),
        }
        .prompt()
    }

    // The rows right before the piece with their speakers, none while the last of them is not known yet.
    fn told_before(&self, piece: &Piece) -> Vec<String> {
        let before: Vec<SpokenRow<'_>> = piece.rows_before(&self.rows).collect();
        let mut told: Vec<String> = before
            .iter()
            .rev()
            .map_while(|row| {
                let voices = self.told.speakers.get(&row.number())?;
                Some(format!("{}  ({voices})", row.row().written()))
            })
            .take(ROWS_BEFORE)
            .collect();
        told.reverse();
        told
    }
}

/// One question about the people of a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part(Asked);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Asked {
    Story(StoryPart),
    Speakers(Piece),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StoryPart {
    // From 1.
    number: usize,
    of: usize,
    last: RowNumber,
    text: String,
}

// As much of the text as a request can hold, a row a line.
struct TextPart {
    last: RowNumber,
    text: String,
}

/// The answer to one question about the people of a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Learned(Answered);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Answered {
    Story { until: RowNumber, told: StoryTold },
    Speakers(BTreeMap<RowNumber, String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct StoryTold {
    story: String,
    pairs: Vec<Pair>,
}

impl StoryTold {
    // What was asked for and no more: only the model's server holds an answer to its form.
    fn within(self, cast: &Cast) -> Self {
        let is_known = |name: &str| cast.names().any(|known| known == name);
        let pairs = self
            .pairs
            .into_iter()
            .filter(|pair| pair.one != pair.to && is_known(&pair.one) && is_known(&pair.to));
        Self {
            story: self.story.chars().take(STORY_CHARS).collect(),
            pairs: (0..MOST_PAIRS)
                .zip(pairs)
                .map(|(_place, pair)| pair)
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Pair {
    one: String,
    to: String,
    form: Form,
}

/// Asks the model about one part of `script`.
///
/// # Errors
/// What the model failed with; [`TranslateError::Story`] or
/// [`TranslateError::Form`] when its answer never had the asked form.
pub async fn read(
    model: &dyn Translator,
    about: &About,
    script: &Script,
    part: &Part,
) -> Result<Learned, TranslateError> {
    let answered = match &part.0 {
        Asked::Story(asked) => {
            let question = script.story_question(about, asked);
            let read =
                |answer: &str| serde_json::from_str::<StoryTold>(answer).map_err(OtherForm::from);
            let told = fill::answer(model, &question, read)
                .await
                .map(|told| told.within(&script.cast))
                .map_err(|error| match error {
                    Unanswered::Model(error) => TranslateError::Model(error),
                    Unanswered::CutOff => TranslateError::Model(ModelError::CutOff),
                    Unanswered::Form(error) => TranslateError::Story(error),
                })?;
            Answered::Story {
                until: asked.last,
                told,
            }
        }
        Asked::Speakers(piece) => {
            let rows: Vec<RowNumber> = piece.rows(&script.rows).map(SpokenRow::number).collect();
            fill::all_texts(
                model,
                &rows,
                SPEAKERS_LIMITS,
                rows::folded,
                |rows: &[RowNumber]| script.speakers_prompt(about, piece, rows),
            )
            .await
            .map(Answered::Speakers)?
        }
    };
    Ok(Learned(answered))
}

// What the model said about the people.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Told {
    // Up to the end of each part of the text, by the last row of the part: the last story of a film can tell of
    // nothing but the song over its closing credits.
    stories: BTreeMap<RowNumber, String>,
    // By who speaks, then by who is spoken to.
    forms: BTreeMap<String, BTreeMap<String, Form>>,
    // As the answer had it, `one > to` for each speaker of the row.
    speakers: BTreeMap<RowNumber, String>,
}

impl Told {
    fn learn(&mut self, learned: Learned) {
        match learned.0 {
            Answered::Story { until, told } => {
                self.stories.insert(until, told.story);
                // Within one answer the last form of two people counts, over the whole title the first one.
                let forms: BTreeMap<(String, String), Form> = told
                    .pairs
                    .into_iter()
                    .map(|pair| ((pair.one, pair.to), pair.form))
                    .collect();
                for ((one, to), form) in forms {
                    self.forms.entry(one).or_default().entry(to).or_insert(form);
                }
            }
            Answered::Speakers(speakers) => self.speakers.extend(speakers),
        }
    }

    // Empty before the first part is read.
    fn story_so_far(&self) -> &str {
        self.stories.values().next_back().map_or("", String::as_str)
    }

    // The story of the part `row` lies in.
    fn story_at(&self, row: RowNumber) -> &str {
        self.stories
            .range(row..)
            .next()
            .map_or("", |(_until, story)| story)
    }

    fn form(&self, speaker: &str, listener: &str) -> Option<Form> {
        self.form_between(speaker, listener)
            .or_else(|| self.form_between(listener, speaker))
            .or_else(|| self.form_of_everybody_with(listener))
            .or_else(|| self.form_of_everybody_with(speaker))
    }

    fn form_between(&self, speaker: &str, listener: &str) -> Option<Form> {
        self.forms.get(speaker)?.get(listener).copied()
    }

    // The one form in every pair that names this person.
    fn form_of_everybody_with(&self, name: &str) -> Option<Form> {
        let mut forms = self
            .forms
            .iter()
            .flat_map(|(one, listeners)| listeners.iter().map(move |(to, form)| (one, to, *form)))
            .filter(|(one, to, _form)| *one == name || *to == name)
            .map(|(_one, _to, form)| form);
        let first = forms.next()?;
        forms.all(|form| form == first).then_some(first)
    }
}

fn is_polite(said: &str) -> bool {
    let said = said.to_lowercase();
    POLITE_WORDS.iter().any(|words| checks::holds(&said, words))
}
