//! Title-matching string primitives shared by the album-match soft gate
//! (`cider-search`), the library-scan title→candidate scorer (`cider-metadata`),
//! and the import matchers (`cider-import`), promoted here so they share one
//! implementation without a lateral crate dependency.
//!
//! [`clean_title`] is the separate, lossless-by-design fold to the **scene form**
//! of a title: it is what the search side sends to an indexer and what the import
//! side keys its library match on, so a punctuated library title cannot be
//! grabbed by one and rejected by the other.

use std::ops::{Range, RangeInclusive};

use crate::ReleaseType;
use crate::title_agreement;

// `jaro_winkler` is O(len1·len2), and one caller (`cider-search`'s album gate) feeds it peer-authored filenames that can be arbitrarily long, so an uncapped compare pins a core.
const MAX_NAME_BYTES: usize = 512;

/// Normalise a title for comparison.
///
/// Lowercases; elides apostrophes with no separator (`Don't` reads `dont`);
/// collapses every other run of non-alphanumeric characters to a single space;
/// trims. A leading number and a dotted suffix stay part of the title: `7 Days`
/// reads `7 days`, `Vol.03` reads `vol 03`.
pub fn normalize(raw: &str) -> String {
    collapse_non_alphanumeric(&raw[..raw.floor_char_boundary(MAX_NAME_BYTES)].to_lowercase())
}

/// Normalise a file name for comparison.
///
/// The name normalised as a title once a trailing file extension and a leading
/// track-number prefix (leading digits then one optional separator among `.`
/// `-` `)` space) are stripped. A name made only of digits keeps them.
pub fn normalize_file_name(raw: &str) -> String {
    let lowered = raw[..raw.floor_char_boundary(MAX_NAME_BYTES)].to_lowercase();
    collapse_non_alphanumeric(strip_track_prefix(strip_extension(&lowered)))
}

/// Prefix-weighted Jaro-Winkler similarity of two strings, in `[0.0, 1.0]`.
/// Callers normalise both sides first (see [`normalize`]).
#[must_use]
pub fn jaro_winkler(a: &str, b: &str) -> f64 {
    strsim::jaro_winkler(a, b)
}

/// Fold a title to its scene form — the one normalisation both the search side
/// and the import side key on.
///
/// - Apostrophes (straight, curly, backtick, modifier-letter) are elided with
///   no separator, so `'97` becomes `97` and `Marvel's` becomes `Marvels` —
///   the scene form.
/// - `&` spells out to `and`.
/// - The unicode dashes (`\u{2010}`..=`\u{2015}`, `\u{2212}`) fold to a plain
///   ASCII hyphen, which scene names keep and the trackers match (`X-Men`).
/// - The scene-hostile separators `: , . _ ! ? ; / \ ( ) [ ] { } * "` and the
///   curly quotes collapse to a space.
/// - Runs of whitespace collapse to a single space, and the result is trimmed.
///
/// Case is preserved: the search side sends the operator-visible casing to the
/// indexers, and the import matchers compare case-insensitively themselves.
#[must_use]
pub fn clean_title(title: &str) -> String {
    let mut cleaned = String::with_capacity(title.len());
    for ch in title.chars() {
        match ch {
            apostrophe if is_apostrophe(apostrophe) => {}
            '&' => cleaned.push_str(" and "),
            '\u{2010}'..='\u{2015}' | '\u{2212}' => cleaned.push('-'),
            ':' | ',' | '.' | '_' | '!' | '?' | ';' | '/' | '\\' | '(' | ')' | '[' | ']' | '{'
            | '}' | '*' | '"' | '\u{201C}' | '\u{201D}' => cleaned.push(' '),
            other if other.is_whitespace() => cleaned.push(' '),
            other => cleaned.push(other),
        }
    }
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

// Both folds elide one with no separator, because a scene name writes `Marvels` and `dont` for `Marvel's` and `Don't`.
/// Whether `ch` is an apostrophe the title folds read: straight, curly,
/// backtick or the modifier letter.
#[must_use]
pub const fn is_apostrophe(ch: char) -> bool {
    matches!(ch, '\'' | '\u{2019}' | '\u{2018}' | '`' | '\u{02BC}')
}

// Unambiguous wherever they appear in a title — no feature is called "the making of" — so they disqualify at any position **and past any exemption**.
const PROMO_PHRASE_MARKERS: &[&str] = &[
    "making of",
    "behind the scenes",
    "bonus features",
    "bonus disc",
    "bonus content",
    "deleted scenes",
    "opening logos",
    "digital cinema endings",
    "press junket",
    "red carpet",
    "official trailer",
    "official teaser",
    "official clip",
    "official featurette",
];

// Each is an ordinary word a real title may own at any position ("Trailer Park Boys", "The Interview", "Extras"), so a bare position rule cannot tell a companion reel from a feature.
const PROMO_WORD_MARKERS: &[&str] = &[
    "trailer",
    "trailers",
    "teaser",
    "teasers",
    "featurette",
    "featurettes",
    "bloopers",
    "outtakes",
    "extras",
    "sample",
    "promo",
    "clip",
    "clips",
    "interview",
    "interviews",
];

/// Whether `release_title` advertises promo or companion content
/// — the check for a caller that knows what it is
/// acquiring.
///
/// A word marker *inside an occurrence of* the target's own title never fires.
/// Phrase markers fire wherever they
/// appear — no feature is called "the making of".
///
/// `targets` is every title the release may legitimately be named after: the
/// library/movie/series title, plus the episode or track titles a file name can
/// carry. An empty [`TargetTitles`] makes this the
/// position rule alone.
#[must_use]
pub fn is_promo_content_for_target(release_title: &str, targets: &TargetTitles) -> bool {
    let tokens = title_tokens(release_title);
    let owned = targets.owned_positions(&tokens);
    carries_phrase_marker(&tokens)
        || tokens
            .iter()
            .enumerate()
            .skip(1)
            .any(|(position, token)| is_word_marker(token) && !owned[position])
}

/// The titles a release may legitimately be named after, folded to tokens once.
///
/// Two reasons this is a type rather than a `&[&str]`. The fold is the expensive
/// half of the exemption and does not vary per candidate, so a search folds its
/// targets once instead of once per release. And the exemption is **positional**
/// — see `Self::owned_positions` — which needs the target's tokens as a *run*,
/// not as a bag of words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetTitles(Vec<Vec<String>>);

impl TargetTitles {
    /// Fold `titles` into comparable token runs, dropping any that fold to
    /// nothing (an empty or punctuation-only title exempts nothing).
    #[must_use]
    pub fn new<I, T>(titles: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: AsRef<str>,
    {
        Self(
            titles
                .into_iter()
                .map(|title| title_tokens(title.as_ref()))
                .filter(|tokens| !tokens.is_empty())
                .collect(),
        )
    }

    /// Whether this names no title at all — a free-text search.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn owned_positions(&self, release: &[String]) -> Vec<bool> {
        owned_by(&self.0, release)
    }

    fn owned_positions_joining_3d(&self, release: &[String]) -> Vec<bool> {
        let joined: Vec<Vec<String>> = self.0.iter().cloned().map(join_3d).collect();
        owned_by(&joined, release)
    }
}

// Positional rather than a set membership test, because a target that owns a marker word would otherwise disarm that word *everywhere* in the name.
fn owned_by(targets: &[Vec<String>], release: &[String]) -> Vec<bool> {
    let mut owned = vec![false; release.len()];
    for tokens in targets {
        if release.len() < tokens.len() {
            continue;
        }
        for start in 0..=(release.len() - tokens.len()) {
            // Matching titles loosely here would hand the exemption to any release that merely resembles the target.
            if release[start..start + tokens.len()] == tokens[..] {
                for slot in &mut owned[start..start + tokens.len()] {
                    *slot = true;
                }
            }
        }
    }
    owned
}

/// Whether `release_title` advertises promo or companion content, for a caller
/// with no known target.
///
/// A word marker fires only *past* `parsed_title` — the leading run of the
/// release name that reads as its title, which the caller recovers with
/// `cider_parser::title_of`. That run ends at the **year or the first quality
/// tag**, and at nothing else: a `SxxEyy` marker does **not** end it.
/// Phrase markers
/// still fire anywhere.
///
/// **Accepted residual: a name with neither a year nor a quality tag has no
/// boundary, so this rule is a no-op for it.**
#[must_use]
pub fn is_promo_content_past_title(release_title: &str, parsed_title: &str) -> bool {
    let tokens = title_tokens(release_title);
    let boundary = past_title_boundary(parsed_title);
    carries_phrase_marker(&tokens)
        || tokens
            .iter()
            .skip(boundary)
            .any(|token| is_word_marker(token))
}

// The first token past the release's own title run; token 0 is never past it.
fn past_title_boundary(parsed_title: &str) -> usize {
    title_tokens(parsed_title).len().max(1)
}

fn carries_phrase_marker(tokens: &[String]) -> bool {
    let padded = format!(" {} ", tokens.join(" "));
    PROMO_PHRASE_MARKERS
        .iter()
        .any(|marker| padded.contains(&format!(" {marker} ")))
}

fn is_word_marker(token: &str) -> bool {
    PROMO_WORD_MARKERS.contains(&token)
}

// Each names a disc image (a whole disc's file tree or image, which no import takes) or a 3D copy, the two copy forms cider never picks. A bare `sbs` is left out: it is also the Australian broadcaster's source tag.
const DISC_IMAGE_OR_3D_MARKERS: &[&[&str]] = &[
    &["bd25"],
    &["bd50"],
    &["bd66"],
    &["bd100"],
    &["bdmv"],
    &["iso"],
    &["dvd5"],
    &["dvd9"],
    &["dvdr"],
    &["dvd", "r"],
    &["3d"],
    &["mvc"],
    &["hsbs"],
    &["half", "sbs"],
    &["h", "sbs"],
    &["full", "sbs"],
    &["hou"],
    &["half", "ou"],
    &["h", "ou"],
    &["full", "ou"],
];

// A whole disc set, read only in a name naming no `ENCODE_CODECS`: an encoded season pack is written `S01.Complete.BluRay.1080p.x264` too.
const DISC_SET_MARKERS: &[&[&str]] = &[
    &["complete", "bluray"],
    &["complete", "blu", "ray"],
    &["complete", "uhd", "bluray"],
    &["complete", "uhd", "blu", "ray"],
];

const ENCODE_CODECS: &[&[&str]] = &[
    &["x264"],
    &["x265"],
    &["h264"],
    &["h265"],
    &["h", "264"],
    &["h", "265"],
];

/// Whether `release_title` names a disc image or a 3D copy, for a caller that
/// knows what it is acquiring.
///
/// A marker at the name's first word, inside an occurrence of a target's own
/// title or in the release group never fires, so a title owning the word
/// (*ISO*, *3D Man*, *Jaws 3-D*) is kept.
#[must_use]
pub fn is_disc_image_or_3d_for_target(release_title: &str, targets: &TargetTitles) -> bool {
    let release = FoldedRelease::new(release_title, |text| join_3d(title_tokens(text)));
    let owned = targets.owned_positions_joining_3d(&release.tokens);
    release
        .markers()
        .any(|marker| 0 < marker.start && !owned[marker].contains(&true))
}

/// Whether `release_title` names a disc image or a 3D copy, for a caller with
/// no known target.
///
/// A marker fires only past `parsed_title`, the release's own title run, and
/// never in the release group; a name with neither a year nor a quality tag
/// has no such boundary, so this is a no-op for it.
#[must_use]
pub fn is_disc_image_or_3d_past_title(release_title: &str, parsed_title: &str) -> bool {
    let release = FoldedRelease::new(release_title, title_tokens);
    let boundary = past_title_boundary(parsed_title);
    release.markers().any(|marker| boundary <= marker.start)
}

// A release name folded for the disc-or-3D markers, with where its release group starts.
struct FoldedRelease {
    tokens: Vec<String>,
    group_start: usize,
}

impl FoldedRelease {
    fn new(release_title: &str, fold: fn(&str) -> Vec<String>) -> Self {
        let tokens = fold(release_title);
        let group_len = release_group(release_title).map_or(0, |group| fold(group).len());
        Self {
            group_start: tokens.len().saturating_sub(group_len),
            tokens,
        }
    }

    fn markers(&self) -> impl Iterator<Item = Range<usize>> + use<'_> {
        let disc_sets: &[&[&str]] = if occurrences(&self.tokens, ENCODE_CODECS).next().is_some() {
            &[]
        } else {
            DISC_SET_MARKERS
        };
        occurrences(&self.tokens, DISC_IMAGE_OR_3D_MARKERS)
            .chain(occurrences(&self.tokens, disc_sets))
            .filter(|marker| marker.start < self.group_start)
    }
}

