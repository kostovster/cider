//! What one person says at a stretch, and how it is asked.

use std::fmt::{self, Display, Write as _};
use std::iter;
use std::ops::RangeInclusive;
use std::time::Duration;

use serde::de::value::{Error as ValueError, U32Deserializer};
use serde::de::{Error as _, IntoDeserializer as _};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::subtitles::rows::{RowNumber, Rows, SpokenRow};

use super::address::{Address, Form};

#[cfg(test)]
mod test;

const PIECE_ROWS: usize = 40;
const SENTENCE_ROWS: usize = 4;
const SENTENCE_CHARS: usize = 220;
// Rows further apart than this are two sentences.
const PAUSE: Duration = Duration::from_secs(2);
const SENTENCE_ENDS: [&str; 9] = [".", "?", "!", "…", ":", ";", "--", "—", "–"];
const CLOSING_SIGNS: [char; 5] = ['"', '”', '’', '\'', ')'];
const NAME_CHARS: RangeInclusive<usize> = 2..=25;
const NAME_SIGNS: [char; 5] = [' ', '_', '.', '\'', '’'];
const REMARK_SIGNS: [char; 2] = [' ', ','];

// A line is asked for shorter once it is a tenth over its room, and never one this short.
const TENTHS_OF_ROOM: usize = 11;
const ALWAYS_SHORT_ENOUGH: usize = 14;

/// The name of a line in a request: the row it begins in, and which of the
/// row's speakers says it when there are several. Shown as `12` or `12b`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key {
    row: RowNumber,
    voice: Option<Voice>,
}

impl Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.row.fmt(f).and_then(|()| {
            self.voice
                .map_or(Ok(()), |voice| f.write_char(voice.letter()))
        })
    }
}

impl Serialize for Key {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let shown = String::deserialize(deserializer)?;
        let voice = Voice::ALL
            .into_iter()
            .find(|voice| shown.ends_with(voice.letter()));
        let row = voice
            .and_then(|voice| shown.strip_suffix(voice.letter()))
            .unwrap_or(&shown);
        row.parse::<u32>()
            .map_err(D::Error::custom)
            .and_then(|row| {
                let row: U32Deserializer<ValueError> = row.into_deserializer();
                RowNumber::deserialize(row).map_err(D::Error::custom)
            })
            .map(|row| Self { row, voice })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Voice {
    A,
    B,
    C,
    D,
}

impl Voice {
    const ALL: [Self; 4] = [Self::A, Self::B, Self::C, Self::D];

    const fn letter(self) -> char {
        match self {
            Self::A => 'a',
            Self::B => 'b',
            Self::C => 'c',
            Self::D => 'd',
        }
    }
}

/// About forty rows of a script, never cut inside a sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    first: RowNumber,
    last: RowNumber,
}

impl Piece {
    pub(super) fn all(rows: &Rows) -> Vec<Self> {
        let mut pieces: Vec<(Self, usize)> = Vec::new();
        for sentence in sentences(rows.spoken()) {
            let (last, count) = (sentence.last().number(), sentence.rows().count());
            match pieces.last_mut() {
                Some((piece, filled)) if *filled + count <= PIECE_ROWS => {
                    piece.last = last;
                    *filled += count;
                }
                _ => pieces.push((
                    Self {
                        first: sentence.first.number(),
                        last,
                    },
                    count,
                )),
            }
        }
        pieces.into_iter().map(|(piece, _filled)| piece).collect()
    }

    pub(super) const fn first(&self) -> RowNumber {
        self.first
    }

    pub(super) fn rows<'rows>(
        &self,
        rows: &'rows Rows,
    ) -> impl Iterator<Item = SpokenRow<'rows>> + use<'rows> {
        let own = self.first..=self.last;
        rows.spoken().filter(move |row| own.contains(&row.number()))
    }

    pub(super) fn rows_before<'rows>(
        &self,
        rows: &'rows Rows,
    ) -> impl Iterator<Item = SpokenRow<'rows>> + use<'rows> {
        let first = self.first;
        rows.spoken().take_while(move |row| row.number() < first)
    }

    pub(super) fn rows_after<'rows>(
        &self,
        rows: &'rows Rows,
    ) -> impl Iterator<Item = SpokenRow<'rows>> + use<'rows> {
        let last = self.last;
        rows.spoken().skip_while(move |row| row.number() <= last)
    }

    pub(super) fn sentences<'rows>(&self, rows: &'rows Rows) -> Vec<Sentence<'rows>> {
        sentences(self.rows(rows))
    }
}

/// The rows over which one speaker says one sentence, or a row of several
/// speakers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sentence<'rows> {
    first: SpokenRow<'rows>,
    rest: Vec<SpokenRow<'rows>>,
}

