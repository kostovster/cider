use std::ops::RangeInclusive;

use crate::ReleaseType;
use crate::title_agreement;

use super::{PREFIX_SAFE_TITLE_TOKENS, WORD_SEPARATOR};

// The parser refuses the same length (`cider_parser::parse`), which the TV rule inherits through `series_name_of`, so an indexer-supplied name cannot make either rule fold an unbounded string.
const MAX_RELEASE_NAME_BYTES: usize = 4 * 1024;

const QUALIFIER_BRACKETS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];

const SCENE_GROUP_SEPARATOR: char = '-';

const ALBUM_FORMAT_TOKENS: &[&str] = &[
    "flac", "mp3", "aac", "alac", "ape", "wv", "wavpack", "wav", "aiff", "ogg", "opus", "vorbis",
    "m4a", "wma", "dsd", "dsf", "dff", "mqa", "lossless", "lossy",
];

const ALBUM_RATE_TOKENS: &[&str] = &[
    "kbps", "kbit", "khz", "bit", "vbr", "cbr", "abr", "v0", "v1", "v2", "hi", "res", "hires",
];

// A bare number is also how a numbered album is told apart (*Chicago 16*, *Now That's What I Call Music! 48*), so one counts as a qualifier only beside a format or rate token, and never straight after the title.
const ALBUM_RATE_NUMBERS: &[&str] = &[
    "16", "24", "32", "44", "48", "88", "96", "128", "160", "176", "192", "224", "256", "320",
    "352", "384",
];

// A word landing here only makes the rule more permissive, and for a magnet the name is the only check there is, so the list stays with what describes a copy.
const ALBUM_QUALIFIER_TOKENS: &[&str] = &[
    "hd",
    "hq",
    "quality",
    "cue",
    "log",
    "image",
    "img",
    "tracks",
    "rip",
    "eac",
    "xld",
    "scans",
    "artwork",
    "dl",
    "lp",
    "ep",
    "shm",
    "xrcd",
    "uhqcd",
    "mfsl",
    "bd",
    "hdtracks",
    "itunes",
    "amazon",
    "qobuz",
    "tidal",
    "deezer",
    "bandcamp",
    "7digital",
    "beatport",
    "spotify",
    "remaster",
    "remastered",
    "reissue",
    "repress",
    "press",
    "pressing",
    "deluxe",
    "super",
    "expanded",
    "edition",
    "anniversary",
    "special",
    "limited",
    "collectors",
    "collector",
    "bonus",
    "track",
    "version",
    "mono",
    "stereo",
    "original",
    "japan",
    "japanese",
    "jpn",
    "jp",
    "uk",
    "us",
    "eu",
    "import",
    "retail",
    "advance",
    "ost",
    "soundtrack",
    "digipak",
    "album",
    "music",
    "proper",
    "repack",
    "internal",
    "int",
    "readnfo",
    "dirfix",
    "nfofix",
    "real",
];

// Where a copy was taken from. `lp` and `ep` also say what a release is, so they stay among the plain qualifiers.
const ALBUM_SOURCE_TOKENS: &[&str] = &[
    "web", "webrip", "webflac", "cd", "cdda", "cdr", "vinyl", "vinylrip", "tape", "cassette",
    "sacd", "hdcd", "dvd", "dvda", "bluray", "sat", "dab", "fm", "dvb",
];

const READ_NFO: [&str; 2] = ["read", "nfo"];

// Two digits number a part or a volume (`PT2`, `VOL12`).
const CATALOGUE_MIN_DIGITS: usize = 3;

const CATALOGUE_MIN_LETTERS: usize = 2;

const CATALOGUE_MAX_SUFFIX: usize = 1;

const INTERNAL_MARK: &str = "int";

// `covers` is left out because a bracket says it far more often about the artwork scans.
const OTHER_RELEASE_TOKENS: &[&str] = &[
    "live",
    "demo",
    "demos",
    "remixes",
    "remixed",
    "instrumental",
    "instrumentals",
    "acoustic",
    "unplugged",
    "karaoke",
    "tribute",
    "bootleg",
    "singles",
    "sessions",
];

// Such a bracket, and every bracket after it, lists what that edition holds, so its [`OTHER_RELEASE_TOKENS`] refuse nothing.
const ALBUM_EDITION_TOKENS: &[&str] = &[
    "deluxe",
    "edition",
    "box",
    "set",
    "incl",
    "including",
    "bonus",
    "anniversary",
    "expanded",
    "remaster",
    "remastered",
    "immersion",
];

// The [`OTHER_RELEASE_TOKENS`] naming a live recording, which a live album's own release writes about itself (`Eric Clapton - Unplugged (Live)`).
const LIVE_RELEASE_TOKENS: &[&str] = &["live", "unplugged"];