// The scene group is glued to the name's last word behind its final hyphen (`x264-ISO`).
fn release_group(release_title: &str) -> Option<&str> {
    let (_, group) = release_title.rsplit_once('-')?;
    (!group.is_empty() && !group.contains(|ch: char| ch.is_whitespace() || matches!(ch, '.' | '_')))
        .then_some(group)
}

// A title spells it `3-D` (*Jaws 3-D*) where its releases write `3D`, and the reverse.
fn join_3d(tokens: Vec<String>) -> Vec<String> {
    let mut joined = Vec::with_capacity(tokens.len());
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        if token == "3" && tokens.next_if(|next| next == "d").is_some() {
            joined.push("3d".to_owned());
        } else {
            joined.push(token);
        }
    }
    joined
}

fn occurrences<'run>(
    tokens: &'run [String],
    runs: &'run [&'run [&'run str]],
) -> impl Iterator<Item = Range<usize>> + use<'run> {
    (0..tokens.len()).flat_map(move |start| {
        runs.iter()
            .filter(move |run| {
                tokens.get(start..start + run.len()).is_some_and(|window| {
                    window
                        .iter()
                        .zip(run.iter())
                        .all(|(token, word)| token == word)
                })
            })
            .map(move |run| start..start + run.len())
    })
}

// A word landing in this list only ever makes the predicate more permissive, which is the side to err on: a false reject stops a legitimate acquisition, a false accept leaves the pre-existing behaviour.
// The release-language vocabulary `cider-parser` reads after the title is a
// separate, narrower table; one shared table would change what this predicate
// ignores.
const IGNORABLE_TITLE_TOKENS: &[&str] = &[
    "extended",
    "edition",
    "cut",
    "director",
    "directors",
    "theatrical",
    "unrated",
    "uncut",
    "uncensored",
    "remastered",
    "restored",
    "criterion",
    "imax",
    "special",
    "collectors",
    "collector",
    "anniversary",
    "ultimate",
    "definitive",
    "redux",
    "final",
    "complete",
    "open",
    "matte",
    "limited",
    "proper",
    "repack",
    "version",
    "hybrid",
    "the",
    "a",
    "an",
    "multi",
    "multi3",
    "multi6",
    "dual",
    "audio",
    "subbed",
    "dubbed",
    "subs",
    "sub",
    "dl",
    "french",
    "truefrench",
    "subfrench",
    "vf",
    "vff",
    "vfq",
    "vfi",
    "vo",
    "vost",
    "vostfr",
    "german",
    "italian",
    "ita",
    "spanish",
    "castellano",
    "latino",
    "english",
    "eng",
    "dutch",
    "nordic",
    "swedish",
    "danish",
    "norwegian",
    "finnish",
    "polish",
    "russian",
    "rus",
    "ukrainian",
    "czech",
    "hungarian",
    "romanian",
    "greek",
    "turkish",
    "hebrew",
    "arabic",
    "portuguese",
    "brazilian",
    "korean",
    "japanese",
    "chinese",
    "hindi",
];

// Far narrower than `IGNORABLE_TITLE_TOKENS`, which governs the residual *after* the title. The same word is safe in one position and not the other: `Greek`, `Italian` and `Russian` are ordinary trailing language tags and ordinary leading title words.
const PREFIX_SAFE_TITLE_TOKENS: &[&str] = &["the", "a", "an"];

// `AKA` is an uploader's claim; these are the words that contradict it outright.
const SEQUEL_MARKER_TOKENS: &[&str] = &["part", "ii", "iii", "iv", "chapter"];

// How far two years may disagree and still pin the same work — a theatrical release and its rerelease or festival year routinely differ by one.
const RERELEASE_YEAR_TOLERANCE: u16 = 1;

/// A work as the title matcher compares it: the words, plus the year that pins
/// which work those words name.
#[derive(Debug, Clone, Copy)]
pub struct TitledWork<'work> {
    /// The title — the library's own, or the run recovered from a release name
    /// (`cider_parser::title_of`).
    pub title: &'work str,
    /// The year, when known.
    pub year: Option<u16>,
}

/// Whether `release` names something other than `library` by carrying extra
/// title words around it.
///
/// The rule is **positional**, and position is the whole of its precision.
///
/// - the release title must **open with** the library title's token run, or
///   with a run of `PREFIX_SAFE_TITLE_TOKENS` (articles and a year) followed
///   by it.
/// - **a leading language tag is rejected by design.**
/// - only the **residual** after that prefix may be ignorable.
/// - a residual that opens `AKA …` is the same feature under its alternate or
///   original-language title when the years corroborate within
///   `RERELEASE_YEAR_TOLERANCE`, the run after the marker does not
///   re-contain the library title, and it carries no `SEQUEL_MARKER_TOKENS`.
/// - a release sharing no run at all answers `false` — the caller cannot tell an
///   unrelated title from a localised one, so it must not guess.
///
/// Both sides run through [`clean_title`] and lowercase first, so punctuation
/// and case cannot hide the relationship.
#[must_use]
pub fn title_carries_extra_tokens(library: TitledWork<'_>, release: TitledWork<'_>) -> bool {
    let library_tokens = title_tokens(library.title);
    let release_tokens = title_tokens(release.title);
    if library_tokens.is_empty()
        || release_tokens.is_empty()
        || release_tokens.len() <= library_tokens.len()
    {
        return false;
    }
    let Some(start) = window_start(&library_tokens, &release_tokens) else {
        // No run at all: unplaceable, and guessing costs a legitimate grab.
        return false;
    };
    if !release_tokens[..start]
        .iter()
        .all(|token| is_prefix_safe_title_token(token))
    {
        return true;
    }
    let residual = &release_tokens[start + library_tokens.len()..];
    !renames_the_same_work(&library_tokens, residual, library.year, release.year)
        && residual
            .iter()
            .any(|token| !is_ignorable_title_token(token))
}

fn renames_the_same_work(
    library_tokens: &[String],
    residual: &[String],
    library_year: Option<u16>,
    release_year: Option<u16>,
) -> bool {
    alternate_title_run(residual).is_some_and(|alternate| {
        years_corroborate(library_year, release_year)
            // A run that spells the library title again is not another name for
            // it — it is the same title plus a distinguishing tail, which is
            // exactly how a sequel is written.
            && window_start(library_tokens, alternate).is_none()
            && !alternate
                .iter()
                .any(|token| SEQUEL_MARKER_TOKENS.contains(&token.as_str()))
    })
}

// A missing year on either side fails: an `AKA` residual is an uploader's unverified claim, and the year is the only independent evidence the title matcher has for it.
fn years_corroborate(library: Option<u16>, release: Option<u16>) -> bool {
    match (library, release) {
        (Some(library), Some(release)) => library.abs_diff(release) <= RERELEASE_YEAR_TOLERANCE,
        _ => false,
    }
}

// The marker is written solid (`AKA`) or dotted (`a.k.a.`, which [`clean_title`] splits into three single letters).
fn alternate_title_run(residual: &[String]) -> Option<&[String]> {
    match residual {
        [first, rest @ ..] if first == "aka" => Some(rest),
        [a, k, second_a, rest @ ..] if a == "a" && k == "k" && second_a == "a" => Some(rest),
        _ => None,
    }
}

fn is_prefix_safe_title_token(token: &str) -> bool {
    PREFIX_SAFE_TITLE_TOKENS.contains(&token) || is_four_digit_year(token)
}

/// Lowercased [`clean_title`] tokens, with the hyphen split so a hyphenated
/// title compares the same as its spaced form.
///
/// The one fold every title comparison in the tree runs through — the promo
/// rules, the extra-token rule, and the import leaf filter's claimed-title
/// check — so two sides can never disagree on where a title's words begin.
#[must_use]
pub fn title_tokens(title: &str) -> Vec<String> {
    clean_title(title)
        .to_lowercase()
        .replace('-', " ")
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

fn window_start(needle: &[String], haystack: &[String]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn is_ignorable_title_token(token: &str) -> bool {
    IGNORABLE_TITLE_TOKENS.contains(&token) || is_four_digit_year(token)
}

fn is_four_digit_year(token: &str) -> bool {
    token.len() == 4 && token.bytes().all(|b| b.is_ascii_digit())
}

// Country codes a release writes after a series title to tell a remake from the same-named original (`The.Office.US`, `Shameless.UK`) — the ones scene naming uses.
const SERIES_COUNTRY_TOKENS: &[&str] = &["us", "uk", "au", "nz", "ca"];

// How far a year written beside a series title may sit from the library's first-air year and still name the same series: a premiere that straddles the new year, or a pilot aired the year before its series.
const SERIES_YEAR_TOLERANCE: u16 = 1;

// The word a RuTracker-style release name puts between the alternate names of one series (`Очень странные дела / Stranger Things / S4E1-9 …`).
const ALTERNATE_NAME_SEPARATOR: &str = "/";

// Length of the country code a library title may carry in trailing parentheses (`The Office (US)`).
const QUALIFIER_COUNTRY_CODE_LEN: usize = 2;

const QUALIFIER_OPEN: char = '(';

const QUALIFIER_CLOSE: char = ')';

const WORD_SEPARATOR: &str = " ";

// The token a possessive leaves when an uploader turns its apostrophe into a space (`Grey s Anatomy`).
const POSSESSIVE_SUFFIX: &str = "s";

// The fewest consecutive single-character tokens that read as a dotted acronym (`S.H.I.E.L.D.`) rather than a lone letter (`X-Men`).
const ACRONYM_MIN_LETTERS: usize = 2;

// The longest alias an operator may store: the bound the title agreement folds its titles under.
const MAX_ALIAS_BYTES: usize = crate::title_agreement::MAX_TITLE_BYTES;

/// A series as the TV identity rule compares it: the titles a release of it may
/// carry, plus the first-air year that tells same-titled shows apart.
#[derive(Debug, Clone, Copy)]
pub struct TitledSeries<'series> {
    /// The library's display title. A trailing parenthesised year or two-letter
    /// country code (`Doctor Who (2005)`, `The Office (US)`) is a qualifier a
    /// release may omit or repeat, not title words.
    pub title: &'series str,
    /// The original-language title, when known: a release named in it
    /// (`La.Casa.de.Papel.S01E01` for *Money Heist*) is still the series.
    pub original_title: Option<&'series str>,
    /// The first-air year, when known.
    pub year: Option<u16>,
    /// The extra release names the operator gave the series.
    pub aliases: &'series [SeriesAlias],
}

impl<'series> TitledSeries<'series> {
    /// Whether a title of the series carrying `year` names `release_name`: its
    /// own titles carry the first-air year, or the year in brackets in the title
    /// when the series has none; an alias its own year.
    #[must_use]
    pub fn is_named_in_year(self, release_name: &str, year: u16) -> bool {
        let names = alternate_names(release_name);
        self.titles()
            .iter()
            .filter(|title| title.year == Some(year))
            .any(|title| names.iter().any(|name| title.is_named_by(name)))
    }

    fn titles(self) -> Vec<SeriesTitle<'series>> {
        std::iter::once(self.title)
            .chain(self.original_title)
            .map(|title| SeriesTitle::of_series(title, self.year))
            .chain(self.aliases.iter().map(SeriesTitle::of_alias))
            .collect()
    }
}

/// An extra release name of a series: a whole title, and the year a release
/// may write beside it, when one is set.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "SeriesAliasFields")
)]
pub struct SeriesAlias {
    title: String,
    year: Option<u16>,
}

impl SeriesAlias {
    /// The alias `title` names, its whitespace trimmed and collapsed, with `year`.
    pub fn new(title: &str, year: Option<u16>) -> Result<Self, SeriesAliasError> {
        let title = title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(WORD_SEPARATOR);
        if MAX_ALIAS_BYTES < title.len() {
            Err(SeriesAliasError::TooLong)
        } else if split_qualifier(&title).is_some() {
            Err(SeriesAliasError::CarriesQualifier)
        } else if series_tokens(&title).is_empty() {
            Err(SeriesAliasError::Empty)
        } else if let Some(bad) = year.filter(|year| !is_four_digit_year(&year.to_string())) {
            Err(SeriesAliasError::BadYear(bad))
        } else {
            let alias = Self { title, year };
            debug_assert!(alias.invariant_held());
            Ok(alias)
        }
    }

    /// The alias as the operator wrote it.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The year a release may write beside the alias, when set.
    #[must_use]
    pub const fn year(&self) -> Option<u16> {
        self.year
    }

