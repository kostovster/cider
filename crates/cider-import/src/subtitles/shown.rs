//! The text of a `.srt` file cider writes, and how long each row stays.

use std::time::Duration;

use super::rows::{At, SpokenRow};

#[cfg(test)]
mod test;

// The usual limit for one subtitle.
const LONGEST: Duration = Duration::from_secs(7);
// A translation runs longer than its English.
const LINGER: Duration = Duration::from_millis(1_500);
// Two frames, so that a change of row is seen.
const GAP: Duration = Duration::from_millis(80);
/// The most characters in one line.
const LINE: usize = 42;
/// The most characters in the two lines of a row.
pub const TWO_LINES: usize = 2 * LINE;
const LEAST_ROOM: usize = 16;
// Characters a second, the pace the trial was judged at.
const PACE: u32 = 22;
const LINE_BREAK: &str = "\n";
const SPEAKER: &str = "- ";
/// The signs after which a sentence is best broken.
pub const PAUSES: [char; 7] = [',', '.', ';', ':', '!', '?', '…'];
// A break after one is worth this many characters of difference between the two lines.
const PAUSE_WORTH: usize = 6;

const MILLIS_A_SECOND: u128 = 1_000;
const MILLIS_A_MINUTE: u128 = 60 * MILLIS_A_SECOND;
const MILLIS_AN_HOUR: u128 = 60 * MILLIS_A_MINUTE;

impl SpokenRow<'_> {
    /// When the row leaves the screen: a little after its end where the next
    /// one leaves the time, and never later than seven seconds after its start.
    pub fn until(self) -> At {
        let start = Duration::from(self.row().start());
        let end = Duration::from(self.row().end());
        let lingering = end + LINGER;
        let before_next = self
            .next_start()
            .map_or(lingering, |next| Duration::from(next).saturating_sub(GAP));
        let until = end.max(lingering.min(before_next)).min(start + LONGEST);
        // Only a row at the very end of the 49 days a time can name has none for its last moment.
        At::try_from(until).unwrap_or_else(|_past_every_time| self.row().end())
    }

    /// The characters a viewer can read while the row stays.
    pub fn room(self) -> usize {
        let stays = Duration::from(self.until()).abs_diff(self.row().start().into());
        // A second for each character.
        let characters = stays * PACE;
        usize::try_from(characters.as_secs())
            .map_or(TWO_LINES, |room| room.clamp(LEAST_ROOM, TWO_LINES))
    }
}

/// One subtitle as it goes into the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub start: At,
    pub end: At,
    pub text: String,
}

impl Shown {
    /// `row` with what each of its speakers says; [`None`] when that is
    /// nothing.
    pub fn of<T>(row: SpokenRow<'_>, voices: &[T]) -> Option<Self>
    where
        T: AsRef<str>,
    {
        let text = match voices {
            [voice] => two_lines(voice.as_ref()),
            voices => voices
                .iter()
                .map(AsRef::as_ref)
                .filter(|voice| !voice.is_empty())
                .map(|voice| format!("{SPEAKER}{voice}"))
                .collect::<Vec<_>>()
                .join(LINE_BREAK),
        };
        (!text.is_empty()).then(|| Self {
            start: row.row().start(),
            end: row.until(),
            text,
        })
    }
}

/// The text of a `.srt` file with these subtitles, numbered from 1.
pub fn write(subtitles: &[Shown]) -> String {
    (1..)
        .zip(subtitles)
        .map(|(number, shown): (u32, &Shown)| {
            format!(
                "{number}\n{} --> {}\n{}\n",
                time(shown.start),
                time(shown.end),
                shown.text
            )
        })
        .collect::<Vec<_>>()
        .join(LINE_BREAK)
}

fn time(at: At) -> String {
    let millis = Duration::from(at).as_millis();
    format!(
        "{:02}:{:02}:{:02},{:03}",
        millis / MILLIS_AN_HOUR,
        millis % MILLIS_AN_HOUR / MILLIS_A_MINUTE,
        millis % MILLIS_A_MINUTE / MILLIS_A_SECOND,
        millis % MILLIS_A_SECOND,
    )
}

fn two_lines(text: &str) -> String {
    if text.chars().count() <= LINE {
        return text.to_owned();
    }
    text.match_indices(' ')
        .map(|(at, blank)| (&text[..at], &text[at + blank.len()..]))
        .min_by_key(|(first, second)| {
            let uneven = first.chars().count().abs_diff(second.chars().count());
            uneven
                + if first.ends_with(PAUSES) {
                    0
                } else {
                    PAUSE_WORTH
                }
        })
        .map_or_else(
            || text.to_owned(),
            |(first, second)| format!("{first}{LINE_BREAK}{second}"),
        )
}
