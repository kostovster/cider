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
mod test {
    use crate::{MAX_INPUT_LEN, ParsedRelease, normalise, parse};

    use super::{series_name_of, series_title_of, series_year_of, tag_onset, title_of};

    #[test]
    fn tag_onset_is_the_year_else_the_first_quality_tag() {
        assert_eq!(
            [Some(2), Some(3), Some(2), None],
            [
                "Fight.Club.1999.1080p.BluRay.x264-FLUX",
                "Deadpool & Wolverine [2024, WEB-DL 1080p] Dub (MovieDalen)",
                "Some.Documentary.1080p.WEB-DL-GROUP",
                "Just A Title",
            ]
            .map(onset),
            "the tags begin at the year, else at the first quality tag",
        );
    }

    #[test]
    fn tag_onset_skips_past_a_season_marker_after_the_year() {
        assert_eq!(
            [Some(5), Some(1)],
            [
                "Show.2021.S02E02.Ep.Title.1080p",
                "Show.2021.S02E02.Ep.Title"
            ]
            .map(onset),
            "past a season marker after the year the tags begin at the next quality tag, else at the year",
        );
    }

    #[test]
    fn title_truncates_at_year() {
        let stem = "Fight.Club.1999.1080p.BluRay.x264-FLUX";
        let p = parse(stem);
        assert_eq!("Fight Club", title_of(stem, &p));
    }

    #[test]
    fn title_handles_spaces_and_year() {
        let stem = "The Matrix 1999 2160p WEB-DL";
        let p = parse(stem);
        assert_eq!("The Matrix", title_of(stem, &p));
    }

    #[test]
    fn title_truncates_at_quality_tag_when_no_year() {
        let stem = "Some.Documentary.1080p.WEB-DL-GROUP";
        let p = parse(stem);
        assert_eq!("Some Documentary", title_of(stem, &p));
    }

    #[test]
    fn title_cuts_at_the_year_ahead_of_a_hyphen_glued_run() {
        let stem = "Harry Potter and the Philosophers Stone (2001) 720p-550MB-YIFY";
        let p = parse(stem);
        assert_eq!(
            "Harry Potter and the Philosophers Stone",
            title_of(stem, &p)
        );
    }

    #[test]
    fn title_keeps_hyphenated_title_words() {
        let stem = "Spider-Man.2002.1080p.BluRay.x264-GRP";
        assert_eq!("Spider-Man", title_of(stem, &parse(stem)));
        let stem = "X-Men.2000.720p.BluRay.x264-GRP";
        assert_eq!("X-Men", title_of(stem, &parse(stem)));
    }

    #[test]
    fn residual_a_hyphen_bordering_a_short_glued_tag_breaks_the_title_word() {
        // Accepted residual (normalise module doc): `4K` qualifies, so
        // `Cam-4K-Show` splits and the title key carries a word break there.
        let stem = "The.Cam-4K-Show.2019.720p.WEBRip.x264-GRP";
        assert_eq!("The Cam 4K-Show", title_of(stem, &parse(stem)));
    }

    #[test]
    fn a_long_hyphen_glued_run_trims() {
        // Hostile input at the length cap: about 800 glued hyphens still split,
        // the movie cut lands on the first tag, and with no marker or year the
        // series title keeps every piece.
        let copies = MAX_INPUT_LEN / 5;
        let run = "720p-".repeat(copies);
        let every_piece = format!("{}720p-", "720p ".repeat(copies - 1));
        assert_eq!(
            (String::new(), every_piece),
            (title_of(&run, &parse(&run)), series_title_of(&run)),
        );
    }

    #[test]
    fn title_cuts_at_a_bracket_glued_year() {
        // The year and source are glued onto the alternate-title bracket; the
        // cut must land on the year piece, not swallow the whole name.
        let stem = "Formula 51 [The 51st State][2001]DVDRIP.XVID.[Eng]-DUQA";
        let p = parse(stem);
        assert_eq!("Formula 51 [The 51st State]", title_of(stem, &p));
    }

    #[test]
    fn title_is_whole_stem_when_no_year_or_tag() {
        let stem = "Just A Title";
        let p = parse(stem);
        assert_eq!("Just A Title", title_of(stem, &p));
    }

    #[test]
    fn title_strips_trailing_separator_before_year() {
        // Plex-style movie names put a ` - ` between the title and the year;
        // the separator token must not survive into the match key.
        let stem = "Some Movie - 2024 1080p WEB-DL";
        let p = parse(stem);
        assert_eq!("Some Movie", title_of(stem, &p));
    }

    #[test]
    fn title_cuts_at_bracketed_plex_year() {
        // A plex library folder pins its year in parens; the year match must
        // see through the brackets so the title stops before it.
        let p = ParsedRelease {
            year: Some(1968),
            ..ParsedRelease::default()
        };
        assert_eq!(
            "2001 A Space Odyssey",
            title_of("2001 A Space Odyssey (1968)", &p)
        );
    }