// Words that make a library title a live album's when its release type does not say so (*Unplugged*, *Alive!*).
const LIVE_TITLE_TOKENS: &[&str] = &["unplugged", "alive"];

const ALBUM_RATE_UNITS: &[&str] = &["bit", "khz", "kbps", "k"];

const ALBUM_COUNT_UNITS: &[&str] = &["cd", "lp", "st", "nd", "rd", "th"];

const ALBUM_QUALIFIER_PREFIXES: &[&str] = &["cd", "disc", "dsd"];

// The sample rates whose decimal the fold splits off into a token of its own: `44.1` reads `44 1`, `88.2` reads `88 2`.
const SAMPLE_RATE_STEMS: &[&str] = &["44", "88", "176", "352"];

// Recorded music begins well after the first, and a four-digit number past the last is a title (*5150*), not a year.
const ALBUM_YEARS: RangeInclusive<u16> = 1900..=2099;

const RATE_JOINER: char = '@';

// The Catalan middle dot joins the letters around it, so `Col·lecció` and `Coŀlecció` (whose `ŀ` decomposes to `l·`) both read `colleccio`, the word a release name writes.
const MIDDLE_DOT: char = '\u{b7}';

/// An album as the music identity rule compares it: the credited artist, the
/// album title and its release type, as the library holds them.
#[derive(Debug, Clone, Copy)]
pub struct TitledAlbum<'album> {
    /// The library artist's name.
    pub artist: &'album str,
    /// The library album's title.
    pub title: &'album str,
    /// The library album's release type: a live album's own release may call
    /// itself live.
    pub release_type: ReleaseType,
}

/// Whether `release_name` names `album`, not another that shares its words.
///
/// With brackets dropped or read as words, it is artist then title, only years
/// before each, then only years, copy words (`flac`), one catalogue number
/// before a source or year, and a scene group behind these. A word for another
/// recording (`live`) refuses in the group or a bracket past the title, save an
/// edition's and any after it. Over 4 KiB, written or folded, it names none.
#[must_use]
pub fn release_names_the_album(album: TitledAlbum<'_>, release_name: &str) -> bool {
    // One character can fold to 18 (U+FDFA), so the folded length is bounded too, or a short name would cost the work of a long one.
    if MAX_RELEASE_NAME_BYTES < release_name.len()
        || MAX_RELEASE_NAME_BYTES < album_fold(release_name).len()
    {
        return false;
    }
    let runs = AlbumRuns::of(album);
    let group = scene_group(release_name);
    let catalogue_numbers = bare_catalogue_numbers(release_name);
    !runs.names_another_release(release_name, &group)
        && bracket_forms(release_name).iter().any(|name| {
            runs.residuals(name)
                .into_iter()
                .any(|residual| is_qualifier_run(residual, &group, &catalogue_numbers))
        })
}

struct AlbumRuns {
    artists: Vec<Vec<String>>,
    titles: Vec<Vec<String>>,
    owned: Vec<String>,
}

impl AlbumRuns {
    fn of(album: TitledAlbum<'_>) -> Self {
        let mut owned: Vec<String> = album_tokens(album.artist)
            .into_iter()
            .chain(album_tokens(album.title))
            .collect();
        let live = album.release_type == ReleaseType::Live
            || owned
                .iter()
                .any(|token| LIVE_TITLE_TOKENS.contains(&token.as_str()));
        if live {
            owned.extend(LIVE_RELEASE_TOKENS.iter().map(|&token| token.to_owned()));
        }
        Self {
            artists: name_forms(album.artist),
            titles: name_forms(album.title),
            owned,
        }
    }

    fn residuals<'name>(&self, name: &'name [String]) -> Vec<&'name [String]> {
        self.artists
            .iter()
            .flat_map(|artist| after_leading_years(name, artist))
            .flat_map(|after_artist| {
                self.titles
                    .iter()
                    .flat_map(move |title| after_leading_years(after_artist, title))
            })
            .collect()
    }

    fn names_another_release(&self, release_name: &str, group: &[String]) -> bool {
        self.refuses(group)
            || self
                .brackets_past_title(release_name)
                .iter()
                .take_while(|words| {
                    !words
                        .iter()
                        .any(|word| ALBUM_EDITION_TOKENS.contains(&word.as_str()))
                })
                .any(|words| self.refuses(words))
    }

    fn brackets_past_title(&self, release_name: &str) -> Vec<Vec<String>> {
        let split = split_bracketed(release_name);
        // Each piece is folded once; a piece ends just before the space the split put where a group opens, which no fold reads across, so the grown prefix is the prefix folded whole.
        let mut prefix = String::with_capacity(split.outside.len());
        let mut folded_to = 0;
        let mut past_title = Vec::new();
        for group in &split.groups {
            prefix.push_str(&album_fold(&split.outside[folded_to..group.opens_at]));
            folded_to = group.opens_at;
            if !self.residuals(&folded_album_tokens(&prefix)).is_empty() {
                past_title.push(album_tokens(&group.text));
            }
        }
        past_title
    }

    fn refuses(&self, words: &[String]) -> bool {
        words
            .iter()
            .any(|word| OTHER_RELEASE_TOKENS.contains(&word.as_str()) && !self.owned.contains(word))
    }
}

