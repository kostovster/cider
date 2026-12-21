//! Pre-tokenisation normalisation pass.
//!
//! Accepted residual: a short tag that is also a title word splits off when it
//! is glued to a quality tag (`The.Cam-4K-Show` → `Cam`, `4K-Show`) and is read
//! as the source, because guarding short-tag neighbours would also block
//! legitimate splits such as `WEB-1080p`.
//!
//! Extension stripping is codec-aware: a trailing dot-token that is itself a
//! recognised audio codec (`Artist.Album.2017.FLAC`, `Album.MP3`) is a scene
//! quality tag, not a file extension, and is kept so the codec extractor can
//! see it.

const STRIPPED_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "avi", "m4v", "mov", "wmv", "flv", "webm", "ts", "mpg", "mpeg", "flac", "mp3",
    "m4a", "ogg", "wav", "opus", "aac", "wma", "aif", "aiff",
];

const PATH_SEPARATOR: char = '/';
const BRACKET_OPEN: char = '[';
const BRACKET_CLOSE: char = ']';
const DOT: char = '.';
const UNDERSCORE: char = '_';
const SPACE: char = ' ';
const HYPHEN: char = '-';

// The shorter tags (`TS`, `TC`, `WP`, `BD`, `CAM`, `DVD`, `WEB`, `AVC`, `UHD`) double as ordinary title words (`Cam` in `Cam-Girl-Diaries`), and the extractors keep their first hit, so a glued piece that short counts only when it carries a digit (`4K`, `AV1`).
const MIN_LETTERS_ONLY_TAG_LEN: usize = 4;

// What joins the parts of a scene word (`Car-24BIT-WEB-FLAC-2022-YumYum`,
// `MP3@320kbps`, `(1994)(flac`).
const GLUE_SEPARATORS: &[char] = &['-', '@', ',', '(', ')', '[', ']', '{', '}'];

/// Run the full normalisation pipeline. Pure — no allocations beyond
/// the returned `Vec`.
#[must_use]
pub fn tokenise(input: &str) -> Vec<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let basename = strip_path(trimmed);
    let no_ext = strip_extension(basename);
    let no_prefix = strip_bracket_prefixes(no_ext);
    let collapsed = collapse_separators(no_prefix);

    collapsed.split_whitespace().fold(Vec::new(), push_token)
}

/// Trim bracket, paren, and comma punctuation from both ends of a single
/// token. Inner dashes are never touched, so
/// `WEB-DL` and `x264-NTb` are unaffected.
// The tokeniser collapsing brackets globally would break the scene `-[GROUP]` release-group convention.
pub fn trim_bracket_edges(token: &str) -> &str {
    token.trim_matches(|c| matches!(c, '[' | ']' | '(' | ')' | ','))
}

/// Append the whitespace-free `word` to `tokens`, split where a quality tag is
/// glued to its neighbours so the exact-match extractors see the tag alone.
///
/// A word holding no glued resolution, source or video-codec tag is appended
/// whole, so hyphenated title words (`Spider-Man`, `X-Men`) never change.
/// Linear in the length of `word`.
pub fn push_token(tokens: Vec<String>, word: &str) -> Vec<String> {
    debug_assert!(
        !word.contains(char::is_whitespace),
        "push_token takes one whitespace-free word"
    );
    if word
        .split([BRACKET_CLOSE, HYPHEN])
        .any(is_glued_quality_tag)
    {
        word.split_inclusive(BRACKET_CLOSE)
            .fold(tokens, push_hyphen_run)
    } else {
        push_piece(tokens, word)
    }
}

/// The non-empty parts of the whitespace-free `token` between its dashes,
/// `@`, commas and brackets, in order.
pub fn glued_parts(token: &str) -> impl Iterator<Item = &str> + use<'_> {
    debug_assert!(
        !token.contains(char::is_whitespace),
        "glued_parts takes one whitespace-free token"
    );
    token.split(GLUE_SEPARATORS).filter(|part| !part.is_empty())
}

