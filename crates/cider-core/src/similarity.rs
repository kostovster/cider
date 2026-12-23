//! Title-matching string primitives shared by the album-match soft gate
//! (`cider-search`), the library-scan title→candidate scorer (`cider-metadata`),
//! and the import matchers (`cider-import`), promoted here so they share one
//! implementation without a lateral crate dependency.
//!
//! [`clean_title`] is the separate, lossless-by-design fold to the **scene form**
//! of a title: it is what the search side sends to an indexer and what the import
//! side keys its library match on, so a punctuated library title cannot be
//! grabbed by one and rejected by the other.

mod album_name;
mod copy_markers;
mod film_name;
mod series_name;

pub use album_name::{TitledAlbum, release_names_the_album};
pub use copy_markers::{
    TargetTitles, is_disc_image_or_3d_for_target, is_disc_image_or_3d_past_title,
    is_promo_content_for_target, is_promo_content_past_title,
};
pub use film_name::{TitledWork, title_carries_extra_tokens};
pub use series_name::{
    SeriesAlias, SeriesAliasError, SeriesTitleKey, TitledSeries, release_names_the_series,
    series_years_agree,
};

// `jaro_winkler` is O(len1·len2), and one caller (`cider-search`'s album gate) feeds it peer-authored filenames that can be arbitrarily long, so an uncapped compare pins a core.
const MAX_NAME_BYTES: usize = 512;

// Far narrower than `IGNORABLE_TITLE_TOKENS`, which governs the residual *after* the title. The same word is safe in one position and not the other: `Greek`, `Italian` and `Russian` are ordinary trailing language tags and ordinary leading title words.
const PREFIX_SAFE_TITLE_TOKENS: &[&str] = &["the", "a", "an"];

const WORD_SEPARATOR: &str = " ";

// The token a possessive leaves when an uploader turns its apostrophe into a space (`Grey s Anatomy`).
const POSSESSIVE_SUFFIX: &str = "s";

// The fewest consecutive single-character tokens that read as a dotted acronym (`S.H.I.E.L.D.`) rather than a lone letter (`X-Men`).
const ACRONYM_MIN_LETTERS: usize = 2;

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

fn is_four_digit_year(token: &str) -> bool {
    token.len() == 4 && token.bytes().all(|b| b.is_ascii_digit())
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
    use super::{clean_title, jaro_winkler, normalize, normalize_file_name, title_tokens};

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
