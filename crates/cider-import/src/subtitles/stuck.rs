//! Whether a listening model got stuck on a piece of sound, and what of its
//! answer is kept.

use std::ops::{Range, RangeInclusive};
use std::slice;
use std::time::Duration;

use cider_models::Spoken;

use super::rows;
use super::sound::Piece;

// How far apart two lines with the same text lie, and how many such lines on end no talk has.
const SAME_LINE: (usize, usize) = (1, 4);
const TWO_IN_TURN: (usize, usize) = (2, 6);

// What a model that lost its clock gives every line, and for how many on end.
const ITS_SECOND: RangeInclusive<Duration> =
    Duration::from_millis(950)..=Duration::from_millis(1_060);
const ON_END: Duration = Duration::from_millis(400);
const LINES_WITHOUT_A_CLOCK: usize = 6;

// A line longer than this, and than so many times what its text needs, covers talk the model left out.
const LONG_LINE: Duration = Duration::from_secs(10);
const TIMES_ITS_NEED: u32 = 3;
// What a model takes in at once: from a shorter piece it leaves out the same again.
const TAKEN_IN_AT_ONCE: Duration = Duration::from_secs(30);

// Nobody speaks faster.
const MOST_CHARS_A_SECOND: u32 = 30;

/// What the answer to one piece comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Judged<'sound> {
    /// The model got stuck or left talk out: these halves are to be heard in
    /// the piece's place.
    Stuck([Piece<'sound>; 2]),
    /// The piece is done with.
    Heard {
        /// What is said in it, at the times of the film.
        lines: Vec<Spoken>,
        /// From when to when of the film the model only repeated itself, so
        /// that no line stands there.
        left_out: Vec<Range<Duration>>,
    },
}

impl<'sound> Judged<'sound> {
    /// What `answer` comes to, the lines a listening model wrote down of
    /// `piece`, their times counted from its start.
    #[must_use]
    pub fn of(piece: &Piece<'sound>, answer: Vec<Spoken>) -> Self {
        let lines = piece.at_film_times(answer);
        let repeats = repeats(&lines);
        let lacks_talk = TAKEN_IN_AT_ONCE < piece.length() && lines.iter().any(leaves_talk_out);
        let is_stuck = !repeats.is_empty() || is_without_a_clock(&lines) || lacks_talk;
        piece
            .halves()
            .filter(|_halves| is_stuck)
            .map_or_else(|| without_the_unsaid(lines, repeats), Self::Stuck)
    }
}

// The places of the lines that repeat themselves, each stretch as long as it goes.
fn repeats(lines: &[Spoken]) -> Vec<Range<usize>> {
    let texts: Vec<String> = lines.iter().map(|line| compared(&line.text)).collect();
    let mut repeats = Vec::new();
    let mut at = 0;
    while at < texts.len() {
        let next = repeated_lines(&texts[at..]).map_or(at + 1, |lines| {
            repeats.push(at..at + lines);
            at + lines
        });
        at = next;
    }
    repeats
}

// How many of `texts`, from the first one on, repeat themselves; `None` when they do not, or too seldom.
fn repeated_lines(texts: &[String]) -> Option<usize> {
    [SAME_LINE, TWO_IN_TURN]
        .into_iter()
        .find_map(|(apart, least)| {
            let again = texts
                .iter()
                .zip(texts.iter().skip(apart))
                .take_while(|(text, later)| !text.is_empty() && text == later)
                .count();
            let lines = again + apart;
            (least <= lines).then_some(lines)
        })
}

fn compared(text: &str) -> String {
    text.chars()
        .filter(|sign| sign.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_without_a_clock(lines: &[Spoken]) -> bool {
    lines
        .chunk_by(|line, next| {
            lasts_its_second(line)
                && lasts_its_second(next)
                && next.from.abs_diff(line.until) <= ON_END
        })
        .any(|on_end| LINES_WITHOUT_A_CLOCK <= on_end.len())
}

fn leaves_talk_out(line: &Spoken) -> bool {
    let needed = rows::time_to_say(slice::from_ref(&line.text));
    LONG_LINE.max(TIMES_ITS_NEED * needed) < length(line)
}

fn without_the_unsaid<'sound>(lines: Vec<Spoken>, repeats: Vec<Range<usize>>) -> Judged<'sound> {
    let unsaid: Vec<Range<usize>> = repeats
        .into_iter()
        .filter(|repeat| !is_said(&lines[repeat.clone()]))
        .collect();
    let left_out = unsaid
        .iter()
        .map(|repeat| lines[repeat.start].from..lines[repeat.end - 1].until)
        .collect();
    let lines = lines
        .into_iter()
        .enumerate()
        .filter(|(at, _line)| !unsaid.iter().any(|repeat| repeat.contains(at)))
        .map(|(_at, line)| line)
        .collect();
    Judged::Heard { lines, left_out }
}

// A refrain, or somebody who says a thing again and again, has times of its own.
fn is_said(repeat: &[Spoken]) -> bool {
    let with_their_own_time = repeat.iter().filter(|line| has_its_own_time(line)).count();
    repeat.len() <= 2 * with_their_own_time
}

fn has_its_own_time(line: &Spoken) -> bool {
    let characters: Duration = line
        .text
        .chars()
        .map(|_character| Duration::from_secs(1))
        .sum();
    !lasts_its_second(line) && characters / MOST_CHARS_A_SECOND <= length(line)
}

fn lasts_its_second(line: &Spoken) -> bool {
    ITS_SECOND.contains(&length(line))
}

const fn length(line: &Spoken) -> Duration {
    line.until.saturating_sub(line.from)
}

#[cfg(test)]
mod test;
