//! The numbered rows of one video, with their times.

use std::fmt::{self, Display};
use std::iter;
use std::num::TryFromIntError;
use std::time::Duration;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[cfg(test)]
mod test;

// How a row's lines stand together in one text: as a request shows them, and while they are read.
const SHOWN_BREAK: &str = " / ";
const LINE_END: &str = "\n";
const SPEAKER_DASH: char = '-';
const NAME_END: char = ':';
const SONG_MARK: char = '♪';
// Both ends of what is no text at all, and of a sound or a remark.
const TAGS: [(char, char); 2] = [('<', '>'), ('{', '}')];
const SOUNDS: [(char, char); 2] = [('[', ']'), ('(', ')')];
const NAME_MIN_CHARS: usize = 3;
// `MAN 2 ON PIER` and four people at once have four; what is longer is a sentence in capitals.
const NAME_MOST_WORDS: usize = 5;
const NAME_PUNCTUATION: [char; 7] = [' ', '.', '\'', '’', '-', '&', ','];
// What stands in small letters in a name in capitals: `McVALE`.
const NAME_PREFIXES: [&str; 2] = ["Mc", "Mac"];
const MOST_SPEAKERS: usize = 4;
// A film has one to three thousand. A track made to hold hundreds of thousands would take the models for days.
const MOST_ROWS: usize = 20_000;

// What a heard row needs before its end: this many characters a second and a moment more, within limits.
const HEARD_CHARS_PER_SECOND: u32 = 13;
const HEARD_MOMENT: Duration = Duration::from_millis(400);
const HEARD_SHORTEST: Duration = Duration::from_secs(1);
const HEARD_LONGEST: Duration = Duration::from_secs(7);
// What a heard row lasts at least once its start was moved.
const HEARD_REST: Duration = Duration::from_millis(200);

// A translation runs longer than its English.
const LINGER: Duration = Duration::from_millis(1_500);
// Two frames, so that a change of row is seen.
const GAP: Duration = Duration::from_millis(80);

/// A time from the start of the video, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct At(u32);

impl At {
    // The start of the video when `by` reaches past it.
    fn earlier(self, by: Duration) -> Self {
        Self(u32::try_from(by.as_millis()).map_or(0, |by| self.0.saturating_sub(by)))
    }
}

impl From<At> for Duration {
    fn from(at: At) -> Self {
        Self::from_millis(at.0.into())
    }
}

/// Cut to whole milliseconds; past 49 days there is no such time.
impl TryFrom<Duration> for At {
    type Error = TryFromIntError;

    fn try_from(from_start: Duration) -> Result<Self, Self::Error> {
        u32::try_from(from_start.as_millis()).map(Self)
    }
}

/// A subtitle as it was found, line by line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cue {
    pub start: At,
    pub end: At,
    pub lines: Vec<String>,
}

/// Where the text of a video's cues comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Somebody wrote it, with the times.
    Written,
    /// A listening model wrote it down: the ends are right, the starts can be
    /// too early.
    Heard,
}

/// One subtitle of a video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    start: At,
    end: At,
    lines: Vec<String>,
    said: Vec<String>,
}

impl Row {
    fn from_cue(cue: Cue, origin: Origin) -> Option<Self> {
        let Cue { start, end, lines } = cue;
        let lines: Vec<String> = lines
            .iter()
            .map(|line| folded(&without_all(line, TAGS)))
            .filter(|line| !line.is_empty())
            .collect();
        (start < end && !lines.is_empty()).then(|| {
            let said = said(&lines);
            let start = match origin {
                Origin::Written => start,
                Origin::Heard => start.max(end.earlier(time_to_say(&said))),
            };
            Self {
                start,
                end,
                lines,
                said,
            }
        })
    }

    #[must_use]
    pub const fn start(&self) -> At {
        self.start
    }

    #[must_use]
    pub const fn end(&self) -> At {
        self.end
    }

    /// The text as it is shown, sounds and speaker names included; at least one
    /// line, none empty.
    #[must_use]
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// What each speaker says, in their order, without sounds and speaker
    /// names: at most four texts, each holding a letter or a digit, and none in
    /// a row in which nothing is said.
    #[must_use]
    pub fn said(&self) -> &[String] {
        &self.said
    }

    /// The lines as one text, parted by ` / `.
    #[must_use]
    pub fn written(&self) -> String {
        self.lines.join(SHOWN_BREAK)
    }

    const fn stored(&self) -> (At, At, &Vec<String>, &Vec<String>) {
        (self.start, self.end, &self.lines, &self.said)
    }

