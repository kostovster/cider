//! What one person says at a stretch, and how it is asked.

use std::iter;
use std::ops::RangeInclusive;
use std::time::Duration;

use crate::subtitles::rows::{RowNumber, Rows, SpokenRow};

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
