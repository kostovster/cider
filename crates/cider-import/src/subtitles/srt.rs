//! Reads a `.srt` text into cues.

use std::time::Duration;

use super::rows::{At, Cue};

#[cfg(test)]
mod test;

const BYTE_ORDER_MARK: char = '\u{feff}';
const ARROW: &str = "-->";
const PART_MARK: char = ':';
const FRACTION_MARKS: [char; 2] = [',', '.'];
const MILLIS_DIGITS: usize = 3;
const SECONDS_A_MINUTE: u64 = 60;
const SECONDS_AN_HOUR: u64 = 60 * SECONDS_A_MINUTE;

/// The cues of `text` in its order, numbered or not; a block without two times
/// that read is passed over.
pub fn read(text: &str) -> Vec<Cue> {
    let lines: Vec<&str> = text
        .trim_start_matches(BYTE_ORDER_MARK)
        .lines()
        .map(str::trim)
        .collect();
    lines
        .split(|line| line.is_empty())
        .filter_map(cue_of)
        .collect()
}

fn cue_of(block: &[&str]) -> Option<Cue> {
    block.iter().enumerate().find_map(|(at, line)| {
        let (start, end) = line.split_once(ARROW)?;
        // A place on the screen can stand behind the end.
        let end = end.split_whitespace().next()?;
        Some(Cue {
            start: time_of(start.trim())?,
            end: time_of(end)?,
            lines: block
                .iter()
                .skip(at + 1)
                .map(|line| (*line).to_owned())
                .collect(),
        })
    })
}

// `hours:minutes:seconds,milliseconds`, the hours of any number of digits.
fn time_of(text: &str) -> Option<At> {
    let (whole, millis) = text.split_once(FRACTION_MARKS)?;
    let mut parts = whole.split(PART_MARK).map(|part| part.parse::<u32>().ok());
    let (hours, minutes, seconds) = (parts.next()??, parts.next()??, parts.next()??);
    let millis = Some(millis).filter(|digits| digits.len() == MILLIS_DIGITS)?;
    let from_start = Duration::from_secs(
        u64::from(hours) * SECONDS_AN_HOUR
            + u64::from(minutes) * SECONDS_A_MINUTE
            + u64::from(seconds),
    ) + Duration::from_millis(millis.parse::<u16>().ok()?.into());
    At::try_from(from_start)
        .ok()
        .filter(|_time| parts.next().is_none())
}