    #[test]
    fn series_title_cuts_at_the_season_marker() {
        assert_eq!(
            "Breaking Bad",
            series_title_of("Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP"),
        );
        assert_eq!(
            "Blood of Zeus",
            series_title_of("Blood.of.Zeus.S03E07.Land.of.the.Dead.1080p.Web.h264-kawaii"),
        );
        assert_eq!(
            "The Wire",
            series_title_of("The.Wire.S01E01.720p.BluRay.x264-GROUP"),
        );
    }

    #[test]
    fn series_title_cuts_at_a_year_before_the_marker() {
        assert_eq!(
            "Doctor Who",
            series_title_of("Doctor.Who.2005.S01E01.1080p.WEB-DL"),
        );
    }

    #[test]
    fn series_title_handles_bare_season_and_season_word() {
        assert_eq!("Show", series_title_of("Show.S05.1080p.WEB-DL"));
        assert_eq!("Show", series_title_of("Show Season 5 1080p"));
    }

    #[test]
    fn series_title_strips_trailing_separator_from_plex_names() {
        assert_eq!(
            "House of the Dragon",
            series_title_of("House of the Dragon - S03E04 - Tumbleton"),
        );
        assert_eq!(
            "Terminator Zero",
            series_title_of("Terminator Zero - S01E01 - Model 101"),
        );
    }

    #[test]
    fn series_title_drops_bracketed_plex_year() {
        // A plex series folder `Show (2019)` must drop the parenthesised year
        // the same way a bare pre-marker year is dropped.
        assert_eq!("Show", series_title_of("Show (2019)"));
    }

    #[test]
    fn series_name_keeps_the_qualifiers_written_before_the_marker() {
        // The year and the country tell same-titled series apart, so the name a
        // release gives its series keeps both — where the match key drops the
        // year.
        assert_eq!(
            "Doctor Who 2005",
            series_name_of("Doctor.Who.2005.S13E01.1080p.WEB.h264-GRP"),
        );
        assert_eq!(
            "The Office US",
            series_name_of("The.Office.US.S01E01.1080p.WEB-DL.DD5.1.H.264-GRP"),
        );
        assert_eq!(
            "Silo (2023)",
            series_name_of("Silo (2023) Season 1 S01 (1080p ATVP WEB-DL x265"),
        );
    }

    #[test]
    fn series_name_ends_at_the_marker_not_at_a_year() {
        // A year after the marker is an air year, and a title that is itself a
        // year is still the title.
        assert_eq!(
            "House of the Dragon",
            series_name_of("House of the Dragon S03E04 2026 1080p HMAX WEB-DL"),
        );
        assert_eq!("1883", series_name_of("1883.S01E01.1080p.WEB.h264-GRP"));
        assert_eq!(
            "Outrageous Pumpkins",
            series_name_of("Outrageous.Pumpkins.S01E01.7.Deadly.Jack-o-Lanterns.720p"),
        );
    }

    #[test]
    fn series_name_keeps_every_rutracker_alternate_name() {
        assert_eq!(
            "Очень странные дела / Stranger Things /",
            series_name_of(
                "Очень странные дела / Stranger Things / S4E1-9 of 9 [2022, WEB-DL 1080p]"
            ),
        );
    }

    #[test]
    fn series_name_strips_a_trailing_separator_and_keeps_a_markerless_name_whole() {
        assert_eq!(
            "Stranger Things",
            series_name_of("Stranger Things - Season 3 S03 - 2019 - 1080p WEB"),
        );
        assert_eq!("Just A Title", series_name_of("Just A Title"));
    }

    #[test]
    fn series_name_ends_at_the_lower_x_marker() {
        // The parser reads `1x03` / `01x03` as S01E03, so the name ends there
        // exactly as it does at `S01E03`.
        assert_eq!(
            "The Terror",
            series_name_of("The.Terror.1x03.720p.HDTV.x264-GRP"),
        );
        assert_eq!(
            "The Terror",
            series_name_of("The Terror 01x03 720p HDTV x264-GRP"),
        );
        // A pixel dimension is not a season: the parser caps the lower-x
        // season at two digits.
        assert_eq!("Show 640x480", series_name_of("Show 640x480 S01E01 1080p"));
    }

    #[test]
    fn series_name_ends_at_a_season_span_and_at_complete_series() {
        for (stem, name) in [
            ("Breaking.Bad.S01-S04.1080p.BluRay", "Breaking Bad"),
            ("Breaking Bad - Seasons 1 and 2", "Breaking Bad"),
            ("Breaking.Bad.Complete.Series.1080p.BluRay", "Breaking Bad"),
            ("Breaking Bad The Complete Series 1080p", "Breaking Bad"),
            (
                "Breaking Bad (2008) - COMPLETE SERIES",
                "Breaking Bad (2008)",
            ),
            ("The Complete Works 1080p", "The Complete Works 1080p"),
        ] {
            assert_eq!(name, series_name_of(stem), "{stem}");
        }
    }

