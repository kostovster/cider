//! Best-effort title trimming shared by the release-name consumers and the
//! directory-aware [`crate::parse_library_name`] mode.

use crate::{MAX_INPUT_LEN, ParsedRelease, normalise, resolution, season_episode, source};

// A year leading a series name is its title (`1883`), never the year cut.
const LEADING_TITLE_WORDS: usize = 1;

/// Best-effort movie/album title from a `stem` (the name without its extension)
/// and the already-parsed `year`.
///
/// The title is everything before
/// the year token. With no year, the title is truncated at the first recognised
/// quality/source/resolution token. The
/// result is trimmed; an empty result means no title could be recovered, which
/// is also what a name longer than [`crate::parse`] accepts reads as.
#[must_use]
pub fn title_of(stem: &str, parsed: &ParsedRelease) -> String {
    if MAX_INPUT_LEN < stem.len() {
        return String::new();
    }
    let words = normalise_words(stem);
    let mut cut = parsed
        .year
        .and_then(|year| position_of_year(&words, year))
        .or_else(|| first_tag_position(&words))
        .unwrap_or(words.len());
    while cut > 0 && is_separator_token(&words[cut - 1]) {
        cut -= 1;
    }
    words[..cut].join(" ").trim().to_owned()
}

/// Best-effort series title from a `stem`: the words before the season/episode
/// marker, or before a `Complete Series` one.
///
/// A year after the first word and
/// before the marker (`Series.2024.S01E01`) is also a cut point, so a series
/// titled as a year (`1883`, `1883 (2021)`) keeps it; of two years in a row the
/// cut is the second (`Blade Runner 2099 (2026)` → `Blade Runner 2099`). A name
/// longer than [`crate::parse`] accepts reads as empty, no title recovered.
#[must_use]
pub fn series_title_of(stem: &str) -> String {
    if MAX_INPUT_LEN < stem.len() {
        return String::new();
    }
    let words = normalise_words(stem);
    let marker = marker_position(&words);
    join_before(&words, year_cut(&words, marker).unwrap_or(marker))
}

/// Best-effort series name from a `stem`: every word before the season/episode
/// marker, or before a `Complete Series` one.
///
/// That is the series title plus whatever qualifier the uploader wrote beside
/// it (`Doctor.Who.2005.S01E01` → `Doctor Who 2005`, `The.Office.US.S01E01` →
/// `The Office US`). A year after the marker is an air year and falls outside the run.
/// A name with no marker
/// is returned whole. A name longer than [`crate::parse`] accepts reads as
/// empty, since the caller hands in indexer-supplied titles.
#[must_use]
pub fn series_name_of(stem: &str) -> String {
    if MAX_INPUT_LEN < stem.len() {
        return String::new();
    }
    let words = normalise_words(stem);
    join_before(&words, marker_position(&words))
}

/// The year [`series_title_of`] ends a TV release's title at, if any.
///
/// That is the year written between the series title and the season marker
/// (`Doctor.Who.2005.S01E01` → 2005), bracket-tolerant — the year that tells
/// same-titled series apart — and [`None`] when the title runs straight into the
/// marker. A year after the marker is an air year and is never returned, and a
/// name longer than [`crate::parse`] accepts yields [`None`].
#[must_use]
pub fn series_year_of(stem: &str) -> Option<u16> {
    if MAX_INPUT_LEN < stem.len() {
        return None;
    }
    let words = normalise_words(stem);
    year_cut(&words, marker_position(&words))
        .and_then(|at| strip_year_brackets(&words[at]).parse().ok())
}

// Of two years in a row the first is the title's own (`Blade Runner 2099 (2026)`), so the cut is the last of the first run.
fn year_cut(words: &[String], marker: usize) -> Option<usize> {
    words[..marker]
        .iter()
        .enumerate()
        .skip(LEADING_TITLE_WORDS)
        .find_map(|(at, word)| is_four_digit_year(word).then_some(at))
        .map(|first| {
            let years_after_first = words[first + 1..marker]
                .iter()
                .take_while(|word| is_four_digit_year(word))
                .count();
            first + years_after_first
        })
}