    // Lets the row that starts at `before` stand for its second, as far as this one keeps a second itself.
    fn give_way(&mut self, before: At, next: Option<At>) {
        let start = (Duration::from(before) + HEARD_SHORTEST + GAP)
            .min(lingering(self.end, next).saturating_sub(HEARD_SHORTEST));
        // Only a row at the very end of the 49 days a time can name has nowhere to go.
        if let (Ok(start), Ok(end)) = (At::try_from(start), At::try_from(start + HEARD_REST))
            && self.start < start
        {
            self.start = start;
            self.end = self.end.max(end);
        }
    }
}

/// The place of a row in its video, counted from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RowNumber(u32);

impl Display for RowNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A row in which something is said, and when the next such row starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpokenRow<'rows> {
    number: RowNumber,
    row: &'rows Row,
    next: Option<At>,
}

impl<'rows> SpokenRow<'rows> {
    #[must_use]
    pub const fn number(self) -> RowNumber {
        self.number
    }

    #[must_use]
    pub const fn row(self) -> &'rows Row {
        self.row
    }

    /// When the next row in which something is said starts; [`None`] for the
    /// last one.
    #[must_use]
    pub const fn next_start(self) -> Option<At> {
        self.next
    }
}

/// Why the cues of a video make no rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NoRows {
    #[error("the English of the video holds no spoken line")]
    Silent,
    #[error("the English of the video has more than {MOST_ROWS} rows, so it is no subtitle")]
    TooMany,
}

/// The rows of one video in the order of time, at most 20,000 and at least one
/// of them spoken.
///
/// # Wire format
/// `[[start, end, [line, …], [said, …]], …]`, the times in milliseconds. A
/// text that is not exactly what some rows are written as does not decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rows(Vec<Row>);

impl Rows {
    /// The rows of `cues`, which can come in any order.
    ///
    /// Tags leave the lines. A cue without a line of text, or whose end is not
    /// after its start, makes no row. A row that was [heard](Origin::Heard)
    /// starts only as long before its end as its text needs, and later still
    /// where the one before it would stand for less than a second.
    ///
    /// # Errors
    /// [`NoRows`] when nothing is said in the cues or there are too many.
    pub fn try_new(cues: Vec<Cue>, origin: Origin) -> Result<Self, NoRows> {
        if MOST_ROWS < cues.len() {
            return Err(NoRows::TooMany);
        }
        let mut rows: Vec<Row> = cues
            .into_iter()
            .filter_map(|cue| Row::from_cue(cue, origin))
            .collect();
        rows.sort_by_key(Row::start);
        if matches!(origin, Origin::Heard) {
            space_out(&mut rows);
            // A row in which nothing is said stays, and one that moved can start after it now.
            rows.sort_by_key(Row::start);
        }
        rows.iter()
            .any(|row| !row.said.is_empty())
            .then_some(Self(rows))
            .ok_or(NoRows::Silent)
    }

    /// Every row, those in which nothing is said included.
    #[must_use]
    pub fn all(&self) -> &[Row] {
        &self.0
    }

    /// The rows in which something is said, each with its place among
    /// [all](Self::all).
    pub fn spoken(&self) -> impl Iterator<Item = SpokenRow<'_>> + use<'_> {
        let spoken = self
            .numbered()
            .filter(|(_number, row)| !row.said.is_empty());
        let next_starts = spoken
            .clone()
            .skip(1)
            .map(|(_number, row)| Some(row.start))
            .chain(iter::once(None));
        spoken
            .zip(next_starts)
            .map(|((number, row), next)| SpokenRow { number, row, next })
    }

    pub(super) fn numbered(&self) -> impl Iterator<Item = (RowNumber, &Row)> + Clone + use<'_> {
        (1..).map(RowNumber).zip(self.all())
    }
}

impl Serialize for Rows {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_seq(self.0.iter().map(Row::stored))
    }
}

impl<'de> Deserialize<'de> for Rows {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let stored: Vec<(At, At, Vec<String>, Vec<String>)> = Vec::deserialize(deserializer)?;
        let cues = stored
            .iter()
            .map(|(start, end, lines, _said)| Cue {
                start: *start,
                end: *end,
                lines: lines.clone(),
            })
            .collect();
        // A row the rules would change or drop today would move the numbers of all after it, and a translation at hand
        // belongs to what was said by the rules it was made under.
        Self::try_new(cues, Origin::Written)
            .ok()
            .filter(|rows| {
                rows.0.iter().map(Row::stored).eq(stored
                    .iter()
                    .map(|(start, end, lines, said)| (*start, *end, lines, said)))
            })
            .ok_or_else(|| D::Error::custom("the stored rows are not the rows of a video"))
    }
}

struct SpokenLine {
    begins_a_speaker: bool,
    text: String,
}

