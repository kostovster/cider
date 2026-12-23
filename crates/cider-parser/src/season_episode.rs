const MAX_SEASON: u16 = 999;
// Real `NxNN` markers top out at two digits; a 3-digit-plus leading number is a pixel-dimensions token (`640x480`), not a season.
const MAX_X_FORM_SEASON: u16 = 99;
const MAX_EPISODE: u16 = 9999;
// A token claiming more than this is implausible and is more likely an attempt to amplify allocation (e.g. `S01E0-E9999` would otherwise expand into a 10 000-entry vector).
const MAX_EPISODES_PER_TOKEN: usize = 500;
const ONE_TOKEN: usize = 1;
const TWO_TOKENS: usize = 2;
const SPELLED_MARKER_TOKENS: usize = 4;
const S_LOWER: u8 = b's';
const S_UPPER: u8 = b'S';
const E_LOWER: u8 = b'e';
const E_UPPER: u8 = b'E';
const X_LOWER: u8 = b'x';
const X_UPPER: u8 = b'X';
const DASH: u8 = b'-';
const COLON: u8 = b':';
const COMMA: u8 = b',';
const DASH_CHAR: char = '-';
const SEASON_LITERAL_LOWER: &str = "season";
const SERIES_LITERAL_LOWER: &str = "series";
const SEASONS_LITERAL_LOWER: &str = "seasons";
const EPISODE_LITERAL_LOWER: &str = "episode";
const AND_LITERAL_LOWER: &str = "and";
const THE_LITERAL_LOWER: &str = "the";
const COMPLETE_LITERAL_LOWER: &str = "complete";

const CARDINAL_WORDS: [(&str, u16); 15] = [
    ("one", 1),
    ("two", 2),
    ("three", 3),
    ("four", 4),
    ("five", 5),
    ("six", 6),
    ("seven", 7),
    ("eight", 8),
    ("nine", 9),
    ("ten", 10),
    ("eleven", 11),
    ("twelve", 12),
    ("thirteen", 13),
    ("fourteen", 14),
    ("fifteen", 15),
];

const ORDINAL_WORDS: [(&str, u16); 15] = [
    ("first", 1),
    ("second", 2),
    ("third", 3),
    ("fourth", 4),
    ("fifth", 5),
    ("sixth", 6),
    ("seventh", 7),
    ("eighth", 8),
    ("ninth", 9),
    ("tenth", 10),
    ("eleventh", 11),
    ("twelfth", 12),
    ("thirteenth", 13),
    ("fourteenth", 14),
    ("fifteenth", 15),
];

/// The output of season-episode extraction.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SeasonEpisode {
    /// Season number, or `None` if no marker was found.
    pub season: Option<u16>,
    /// Episode numbers in document order. Empty when no `Exx` marker
    /// was found.
    pub episodes: Vec<u16>,
}

/// The seasons a multi-season or complete-series release holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeasonSpan(Span);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Span {
    Range { first: u16, last: u16 },
    Complete,
}

impl SeasonSpan {
    /// Every regular season of a series: its specials season aside.
    pub const COMPLETE: Self = Self(Span::Complete);