fn strip_path(s: &str) -> &str {
    // A `/` is only a path separator when the whole input is path-shaped —
    // carries no whitespace. RuTracker bilingual titles glue their Russian
    // and English halves with ` / ` and their director blocks list authors as
    // `(A, / B)`; splitting those on the last slash discards the entire title
    // before the marker. A real path or filename
    // (`/downloads/dir/Foo.S01E01.mkv`) has no interior whitespace, so the
    // guard keeps stripping those while leaving spaced titles intact.
    if s.contains(char::is_whitespace) {
        return s;
    }
    s.rsplit(PATH_SEPARATOR).next().unwrap_or(s)
}

fn strip_extension(s: &str) -> &str {
    let Some(dot_idx) = s.rfind(DOT) else {
        return s;
    };
    let ext = &s[dot_idx + 1..];
    let ext_lower = ext.to_ascii_lowercase();
    if STRIPPED_EXTENSIONS.contains(&ext_lower.as_str()) && !is_audio_codec_tag(ext) {
        &s[..dot_idx]
    } else {
        s
    }
}

// The codec extractor's own vocabulary is the authority, so this never drifts from what the parser recognises.
fn is_audio_codec_tag(ext: &str) -> bool {
    crate::audio_codec::extract(&[ext.to_owned()]).is_some()
}

fn strip_bracket_prefixes(s: &str) -> &str {
    let mut remaining = s.trim_start();
    loop {
        let next = strip_one_bracket_prefix(remaining);
        if next.len() == remaining.len() {
            break remaining;
        }
        remaining = next.trim_start();
    }
}

fn strip_one_bracket_prefix(s: &str) -> &str {
    if !s.starts_with(BRACKET_OPEN) {
        return s;
    }
    s.find(BRACKET_CLOSE)
        .map_or(s, |close_idx| s[close_idx + 1..].trim_start())
}

fn collapse_separators(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_was_space = false;
    for ch in s.chars() {
        // `/` is a token separator too, not just a leading path marker: after
        // the whitespace-guarded `strip_path`, a spaced title keeps its slashes,
        // and a slash-glued token (`WEB-DL/1080p`, a `1992/2023` reissue pair, a
        // `11/4/1992` date) must split so the per-dimension extractors see the
        // clean value instead of a glued blob.
        let mapped = if ch == DOT || ch == UNDERSCORE || ch == PATH_SEPARATOR {
            SPACE
        } else {
            ch
        };
        if mapped == SPACE {
            if !last_was_space {
                out.push(SPACE);
            }
            last_was_space = true;
        } else {
            out.push(mapped);
            last_was_space = false;
        }
    }
    out
}

fn push_hyphen_run(tokens: Vec<String>, run: &str) -> Vec<String> {
    // Each piece splits at every hyphen that borders a quality tag, except its final hyphen: that one glues the scene group on, so the group extractor still reads it.
    let tail_hyphen = run.rfind(HYPHEN).unwrap_or_default();
    let (tokens, start) = run[..tail_hyphen]
        .match_indices(HYPHEN)
        .map(|(hyphen, _)| hyphen)
        .filter(|&hyphen| borders_glued_quality_tag(run, hyphen))
        .fold((tokens, 0), |(tokens, start), hyphen| {
            (
                push_piece(tokens, &run[start..hyphen]),
                hyphen + HYPHEN.len_utf8(),
            )
        });
    push_piece(tokens, &run[start..])
}

fn borders_glued_quality_tag(run: &str, hyphen: usize) -> bool {
    debug_assert!(
        run.is_char_boundary(hyphen) && run[hyphen..].starts_with(HYPHEN),
        "borders_glued_quality_tag takes the byte offset of a hyphen in run"
    );
    let before = run[..hyphen].rsplit(HYPHEN).next().unwrap_or_default();
    let after = run[hyphen + HYPHEN.len_utf8()..]
        .split(HYPHEN)
        .next()
        .unwrap_or_default();
    is_glued_quality_tag(before) || is_glued_quality_tag(after)
}

