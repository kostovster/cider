//! A translated sentence over the rows it came from.

use std::iter;
use std::time::Duration;

use cider_core::SubtitleLanguage;

use crate::subtitles::rows::SpokenRow;
use crate::subtitles::shown;

use super::checks;

// What a row is to get of a sentence: by the length of its English and by its time.
const BY_LENGTH: f64 = 0.6;
const BY_TIME: f64 = 0.4;
const SHORTEST: Duration = Duration::from_millis(500);

// What speaks against a division.
const UNFIT: f64 = 6.0;
const OVER_TWO_LINES: f64 = 1.0;
const BEFORE_A_JOINING_WORD: f64 = 0.08;
const INSIDE_A_PHRASE: f64 = 0.35;
const AFTER_A_SHORT_WORD: f64 = 0.15;
const SHORT_WORD: usize = 4;
// Shorter than this, a word before a joining one belongs to it.
const FULL_WORD: usize = 3;
const TWO_LINES: f64 = 84.0;
const QUOTES: [char; 2] = ['„', '"'];

const JOINING_SPANISH: &[&str] = &[
    "que", "y", "o", "pero", "porque", "cuando", "si", "como", "para", "donde", "quien", "antes",
    "después", "sin",
];
const JOINING_GERMAN: &[&str] = &[
    "dass", "und", "oder", "aber", "weil", "wenn", "als", "wie", "um", "der", "die", "das", "wo",
    "bevor", "nachdem", "ohne", "denn",
];
const JOINING_BULGARIAN: &[&str] = &[
    "че",
    "който",
    "която",
    "което",
    "които",
    "чийто",
    "да",
    "за",
    "и",
    "или",
    "но",
    "а",
    "ако",
    "когато",
    "докато",
    "защото",
    "като",
    "където",
    "преди",
    "след",
    "без",
];