    /// Whether a release this alias names could also name `series`, or one a
    /// name of `series` names could name this alias, whatever the years.
    #[must_use]
    pub fn collides_with(&self, series: TitledSeries<'_>) -> bool {
        let names: Vec<&str> = std::iter::once(series.title)
            .chain(series.original_title)
            .chain(series.aliases.iter().map(Self::title))
            .collect();
        let titles: Vec<SeriesTitle<'_>> = names
            .iter()
            .map(|name| SeriesTitle::undated(name))
            .collect();
        let own = SeriesTitle::undated(&self.title);
        alternate_names(&self.title)
            .iter()
            .any(|name| titles.iter().any(|title| title.is_named_by(name)))
            || names.iter().any(|name| {
                alternate_names(name)
                    .iter()
                    .any(|name| own.is_named_by(name))
            })
    }

    fn invariant_held(&self) -> bool {
        self.title.len() <= MAX_ALIAS_BYTES
            && self
                .title
                .split_whitespace()
                .eq(self.title.split(WORD_SEPARATOR))
            && split_qualifier(&self.title).is_none()
            && !series_tokens(&self.title).is_empty()
            && self
                .year
                .is_none_or(|year| is_four_digit_year(&year.to_string()))
    }
}

/// Why a [`SeriesAlias`] was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SeriesAliasError {
    /// The title holds no word.
    #[error("a release name needs at least one word")]
    Empty,
    /// The title is longer than 512 bytes.
    #[error("a release name is at most {MAX_ALIAS_BYTES} bytes")]
    TooLong,
    /// The title ends in a parenthesised year or country code.
    #[error("a release name ends in no parenthesised year or country; set the year on its own")]
    CarriesQualifier,
    /// The year is not a four-digit year.
    #[error("{0} is not a four-digit year")]
    BadYear(u16),
}

/// The fold under which two series titles or aliases claim the same releases.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SeriesTitleKey(String);

impl SeriesTitleKey {
    /// The key of `title`: its words as the series rule reads them, without a
    /// parenthesised year or country and without leading articles.
    #[must_use]
    pub fn of(title: &str) -> Self {
        let words = SeriesTitle::undated(title).words;
        let articles = words
            .iter()
            .take_while(|word| PREFIX_SAFE_TITLE_TOKENS.contains(&word.as_str()))
            .count();
        Self(words[articles..].join(WORD_SEPARATOR))
    }
}

#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct SeriesAliasFields {
    title: String,
    year: Option<u16>,
}

#[cfg(feature = "serde")]
impl TryFrom<SeriesAliasFields> for SeriesAlias {
    type Error = SeriesAliasError;

    fn try_from(fields: SeriesAliasFields) -> Result<Self, Self::Error> {
        Self::new(&fields.title, fields.year)
    }
}

/// Whether `release_name` names `series` rather than another show.
///
/// `release_name` is the run a TV release carries **before** its season marker,
/// qualifiers included.
///
/// The run names the series when
///
/// - it **opens with** one of the series' titles — the display title, the
///   original-language title or an alias — behind nothing but articles.
/// - and everything after that title is a **qualifier**, never a word: a
///   four-digit year that [`series_years_agree`] with the first-air year (an
///   alias's own year), or a country code (`SERIES_COUNTRY_TOKENS`).
/// - a qualifier the library title carries in parentheses pins that dimension.
///
/// A RuTracker-style run lists several names of one series separated by ` / `
/// (`Очень странные дела / Stranger Things`); it names the series when any one
/// of them does.
#[must_use]
pub fn release_names_the_series(series: TitledSeries<'_>, release_name: &str) -> bool {
    let titles = series.titles();
    alternate_names(release_name)
        .iter()
        .any(|name| titles.iter().any(|title| title.is_named_by(name)))
}

/// Whether a year written in a release name agrees with a series' first-air
/// year: within `SERIES_YEAR_TOLERANCE` of it, or trivially when either is
/// unknown.
///
/// The one year check the TV acquisition rule and the TV import match share, so
/// a release one side takes for the series cannot be refused by the other for
/// its year.
#[must_use]
pub fn series_years_agree(series_year: Option<u16>, written_year: Option<u16>) -> bool {
    match (series_year, written_year) {
        (Some(series), Some(written)) => series.abs_diff(written) <= SERIES_YEAR_TOLERANCE,
        _ => true,
    }
}

struct SeriesTitle<'title> {
    words: Vec<String>,
    qualifier: Option<SeriesQualifier<'title>>,
    year: Option<u16>,
}

#[derive(Debug, Clone, Copy)]
enum SeriesQualifier<'title> {
    Year(u16),
    Country(&'title str),
}

impl<'title> SeriesTitle<'title> {
    // A series title stands in its parenthesised year for a first-air year it lacks.
    fn of_series(title: &'title str, year: Option<u16>) -> Self {
        let undated = Self::undated(title);
        Self {
            year: year.or_else(|| undated.qualifier_year()),
            ..undated
        }
    }

    fn of_alias(alias: &'title SeriesAlias) -> Self {
        Self {
            year: alias.year,
            ..Self::undated(&alias.title)
        }
    }

    fn undated(title: &'title str) -> Self {
        split_qualifier(title).map_or_else(
            || Self {
                words: series_tokens(title),
                qualifier: None,
                year: None,
            },
            |(words, qualifier)| Self {
                words: series_tokens(words),
                qualifier: Some(qualifier),
                year: None,
            },
        )
    }

    fn is_named_by(&self, name: &[String]) -> bool {
        if self.words.is_empty() {
            return false;
        }
        window_start(&self.words, name).is_some_and(|start| {
            name[..start]
                .iter()
                .all(|token| PREFIX_SAFE_TITLE_TOKENS.contains(&token.as_str()))
                && name[start + self.words.len()..]
                    .iter()
                    .all(|token| self.admits_qualifier(token))
        })
    }

    fn admits_qualifier(&self, token: &str) -> bool {
        if is_four_digit_year(token) {
            series_years_agree(self.year, token.parse().ok())
        } else {
            match self.qualifier {
                Some(SeriesQualifier::Country(code)) => token.eq_ignore_ascii_case(code),
                Some(SeriesQualifier::Year(_)) | None => SERIES_COUNTRY_TOKENS.contains(&token),
            }
        }
    }

    const fn qualifier_year(&self) -> Option<u16> {
        match self.qualifier {
            Some(SeriesQualifier::Year(year)) => Some(year),
            Some(SeriesQualifier::Country(_)) | None => None,
        }
    }
}

impl<'title> SeriesQualifier<'title> {
    fn parse(text: &'title str) -> Option<Self> {
        if is_four_digit_year(text) {
            text.parse().ok().map(Self::Year)
        } else if text.len() == QUALIFIER_COUNTRY_CODE_LEN
            && text.bytes().all(|b| b.is_ascii_alphabetic())
        {
            Some(Self::Country(text))
        } else {
            None
        }
    }
}

// A parenthesised tail that is neither a year nor a country code (`Cosmos (A Spacetime Odyssey)`) is part of the title.
fn split_qualifier(title: &str) -> Option<(&str, SeriesQualifier<'_>)> {
    title
        .trim_end()
        .strip_suffix(QUALIFIER_CLOSE)
        .and_then(|open| open.rsplit_once(QUALIFIER_OPEN))
        .and_then(|(words, inner)| {
            SeriesQualifier::parse(inner.trim()).map(|qualifier| (words, qualifier))
        })
}

fn alternate_names(release_name: &str) -> Vec<Vec<String>> {
    let words: Vec<&str> = release_name.split_whitespace().collect();
    words
        .split(|word| *word == ALTERNATE_NAME_SEPARATOR)
        .map(|name| series_tokens(&name.join(WORD_SEPARATOR)))
        .filter(|tokens| !tokens.is_empty())
        .collect()
}

fn series_tokens(title: &str) -> Vec<String> {
    title_tokens(title)
        .into_iter()
        .fold(SeriesTokens::default(), SeriesTokens::push)
        .finish()
}

#[derive(Default)]
struct SeriesTokens {
    words: Vec<String>,
    letters: Vec<String>,
}

impl SeriesTokens {
    fn push(self, token: String) -> Self {
        let Self {
            mut words,
            mut letters,
        } = self;
        if is_single_character(&token) {
            letters.push(token);
        } else {
            words = join_letters(words, std::mem::take(&mut letters));
            words.push(token);
        }
        Self { words, letters }
    }

    fn finish(self) -> Vec<String> {
        join_letters(self.words, self.letters)
    }
}

fn is_single_character(token: &str) -> bool {
    let mut chars = token.chars();
    chars.next().is_some() && chars.next().is_none()
}

fn join_letters(mut words: Vec<String>, letters: Vec<String>) -> Vec<String> {
    let possessive = matches!(letters.as_slice(), [letter] if letter == POSSESSIVE_SUFFIX);
    match words.last_mut() {
        Some(previous) if possessive => previous.push_str(POSSESSIVE_SUFFIX),
        _ if letters.len() < ACRONYM_MIN_LETTERS => words.extend(letters),
        _ => words.push(letters.concat()),
    }
    words
}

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
    "web",
    "webrip",
    "webflac",
    "dl",
    "cd",
    "cdda",
    "cdr",
    "vinyl",
    "vinylrip",
    "lp",
    "ep",
    "tape",
    "cassette",
    "sacd",
    "hdcd",
    "shm",
    "xrcd",
    "uhqcd",
    "mfsl",
    "dvd",
    "dvda",
    "bluray",
    "bd",
    "sat",
    "dab",
    "fm",
    "dvb",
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