    /// Seasons `first` through `last`, or `None` unless `first` is below `last`.
    #[must_use]
    pub const fn range(first: u16, last: u16) -> Option<Self> {
        if first < last {
            Some(Self(Span::Range { first, last }))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn covers(self, season: u16) -> bool {
        match self.0 {
            Span::Range { first, last } => first <= season && season <= last,
            Span::Complete => season != cider_core::SPECIALS_SEASON_NUMBER,
        }
    }
}

/// The seasons the first season marker in `tokens` spans, or every regular
/// season for a `Complete Series` name with no marker; `None` for a name that
/// spans no seasons.
#[must_use]
pub fn span(tokens: &[String]) -> Option<SeasonSpan> {
    match first_marker(tokens) {
        None => names_complete_series(tokens).then_some(SeasonSpan::COMPLETE),
        Some(MarkerAt { at, marker, .. }) => marker
            .season
            .filter(|_season| marker.episodes.is_empty())
            .and_then(|first| range_at(tokens, at, first)),
    }
}

fn range_at(tokens: &[String], at: usize, first: u16) -> Option<SeasonSpan> {
    let word_at = |at: usize| word_at(tokens, at);
    let token = word_at(at)?;
    match_bare_sxx_range(token)
        .map(|pair| pair.last)
        .or_else(|| {
            let number = word_at(at + 1).filter(|_number| is_season_keyword(token))?;
            season_range_end(number)
                .or_else(|| season_pair_end(first, number, word_at(at + 2), word_at(at + 3)))
        })
        .and_then(|last| SeasonSpan::range(first, last))
}

/// Whether a series name ends at the `Complete Series` marker opening at
/// `words[at]` (`The Complete Series` from its article), which names every
/// season and no number.
pub fn opens_complete_series(words: &[String], at: usize) -> bool {
    let is = |at: usize, literal: &str| {
        word_at(words, at).is_some_and(|word| word.eq_ignore_ascii_case(literal))
    };
    let complete_at = if is(at, THE_LITERAL_LOWER) {
        at + 1
    } else {
        at
    };
    is(complete_at, COMPLETE_LITERAL_LOWER) && is(complete_at + 1, SERIES_LITERAL_LOWER)
}

fn names_complete_series(tokens: &[String]) -> bool {
    (0..tokens.len()).any(|at| opens_complete_series(tokens, at))
}

fn word_at(tokens: &[String], at: usize) -> Option<&str> {
    tokens
        .get(at)
        .map(|word| trim_marker_edges(word))
        .filter(|word| !word.is_empty())
}

/// Scan tokens for the first season-episode marker.
///
/// Each token is first stripped of leading and trailing non-alphanumeric
/// edges, so a marker glued to surrounding punctuation still matches. The
/// ambiguous lower-x form is the one exception: it matches on the raw,
/// untrimmed token only.
#[must_use]
pub fn extract(tokens: &[String]) -> SeasonEpisode {
    first_marker(tokens)
        .map(|found| found.marker)
        .unwrap_or_default()
}

/// The first season-episode marker of a token run and where it lies.
pub struct MarkerAt {
    pub at: usize,
    /// The index just past the marker's last token.
    pub end: usize,
    pub marker: SeasonEpisode,
}

/// The first season-episode marker in `tokens`, with its token range.
pub fn first_marker(tokens: &[String]) -> Option<MarkerAt> {
    tokens.iter().enumerate().find_map(|(i, raw)| {
        let token = word_at(tokens, i)?;
        let next = word_at(tokens, i + 1);
        let spanning = |width: usize| {
            move |marker: SeasonEpisode| MarkerAt {
                at: i,
                end: i + width,
                marker,
            }
        };
        // The lower-x form alone matches on the RAW token, never the
        // trimmed one: `NxNN` is inherently ambiguous (the Russian dub
        // studio `(2x2)` trims to a perfect `2x2` marker), so it keeps
        // requiring a clean bare token, while the unambiguous `S`/`E`
        // and word forms get the punctuation tolerance.
        match_sxxexx_token(token)
            .map(spanning(ONE_TOKEN))
            .or_else(|| match_split_s_then_e(token, next).map(spanning(TWO_TOKENS)))
            .or_else(|| match_lower_x_pair(raw).map(spanning(ONE_TOKEN)))
            .or_else(|| {
                match_spelled_episode(
                    token,
                    [next, word_at(tokens, i + 2), word_at(tokens, i + 3)],
                )
                .map(spanning(SPELLED_MARKER_TOKENS))
            })
            .or_else(|| {
                let width = if match_glued_season_word(token).is_some() {
                    ONE_TOKEN
                } else {
                    TWO_TOKENS
                };
                match_season_word(token, next).map(spanning(width))
            })
            .or_else(|| {
                match_bare_sxx(token)
                    .or_else(|| match_bare_sxx_range(token).map(|pair| pair.first))
                    .map(season_only)
                    .map(spanning(ONE_TOKEN))
            })
    })
}

/// Whether [`extract`] reads a lower-x or season-word marker opening at the
/// token `raw`, given the token after it.
///
/// These are the marker forms a caller cutting a title at the marker cannot
/// tell from a token's first characters: `1x03`, and a season keyword only once
/// its number follows (`Season 3`, `Series 2`, `First Season`), so a title that
/// ends in the word (`Open Season`) keeps it. The matchers and the edge handling
/// are [`extract`]'s own — the lower-x form on the raw token, the word forms on
/// edge-trimmed tokens — so the two can never disagree on where a marker opens.
pub fn opens_word_marker(raw: &str, next: Option<&str>) -> bool {
    let next = next.map(trim_marker_edges).filter(|next| !next.is_empty());
    match_lower_x_pair(raw).is_some() || match_season_word(trim_marker_edges(raw), next).is_some()
}

// Internal punctuation is preserved, so a glued group suffix (`S02E05-FLUX`), a bare season-pack range (`S6E1-13`), and a comma-list continuation (`S1E4-E6,8-11`) all reach the matchers intact.
fn trim_marker_edges(token: &str) -> &str {
    token.trim_matches(|c: char| !c.is_ascii_alphanumeric())
}

// The hyphen tolerance covers names like `Show.Name.-S01E01-SDTV-GROUP` whose dot-collapse leaves the marker glued to surrounding hyphens.
fn match_sxxexx_token(token: &str) -> Option<SeasonEpisode> {
    let bytes = token.trim_start_matches(DASH_CHAR).as_bytes();
    if bytes.is_empty() || !is_s(bytes[0]) {
        return None;
    }
    let (season, after_season) = consume_digits(bytes, 1)?;
    if season > MAX_SEASON {
        return None;
    }
    // Tolerate a single `-` or `:` between the season and the episode marker so
    // a dash/colon-split pair glued into one token (`S1-E11`, `S1:E1-9`) still
    // parses. The `is_e` guard keeps it narrow: a bare `S1-2` season range or a
    // `S02E05-2HD` group suffix (dash NOT followed by `E`) is left untouched,
    // preserving the numeric-leading-glued rejection.
    let after_season = skip_marker_separator(bytes, after_season);
    if after_season >= bytes.len() || !is_e(bytes[after_season]) {
        return None;
    }
    let episodes = consume_episode_sequence(bytes, after_season)?;
    if episodes.is_empty() {
        return None;
    }
    Some(SeasonEpisode {
        season: Some(season),
        episodes,
    })
}

// Only advances when an `E` genuinely follows the separator, so non-marker dashes are never consumed here.
fn skip_marker_separator(bytes: &[u8], pos: usize) -> usize {
    if pos + 1 < bytes.len() && (bytes[pos] == DASH || bytes[pos] == COLON) && is_e(bytes[pos + 1])
    {
        pos + 1
    } else {
        pos
    }
}

fn match_split_s_then_e(token: &str, next: Option<&str>) -> Option<SeasonEpisode> {
    let bytes = token.as_bytes();
    if bytes.len() < 2 || !is_s(bytes[0]) {
        return None;
    }
    let (season, after) = consume_digits(bytes, 1)?;
    if after != bytes.len() || season > MAX_SEASON {
        return None;
    }
    let next_bytes = next?.as_bytes();
    if next_bytes.is_empty() || !is_e(next_bytes[0]) {
        return None;
    }
    let episodes = consume_episode_sequence(next_bytes, 0)?;
    if episodes.is_empty() {
        return None;
    }
    Some(SeasonEpisode {
        season: Some(season),
        episodes,
    })
}

// A 3-digit "season" glued to an `x` is a pixel-dimensions token (`640x480`, `480x200`, `1280x720`) that must never read as a season/episode pair.
fn match_lower_x_pair(token: &str) -> Option<SeasonEpisode> {
    let bytes = token.as_bytes();
    let (season, after_season) = consume_digits(bytes, 0)?;
    if season == 0 || season > MAX_X_FORM_SEASON {
        return None;
    }
    if after_season >= bytes.len() || !is_x(bytes[after_season]) {
        return None;
    }
    let (episode, after_ep) = consume_digits(bytes, after_season + 1)?;
    if after_ep != bytes.len() || episode > MAX_EPISODE {
        return None;
    }
    Some(SeasonEpisode {
        season: Some(season),
        episodes: vec![episode],
    })
}

// The British `Series` keyword requires a numeric follower, so the junk-data `Xbox Series X` and `Series X|S` never match.
fn match_season_word(token: &str, next: Option<&str>) -> Option<SeasonEpisode> {
    if let Some(season) = match_glued_season_word(token) {
        return Some(season_only(season));
    }
    if let Some(value) = spelled_value(token, &ORDINAL_WORDS)
        && next.is_some_and(is_season_keyword)
    {
        return Some(season_only(value));
    }
    if is_season_keyword(token) {
        let next = next?;
        if let Some(value) = spelled_value(next, &CARDINAL_WORDS) {
            return Some(season_only(value));
        }
        if let Some(season) = leading_season_number(next) {
            return Some(season_only(season));
        }
    }
    None
}

// Both numbers must be whole tokens: a glued range (`5-6`) or a spelled number leaves the match to `match_season_word`, which reads the season alone, while a spaced range (`1 - 10`) reads as its first episode.
fn match_spelled_episode(token: &str, after: [Option<&str>; 3]) -> Option<SeasonEpisode> {
    let [Some(season), Some(keyword), Some(episode)] = after else {
        return None;
    };
    if !(token.eq_ignore_ascii_case(SEASON_LITERAL_LOWER)
        || token.eq_ignore_ascii_case(SERIES_LITERAL_LOWER))
        || !keyword.eq_ignore_ascii_case(EPISODE_LITERAL_LOWER)
    {
        return None;
    }
    let season = whole_number(season).filter(|&season| season != 0 && season <= MAX_SEASON)?;
    let episode = whole_number(episode).filter(|&episode| episode <= MAX_EPISODE)?;
    Some(SeasonEpisode {
        season: Some(season),
        episodes: vec![episode],
    })
}

fn whole_number(token: &str) -> Option<u16> {
    consume_digits(token.as_bytes(), 0)
        .and_then(|(value, after)| (after == token.len()).then_some(value))
}

fn season_only(season: u16) -> SeasonEpisode {
    SeasonEpisode {
        season: Some(season),
        episodes: Vec::new(),
    }
}

fn is_season_keyword(word: &str) -> bool {
    word.eq_ignore_ascii_case(SEASON_LITERAL_LOWER)
        || word.eq_ignore_ascii_case(SEASONS_LITERAL_LOWER)
        || word.eq_ignore_ascii_case(SERIES_LITERAL_LOWER)
}

fn spelled_value(word: &str, table: &[(&str, u16)]) -> Option<u16> {
    table
        .iter()
        .find(|(spelling, _)| word.eq_ignore_ascii_case(spelling))
        .map(|&(_, value)| value)
}

fn match_glued_season_word(token: &str) -> Option<u16> {
    for keyword in [SEASON_LITERAL_LOWER, SERIES_LITERAL_LOWER] {
        if token
            .get(..keyword.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(keyword))
            && let Some((value, after)) = consume_digits(token.as_bytes(), keyword.len())
            && after == token.len()
            && value != 0
            && value <= MAX_SEASON
        {
            return Some(value);
        }
    }
    None
}

// The digits must be the whole token or be followed by a `-` range dash, so a trailing tag like the `4K` in `Season 4K` is not read as a season.
fn leading_season_number(token: &str) -> Option<u16> {
    let bytes = token.as_bytes();
    let (value, after) = consume_digits(bytes, 0)?;
    if after != bytes.len() && bytes[after] != DASH {
        return None;
    }
    if value == 0 || value > MAX_SEASON {
        return None;
    }
    Some(value)
}

fn match_bare_sxx(token: &str) -> Option<u16> {
    let bytes = token.as_bytes();
    if bytes.len() < 2 || !is_s(bytes[0]) {
        return None;
    }
    let (season, after) = consume_digits(bytes, 1)?;
    if after != bytes.len() || season > MAX_SEASON {
        return None;
    }
    Some(season)
}

fn match_bare_sxx_range(token: &str) -> Option<SeasonPair> {
    let (first, last) = token.split_once(DASH_CHAR)?;
    let (first, last) = (match_bare_sxx(first)?, match_bare_sxx(last)?);
    (first < last).then_some(SeasonPair { first, last })
}

struct SeasonPair {
    first: u16,
    last: u16,
}

fn season_range_end(token: &str) -> Option<u16> {
    let (first, last) = token.split_once(DASH_CHAR)?;
    // The first number is the season `leading_season_number` already read.
    whole_number(first)?;
    whole_number(last).filter(|&last| last <= MAX_SEASON)
}

fn season_pair_end(first: u16, number: &str, and: Option<&str>, last: Option<&str>) -> Option<u16> {
    (whole_number(number) == Some(first) && and?.eq_ignore_ascii_case(AND_LITERAL_LOWER))
        .then(|| whole_number(last?))
        .flatten()
        // `Seasons 1 and 3` names two seasons, not the ones between them.
        .filter(|&last| last <= MAX_SEASON && first.checked_add(1) == Some(last))
}

fn consume_episode_sequence(bytes: &[u8], start: usize) -> Option<Vec<u16>> {
    let mut episodes: Vec<u16> = Vec::new();
    let mut pos = start;
    while pos < bytes.len() && is_e(bytes[pos]) {
        let (ep, after) = consume_digits(bytes, pos + 1)?;
        if ep > MAX_EPISODE {
            return None;
        }
        episodes.push(ep);
        if episodes.len() > MAX_EPISODES_PER_TOKEN {
            return None;
        }
        pos = after;
    }
    // Handle a trailing range marker after the `Exx` run (only one is
    // supported). Two mutually exclusive forms, both bounded by the same
    // per-token expansion cap:
    //   * `-Exx` — an explicit episode range (`S03E07-E09`), which may still
    //     carry a glued group suffix afterwards (`-E09-SDTV`).
    //   * `-xx` whose digits run to the very end of the token — a bare
    //     season-pack range (`S6E1-13`, `S1E1-10`). The run-to-end guard is
    //     load-bearing: a numeric-leading glued release group such as
    //     `S02E05-2HD` (digits then letters) must NOT be read as a range.
    if pos < bytes.len() && bytes[pos] == DASH && pos + 1 < bytes.len() && is_e(bytes[pos + 1]) {
        let (range_end, after) = consume_digits(bytes, pos + 2)?;
        apply_episode_range(&mut episodes, range_end)?;
        pos = after;
    } else if pos < bytes.len()
        && bytes[pos] == DASH
        && pos + 1 < bytes.len()
        && bytes[pos + 1].is_ascii_digit()
        && let Some((range_end, after)) = consume_digits(bytes, pos + 1)
        && after == bytes.len()
    {
        apply_episode_range(&mut episodes, range_end)?;
        pos = after;
    }
    if pos == bytes.len() {
        return Some(episodes);
    }
    // A comma begins a disjoint episode-list continuation we do not expand
    // (`S1E4-E6,8-11`); accept it as a terminator and keep the leading run
    // rather than rejecting the whole marker. Unambiguous — a comma is never a
    // glued release group, unlike the `-<digit>` numeric-leading case below.
    if bytes[pos] == COMMA {
        return Some(episodes);
    }
    // A trailing `-<letter>...` the range branch left behind is a glued
    // release-group / source suffix (`S02E05-FLUX`, `-S01E01-SDTV-GROUP`) —
    // accept it as a terminator. A bare `-<digit>` range that ran to the end
    // of the token was already consumed above (`S6E1-13`); a `-<digit>` tail
    // that does NOT run to token end is a numeric-leading glued group
    // (`S02E05-2HD`), which neither range branch nor this terminator claims,
    // so it rejects the whole match rather than dropping the episode bound.
    if bytes[pos] == DASH && pos + 1 < bytes.len() && bytes[pos + 1].is_ascii_alphabetic() {
        return Some(episodes);
    }
    None
}

// Shared by the `-Exx` and bare `-xx` range forms so their bounds stay identical.
fn apply_episode_range(episodes: &mut Vec<u16>, range_end: u16) -> Option<()> {
    if range_end > MAX_EPISODE {
        return None;
    }
    let last = *episodes.last()?;
    if range_end > last {
        let expansion = usize::from(range_end - last);
        if episodes.len() + expansion > MAX_EPISODES_PER_TOKEN {
            return None;
        }
        for ep in (last + 1)..=range_end {
            episodes.push(ep);
        }
    }
    Some(())
}

fn consume_digits(bytes: &[u8], start: usize) -> Option<(u16, usize)> {
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == start {
        return None;
    }
    let slice = std::str::from_utf8(&bytes[start..end]).ok()?;
    let value: u16 = slice.parse().ok()?;
    Some((value, end))
}

const fn is_s(b: u8) -> bool {
    b == S_LOWER || b == S_UPPER
}

const fn is_e(b: u8) -> bool {
    b == E_LOWER || b == E_UPPER
}

const fn is_x(b: u8) -> bool {
    b == X_LOWER || b == X_UPPER
}

#[cfg(test)]
mod test;