/// Index of the token in `tokens` at which the release's tags begin, or [`None`]
/// when no token ends its title.
///
/// The tags begin at the first token equal to the parsed `year` (brackets and
/// commas aside), else at the first resolution or source token. When a
/// season/episode marker follows that year, they begin at the first
/// resolution or source token after the marker, or at the year when none
/// follows it.
#[must_use]
pub fn tag_onset(tokens: &[String], year: Option<u16>) -> Option<usize> {
    year.and_then(|year| year_token_position(tokens, year))
        .map(|year_at| quality_tag_after_season_marker(tokens, year_at).unwrap_or(year_at))
        .or_else(|| quality_tag_position(tokens, 0))
}

fn marker_position(words: &[String]) -> usize {
    words
        .iter()
        .enumerate()
        .position(|(index, word)| {
            is_season_marker(word, words.get(index + 1).map(String::as_str))
                || season_episode::opens_complete_series(words, index)
        })
        .unwrap_or(words.len())
}

fn join_before(words: &[String], cut: usize) -> String {
    let mut cut = cut;
    while cut > 0 && is_separator_token(&words[cut - 1]) {
        cut -= 1;
    }
    words[..cut].join(" ").trim().to_owned()
}

/// Whether `word` is a lone separator token — non-empty and made up solely of
/// separator punctuation (ASCII `-`, en dash `–`, em dash `—`, or `:`). A
/// plex-style name puts such a token between the title and the year or season
/// marker, where it survives the title cut and must be stripped.
pub fn is_separator_token(word: &str) -> bool {
    !word.is_empty()
        && word
            .chars()
            .all(|c| matches!(c, '-' | '\u{2013}' | '\u{2014}' | ':'))
}

/// Split a stem into words the way the parser's normaliser does: dots and
/// underscores become spaces, runs of whitespace collapse, and a glued quality
/// tag splits off, so the year cut can land on a glued `[2001]`.
pub fn normalise_words(stem: &str) -> Vec<String> {
    stem.chars()
        .map(|ch| if ch == '.' || ch == '_' { ' ' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .fold(Vec::new(), normalise::push_token)
}

// A scene name carries the year bare, so this is a no-op there; a library folder pins the year in brackets.
fn strip_year_brackets(word: &str) -> &str {
    word.trim_matches(|c| matches!(c, '(' | ')' | '[' | ']'))
}

fn position_of_year(words: &[String], year: u16) -> Option<usize> {
    let needle = year.to_string();
    words
        .iter()
        .position(|word| strip_year_brackets(word) == needle)
}

/// Index of the first word that is a recognised quality/source/resolution tag —
/// the boundary between the title and the scene metadata when no year is present.
/// Re-parsing each single word is cheap and reuses the parser's own vocabulary so
/// this never drifts from what the parser recognises.
pub fn first_tag_position(words: &[String]) -> Option<usize> {
    words.iter().position(|word| {
        let parsed = crate::parse(word);
        parsed.resolution.is_some() || parsed.source.is_some()
    })
}

fn year_token_position(tokens: &[String], year: u16) -> Option<usize> {
    let needle = year.to_string();
    tokens
        .iter()
        .position(|token| normalise::trim_bracket_edges(token) == needle)
}

fn quality_tag_after_season_marker(tokens: &[String], year_at: usize) -> Option<usize> {
    (year_at + 1..tokens.len())
        .find(|&index| is_season_marker(&tokens[index], tokens.get(index + 1).map(String::as_str)))
        .and_then(|marker_at| quality_tag_position(tokens, marker_at + 1))
}

fn quality_tag_position(tokens: &[String], from: usize) -> Option<usize> {
    tokens
        .iter()
        .enumerate()
        .skip(from)
        .find(|(_, token)| {
            resolution::match_token(token).is_some() || source::match_at(token, None).is_some()
        })
        .map(|(index, _)| index)
}

// Never a bare `Season`, see [`season_episode::opens_word_marker`].
fn is_season_marker(word: &str, next: Option<&str>) -> bool {
    opens_with_season_digit(word) || season_episode::opens_word_marker(word, next)
}

fn opens_with_season_digit(word: &str) -> bool {
    let mut chars = word.chars();
    chars
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case(&'s'))
        && chars.next().is_some_and(|second| second.is_ascii_digit())
}

fn is_four_digit_year(word: &str) -> bool {
    let bare = strip_year_brackets(word);
    bare.len() == 4 && bare.chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod test;