    #[test]
    fn the_word_season_ends_the_name_only_before_its_number() {
        assert_eq!(
            "Open Season",
            series_name_of("Open.Season.S01E01.1080p.WEB.h264-GRP"),
        );
        assert_eq!(
            "Hunting Season",
            series_name_of("Hunting Season S02 1080p WEB-DL x264-GRP"),
        );
        assert_eq!("Show", series_name_of("Show Season 5 1080p"));
    }

    #[test]
    fn the_import_match_key_ends_at_the_same_markers() {
        // The match key shares the marker with the series name, so the import
        // reads the same title the acquisition rule judged.
        assert_eq!(
            "The Terror",
            series_title_of("The.Terror.1x03.720p.HDTV.x264-GRP"),
        );
        assert_eq!(
            "Open Season",
            series_title_of("Open.Season.S01E01.1080p.WEB.h264-GRP"),
        );
        // A year after the word is still the year cut, not a season number.
        assert_eq!(
            "Hunting Season",
            series_title_of("Hunting.Season.2012.S02E01.1080p.WEB.h264-GRP"),
        );
    }

    #[test]
    fn a_series_titled_as_a_year_keeps_its_title() {
        assert_eq!(
            [
                ("1883".to_owned(), None),
                ("1883".to_owned(), Some(2021)),
                ("1923".to_owned(), None),
                ("1883".to_owned(), Some(2021)),
            ],
            [
                "1883.S01E01.1080p.WEB-DL.x264-GRP",
                "1883.2021.S01E01.1080p.WEB-DL.x264-GRP",
                "1923",
                "1883 (2021)",
            ]
            .map(|stem| (series_title_of(stem), series_year_of(stem))),
            "a year leading the name is the series title, and a year after it stays the year",
        );
    }

    #[test]
    fn a_series_title_holding_a_year_keeps_it_before_the_series_year() {
        assert_eq!(
            [
                ("Blade Runner 2099".to_owned(), Some(2026)),
                ("Blade Runner 2099".to_owned(), Some(2026)),
                ("Blade Runner".to_owned(), Some(2099)),
                ("Doctor Who".to_owned(), Some(2005)),
            ],
            [
                "Blade Runner 2099 (2026)",
                "Blade.Runner.2099.2026.S01E01.1080p.WEB.H264-CAKES",
                "Blade.Runner.2099.S01E01.1080p.WEB.H264-CAKES",
                "Doctor.Who.2005.1080p.WEB-DL.2160",
            ]
            .map(|stem| (series_title_of(stem), series_year_of(stem))),
            "of two years in a row the last is the series year; a lone year stays the cut",
        );
    }

    #[test]
    fn a_name_past_the_input_cap_reads_as_nothing() {
        // The ceiling `parse` applies to an indexer-supplied title: a name at
        // it is read, one byte past it reads as nothing.
        let prefix = "Doctor.Who.2005.S01E01.";
        let at_cap = format!("{prefix}{}", "x".repeat(MAX_INPUT_LEN - prefix.len()));
        let past_cap = format!("{at_cap}x");
        let read = |stem: &str| {
            (
                title_of(stem, &parse(stem)),
                series_title_of(stem),
                series_name_of(stem),
                series_year_of(stem),
            )
        };
        assert_eq!(
            (
                "Doctor Who".to_owned(),
                "Doctor Who".to_owned(),
                "Doctor Who 2005".to_owned(),
                Some(2005),
            ),
            read(&at_cap),
        );
        assert_eq!(
            (String::new(), String::new(), String::new(), None),
            read(&past_cap),
        );
    }

    #[test]
    fn series_year_is_the_year_before_the_marker() {
        assert_eq!(
            Some(1963),
            series_year_of("Doctor.Who.1963.S01E01.576p.BluRay.x264-GRP"),
        );
        assert_eq!(
            Some(2023),
            series_year_of("Silo (2023) Season 1 S01 (1080p ATVP WEB-DL"),
        );
    }

    #[test]
    fn series_year_ignores_an_air_year_after_the_marker() {
        assert_eq!(
            None,
            series_year_of("House of the Dragon S03E04 2026 1080p HMAX WEB-DL"),
        );
        assert_eq!(None, series_year_of("Breaking.Bad.S03E07.1080p.WEB-DL"));
    }

    fn onset(name: &str) -> Option<usize> {
        tag_onset(&normalise::tokenise(name), parse(name).year)
    }
}