/// `text` in one part per row, in their order: by the length and the time of
/// each row, best cut after a comma or before a joining word. With fewer words
/// than rows the first one gets them all.
pub fn over(text: &str, rows: &[SpokenRow<'_>], language: SubtitleLanguage) -> Vec<String> {
    let sentence = Sentence::new(text, language);
    let ends = sentence
        .best_ends(&wanted_shares(rows))
        .unwrap_or_else(|| vec![sentence.words.len()]);
    let mut parts: Vec<String> = iter::once(0)
        .chain(ends.iter().copied())
        .zip(ends.iter().copied())
        .map(|(from, end)| sentence.words[from..end].join(" "))
        .collect();
    parts.resize(rows.len(), String::new());
    parts
}

fn wanted_shares(rows: &[SpokenRow<'_>]) -> Vec<f64> {
    let lengths: Vec<f64> = rows
        .iter()
        .map(|row| {
            row.row()
                .said()
                .iter()
                .map(|said| checks::length(said))
                .sum()
        })
        .collect();
    let times: Vec<f64> = rows
        .iter()
        .map(|row| {
            Duration::from(row.row().end())
                .abs_diff(row.row().start().into())
                .max(SHORTEST)
                .as_secs_f64()
        })
        .collect();
    let (all_lengths, all_times): (f64, f64) = (lengths.iter().sum(), times.iter().sum());
    lengths
        .iter()
        .zip(&times)
        .map(|(length, time)| BY_LENGTH * length / all_lengths + BY_TIME * time / all_times)
        .collect()
}

struct Sentence<'text> {
    words: Vec<&'text str>,
    // How long the text is up to each word, the blank before the word included; at last its whole length and one.
    starts: Vec<f64>,
    // What speaks against a cut before each word, and at last nothing against the end.
    cuts: Vec<f64>,
}

impl<'text> Sentence<'text> {
    fn new(text: &'text str, language: SubtitleLanguage) -> Self {
        let words: Vec<&str> = text.split_whitespace().collect();
        let starts = iter::once(0.0)
            .chain(words.iter().scan(0.0, |start, word| {
                *start += checks::length(word) + 1.0;
                Some(*start)
            }))
            .collect();
        let joining = joining_words(language);
        let cuts = iter::once(0.0)
            .chain(
                words
                    .iter()
                    .zip(words.iter().skip(1))
                    .map(|(before, after)| cost_of_cut(before, after, joining)),
            )
            .chain([0.0])
            .collect();
        Self {
            words,
            starts,
            cuts,
        }
    }

    // Where the parts of the cheapest division end; none when there are fewer words than parts.
    fn best_ends(&self, wanted: &[f64]) -> Option<Vec<usize>> {
        let all = self.words.len();
        // The cheapest way to divide the words from each one on, first over no part at all.
        let mut ways: Vec<Option<Way>> = vec![None; all];
        ways.push(Some(Way::default()));
        for wanted in wanted.iter().rev() {
            ways = (0..=all)
                .map(|from| {
                    ways.iter()
                        .enumerate()
                        .skip(from + 1)
                        .filter_map(|(end, rest)| rest.as_ref().map(|rest| (end, rest)))
                        .map(|(end, rest)| {
                            let cost = self.cost_of_part(from, end, *wanted) + rest.cost;
                            (cost, end, rest)
                        })
                        .min_by(|(one, ..), (other, ..)| one.total_cmp(other))
                        .map(|(cost, end, rest)| Way {
                            cost,
                            ends: iter::once(end).chain(rest.ends.iter().copied()).collect(),
                        })
                })
                .collect();
        }
        ways.swap_remove(0).map(|way| way.ends)
    }

    // What speaks against a part of the words, the cut behind it included.
    fn cost_of_part(&self, from: usize, end: usize, wanted: f64) -> f64 {
        let length = self.length_of(from, end);
        let unfit = UNFIT * (length / self.length_of(0, self.words.len()) - wanted).powi(2);
        let too_long = if TWO_LINES < length {
            OVER_TWO_LINES
        } else {
            0.0
        };
        unfit + too_long + self.cuts[end]
    }

    fn length_of(&self, from: usize, end: usize) -> f64 {
        self.starts[end] - self.starts[from] - 1.0
    }
}

#[derive(Clone, Default)]
struct Way {
    cost: f64,
    ends: Vec<usize>,
}

// What speaks against a cut between two words.
fn cost_of_cut(before: &str, after: &str, joining: &[&str]) -> f64 {
    let length = before.chars().count();
    let after = after.to_lowercase();
    if before.ends_with(shown::PAUSES) {
        0.0
    } else if FULL_WORD <= length && joining.contains(&after.trim_matches(QUOTES)) {
        BEFORE_A_JOINING_WORD
    } else if length <= SHORT_WORD {
        INSIDE_A_PHRASE + AFTER_A_SHORT_WORD
    } else {
        INSIDE_A_PHRASE
    }
}

const fn joining_words(language: SubtitleLanguage) -> &'static [&'static str] {
    match language {
        SubtitleLanguage::English => &[],
        SubtitleLanguage::Spanish => JOINING_SPANISH,
        SubtitleLanguage::German => JOINING_GERMAN,
        SubtitleLanguage::Bulgarian => JOINING_BULGARIAN,
    }
}

#[cfg(test)]
mod test {
    use proptest::collection::vec;
    use proptest::prelude::{prop_assert, prop_assert_eq, proptest};
    use proptest::sample::select;

    use cider_core::SubtitleLanguage;

    use crate::subtitles::translate::scripted;

    use super::over;

    proptest! {
        #[test]
        fn dividing_loses_no_word(
            words in vec("[a-zа-я]{1,12}[,.]?", 1..20),
            english in vec("[a-z]{1,30}", 1..=4),
            language in select(SubtitleLanguage::ALL.to_vec()),
        ) {
            let english: Vec<&str> = english.iter().map(String::as_str).collect();
            let rows = scripted::rows(&english);
            let rows: Vec<_> = rows.spoken().collect();
            let text = words.join(" ");
            let parts = over(&text, &rows, language);
            prop_assert_eq!(rows.len(), parts.len());
            let joined = parts.join(" ");
            prop_assert_eq!(text, joined.trim_end());
            prop_assert!(
                words.len() < rows.len() || parts.iter().all(|part| !part.is_empty()),
                "a row stays empty: {:?}",
                parts,
            );
        }
    }
}