/// Whether `release_name` names `album` — the artist and this album — rather
/// than another album of the artist or another artist's album that shares the
/// searched words.
///
/// The name names the album when
///
/// - it **opens with** the artist — behind nothing but years — and the album
///   title follows it, with nothing between the two but years.
/// - everything after the title is a **qualifier**.
/// - a **bracketed group** is a qualifier wherever it sits, unless
///   it follows the title and holds one of the `OTHER_RELEASE_TOKENS`
///   the album does not own: that is
///   another recording.
/// - the qualifiers may end in the **scene group** a hyphen glues on.
///
/// A name longer than `MAX_RELEASE_NAME_BYTES`, as written or with its accents
/// folded, names nothing.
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
    !runs.names_another_release(release_name, &group)
        && bracket_forms(release_name).iter().any(|name| {
            runs.residuals(name)
                .into_iter()
                .any(|residual| is_qualifier_run(residual, &group))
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
    is_four_digit_year(token)
        && token
            .parse()
            .is_ok_and(|year: u16| ALBUM_YEARS.contains(&year))
}

fn is_qualifier_run(residual: &[String], group: &[String]) -> bool {
    let qualifiers = (!group.is_empty())
        .then(|| residual.strip_suffix(group))
        .flatten()
        // A lone word after the title cannot be told from an album word.
        .filter(|before_group| !before_group.is_empty())
        .unwrap_or(residual);
    qualifiers.iter().enumerate().all(|(at, token)| {
        let before = at.checked_sub(1).and_then(|before| qualifiers.get(before));
        let after = qualifiers.get(at + 1);
        is_album_qualifier(token)
            || before.is_some_and(|before| is_rate_decimal(before, token))
            || (ALBUM_RATE_NUMBERS.contains(&token.as_str())
                && before.is_some()
                && (before.is_some_and(|before| is_rate_or_format(before))
                    || after.is_some_and(|after| {
                        is_rate_or_format(after) || is_rate_decimal(token, after)
                    })))
    })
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

// A tail with a space in it is part of the name (`Animals Deluxe - Live At Knebworth`), not a group, and so is a lone rate number after another (`Animals (1977) 24-96`): one bit depth and sample rate pair.
fn scene_group(release_name: &str) -> Vec<String> {
    release_name
        .trim_end()
        .rsplit_once(SCENE_GROUP_SEPARATOR)
        .filter(|(head, tail)| {
            !tail.is_empty()
                && !tail.contains(char::is_whitespace)
                && !completes_a_rate_pair(head, tail)
        })
        .map(|(_, tail)| album_tokens(tail))
        .unwrap_or_default()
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
    series_tokens(folded)
        .into_iter()
        .filter(|token| token.chars().any(char::is_alphanumeric))
        .collect()
}

fn strip_extension(s: &str) -> &str {
    match s.rsplit_once('.') {
        Some((stem, ext))
            if !ext.is_empty()
                && ext.len() <= 5
                && ext.bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            stem
        }
        _ => s,
    }
}

fn strip_track_prefix(s: &str) -> &str {
    let trimmed = s.trim_start();
    let after_digits = trimmed.trim_start_matches(|c: char| c.is_ascii_digit());
    // No leading digits, or the whole string is digits (a numeric title like
    // "1979") — keep it verbatim. Stripping an all-digit title would erase it and
    // both collide any two such titles at jaro_winkler 1.0.
    if after_digits.len() == trimmed.len() || after_digits.is_empty() {
        return trimmed;
    }
    let stripped = match after_digits.chars().next() {
        Some(c @ ('.' | '-' | ')' | ' ')) => &after_digits[c.len_utf8()..],
        _ => after_digits,
    };
    // A separator with nothing after it (e.g. "05 - ") would leave empty; fall
    // back to the digits-stripped remainder rather than erase the string.
    if stripped.is_empty() {
        after_digits
    } else {
        stripped
    }
}

// An apostrophe is dropped rather than treated as a gap, so the word it sits in stays one word.
fn collapse_non_alphanumeric(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_gap = false;
    for c in s.chars().filter(|&c| !is_apostrophe(c)) {
        if c.is_alphanumeric() {
            out.push(c);
            in_gap = false;
        } else if !in_gap {
            out.push(' ');
            in_gap = true;
        }
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{
        MAX_RELEASE_NAME_BYTES, SeriesAlias, SeriesAliasError, SeriesTitleKey, TargetTitles,
        TitledAlbum, TitledSeries, TitledWork, clean_title, is_disc_image_or_3d_for_target,
        is_disc_image_or_3d_past_title, is_promo_content_for_target, is_promo_content_past_title,
        jaro_winkler, normalize, normalize_file_name, release_names_the_album,
        release_names_the_series, series_years_agree, title_carries_extra_tokens, title_tokens,
    };
    use crate::ReleaseType;

    // A table of the rule's accepting shapes; the ciderd loop tests over the fixture itself are the corpus's authority.
    const CORPUS_SERIES_NAMES: &[(&str, Option<u16>, &str)] = &[
        ("Fallout", Some(2024), "Fallout 2024"),
        ("House of the Dragon", Some(2022), "House of the Dragon"),
        ("Lanterns", Some(2026), "Lanterns 2026"),
        ("Lanterns", Some(2026), "Lanterns"),
        ("MobLand", Some(2025), "MobLand"),
        ("President Curtis", Some(2026), "President Curtis"),
        ("Rick and Morty", Some(2013), "Rick And Morty"),
        ("Rick and Morty", Some(2013), "Rick and Morty /"),
        ("Rick and Morty", Some(2013), "Rick and Morty"),
        ("Secret Level", Some(2024), "Secret Level"),
        ("South Park", Some(1997), "South Park"),
        (
            "Star Trek: Strange New Worlds",
            Some(2022),
            "Star Trek Strange New Worlds",
        ),
        ("Star Wars: Visions", Some(2021), "Star Wars Visions"),
        ("Terminator Zero", Some(2024), "Terminator Zero"),
        ("The Gentlemen", Some(2024), "The Gentlemen 2024"),
        ("The Gentlemen", Some(2024), "The Gentlemen"),
        ("The Terror", Some(2018), "The Terror"),
        (
            "Gordon Ramsay: Uncharted",
            Some(2019),
            "Gordon Ramsay Uncharted",
        ),
        ("The Mighty Nein", Some(2025), "The Mighty Nein /"),
        ("X-Men '97", Some(2024), "X-Men '97 /"),
        ("X-Men '97", Some(2024), "X-Men '97"),
        ("X-Men '97", Some(2024), "X-Men 97"),
        ("X-Men '97", Some(2024), "X-men 97 2024"),
        ("Ugly Americans", Some(2010), "Ugly Americans /"),
        ("Ugly Americans", Some(2010), "Ugly Americans"),
        ("Silo", Some(2023), "Silo (2023)"),
        ("Silo", Some(2023), "Silo 2023"),
        ("Silo", Some(2023), "Silo"),
        ("Cape Fear", Some(2026), "Cape Fear"),
        ("Lucky", Some(2026), "Lucky 2026"),
        ("Samurai Jack", Some(2001), "Samurai Jack"),
        ("Stranger Things", Some(2016), "Stranger Things"),
        ("The Office (US)", Some(2005), "The Office US"),
        ("The Office", Some(2005), "The Office US"),
        ("Doctor Who", Some(2005), "Doctor Who 2005"),
        ("Doctor Who (2005)", Some(2005), "Doctor Who 2005"),
        ("The Terror", Some(2018), "The Terror 2018"),
        (
            "Marvel's Agents of S.H.I.E.L.D.",
            Some(2013),
            "Marvels Agents of S H I E L D",
        ),
        (
            "Marvel's Agents of S.H.I.E.L.D.",
            Some(2013),
            "Marvels Agents of SHIELD",
        ),
        ("Grey's Anatomy", Some(2005), "Greys Anatomy"),
        (
            "Law & Order: Special Victims Unit",
            Some(1999),
            "Law and Order Special Victims Unit",
        ),
        ("Mr. Robot", Some(2015), "Mr Robot"),
        ("The Terror", Some(2018), "the terror"),
        (
            "Stranger Things",
            Some(2016),
            "Очень странные дела / Stranger Things /",
        ),
    ];

    const CORPUS_OTHER_SHOW_NAMES: &[(&str, Option<u16>, &str)] = &[
        (
            "The Terror",
            Some(2018),
            "Outback Terror The Falconio Murder",
        ),
        (
            "The Terror",
            Some(2018),
            "Turning Point 9 11 and the War on Terror",
        ),
        ("The Terror", Some(2018), "The Ghost Town Terror"),
        (
            "Stranger Things",
            Some(2016),
            "Stranger Things Tales from 85",
        ),
        ("Lanterns", Some(2026), "Outrageous Pumpkins"),
        ("The Walking Dead", Some(2010), "The Walking Dead Dead City"),
        (
            "The Walking Dead",
            Some(2010),
            "The Walking Dead Daryl Dixon",
        ),
        ("Rick and Morty", Some(2013), "Rick and Morty The Anime"),
        (
            "Law & Order",
            Some(1990),
            "Law and Order Special Victims Unit",
        ),
        ("Lost", Some(2004), "Lost in Space 2018"),
        ("The Terror", Some(2018), "Terror Lake Drive"),
        ("Doctor Who", Some(2005), "Doctor Who 1963"),
        ("The Office (US)", Some(2005), "The Office UK"),
        (
            "Stranger Things",
            Some(2016),
            "Очень странные дела: Байки из 85-го / Stranger Things: Tales from '85 /",
        ),
    ];

    const ALBUM_RELEASE_NAMES: &[(&str, &str, &str)] = &[
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals (1977) [FLAC]",
        ),
        (
            "Led Zeppelin",
            "Led Zeppelin II",
            "Led Zeppelin - Led Zeppelin II (1969) [FLAC]",
        ),
        (
            "Led Zeppelin",
            "Led Zeppelin",
            "Led Zeppelin - Led Zeppelin (1969) [FLAC]",
        ),
        ("Queen", "Jazz", "Queen - Jazz (1978) [FLAC]"),
        ("Queen", "Jazz", "Queen-Jazz-WEB-2011-ENRiCH"),
        ("Genesis", "Duke", "Genesis - Duke (1980) [FLAC]"),
        ("Queen", "Jazz", "Queen_-_Jazz-(Remastered)-WEB-2011-ENRiCH"),
        (
            "Pink Floyd",
            "Animals",
            "(Progressive Rock) Pink Floyd - Animals - 1977, FLAC (tracks+.cue), lossless",
        ),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - 1977 - Animals [FLAC]",
        ),
        (
            "Pink Floyd",
            "Animals",
            "(1977) Pink Floyd - Animals [FLAC]",
        ),
        ("Pink Floyd", "Animals", "pink.floyd.animals.1977.flac"),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals 1977 Vinyl Rip 24bit 96khz",
        ),
        ("Queen", "Jazz", "Queen - Jazz Deluxe Edition 2CD 2011 FLAC"),
        (
            "Motörhead",
            "Ace of Spades",
            "Motorhead-Ace_Of_Spades-REMASTERED-2005-GROUP",
        ),
        (
            "Björk",
            "Homogenic",
            "Bjork - Homogenic (1997) [FLAC 24-96]",
        ),
        (
            "Simon & Garfunkel",
            "Bookends",
            "Simon and Garfunkel - Bookends (1968) [FLAC]",
        ),
        (
            "Guns N' Roses",
            "Appetite for Destruction",
            "Guns N Roses - Appetite For Destruction (1987) [MP3 320]",
        ),
        (
            "R.E.M.",
            "Automatic for the People",
            "REM - Automatic for the People (1992) [FLAC]",
        ),
        (
            "The Beatles",
            "Abbey Road",
            "Beatles - Abbey Road (1969) [FLAC]",
        ),
        (
            "Pink Floyd",
            "The Dark Side of the Moon",
            "Pink Floyd - Dark Side Of The Moon 1973 FLAC",
        ),
        ("Van Halen", "1984", "Van Halen - 1984 (1984) [FLAC]"),
        (
            "Oasis",
            "(What's the Story) Morning Glory?",
            "Oasis - (What's The Story) Morning Glory? (1995) [FLAC]",
        ),
        (
            "Oasis",
            "(What's the Story) Morning Glory?",
            "Oasis-Whats_The_Story_Morning_Glory-Remastered-2014-GROUP",
        ),
        (
            "Oasis",
            "(What's the Story) Morning Glory?",
            "Oasis - (What's The Story) Morning Glory [2014 Remaster] [3CD Chasing the Sun Edition]",
        ),
        (
            "Fleetwood Mac",
            "Rumours",
            "Fleetwood Mac - Rumours 35th Anniversary Edition 2013 FLAC",
        ),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals - 1977, FLAC (tracks), 24 bit/44.1 kHz",
        ),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals UK 1st Press Vinyl Rip 24/88.2 FLAC",
        ),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals (1977) FLAC EAC",
        ),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals 1977 MFSL FLAC",
        ),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals [FLAC] Lossless Music",
        ),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals (2018 Remix) (2018) Mp3 320kbps [PMEDIA] \u{2b50}\u{fe0f}",
        ),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals (1977) MP3@320",
        ),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals (1977) FLAC 24 96",
        ),
        ("Van Halen", "5150", "Van Halen - 1984 - 5150 [FLAC]"),
        (
            "George Harrison",
            "The Concert for Bangladesh (Live)",
            "George Harrison - The Concert for Bangladesh (Live) [FLAC]",
        ),
    ];

    const OTHER_ALBUM_RELEASE_NAMES: &[(&str, &str, &str)] = &[
        (
            "Led Zeppelin",
            "Led Zeppelin II",
            "Led Zeppelin - Led Zeppelin (1969) [FLAC]",
        ),
        (
            "Led Zeppelin",
            "Led Zeppelin",
            "Led Zeppelin - Led Zeppelin II (1969) [FLAC]",
        ),
        (
            "Led Zeppelin",
            "Led Zeppelin",
            "Led_Zeppelin-Led_Zeppelin_II-REMASTERED-2014-GROUP",
        ),
        (
            "Queen",
            "Jazz",
            "Queen Latifah - Trav'lin' Light (2007) [Jazz] [FLAC]",
        ),
        ("Queen", "Jazz", "Queen - Greatest Hits [Jazz]"),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Discography (1967-2014) [FLAC]",
        ),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals + Wish You Were Here (2CD) [FLAC]",
        ),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals Live 1977 FLAC",
        ),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals Deluxe - Live At Knebworth",
        ),
        ("Genesis", "Duke", "Genesis - Duke 1980 Singles"),
        (
            "Michael Jackson",
            "Thriller",
            "Michael_Jackson-Thriller-CDM-1983-GROUP",
        ),
        ("Pink Floyd", "Animals", "Animals (1977) [FLAC]"),
        ("Pink Floyd", "Animals", "Pink Floyd (1977) [FLAC]"),
        (
            "Led Zeppelin",
            "Led Zeppelin",
            "Led Zeppelin - Led Zeppelin 2 (1969) [FLAC]",
        ),
        (
            "Led Zeppelin",
            "Led Zeppelin",
            "Led Zeppelin - Led Zeppelin 1969 FLAC 2",
        ),
        ("Van Halen", "1984", "Van Halen - 1984 - 5150 [FLAC]"),
        ("Chicago", "Chicago", "Chicago - Chicago 16 (1982) [FLAC]"),
        ("Chicago", "Chicago", "Chicago - Chicago 16 FLAC"),
        (
            "Various Artists",
            "Now That's What I Call Music!",
            "Now That's What I Call Music! 48",
        ),
        (
            "Various Artists",
            "Now That's What I Call Music!",
            "Various Artists - Now That's What I Call Music! 48 (2001) [FLAC]",
        ),
        ("Queen", "Jazz", "Queen-Jazz-WEB-FLAC-Live"),
        ("Queen", "Jazz", "Queen-Jazz-WEB-FLAC-Demos"),
        ("Queen", "Jazz", "Queen-Jazz-2CD-Live"),
        (
            "Led Zeppelin",
            "Led Zeppelin",
            "Led Zeppelin - Led Zeppelin (Live At The Olympia)",
        ),
        (
            "Led Zeppelin",
            "Led Zeppelin",
            "Led Zeppelin - Led Zeppelin (Live Bootleg) [FLAC]",
        ),
        (
            "Led Zeppelin",
            "Led Zeppelin",
            "Led Zeppelin - Led Zeppelin (Tribute) [FLAC]",
        ),
        (
            "Led Zeppelin",
            "Led Zeppelin",
            "Led Zeppelin - Led Zeppelin (Karaoke Version) [FLAC]",
        ),
    ];

    fn undated(title: &str) -> TitledWork<'_> {
        TitledWork { title, year: None }
    }

    const fn dated(title: &str, year: u16) -> TitledWork<'_> {
        TitledWork {
            title,
            year: Some(year),
        }
    }

    const fn series(title: &str, year: Option<u16>) -> TitledSeries<'_> {
        aliased(title, year, &[])
    }

    const fn aliased<'series>(
        title: &'series str,
        year: Option<u16>,
        aliases: &'series [SeriesAlias],
    ) -> TitledSeries<'series> {
        TitledSeries {
            title,
            original_title: None,
            year,
            aliases,
        }
    }

    fn alias(title: &str, year: Option<u16>) -> SeriesAlias {
        SeriesAlias::new(title, year).expect("a valid alias")
    }

    const fn album<'album>(artist: &'album str, title: &'album str) -> TitledAlbum<'album> {
        TitledAlbum {
            artist,
            title,
            release_type: ReleaseType::Album,
        }
    }

    const fn live_album<'album>(artist: &'album str, title: &'album str) -> TitledAlbum<'album> {
        TitledAlbum {
            artist,
            title,
            release_type: ReleaseType::Live,
        }
    }

    #[test]
    fn promo_markers_are_recognised_across_their_shapes() {
        for (target, title) in [
            ("The Odyssey", "The Odyssey The Making Of An Epic 2026"),
            ("Moana 2", "Moana 2 Opening Logos 2026 1080p"),
            ("Moana 2", "Moana 2 Digital Cinema Endings 2026"),
            ("Some Movie", "Some Movie 2026 Behind The Scenes"),
            ("Some Movie", "Some Movie 2026 Featurette"),
            ("Some Movie", "Some Movie Official Trailer 2026"),
            ("Some Movie", "Some Movie 2026 Deleted Scenes"),
            // The fold sees through punctuation, so a marker cannot hide behind it.
            ("Some Movie", "Some Movie (2026) - Making-of"),
        ] {
            assert!(
                is_promo_content_for_target(title, &TargetTitles::new([target])),
                "expected promo marker in {title}"
            );
        }
    }

    #[test]
    fn a_marker_the_target_title_owns_never_fires() {
        // The release-identity gate must never drop the feature itself.
        for (target, title) in [
            (
                "The Interview",
                "The Interview 2014 1080p BluRay x264-SPARKS",
            ),
            ("Trailer Park Boys", "Trailer Park Boys S01E03 1080p WEB"),
            ("Interviews", "Various Artists - Interviews 2020 FLAC"),
            ("The Trailer Park", "Show S01E03 The Trailer Park 1080p WEB"),
        ] {
            assert!(
                !is_promo_content_for_target(title, &TargetTitles::new([target])),
                "expected {title} to survive for {target}"
            );
        }
    }

    #[test]
    fn a_promo_phrase_fires_through_a_targets_own_marker_word() {
        // The exemption is what makes `Trailer Park Boys S01E03` acquirable, and
        // it would otherwise make the series' own promos permanently acquirable
        // too — the word rule can never fire on a word the target owns.
        assert!(is_promo_content_for_target(
            "Trailer Park Boys S02 Official Trailer 1080p",
            &TargetTitles::new(["Trailer Park Boys"])
        ));
        assert!(!is_promo_content_for_target(
            "Trailer Park Boys S01E03 1080p WEB",
            &TargetTitles::new(["Trailer Park Boys"])
        ));
    }

    #[test]
    fn a_marker_outside_every_matched_run_fires_even_when_the_target_owns_it() {
        // The exemption is positional, not a bag of words: a series called
        // *Trailer Park Boys* owns `trailer`, and a global exemption would make
        // its own trailers permanently indistinguishable from its episodes.
        let target = TargetTitles::new(["Trailer Park Boys"]);
        assert!(is_promo_content_for_target(
            "Trailer.Park.Boys.S01E03.1080p.WEB.Trailer",
            &target
        ));
        assert!(!is_promo_content_for_target(
            "Trailer.Park.Boys.S01E03.1080p.WEB",
            &target
        ));
    }

    #[test]
    fn a_disc_image_or_3d_marker_fires_only_outside_the_title() {
        let matrix = TargetTitles::new(["The Matrix"]);
        assert!(
            is_disc_image_or_3d_for_target(
                "The.Matrix.1999.1080p.COMPLETE.UHD.BLU-RAY-GRP",
                &matrix
            ),
            "a complete UHD Blu-ray past the title fires"
        );
        assert!(
            is_disc_image_or_3d_past_title(
                "The.Matrix.1999.1080p.BluRay.H-SBS.x264-GRP",
                "The Matrix"
            ),
            "a half-SBS past the title run fires"
        );
        assert!(
            !is_disc_image_or_3d_for_target(
                "The.ISO.Files.2019.1080p.WEB-DL",
                &TargetTitles::new(["The ISO Files"])
            ),
            "the target's own ISO never fires"
        );
        assert!(
            !is_disc_image_or_3d_past_title("The.ISO.Files.2019.1080p.WEB-DL", "The ISO Files"),
            "an ISO inside the title run never fires"
        );
        assert!(
            !is_disc_image_or_3d_for_target("The.Matrix.1999.1080p.BluRay.x264-SPARKS", &matrix),
            "an encode names no marker"
        );
    }

    #[test]
    fn a_complete_blu_ray_is_a_disc_set_only_when_no_encode_codec_is_named() {
        let show = TargetTitles::new(["Show"]);
        for title in [
            "Show.S01.COMPLETE.BLURAY-GRP",
            "Show.2019.2160p.COMPLETE.UHD.BLURAY.HEVC.TrueHD.7.1-GRP",
            "Show.2019.1080p.COMPLETE.BLURAY.AVC.DTS-HD.MA.5.1-GRP",
        ] {
            assert!(
                is_disc_image_or_3d_for_target(title, &show),
                "{title} is a disc set"
            );
        }
        for title in [
            "Show.S01.Complete.BluRay.1080p.x264-GRP",
            "Show.S01.Complete.BluRay.2160p.x265-GRP",
            "Show.S01.COMPLETE.BLURAY.1080p.H.264-GRP",
            "Show.S01.COMPLETE.BLU-RAY.720p.h265-GRP",
        ] {
            assert!(
                !is_disc_image_or_3d_for_target(title, &show),
                "{title} is an encoded pack"
            );
        }
    }

    #[test]
    fn a_marker_that_is_the_release_group_never_fires() {
        let matrix = TargetTitles::new(["The Matrix"]);
        for title in [
            "The.Matrix.1999.1080p.BluRay.x264-ISO",
            "The.Matrix.1999.1080p.BluRay.x264-3D",
            "The.Matrix.1999.1080p.BluRay.x264-MVC[rarbg]",
        ] {
            assert!(
                !is_disc_image_or_3d_for_target(title, &matrix),
                "{title}: the group is no copy form"
            );
            assert!(
                !is_disc_image_or_3d_past_title(title, "The Matrix"),
                "{title}: the group is no copy form, free-text"
            );
        }
        assert!(
            is_disc_image_or_3d_for_target("The.Matrix.1999.1080p.BluRay.3D-GRP", &matrix),
            "a marker the group is glued to still fires"
        );
    }

    #[test]
    fn a_3_d_title_owns_its_3d_spelled_release() {
        for (target, title) in [
            (
                "Spy Kids 3-D: Game Over",
                "Spy.Kids.3D.Game.Over.2003.1080p.BluRay.x264-GRP",
            ),
            ("Jaws 3-D", "Jaws.3D.1983.1080p.BluRay.x264-GRP"),
            (
                "Spy Kids 3D: Game Over",
                "Spy.Kids.3-D.Game.Over.2003.1080p.BluRay.x264-GRP",
            ),
        ] {
            assert!(
                !is_disc_image_or_3d_for_target(title, &TargetTitles::new([target])),
                "{title} is {target} itself"
            );
        }
        assert!(
            is_disc_image_or_3d_for_target(
                "Jaws.3D.1983.1080p.BluRay.HSBS.x264-GRP",
                &TargetTitles::new(["Jaws 3-D"])
            ),
            "a half-SBS of the 3-D title still fires"
        );
    }

    #[test]
    fn title_tokens_is_the_one_fold_every_comparison_shares() {
        // Lowercased, punctuation collapsed, hyphens split, apostrophes elided —
        // the properties every caller of this fold depends on lining up.
        assert_eq!(
            vec!["star", "trek", "strange", "new", "worlds"],
            title_tokens("Star Trek: Strange New Worlds")
        );
        assert_eq!(vec!["x", "men", "97"], title_tokens("X-Men '97"));
        assert_eq!(
            vec!["show", "s01e03", "the", "trailer", "park"],
            title_tokens("Show.S01E03.The.Trailer.Park")
        );
        assert_eq!(vec!["tom", "and", "jerry"], title_tokens("Tom&Jerry"));
        assert!(title_tokens("   ").is_empty());
    }

    #[test]
    fn target_titles_drop_the_ones_that_fold_to_nothing() {
        assert!(TargetTitles::new(["", "   ", "..."]).is_empty());
        assert!(!TargetTitles::new(["", "Breaking Bad"]).is_empty());
    }

    #[test]
    fn a_marker_outside_the_target_title_still_fires() {
        assert!(is_promo_content_for_target(
            "The Interview 2014 1080p Featurette",
            &TargetTitles::new(["The Interview"])
        ));
        // An exemption is per-token, so a second, unowned marker still fires.
        assert!(is_promo_content_for_target(
            "Trailer Park Boys S01E03 Bloopers",
            &TargetTitles::new(["Trailer Park Boys"])
        ));
    }

    #[test]
    fn a_phrase_marker_fires_whatever_the_target_is() {
        assert!(is_promo_content_for_target(
            "The Making Of The Odyssey",
            &TargetTitles::new(["The Making Of The Odyssey"])
        ));
        assert!(is_promo_content_past_title(
            "The Making Of The Odyssey",
            "The Making Of The Odyssey"
        ));
    }

    #[test]
    fn a_target_less_check_judges_only_past_the_title_run() {
        // `parsed_title` is what `cider_parser::title_of` recovers: the run
        // before the year or the first quality tag.
        assert!(!is_promo_content_past_title(
            "The Interview 2014 1080p BluRay x264-SPARKS",
            "The Interview"
        ));
        assert!(!is_promo_content_past_title(
            "Show S01E03 The Trailer Park 1080p WEB",
            "Show S01E03 The Trailer Park"
        ));
        assert!(is_promo_content_past_title(
            "Movie 2014 TRAILER 1080p",
            "Movie"
        ));
        assert!(is_promo_content_past_title(
            "Some Movie 1080p WEB Sample",
            "Some Movie"
        ));
    }

    #[test]
    fn a_target_less_check_is_a_no_op_without_a_year_or_quality_tag() {
        // Accepted, deliberate residual: `title_of` cuts at the year or
        // the first quality tag and at nothing else, so a name carrying neither
        // is entirely inside its own title run and no word marker can fire. The
        // alternative — the bare position rule — is the false-positive class
        // this replaced. The import legs' episode/movie mapping, the
        // largest-file choice, the bytes-per-minute floor and the scan review
        // screen are the nets that catch what gets through here.
        assert!(!is_promo_content_past_title(
            "Show S01E03 Bloopers",
            "Show S01E03 Bloopers"
        ));
        // The same name with a quality tag DOES have a boundary, and fires.
        assert!(is_promo_content_past_title(
            "Show S01E03 1080p WEB Bloopers",
            "Show S01E03"
        ));
    }

    #[test]
    fn a_target_less_check_always_exempts_the_first_token() {
        // An empty or unrecoverable title run must not turn the opening word of
        // a real title into a promo verdict.
        assert!(!is_promo_content_past_title("Trailer Park Boys", ""));
        assert!(!is_promo_content_past_title("Extras", ""));
    }

    #[test]
    fn extra_tokens_flag_the_odyssey_making_of_shape() {
        assert!(title_carries_extra_tokens(
            undated("The Odyssey"),
            undated("The Odyssey The Making Of An Epic")
        ));
    }

    #[test]
    fn extra_tokens_ignore_edition_and_packaging_tails() {
        for (library, release) in [
            (
                "The Lord of the Rings: The Fellowship of the Ring",
                "The Lord of the Rings: The Fellowship of the Ring Extended Edition",
            ),
            ("Blade Runner", "Blade Runner - The Final Cut"),
            ("Dune: Part Two", "Dune Part Two IMAX"),
            ("Aliens", "Aliens (1986) Special Edition"),
        ] {
            assert!(
                !title_carries_extra_tokens(undated(library), undated(release)),
                "{release} must stay acquirable for {library}"
            );
        }
    }

    #[test]
    fn extra_tokens_ignore_a_language_run_between_title_and_year() {
        // Scene groups write the language between the title and the year.
        // The caller passes the pre-year run
        // (`cider_parser::title_of`), so the fixtures are that run rather than
        // the whole release name.
        for (library, release) in [
            ("Amelie", "Amelie TRUEFRENCH"),
            ("Downfall", "Downfall German DL"),
            ("Parasite", "Parasite MULTi VFF"),
            ("The Great Beauty", "The Great Beauty ITA Sub"),
            ("Roma", "Roma VOSTFR"),
        ] {
            assert!(
                !title_carries_extra_tokens(undated(library), undated(release)),
                "{release} must stay acquirable for {library}"
            );
        }
    }

    #[test]
    fn extra_tokens_allow_an_article_or_year_before_the_library_title() {
        // A library row titled `Odyssey` still matches the scene form that spells
        // the article; the prefix-safe set is what keeps the position rule from
        // over-rejecting.
        assert!(!title_carries_extra_tokens(
            dated("Odyssey", 2026),
            dated("The Odyssey", 2026)
        ));
        assert!(!title_carries_extra_tokens(
            dated("Odyssey", 2026),
            dated("2026 The Odyssey", 2026)
        ));
    }

    #[test]
    fn extra_tokens_reject_a_leading_language_tag_by_design() {
        // Intended behaviour, not an oversight: nothing distinguishes a leading
        // `TRUEFRENCH` that is a language tag from a leading word that is part of
        // the title, and admitting the trailing vocabulary in front is exactly
        // what accepted `Greek Wedding` for `Wedding`. Scene names put the
        // language AFTER the title, which is the form the acceptance path serves.
        assert!(title_carries_extra_tokens(
            undated("Amelie"),
            undated("TRUEFRENCH Amelie")
        ));
        assert!(title_carries_extra_tokens(
            undated("Amelie"),
            undated("MULTi Amelie")
        ));
        // The trailing form of the same tag stays accepted.
        assert!(!title_carries_extra_tokens(
            undated("Amelie"),
            undated("Amelie TRUEFRENCH")
        ));
    }

    #[test]
    fn extra_tokens_reject_a_release_that_only_contains_the_library_title() {
        // Position is the whole of the rule. `greek`, `italian` and `the`
        // are all legitimate TRAILING tags, so judging the leading tokens by the
        // ignorable list read every one of these as the same film.
        for (library, release) in [
            ("Wedding", "Greek Wedding"),
            ("Job", "The Italian Job"),
            ("Doll", "Russian Doll"),
            ("The Odyssey", "Inside The Odyssey"),
        ] {
            assert!(
                title_carries_extra_tokens(undated(library), undated(release)),
                "{release} must not be accepted for {library}"
            );
        }
    }

    #[test]
    fn extra_tokens_read_a_corroborated_aka_residual_as_an_alternate_title() {
        assert!(!title_carries_extra_tokens(
            dated("The Wages of Fear", 1953),
            dated("The Wages of Fear AKA Le Salaire de la Peur", 1953)
        ));
        assert!(!title_carries_extra_tokens(
            dated("The Handmaiden", 2016),
            dated("The Handmaiden AKA Ah-ga-ssi", 2016)
        ));
        // ±1 absorbs a release/rerelease disagreement.
        assert!(!title_carries_extra_tokens(
            dated("Nightmare City", 1980),
            dated("Nightmare City a.k.a. Incubo sulla citta contaminata", 1981)
        ));
    }

    #[test]
    fn extra_tokens_reject_an_aka_run_that_names_a_sequel() {
        // The years can agree and the claim still be false: a sequel's own title
        // re-contains the original's, or carries a part/chapter marker.
        assert!(title_carries_extra_tokens(
            dated("The Godfather", 1972),
            dated("The Godfather AKA The Godfather Part II", 1972)
        ));
        assert!(title_carries_extra_tokens(
            dated("Dune", 2021),
            dated("Dune AKA Chapter Two", 2021)
        ));
        assert!(title_carries_extra_tokens(
            dated("Kill Bill", 2003),
            dated("Kill Bill AKA Kill Bill Vol 2", 2003)
        ));
    }

    #[test]
    fn extra_tokens_reject_an_uncorroborated_aka_residual() {
        // `AKA` is a claim the uploader makes and nothing in the words checks it,
        // so a sequel or a different film in the series wears exactly its shape.
        // The year is the independent evidence; with none, the claim fails.
        assert!(title_carries_extra_tokens(
            dated("Alien", 1979),
            undated("Alien AKA Aliens")
        ));
        assert!(title_carries_extra_tokens(
            dated("The Godfather", 1972),
            undated("The Godfather AKA The Godfather Part II")
        ));
        assert!(title_carries_extra_tokens(
            dated("The Godfather", 1972),
            dated("The Godfather AKA The Godfather Part II", 1974)
        ));
        // Leading text before the library title is not the AKA shape at all.
        assert!(title_carries_extra_tokens(
            dated("The Odyssey", 2026),
            dated("Inside The Odyssey AKA The Making", 2026)
        ));
    }

    #[test]
    fn extra_tokens_stay_silent_when_the_library_title_is_absent() {
        // An alternate or localised title shares no contiguous run; the caller
        // cannot tell it from junk, so the predicate must not guess.
        assert!(!title_carries_extra_tokens(
            undated("The Odyssey"),
            undated("Odyssee")
        ));
        assert!(!title_carries_extra_tokens(
            undated("The Odyssey"),
            undated("The Odyssey")
        ));
        // A release title shorter than the library title is never "extra".
        assert!(!title_carries_extra_tokens(
            undated("The Odyssey"),
            undated("Odyssey")
        ));
    }

    #[test]
    fn extra_tokens_see_through_punctuation_and_hyphens() {
        assert!(title_carries_extra_tokens(
            undated("The Odyssey"),
            undated("The.Odyssey.Making-of.An.Epic")
        ));
    }

    #[test]
    fn corpus_shaped_names_of_the_series_name_it() {
        let refused: Vec<String> = CORPUS_SERIES_NAMES
            .iter()
            .filter(|(title, year, name)| !release_names_the_series(series(title, *year), name))
            .map(|(title, year, name)| format!("{title} ({year:?}) <- {name:?}"))
            .collect();
        assert!(
            refused.is_empty(),
            "releases of the series were refused:\n{}",
            refused.join("\n"),
        );
    }

    #[test]
    fn corpus_shaped_names_of_other_shows_do_not_name_the_series() {
        let accepted: Vec<String> = CORPUS_OTHER_SHOW_NAMES
            .iter()
            .filter(|(title, year, name)| release_names_the_series(series(title, *year), name))
            .map(|(title, year, name)| format!("{title} ({year:?}) <- {name:?}"))
            .collect();
        assert!(
            accepted.is_empty(),
            "releases of other shows were accepted:\n{}",
            accepted.join("\n"),
        );
    }

    #[test]
    fn a_release_named_after_the_original_title_names_the_series() {
        let money_heist = TitledSeries {
            title: "Money Heist",
            original_title: Some("La casa de papel"),
            year: Some(2017),
            aliases: &[],
        };
        for (expected, name) in [
            (true, "La Casa de Papel"),
            (true, "Money Heist"),
            // The alias is a whole title too: extending it is another show.
            (false, "La Casa de Papel Corea"),
        ] {
            assert_eq!(
                expected,
                release_names_the_series(money_heist, name),
                "whether {name:?} names Money Heist",
            );
        }
    }

    #[test]
    fn a_year_beside_the_title_must_agree_with_the_first_air_year() {
        for (expected, title, year, name) in [
            // ±1 absorbs a premiere that straddles the new year; beyond it the
            // year names another series of the same title.
            (
                true,
                "Battlestar Galactica",
                Some(2004),
                "Battlestar Galactica 2003",
            ),
            (
                false,
                "Battlestar Galactica",
                Some(2004),
                "Battlestar Galactica 1978",
            ),
            // With no first-air year on record there is nothing to contradict.
            (
                true,
                "Battlestar Galactica",
                None,
                "Battlestar Galactica 1978",
            ),
            // A year the library title carries stands in for a missing one.
            (false, "Doctor Who (2005)", None, "Doctor Who 1963"),
        ] {
            assert_eq!(
                expected,
                release_names_the_series(series(title, year), name),
                "whether {name:?} names {title} ({year:?})",
            );
        }
    }

    #[test]
    fn a_country_the_library_title_carries_pins_the_release() {
        for (expected, title, name) in [
            // Omitting the library's qualifier is fine; contradicting it is not.
            (true, "The Office (US)", "The Office"),
            (false, "The Office (US)", "The Office AU"),
            // A code outside the scene set is still the library's own qualifier.
            (true, "Stromberg (DE)", "Stromberg DE"),
            (true, "Stromberg (DE)", "Stromberg"),
            // A parenthesised tail that is neither a year nor a code is title
            // words.
            (false, "Cosmos (A Spacetime Odyssey)", "Cosmos"),
        ] {
            assert_eq!(
                expected,
                release_names_the_series(series(title, None), name),
                "whether {name:?} names {title}",
            );
        }
    }

    #[test]
    fn a_franchise_before_the_series_title_is_another_show_by_design() {
        // Deliberate, like the movie rule's leading-word refusal: nothing tells
        // `Star Wars Andor` from `The Ghost Town Terror`, where the leading words
        // really do name another show. Only articles may precede the title.
        assert!(
            !release_names_the_series(series("Andor", Some(2022)), "Star Wars Andor"),
            "a franchise prefix names another show",
        );
        assert!(
            release_names_the_series(series("Office", None), "The Office"),
            "an article may precede the title",
        );
    }

    #[test]
    fn a_possessive_split_at_its_apostrophe_folds_back_to_its_word() {
        for (title, name) in [
            ("Grey's Anatomy", "Grey s Anatomy"),
            (
                "Marvel's Agents of S.H.I.E.L.D.",
                "Marvel s Agents of S H I E L D",
            ),
        ] {
            assert!(
                release_names_the_series(series(title, None), name),
                "{name:?} names {title}",
            );
        }
    }

    #[test]
    fn a_title_that_is_itself_a_year_is_matched_as_title_words() {
        assert!(
            release_names_the_series(series("1883", Some(2021)), "1883"),
            "the title 1883 names the series 1883",
        );
        assert!(
            !release_names_the_series(series("1883", Some(2021)), "1923"),
            "another year-shaped title names another series",
        );
    }

    #[test]
    fn a_title_ending_in_a_year_like_word_keeps_it_as_a_title_word() {
        for (expected, name) in [
            (true, "Blade Runner 2099"),
            (true, "Blade Runner 2099 2026"),
            (false, "Blade Runner 2026"),
            (false, "Blade Runner"),
        ] {
            assert_eq!(
                expected,
                release_names_the_series(series("Blade Runner 2099", Some(2026)), name),
                "whether {name:?} names Blade Runner 2099",
            );
        }
    }

    #[test]
    fn an_empty_name_or_an_unfoldable_title_names_nothing() {
        for (title, name) in [
            ("The Terror", ""),
            ("The Terror", " / "),
            ("...", "The Terror"),
        ] {
            assert!(
                !release_names_the_series(series(title, None), name),
                "{name:?} does not name {title:?}",
            );
        }
    }

    #[test]
    fn a_release_named_after_an_alias_names_the_series() {
        let aliases = [alias("Great Greek Myths The Iliad", Some(2019))];
        let myths = aliased("Great Greek Myths", Some(2016), &aliases);
        for (expected, name) in [
            (true, "Great Greek Myths The Iliad 2019"),
            (true, "Great Greek Myths The Iliad"),
            // The alias is a whole title: extending it is another show.
            (false, "Great Greek Myths The Iliad Extended 2019"),
            // A year beside the alias is read against the alias's own year.
            (true, "Great Greek Myths The Iliad 2020"),
            (false, "Great Greek Myths The Iliad 2016"),
            (false, "Great Greek Myths The Iliad 2022"),
            // The display title keeps the first-air year.
            (true, "Great Greek Myths 2015"),
            (false, "Great Greek Myths 2019"),
        ] {
            assert_eq!(
                expected,
                release_names_the_series(myths, name),
                "whether {name:?} names Great Greek Myths with its Iliad alias",
            );
        }
    }

    #[test]
    fn a_yearless_alias_admits_any_year_beside_it() {
        let aliases = [alias("Great Greek Myths The Odyssey", None)];
        let myths = aliased("Great Greek Myths", Some(2016), &aliases);
        for (expected, name) in [
            (true, "Great Greek Myths The Odyssey 2020"),
            (true, "Great Greek Myths The Odyssey 1990"),
            (true, "Great Greek Myths The Odyssey"),
            (false, "Great Greek Myths 2019"),
        ] {
            assert_eq!(
                expected,
                release_names_the_series(myths, name),
                "whether {name:?} names Great Greek Myths with a yearless Odyssey alias",
            );
        }
    }

    #[test]
    fn a_series_is_named_in_the_year_of_the_title_naming_the_release() {
        let aliases = [
            alias("Great Greek Myths The Iliad", Some(2019)),
            alias("Great Greek Myths The Odyssey", None),
        ];
        let myths = aliased("Great Greek Myths", Some(2016), &aliases);
        for (expected, name, year) in [
            (true, "Great Greek Myths 2016", 2016),
            (true, "Great Greek Myths The Iliad 2019", 2019),
            // The display title's year is not the alias's, nor the other way round.
            (false, "Great Greek Myths The Iliad 2016", 2016),
            (false, "Great Greek Myths 2019", 2019),
            // Within ±1 the title names the release, but not in exactly that year.
            (false, "Great Greek Myths The Iliad 2020", 2020),
            // A yearless alias carries no year to be named in.
            (false, "Great Greek Myths The Odyssey 2020", 2020),
        ] {
            assert_eq!(
                expected,
                myths.is_named_in_year(name, year),
                "whether Great Greek Myths is named in {year} by {name:?}",
            );
        }
    }

    #[test]
    fn a_series_without_a_first_air_year_is_named_in_the_year_its_title_carries() {
        let undated = series("Doctor Who (2005)", None);
        let dated = series("Doctor Who", Some(2005));
        for (series, label) in [(undated, "Doctor Who (2005)"), (dated, "Doctor Who 2005")] {
            for (expected, name, year) in [
                (true, "Doctor Who 2005", 2005),
                // Within ±1 the title names the release, but not in exactly that year.
                (false, "Doctor Who 2006", 2006),
            ] {
                assert_eq!(
                    expected,
                    series.is_named_in_year(name, year),
                    "whether {label} is named in {year} by {name:?}",
                );
            }
        }
    }

    #[test]
    fn an_alias_keeps_its_title_trimmed_and_collapsed() {
        let alias = alias("  Great  Greek\tMyths   The Iliad ", Some(2019));
        assert_eq!(
            ("Great Greek Myths The Iliad", Some(2019)),
            (alias.title(), alias.year()),
            "an alias stores its title with its whitespace trimmed and collapsed, and its year",
        );
    }

    #[test]
    fn an_alias_refuses_a_title_with_no_word() {
        for title in ["", "   ", "...", " - / "] {
            assert_eq!(
                Err(SeriesAliasError::Empty),
                SeriesAlias::new(title, None),
                "{title:?} holds no word",
            );
        }
    }

    #[test]
    fn an_alias_refuses_a_title_past_512_bytes() {
        assert_eq!(
            (Err(SeriesAliasError::TooLong), true),
            (
                SeriesAlias::new(&"x".repeat(513), None),
                SeriesAlias::new(&"x".repeat(512), None).is_ok(),
            ),
            "an alias of 513 bytes is refused and one of 512 is kept",
        );
    }

    #[test]
    fn an_alias_refuses_a_parenthesised_year_or_country() {
        for title in [
            "Great Greek Myths (2019)",
            "The Office (US)",
            "Stromberg (de)",
        ] {
            assert_eq!(
                Err(SeriesAliasError::CarriesQualifier),
                SeriesAlias::new(title, None),
                "{title:?} carries its qualifier in parentheses",
            );
        }
        assert!(
            SeriesAlias::new("Cosmos (A Spacetime Odyssey)", None).is_ok(),
            "a parenthesised tail that is neither a year nor a country is title words",
        );
    }

    #[test]
    fn an_alias_refuses_a_year_that_is_not_four_digits() {
        for year in [0, 999, 10_000] {
            assert_eq!(
                Err(SeriesAliasError::BadYear(year)),
                SeriesAlias::new("Great Greek Myths The Iliad", Some(year)),
                "{year} is not a four-digit year",
            );
        }
        for year in [1000, 9999] {
            assert!(
                SeriesAlias::new("Great Greek Myths The Iliad", Some(year)).is_ok(),
                "{year} is a four-digit year",
            );
        }
    }

    #[test]
    fn a_title_key_drops_articles_qualifiers_dots_and_case() {
        assert_eq!(
            (
                SeriesTitleKey::of("Iliad"),
                SeriesTitleKey::of("SHIELD"),
                SeriesTitleKey::of("doctor who"),
            ),
            (
                SeriesTitleKey::of("The Iliad"),
                SeriesTitleKey::of("S.H.I.E.L.D."),
                SeriesTitleKey::of("Doctor Who (2005)"),
            ),
            "a leading article, the dots of an acronym, a parenthesised year and case do not \
             change a key",
        );
        assert_ne!(
            SeriesTitleKey::of("The Iliad"),
            SeriesTitleKey::of("The Odyssey"),
            "two titles of different words have different keys",
        );
    }

    #[test]
    fn an_alias_collides_with_a_series_a_name_of_either_could_name() {
        let iliad_elsewhere = [alias("Great Greek Myths The Iliad", Some(2016))];
        for (expected, alias, other, case) in [
            (
                true,
                alias("The Office US", None),
                series("The Office (US)", None),
                "the alias read as a release names the other series",
            ),
            (
                true,
                alias("Doctor Who 2005", None),
                series("Doctor Who", Some(2005)),
                "a year in the alias's words is a qualifier of the other title",
            ),
            (
                true,
                alias("Doctor Who", Some(1963)),
                series("Doctor Who (2005)", None),
                "the other title read as a release names the alias, years ignored",
            ),
            (
                true,
                alias("Great Greek Myths The Iliad", Some(2019)),
                aliased("Myths", None, &iliad_elsewhere),
                "the other series holds the same alias with another year",
            ),
            (
                false,
                alias("The Office UK", None),
                series("The Office (US)", None),
                "the other title's country pins another show",
            ),
            (
                false,
                alias("Great Greek Myths The Iliad", Some(2019)),
                series("Great Greek Myths", Some(2016)),
                "the alias extends the other title by words",
            ),
        ] {
            assert_eq!(expected, alias.collides_with(other), "{case}");
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_deserialised_alias_passes_the_constructor() {
        let kept: SeriesAlias = serde_json::from_str(r#"{"title":" The  Iliad ","year":2019}"#)
            .expect("a valid alias deserialises");
        assert_eq!(
            (
                alias("The Iliad", Some(2019)),
                true,
                Some(r#"{"title":"The Iliad","year":2019}"#.to_owned()),
            ),
            (
                kept.clone(),
                serde_json::from_str::<SeriesAlias>(r#"{"title":"The Iliad (2019)","year":null}"#)
                    .is_err(),
                serde_json::to_string(&kept).ok(),
            ),
            "deserialising runs the constructor, and an alias serialises as its title and year",
        );
    }

    #[test]
    fn names_of_the_album_name_it() {
        let refused: Vec<String> = ALBUM_RELEASE_NAMES
            .iter()
            .filter(|(artist, title, name)| !release_names_the_album(album(artist, title), name))
            .map(|(artist, title, name)| format!("{artist} - {title} <- {name:?}"))
            .collect();
        assert!(
            refused.is_empty(),
            "releases of the album were refused:\n{}",
            refused.join("\n"),
        );
    }

    #[test]
    fn names_of_another_album_do_not_name_it() {
        let accepted: Vec<String> = OTHER_ALBUM_RELEASE_NAMES
            .iter()
            .filter(|(artist, title, name)| release_names_the_album(album(artist, title), name))
            .map(|(artist, title, name)| format!("{artist} - {title} <- {name:?}"))
            .collect();
        assert!(
            accepted.is_empty(),
            "releases of another album were accepted:\n{}",
            accepted.join("\n"),
        );
    }

    #[test]
    fn a_release_name_without_the_album_accents_names_it() {
        let refused: Vec<&str> = [
            (
                "M\u{1ed9}ng Tuy\u{1ebf}t",
                "Artist - Mong Tuyet (2001) [FLAC]",
            ),
            ("\u{1e2}lfred", "Artist - Aelfred (2001) [FLAC]"),
            // The Catalan middle dot joins its letters, written apart or inside `ŀ`.
            ("Co\u{140}lecci\u{f3}", "Artist - Colleccio (2001) [FLAC]"),
            ("Col\u{b7}lecci\u{f3}", "Artist - Colleccio (2001) [FLAC]"),
        ]
        .into_iter()
        .filter(|&(title, name)| !release_names_the_album(album("Artist", title), name))
        .map(|(title, _)| title)
        .collect();
        assert!(refused.is_empty(), "refused for {refused:?}");
    }

    #[test]
    fn a_lone_word_after_the_title_is_refused_even_as_a_scene_group() {
        // Deliberate: a word glued on after the title reads exactly like an album
        // word, so `Pink_Floyd-Animals-GROUP` is refused for the same reason
        // `Led_Zeppelin-Led_Zeppelin-II` must be. A group is a group only behind a
        // qualifier (`…-2011-GROUP`).
        for (artist, title, name) in [
            (
                "Led Zeppelin",
                "Led Zeppelin",
                "Led_Zeppelin-Led_Zeppelin-II",
            ),
            ("Pink Floyd", "Animals", "Pink_Floyd-Animals-GROUP"),
        ] {
            assert!(
                !release_names_the_album(album(artist, title), name),
                "{name:?} is refused for {title}",
            );
        }
        assert!(
            release_names_the_album(
                album("Pink Floyd", "Animals"),
                "Pink_Floyd-Animals-2011-GROUP"
            ),
            "a group behind a qualifier is a scene group",
        );
    }

    #[test]
    fn a_collaboration_credit_before_the_artist_is_refused_by_design() {
        // Like the series rule's franchise prefix: nothing tells `Lou Reed &
        // Metallica` from `Queen Latifah`, where the extra words really do name
        // another artist.
        assert!(
            !release_names_the_album(
                album("Metallica", "Lulu"),
                "Lou Reed & Metallica - Lulu (2011) [FLAC]"
            ),
            "a name opening with another credit is refused",
        );
    }

    #[test]
    fn a_bracket_is_a_qualifier_unless_it_names_another_release() {
        for (expected, name) in [
            (
                true,
                "Led Zeppelin - Led Zeppelin [Remastered] (Deluxe Edition) {2014}",
            ),
            (true, "Led Zeppelin - Led Zeppelin (1969"),
            (true, "Led Zeppelin - Led Zeppelin (2018 Remix) [FLAC]"),
            (false, "Led Zeppelin - Led Zeppelin (Live At The Olympia)"),
            (false, "Led Zeppelin - Led Zeppelin Live At The Olympia"),
        ] {
            assert_eq!(
                expected,
                release_names_the_album(album("Led Zeppelin", "Led Zeppelin"), name),
                "whether {name:?} names Led Zeppelin",
            );
        }
    }

    #[test]
    fn an_other_release_word_the_library_title_owns_does_not_refuse_the_album() {
        // A live album whose title carries the word is still its own release;
        // the same bracket on another album is a live recording of it.
        assert!(
            release_names_the_album(
                album("George Harrison", "The Concert for Bangladesh (Live)"),
                "George Harrison - The Concert for Bangladesh (Live) [FLAC]"
            ),
            "the title owns `live`",
        );
        assert!(
            !release_names_the_album(
                album("George Harrison", "All Things Must Pass"),
                "George Harrison - All Things Must Pass (Live) [FLAC]"
            ),
            "a bracketed `live` the title does not own is another recording",
        );
    }

    #[test]
    fn a_leading_genre_bracket_never_refuses_the_album() {
        // RuTracker opens a name with the genre, before the artist; `Instrumental`
        // there says what the music is, not which recording this is.
        for (artist, title, name) in [
            (
                "Joe Satriani",
                "Surfing with the Alien",
                "(Instrumental Rock) Joe Satriani - Surfing with the Alien - 1987, FLAC (tracks+.cue), lossless",
            ),
            (
                "Explosions in the Sky",
                "The Earth Is Not a Cold Dead Place",
                "(Post-Rock, Instrumental) Explosions in the Sky - The Earth Is Not a Cold Dead Place - 2003, FLAC (image+.cue)",
            ),
        ] {
            assert!(
                release_names_the_album(album(artist, title), name),
                "{name:?} names {title}",
            );
        }
        assert!(
            release_names_the_album(
                album("Pink Floyd", "Animals"),
                "(Live) Pink Floyd - Animals [FLAC]"
            ),
            "a bracket before the artist is read as a genre, whatever it says",
        );
    }

    #[test]
    fn an_edition_bracket_and_the_brackets_after_it_never_refuse_the_album() {
        for (artist, title, name) in [
            (
                "Nirvana",
                "Nevermind",
                "Nirvana - Nevermind (20th Anniversary Super Deluxe Edition, incl. Live at the Paramount) [FLAC]",
            ),
            (
                "Pink Floyd",
                "The Dark Side of the Moon",
                "Pink Floyd - The Dark Side of the Moon (Immersion Box Set, Demos & Live) [FLAC]",
            ),
            (
                "The Beatles",
                "Let It Be",
                "The Beatles - Let It Be (Super Deluxe) (Sessions) [FLAC]",
            ),
            (
                "Pink Floyd",
                "Animals",
                "Pink Floyd - Animals (Remastered) (Live) [FLAC]",
            ),
        ] {
            assert!(
                release_names_the_album(album(artist, title), name),
                "{name:?} names {title}",
            );
        }
        assert!(
            !release_names_the_album(
                album("Led Zeppelin", "Led Zeppelin"),
                "Led Zeppelin - Led Zeppelin (Live At The Olympia) (Remastered) [FLAC]"
            ),
            "an edition bracket after an other-release bracket does not excuse it",
        );
    }

    #[test]
    fn a_live_album_owns_the_words_naming_a_live_recording() {
        // Neither title spells `live`: *Unplugged* and *Alive!* say it themselves,
        // and a MusicBrainz Live release type says it for any title.
        for (artist, title, name) in [
            (
                "Eric Clapton",
                "Unplugged",
                "Eric Clapton - Unplugged (Live) [FLAC]",
            ),
            ("KISS", "Alive!", "KISS - Alive! (Live) [FLAC]"),
        ] {
            assert!(
                release_names_the_album(album(artist, title), name),
                "{name:?} names {title}",
            );
        }
        let made_in_japan = "Deep Purple - Made in Japan (Live) [FLAC]";
        assert!(
            release_names_the_album(live_album("Deep Purple", "Made in Japan"), made_in_japan),
            "a live album's release calls itself live",
        );
        assert!(
            !release_names_the_album(album("Deep Purple", "Made in Japan"), made_in_japan),
            "a studio album's live recording is another release",
        );
    }

    #[test]
    fn a_live_album_still_refuses_every_other_kind_of_release() {
        for name in [
            "Eric Clapton - Unplugged (Tribute) [FLAC]",
            "Eric Clapton - Unplugged (Karaoke) [FLAC]",
            "Eric Clapton - Unplugged (Demos) [FLAC]",
        ] {
            assert!(
                !release_names_the_album(album("Eric Clapton", "Unplugged"), name),
                "{name:?} is another release of Unplugged",
            );
        }
    }

    #[test]
    fn a_studio_album_refuses_a_live_tribute_or_karaoke_release() {
        for name in [
            "Led Zeppelin - Led Zeppelin (Live At The Olympia) [FLAC]",
            "Led_Zeppelin-Led_Zeppelin-2014-FLAC-Live",
            "Led Zeppelin - Led Zeppelin (Tribute) [FLAC]",
            "Led Zeppelin - Led Zeppelin (Karaoke) [FLAC]",
        ] {
            assert!(
                !release_names_the_album(album("Led Zeppelin", "Led Zeppelin"), name),
                "{name:?} is another release of Led Zeppelin",
            );
        }
    }

    #[test]
    fn a_bare_rate_number_counts_only_beside_a_format_or_rate() {
        for (expected, name) in [
            (true, "Pink Floyd - Animals (1977) FLAC 24 96"),
            (true, "Pink Floyd - Animals 1977 24bit 96"),
            (true, "Pink Floyd - Animals FLAC 44.1"),
            (false, "Pink Floyd - Animals 1977 24"),
            (false, "Pink Floyd - Animals 24 96 FLAC"),
        ] {
            assert_eq!(
                expected,
                release_names_the_album(album("Pink Floyd", "Animals"), name),
                "whether {name:?} names Animals",
            );
        }
    }

    #[test]
    fn a_hyphenated_rate_pair_ending_the_name_is_a_rate_not_a_scene_group() {
        for (expected, name) in [
            (true, "Pink Floyd - Animals (1977) 24-96"),
            (true, "Pink Floyd - Animals 1977 Vinyl Rip 24-96"),
            (true, "Pink Floyd - Animals (1977) [FLAC 24-96]"),
            // `(2018 Remix)` is a qualifier only as a bracket dropped whole, and
            // that leaves the bare `24` straight after the title, where it
            // numbers an album; read as words, `remix` is not a copy qualifier.
            (false, "Pink Floyd - Animals (2018 Remix) 24-96"),
        ] {
            assert_eq!(
                expected,
                release_names_the_album(album("Pink Floyd", "Animals"), name),
                "whether {name:?} names Animals",
            );
        }
    }

    #[test]
    fn a_name_past_the_length_cap_names_nothing() {
        let prefix = "Pink Floyd - Animals";
        let padding = " flac".repeat((MAX_RELEASE_NAME_BYTES - prefix.len()) / " flac".len());
        let at_cap = format!("{prefix}{padding}");
        let at_cap = format!(
            "{at_cap}{}",
            " ".repeat(MAX_RELEASE_NAME_BYTES - at_cap.len())
        );
        let past_cap = format!("{at_cap} ");
        let animals = album("Pink Floyd", "Animals");
        assert_eq!(
            (true, false),
            (
                release_names_the_album(animals, &at_cap),
                release_names_the_album(animals, &past_cap)
            ),
            "a name at the cap is read; one byte past it names nothing",
        );
    }

    #[test]
    fn a_short_name_whose_fold_passes_the_length_cap_names_nothing() {
        // U+FDFA is 3 bytes and folds to 33: a name of 323 bytes folds to 3323, one of 623 to 6623.
        let animals = album("Pink Floyd", "Animals");
        let name = |marks: usize| format!("Pink Floyd - Animals [{}]", "\u{fdfa}".repeat(marks));
        assert_eq!(
            (true, false),
            (
                release_names_the_album(animals, &name(100)),
                release_names_the_album(animals, &name(200))
            ),
            "a name folding under the cap is read; one folding past it names nothing",
        );
    }

    #[test]
    fn an_empty_name_or_an_unfoldable_artist_or_title_names_nothing() {
        for (artist, title, name) in [
            ("Pink Floyd", "Animals", ""),
            ("Pink Floyd", "Animals", "[FLAC] (1977)"),
            ("...", "Animals", "Pink Floyd - Animals"),
            ("Pink Floyd", "...", "Pink Floyd - Animals"),
        ] {
            assert!(
                !release_names_the_album(album(artist, title), name),
                "{name:?} does not name {artist:?} - {title:?}",
            );
        }
    }

    #[test]
    fn series_years_agree_within_one_year_or_when_either_is_unknown() {
        for (expected, series_year, written_year) in [
            (true, Some(2005), Some(2005)),
            (true, Some(2005), Some(2006)),
            (true, Some(2005), Some(2004)),
            (false, Some(2005), Some(2007)),
            (false, Some(2005), Some(1963)),
            (true, None, Some(1963)),
            (true, Some(2005), None),
        ] {
            assert_eq!(
                expected,
                series_years_agree(series_year, written_year),
                "whether {written_year:?} agrees with {series_year:?}",
            );
        }
    }

    #[test]
    fn normalize_file_name_strips_extension_and_track_prefix() {
        for (file_name, expected) in [
            ("01_-_Hello_World.flac", "hello world"),
            ("02. Goodbye (Blue) Sky.flac", "goodbye blue sky"),
            ("Song", "song"),
        ] {
            assert_eq!(
                expected,
                normalize_file_name(file_name),
                "{file_name:?} reads without its extension and track number",
            );
        }
    }

    #[test]
    fn normalize_keeps_a_title_leading_number_and_dotted_number() {
        for (title, expected) in [
            ("7 Days", "7 days"),
            ("20syl", "20syl"),
            ("Modeselektion Vol.03", "modeselektion vol 03"),
            ("Dr.Dre", "dr dre"),
            ("Type.Raw", "type raw"),
            ("99.9%", "99 9"),
        ] {
            assert_eq!(expected, normalize(title), "{title:?} reads as a title");
        }
    }

    #[test]
    fn normalize_keeps_a_pure_numeric_title() {
        // A numeric title must survive normalisation rather than be stripped to
        // empty (the track-prefix stripper must leave an all-digit input alone).
        for fold in [normalize, normalize_file_name] {
            assert_eq!("1979", fold("1979"), "an all-digit title keeps its digits");
        }
    }

    #[test]
    fn normalize_caps_an_oversized_input() {
        let huge = format!("{}.flac", "a".repeat(20_000));
        for fold in [normalize, normalize_file_name] {
            assert!(
                fold(&huge).len() <= 512,
                "an oversized input is cut to at most 512 bytes",
            );
        }
    }

    #[test]
    fn a_name_capped_inside_a_character_cuts_before_it() {
        // Byte 512 falls inside the 256th two-byte `é`, so the cut keeps 255 of them.
        let name = format!("a{}", "é".repeat(300));
        assert_eq!(
            format!("a{}", "é".repeat(255)),
            normalize(&name),
            "the cap steps back to the character boundary below it",
        );
    }

    #[test]
    fn normalize_elides_an_apostrophe_instead_of_splitting_its_word() {
        // A scene file name drops the apostrophe a track title carries, so both
        // sides must read the same words: `dont`, never `don t`.
        assert_eq!(
            "queen dont stop me now",
            normalize_file_name("12-queen-dont_stop_me_now.flac"),
            "the scene file name folds to its words",
        );
        for title in [
            "Don't Stop Me Now",
            "Don\u{2019}t Stop Me Now",
            "Don\u{2018}t Stop Me Now",
            "Don\u{02BC}t Stop Me Now",
            "Don`t Stop Me Now",
        ] {
            assert_eq!(
                "dont stop me now",
                normalize(title),
                "the apostrophe in {title:?} is elided",
            );
        }
        assert_eq!(
            "rock n roll",
            normalize("Rock 'n' Roll"),
            "apostrophes around a word elide without joining it to its neighbours",
        );
    }

    #[test]
    fn jaro_winkler_scores_identical_strings_one() {
        assert!((jaro_winkler("fight club", "fight club") - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn jaro_winkler_scores_disjoint_strings_below_confidence() {
        assert!(jaro_winkler("ok computer", "kid a") < 0.92);
    }

    #[test]
    fn clean_title_folds_a_library_title_to_its_scene_form() {
        assert_eq!(
            "Star Trek Strange New Worlds",
            clean_title("Star Trek: Strange New Worlds"),
        );
        assert_eq!("Sex Love and Goop", clean_title("Sex, Love & Goop"));
        assert_eq!(
            "Marvels Jessica Jones",
            clean_title("Marvel's Jessica Jones")
        );
        assert_eq!(
            "Whose Line Is It Anyway US",
            clean_title("Whose Line Is It Anyway (US)")
        );
    }

    #[test]
    fn clean_title_leaves_an_already_clean_title_byte_identical() {
        // The search side builds its indexer query through this fold, so a title
        // that is already scene-shaped must survive it unchanged — including the
        // ASCII hyphen and the digits a `9-1-1` style title depends on.
        assert_eq!("Breaking Bad", clean_title("Breaking Bad"));
        assert_eq!("X-Men 97", clean_title("X-Men 97"));
        assert_eq!("9-1-1 Lone Star", clean_title("9-1-1 Lone Star"));
    }

    #[test]
    fn clean_title_is_idempotent() {
        // The import side folds a title recovered from a scene name (already
        // punctuation-free) and compares it to the folded library title, so a
        // second application must be a no-op or the two sides drift again.
        for raw in [
            "Star Trek: Strange New Worlds",
            "Sex, Love & Goop",
            "X-Men '97",
            "Marvel\u{2019}s Agents",
        ] {
            let once = clean_title(raw);
            assert_eq!(once, clean_title(&once), "fold is idempotent for {raw}");
        }
    }

    #[test]
    fn clean_title_separates_a_scene_underscore() {
        assert_eq!("The Northman", clean_title("The_Northman"));
    }

    #[test]
    fn clean_title_elides_a_leading_and_a_curly_apostrophe() {
        assert_eq!("X-Men 97", clean_title("X-Men '97"));
        assert_eq!("Marvels", clean_title("Marvel\u{2019}s"));
    }

    #[test]
    fn clean_title_folds_a_unicode_dash_to_an_ascii_hyphen() {
        assert_eq!("X-Men 97", clean_title("X\u{2013}Men '97"));
        assert_eq!("Spider-Man", clean_title("Spider\u{2014}Man"));
    }

    #[test]
    fn clean_title_collapses_and_trims_whitespace() {
        assert_eq!("X-Men 97", clean_title("  X-Men    97  "));
    }
}