fn name_forms(text: &str) -> Vec<Vec<String>> {
    bracket_forms(text)
        .into_iter()
        .flat_map(with_and_without_article)
        .collect()
}

fn bracket_forms(text: &str) -> Vec<Vec<String>> {
    let mut forms = vec![album_tokens(&strip_bracketed(text)), album_tokens(text)];
    forms.dedup();
    forms.retain(|form| !form.is_empty());
    forms
}

// A release may drop the article a library name carries.
fn with_and_without_article(tokens: Vec<String>) -> Vec<Vec<String>> {
    let bare = match tokens.split_first() {
        Some((first, rest))
            if !rest.is_empty() && PREFIX_SAFE_TITLE_TOKENS.contains(&first.as_str()) =>
        {
            Some(rest.to_vec())
        }
        _ => None,
    };
    std::iter::once(tokens).chain(bare).collect()
}

fn after_leading_years<'tokens>(
    tokens: &'tokens [String],
    run: &[String],
) -> Vec<&'tokens [String]> {
    (0..=leading_years(tokens))
        .filter_map(|skip| tokens[skip..].strip_prefix(run))
        .collect()
}

fn leading_years(tokens: &[String]) -> usize {
    tokens
        .iter()
        .take_while(|token| is_album_year(token))
        .count()
}

fn is_album_year(token: &str) -> bool {
    super::is_four_digit_year(token)
        && token
            .parse()
            .is_ok_and(|year: u16| ALBUM_YEARS.contains(&year))
}

fn is_qualifier_run(residual: &[String], group: &[String], catalogue_numbers: &[String]) -> bool {
    let qualifiers = (!group.is_empty())
        .then(|| residual.strip_suffix(group))
        .flatten()
        // A lone word after the title cannot be told from an album word.
        .filter(|before_group| !before_group.is_empty())
        .unwrap_or(residual);
    // One at most, and only straight before a source or a year: alone it reads like a word of another album's title.
    let catalogue_number =
        residual
            .iter()
            .zip(residual.iter().skip(1))
            .position(|(number, after)| {
                catalogue_numbers.contains(number)
                    && (ALBUM_SOURCE_TOKENS.contains(&after.as_str()) || is_album_year(after))
            });
    qualifiers.iter().enumerate().all(|(at, token)| {
        let before = at.checked_sub(1).and_then(|before| qualifiers.get(before));
        let after = qualifiers.get(at + 1);
        is_album_qualifier(token)
            || catalogue_number == Some(at)
            || is_half_of_read_nfo(before, token, after)
            || before.is_some_and(|before| is_rate_decimal(before, token))
            || (ALBUM_RATE_NUMBERS.contains(&token.as_str())
                && before.is_some()
                && (before.is_some_and(|before| is_rate_or_format(before))
                    || after.is_some_and(|after| {
                        is_rate_or_format(after) || is_rate_decimal(token, after)
                    })))
    })
}

fn is_half_of_read_nfo(before: Option<&String>, token: &str, after: Option<&String>) -> bool {
    let [read, nfo] = READ_NFO;
    (token == read && after.is_some_and(|after| after == nfo))
        || (token == nfo && before.is_some_and(|before| before == read))
}

fn bare_catalogue_numbers(release_name: &str) -> Vec<String> {
    release_name
        .split_once(SCENE_GROUP_SEPARATOR)
        .and_then(|(_, rest)| rest.rsplit_once(SCENE_GROUP_SEPARATOR))
        .into_iter()
        .flat_map(|(between_dashes, _)| between_dashes.split(SCENE_GROUP_SEPARATOR))
        .filter_map(|piece| match album_tokens(piece).as_slice() {
            [token] if is_catalogue_number(token) => Some(token.clone()),
            _ => None,
        })
        .collect()
}

// Letters, digits and at most one letter more, as in `ABC123D`. Digits that read as a year date a recording (`LIVE1999`).
fn is_catalogue_number(token: &str) -> bool {
    let numbered = token.trim_start_matches(|ch: char| ch.is_ascii_alphabetic());
    let suffix = numbered.trim_start_matches(|ch: char| ch.is_ascii_digit());
    let digits = numbered.strip_suffix(suffix).unwrap_or(numbered);
    CATALOGUE_MIN_LETTERS <= token.len().strict_sub(numbered.len())
        && CATALOGUE_MIN_DIGITS <= digits.len()
        && suffix.len() <= CATALOGUE_MAX_SUFFIX
        && !is_album_year(digits)
}