impl SpokenLine {
    fn read(line: &str) -> Self {
        let line = line.trim();
        // A colon here stood behind a sound, before a name or after it.
        let text = line.trim_start_matches([SPEAKER_DASH, NAME_END, ' ']);
        Self {
            begins_a_speaker: line.starts_with(SPEAKER_DASH),
            text: folded(without_name(text).trim_start_matches([NAME_END, ' '])),
        }
    }
}

// The lines stay apart while the sounds go, since one sound can run over two of them.
fn said(lines: &[String]) -> Vec<String> {
    let text = without_songs(&without_all(&lines.join(LINE_END), SOUNDS));
    let lines: Vec<SpokenLine> = text.split(LINE_END).map(SpokenLine::read).collect();
    let several = 1 < lines.iter().filter(|line| line.begins_a_speaker).count();
    let speakers = lines
        .chunk_by(|_line, next| !(several && next.begins_a_speaker))
        .map(|lines| joined(lines.iter().map(|line| line.text.as_str())))
        .filter(|text| text.chars().any(char::is_alphanumeric))
        .collect();
    at_most_four(speakers)
}

fn at_most_four(mut speakers: Vec<String>) -> Vec<String> {
    if MOST_SPEAKERS < speakers.len() {
        let rest = speakers.split_off(MOST_SPEAKERS - 1);
        speakers.push(joined(rest.iter().map(String::as_str)));
    }
    speakers
}

fn joined<'text, T>(texts: T) -> String
where
    T: Iterator<Item = &'text str>,
{
    texts
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn without_all<const PAIRS: usize>(text: &str, pairs: [(char, char); PAIRS]) -> String {
    pairs
        .into_iter()
        .fold(text.to_owned(), |text, pair| without(&text, pair))
}

// Everything from an opening sign to its closing one goes but the ends of lines; a sign without its other end is text.
pub fn without(text: &str, (opening, closing): (char, char)) -> String {
    text.split_inclusive(closing)
        .flat_map(|part| {
            let (kept, gone) = part
                .strip_suffix(closing)
                .and_then(|part| part.split_once(opening))
                .unwrap_or((part, ""));
            kept.chars()
                .chain(gone.chars().filter(|sign| LINE_END.contains(*sign)))
        })
        .collect()
}

// A song without its second mark runs to the end.
fn without_songs(text: &str) -> String {
    text.split(SONG_MARK)
        .enumerate()
        .flat_map(|(at, part)| {
            let sung = at % 2 == 1;
            part.chars()
                .filter(move |sign| !sung || LINE_END.contains(*sign))
        })
        .collect()
}

fn without_name(text: &str) -> &str {
    text.split_once(NAME_END)
        .filter(|(name, rest)| is_speaker_name(name) && !is_time(name, rest))
        .map_or(text, |(_name, rest)| rest)
}

fn is_speaker_name(name: &str) -> bool {
    name.starts_with(char::is_uppercase)
        && name.split(NAME_PUNCTUATION).all(is_in_capitals)
        && NAME_MIN_CHARS <= name.chars().count()
        && name.split_whitespace().count() <= NAME_MOST_WORDS
}

fn is_in_capitals(word: &str) -> bool {
    NAME_PREFIXES
        .iter()
        .find_map(|prefix| word.strip_prefix(prefix))
        .filter(|rest| rest.starts_with(char::is_uppercase))
        .unwrap_or(word)
        .chars()
        .all(|sign| sign.is_uppercase() || sign.is_ascii_digit())
}

// `AT 9` and `30` around a colon.
fn is_time(before: &str, after: &str) -> bool {
    let is_digit = |sign: char| sign.is_ascii_digit();
    before.ends_with(is_digit) && after.starts_with(is_digit)
}

pub fn folded(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How long a row can stay past its `end`: a little, where the `next` one
/// leaves the time. It lies before `end` when the next one starts by then.
pub fn lingering(end: At, next: Option<At>) -> Duration {
    let lingering = Duration::from(end) + LINGER;
    next.map_or(lingering, |next| {
        lingering.min(Duration::from(next).saturating_sub(GAP))
    })
}

// Goes over the spoken rows in the order of time: a listening model cuts short answers into rows of a third of a second.
fn space_out(rows: &mut [Row]) {
    let mut spoken = rows
        .iter_mut()
        .filter(|row| !row.said.is_empty())
        .peekable();
    let mut before = None;
    while let Some(row) = spoken.next() {
        if let Some(before) = before {
            row.give_way(before, spoken.peek().map(|next| next.start));
        }
        before = Some(row.start);
    }
}

pub(super) fn time_to_say(said: &[String]) -> Duration {
    let characters = said
        .iter()
        .flat_map(|text| text.chars())
        .map(|_character| Duration::from_secs(1))
        .sum::<Duration>();
    (characters / HEARD_CHARS_PER_SECOND + HEARD_MOMENT).clamp(HEARD_SHORTEST, HEARD_LONGEST)
}