impl<'rows> Sentence<'rows> {
    pub fn rows(&self) -> impl Iterator<Item = SpokenRow<'rows>> {
        iter::once(self.first).chain(self.rest.iter().copied())
    }

    /// What is said in it, one line for each speaker.
    pub fn said(&self) -> Vec<(Key, String)> {
        let row = self.first.number();
        match self.first.row().said() {
            [_one_speaker] => vec![(Key { row, voice: None }, self.text())],
            several => Voice::ALL
                .into_iter()
                .zip(several)
                .map(|(voice, said)| {
                    let voice = Some(voice);
                    (Key { row, voice }, said.clone())
                })
                .collect(),
        }
    }

    fn text(&self) -> String {
        self.rows()
            .flat_map(|row| row.row().said())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn last(&self) -> SpokenRow<'rows> {
        self.rest.last().copied().unwrap_or(self.first)
    }

    fn goes_on_in(&self, next: SpokenRow<'_>) -> bool {
        let last = self.last();
        let ([said], [goes_on]) = (last.row().said(), next.row().said()) else {
            return false;
        };
        let named = speaker_name(next);
        !is_whole(said)
            && Duration::from(next.row().start()) < Duration::from(last.row().end()) + PAUSE
            && (named.is_none() || named == speaker_name(self.first))
            && self.rows().count() < SENTENCE_ROWS
            && self.text().chars().count() + 1 + goes_on.chars().count() <= SENTENCE_CHARS
    }
}

/// `rows` as the sentences said in them.
pub fn sentences<'rows, R>(rows: R) -> Vec<Sentence<'rows>>
where
    R: Iterator<Item = SpokenRow<'rows>>,
{
    let mut sentences: Vec<Sentence<'rows>> = Vec::new();
    for row in rows {
        match sentences.last_mut() {
            Some(sentence) if sentence.goes_on_in(row) => sentence.rest.push(row),
            _ => sentences.push(Sentence {
                first: row,
                rest: Vec::new(),
            }),
        }
    }
    sentences
}

/// A line as a request needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub english: String,
    pub address: Option<Address>,
    /// The characters a viewer can read while its rows stay.
    pub room: usize,
    longest: usize,
}

impl Line {
    /// One of the lines of `sentence`; several speakers share its room by what
    /// they say.
    pub fn new(english: String, address: Option<Address>, sentence: &Sentence<'_>) -> Self {
        let room: usize = sentence.rows().map(SpokenRow::room).sum();
        let (own, all) = match sentence.first.row().said() {
            [_one_speaker] => (1, 1),
            several => (
                english.chars().count(),
                several.iter().map(|said| said.chars().count()).sum(),
            ),
        };
        let tenths = |tenths: usize| (room * own * tenths).checked_div(all * 10).unwrap_or(room);
        Self {
            english,
            address,
            room: tenths(10),
            longest: tenths(TENTHS_OF_ROOM).max(ALWAYS_SHORT_ENOUGH),
        }
    }

    /// The form of address its people use, where it is known.
    pub fn form(&self) -> Option<Form> {
        self.address.and_then(Address::form)
    }

    /// Whether `text` cannot be read while the line's rows stay.
    pub fn is_too_long(&self, text: &str) -> bool {
        self.longest < text.chars().count()
    }
}

fn is_whole(text: &str) -> bool {
    let text = text.trim_end_matches(CLOSING_SIGNS);
    SENTENCE_ENDS.iter().any(|end| text.ends_with(end))
}

// The name a row begins with in square brackets, without a remark in small letters behind it: `[Mara whispering]`.
fn speaker_name(row: SpokenRow<'_>) -> Option<&str> {
    let line = row.row().lines().first()?;
    let line = line.strip_prefix('-').unwrap_or(line).trim_start();
    let (named, _said) = line.strip_prefix('[')?.split_once(']')?;
    named
        .match_indices(' ')
        .map(|(at, _blank)| at)
        .chain([named.len()])
        .map(|at| named.split_at(at))
        .find(|(name, remark)| is_name(name) && is_remark(remark))
        .map(|(name, _remark)| name)
}

fn is_name(name: &str) -> bool {
    NAME_CHARS.contains(&name.chars().count())
        && name.starts_with(|first: char| first.is_ascii_uppercase())
        && name
            .chars()
            .all(|sign| sign.is_alphanumeric() || NAME_SIGNS.contains(&sign))
}

fn is_remark(text: &str) -> bool {
    text.is_empty()
        || text.trim() != ""
            && text
                .chars()
                .all(|sign| sign.is_ascii_lowercase() || REMARK_SIGNS.contains(&sign))
}