fn is_rate_or_format(token: &str) -> bool {
    ALBUM_FORMAT_TOKENS.contains(&token)
        || ALBUM_RATE_TOKENS.contains(&token)
        || ALBUM_RATE_NUMBERS.contains(&token)
        || has_unit(token, ALBUM_RATE_UNITS)
}

// Only there is a lone digit a qualifier — anywhere else it is a numeral naming another album (`Led Zeppelin 2`).
fn is_rate_decimal(before: &str, token: &str) -> bool {
    SAMPLE_RATE_STEMS.contains(&before)
        && token.len() == 1
        && token.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_album_qualifier(token: &str) -> bool {
    ALBUM_FORMAT_TOKENS.contains(&token)
        || ALBUM_RATE_TOKENS.contains(&token)
        || ALBUM_QUALIFIER_TOKENS.contains(&token)
        || ALBUM_SOURCE_TOKENS.contains(&token)
        || is_album_year(token)
        || has_unit(token, ALBUM_RATE_UNITS)
        || has_unit(token, ALBUM_COUNT_UNITS)
        || has_numbered_prefix(token)
}

fn has_unit(token: &str, units: &[&str]) -> bool {
    let unit = token.trim_start_matches(|ch: char| ch.is_ascii_digit());
    unit.len() < token.len() && units.contains(&unit)
}

fn has_numbered_prefix(token: &str) -> bool {
    let prefix = token.trim_end_matches(|ch: char| ch.is_ascii_digit());
    prefix.len() < token.len() && ALBUM_QUALIFIER_PREFIXES.contains(&prefix)
}

// A tail with a space in it is part of the name (`Animals Deluxe - Live At Knebworth`), not a group, unless the space sets off an internal release's mark (`-GRP INT`); and so is a lone rate number after another (`Animals (1977) 24-96`): one bit depth and sample rate pair.
fn scene_group(release_name: &str) -> Vec<String> {
    release_name
        .trim_end()
        .rsplit_once(SCENE_GROUP_SEPARATOR)
        .filter(|(head, tail)| {
            let group = without_internal_mark(tail);
            !group.is_empty()
                && !group.contains(char::is_whitespace)
                && !completes_a_rate_pair(head, group)
        })
        .map(|(_, tail)| album_tokens(tail))
        .unwrap_or_default()
}

fn without_internal_mark(tail: &str) -> &str {
    tail.rsplit_once(char::is_whitespace)
        .filter(|(_, mark)| mark.eq_ignore_ascii_case(INTERNAL_MARK))
        .map_or(tail, |(group, _)| group)
}

fn completes_a_rate_pair(head: &str, tail: &str) -> bool {
    let is_rate_number = |token: &String| ALBUM_RATE_NUMBERS.contains(&token.as_str());
    matches!(album_tokens(tail).as_slice(), [number] if is_rate_number(number))
        && album_tokens(head).last().is_some_and(is_rate_number)
}

fn strip_bracketed(text: &str) -> String {
    split_bracketed(text).outside
}

struct BracketSplit {
    outside: String,
    groups: Vec<BracketGroup>,
}

impl BracketSplit {
    fn push_inside(&mut self, ch: char) {
        if let Some(group) = self.groups.last_mut() {
            group.text.push(ch);
        }
    }
}

struct BracketGroup {
    opens_at: usize,
    text: String,
}

fn split_bracketed(text: &str) -> BracketSplit {
    let mut split = BracketSplit {
        outside: String::with_capacity(text.len()),
        groups: Vec::new(),
    };
    let mut closers: Vec<char> = Vec::new();
    for ch in text.chars() {
        if let Some(&(_, close)) = QUALIFIER_BRACKETS.iter().find(|(open, _)| *open == ch) {
            if closers.is_empty() {
                split.groups.push(BracketGroup {
                    opens_at: split.outside.len(),
                    text: String::new(),
                });
                split.outside.push(' ');
            }
            split.push_inside(' ');
            closers.push(close);
        } else if closers.last() == Some(&ch) {
            closers.pop();
        } else if closers.is_empty() {
            split.outside.push(ch);
        } else {
            split.push_inside(ch);
        }
    }
    split
}

fn album_tokens(text: &str) -> Vec<String> {
    folded_album_tokens(&album_fold(text))
}

fn album_fold(text: &str) -> String {
    title_agreement::fold_to_base_letters(&text.to_lowercase())
        .replace(MIDDLE_DOT, "")
        .replace(RATE_JOINER, WORD_SEPARATOR)
}

fn folded_album_tokens(folded: &str) -> Vec<String> {
    super::series_tokens(folded)
        .into_iter()
        .filter(|token| token.chars().any(char::is_alphanumeric))
        .collect()
}

#[cfg(test)]
mod tests;