fn is_glued_quality_tag(piece: &str) -> bool {
    let bare = trim_bracket_edges(piece);
    // The extractors' own vocabularies, so the split never drifts from what
    // they read. A video codec is not parsed, but a glued one still splits off
    // so the source and group beside it are read.
    (MIN_LETTERS_ONLY_TAG_LEN <= bare.len() || bare.contains(|c: char| c.is_ascii_digit()))
        && (crate::resolution::match_token(bare).is_some()
            || crate::source::match_at(bare, None).is_some()
            || crate::video_codec::is_tag(bare))
}

fn push_piece(mut tokens: Vec<String>, piece: &str) -> Vec<String> {
    if !piece.is_empty() {
        tokens.push(piece.to_owned());
    }
    tokens
}

#[cfg(test)]
mod test {
    use super::{glued_parts, tokenise};

    #[test]
    fn a_glued_token_splits_at_dashes_at_signs_commas_and_brackets() {
        for (token, parts) in [
            (
                "Car-24BIT-WEB-FLAC-2022-YumYum",
                vec!["Car", "24BIT", "WEB", "FLAC", "2022", "YumYum"],
            ),
            ("MP3@320kbps", vec!["MP3", "320kbps"]),
            ("(1994)(flac", vec!["1994", "flac"]),
            ("[MP3,", vec!["MP3"]),
            ("{x}-", vec!["x"]),
            ("Title", vec!["Title"]),
            ("--", Vec::new()),
        ] {
            assert_eq!(parts, glued_parts(token).collect::<Vec<_>>(), "{token}");
        }
    }

    #[test]
    fn empty_input_returns_empty() {
        assert!(tokenise("").is_empty());
        assert!(tokenise("   ").is_empty());
    }

    #[test]
    fn strips_known_video_extension() {
        assert_eq!(vec!["Foo".to_owned()], tokenise("Foo.mkv"));
        assert_eq!(vec!["Foo".to_owned()], tokenise("Foo.MP4"));
    }

    #[test]
    fn strips_known_audio_extension() {
        // A plain container extension that is NOT also a codec tag is stripped.
        assert_eq!(vec!["Track".to_owned()], tokenise("Track.m4a"));
        assert_eq!(vec!["Track".to_owned()], tokenise("Track.ogg"));
        assert_eq!(vec!["Track".to_owned()], tokenise("Track.wav"));
    }

    #[test]
    fn keeps_trailing_audio_codec_tag_not_as_extension() {
        // A trailing dot-token that is a recognised audio codec is a scene
        // quality tag, not a file extension — it must survive tokenisation so
        // the codec extractor sees it. Dotted-trailing-codec music release shapes
        // would otherwise lose the codec and classify as unknown quality.
        assert_eq!(
            vec![
                "Artist".to_owned(),
                "Album".to_owned(),
                "2017".to_owned(),
                "FLAC".to_owned(),
            ],
            tokenise("Artist.Album.2017.FLAC"),
        );
        assert_eq!(
            vec!["Some".to_owned(), "Album".to_owned(), "MP3".to_owned()],
            tokenise("Some.Album.MP3"),
        );
        assert_eq!(
            vec!["Album".to_owned(), "MP3".to_owned()],
            tokenise("Album.MP3"),
        );
    }

    #[test]
    fn leaves_unknown_extension_alone() {
        assert_eq!(
            vec!["Foo".to_owned(), "weirdext".to_owned()],
            tokenise("Foo.weirdext"),
        );
    }

    #[test]
    fn strips_leading_path() {
        assert_eq!(
            vec!["Foo".to_owned(), "S01E01".to_owned()],
            tokenise("/downloads/dir/Foo.S01E01.mkv"),
        );
    }

    #[test]
    fn keeps_slash_separated_bilingual_title() {
        // A spaced ` / `-separated bilingual title is not a path: the marker
        // after the last slash must survive alongside the title before it.
        let toks = tokenise("South Park / S1E1-E13 of 13 [1997]");
        assert!(toks.contains(&"S1E1-E13".to_owned()));
        assert_eq!("South", toks[0]);
    }

    #[test]
    fn splits_slash_glued_tokens() {
        // In a spaced title (which the whitespace guard keeps whole), a
        // `/`-glued quality or date token splits so each side is its own token
        // for the dimension extractors.
        let toks = tokenise("Show 2020 WEB-DL/1080p x264");
        assert!(toks.contains(&"WEB-DL".to_owned()));
        assert!(toks.contains(&"1080p".to_owned()));
        let date = tokenise("ITV Chart Show 11/4/1992");
        assert!(date.contains(&"1992".to_owned()));
    }

    #[test]
    fn still_strips_spaceless_path() {
        // A whitespace-free path keeps the leading-path strip: only the
        // basename survives.
        assert_eq!(
            "Show",
            tokenise("/downloads/dir/Show.S01E05.1080p.WEB-DL-GRP.mkv")[0],
        );
    }

    #[test]
    fn strips_leading_bracket_prefixes() {
        let toks = tokenise("[TR24][OF] Adam F - Colours Revisited - 2025 (Drum & Bass)");
        assert_eq!("Adam", toks[0]);
    }

    #[test]
    fn collapses_dots_and_underscores() {
        assert_eq!(
            vec![
                "Foo".to_owned(),
                "Bar".to_owned(),
                "Baz".to_owned(),
                "Quux".to_owned(),
            ],
            tokenise("Foo.Bar_Baz Quux"),
        );
    }

    #[test]
    fn collapses_runs_of_spaces() {
        assert_eq!(vec!["A".to_owned(), "B".to_owned()], tokenise("A     B"),);
    }

    #[test]
    fn preserves_dashes_inside_tokens() {
        let toks = tokenise("Foo WEB-DL x264-NTb");
        assert!(toks.contains(&"WEB-DL".to_owned()));
        assert!(toks.contains(&"x264-NTb".to_owned()));
    }

    #[test]
    fn splits_a_hyphen_glued_quality_tag_off_the_group_tail() {
        assert_eq!(
            vec![
                "Movie".to_owned(),
                "720p".to_owned(),
                "550MB-YIFY".to_owned()
            ],
            tokenise("Movie 720p-550MB-YIFY"),
        );
    }

    #[test]
    fn keeps_hyphenated_title_words_whole() {
        assert_eq!(
            vec![
                "Spider-Man".to_owned(),
                "X-Men".to_owned(),
                "Jay-Z".to_owned()
            ],
            tokenise("Spider-Man X-Men Jay-Z"),
        );
    }

    #[test]
    fn keeps_a_short_tag_word_glued_inside_a_title() {
        assert_eq!(
            vec!["The".to_owned(), "Cam-Girl-Diaries".to_owned()],
            tokenise("The Cam-Girl-Diaries"),
        );
    }

    #[test]
    fn splits_a_bracket_glued_run_holding_a_quality_tag() {
        assert_eq!(
            vec![
                "State]".to_owned(),
                "[2001]".to_owned(),
                "DVDRIP".to_owned(),
            ],
            tokenise("State][2001]DVDRIP"),
        );
    }

    #[test]
    fn keeps_a_bracket_glued_run_without_a_quality_tag() {
        assert_eq!(
            vec![
                "Show".to_owned(),
                "13][2008,".to_owned(),
                "DVDRip]".to_owned()
            ],
            tokenise("Show 13][2008, DVDRip]"),
        );
    }

    #[test]
    fn splits_around_stray_hyphens_and_non_ascii_neighbours() {
        assert_eq!(
            vec![
                "720p".to_owned(),
                "x264-GRP".to_owned(),
                "Дюна".to_owned(),
                "1080p-ГРП".to_owned(),
            ],
            tokenise("-720p--x264-GRP Дюна-1080p-ГРП"),
        );
    }
}
