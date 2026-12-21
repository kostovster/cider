//! The trailing bracketed groups of a track title or a music file name, and the
//! vocabulary that tells a group naming a different recording (`(Live)`,
//! `(Instrumental)`, `(Extended Mix)`) from one that decorates the same
//! recording (a session id, a remaster note, a credit).

const FEAT_KEYWORDS: [&str; 3] = ["feat", "ft", "featuring"];

// Spanish and Italian for "with": a guest credit when its group holds no version word, while `(con orchestra)` names a version.
const GUEST_CREDIT_WORD: &str = "con";

// `symphony` is left out on purpose: a classical title carries it as part of the work's name, and the edition sense is covered by `symphonic` and `orchestra`.
const VERSION_WORDS: [&str; 98] = [
    "acapella",
    "acappella",
    "acoustic",
    "alt",
    "alternate",
    "backing",
    "bootleg",
    "capella",
    "cappella",
    "censored",
    "chopped",
    "clean",
    "cover",
    "covers",
    "cut",
    "demo",
    "demos",
    "directo",
    "dub",
    "dubs",
    "edit",
    "edited",
    "edits",
    "extended",
    "flip",
    "inst",
    "instr",
    "instrumental",
    "instrumentals",
    "interlude",
    "interpretation",
    "intro",
    "karaoke",
    "live",
    "mashup",
    "medley",
    "megamix",
    "mix",
    "mixed",
    "mixes",
    "mono",
    "nightcore",
    "orchestra",
    "orchestral",
    "outro",
    "outtake",
    "outtakes",
    "part",
    "piano",
    "pt",
    "reconstruction",
    "recorded",
    "recording",
    "redefinition",
    "redux",
    "reedit",
    "refix",
    "refixed",
    "rehearsal",
    "reinterpretation",
    "reloop",
    "remake",
    "remix",
    "remixed",
    "remixes",
    "reprise",
    "rerecorded",
    "rerub",
    "revamp",
    "revision",
    "revisit",
    "revisited",
    "revoice",
    "rework",
    "reworked",
    "rewritten",
    "rmx",
    "rub",
    "screwed",
    "session",
    "sessions",
    "skit",
    "slowed",
    "sped",
    "stripped",
    "symphonic",
    "take",
    "tribute",
    "unplugged",
    "unreleased",
    "vamp",
    "ver",
    "version",
    "versions",
    "vip",
    "vivo",
    "vocal",
    "vocals",
];

// Whole groups that carry a `VERSION_WORDS` word yet name the release's own primary recording — what an unmarked MusicBrainz title already means — so they name no version.
const PRIMARY_RECORDING_GROUPS: [&str; 2] = ["original mix", "original version"];

/// A title split before its last trailing bracketed group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrailingGroup<'title> {
    core: &'title str,
    inner: &'title str,
}

impl<'title> TrailingGroup<'title> {
    /// Split `title` before its last trailing bracketed group — `(…)` or `[…]`,
    /// nesting-aware. `None` when the title does not end in a balanced group, or
    /// nothing would remain before it.
    #[must_use]
    pub fn split(title: &'title str) -> Option<Self> {
        let trimmed = title.trim_end();
        let close = trimmed.chars().next_back()?;
        let open = opening_bracket(close)?;
        trimmed
            .char_indices()
            .rev()
            .scan(0_usize, |depth, (index, ch)| {
                *depth = match ch {
                    _ if ch == close => depth.checked_add(1)?,
                    _ if ch == open => depth.checked_sub(1)?,
                    _ => *depth,
                };
                Some((index, *depth))
            })
            .find(|&(_, depth)| depth == 0)
            .map(|(open_index, _)| Self {
                core: trimmed[..open_index].trim_end(),
                inner: &trimmed[open_index + open.len_utf8()..trimmed.len() - close.len_utf8()],
            })
            .filter(|group| !group.core.is_empty())
    }

    // A title cut off before its bracket closed (an ID3v1 field ends at 30
    // characters): its first bracket left open, whose group holds only the
    // whole words, a last word the cut may have shortened set aside.
    pub(crate) fn cut(title: &'title str) -> Option<Self> {
        let mut open: Vec<(usize, char)> = Vec::new();
        for (index, ch) in title.char_indices() {
            match ch {
                '(' | '[' => open.push((index, ch)),
                _ if open
                    .last()
                    .is_some_and(|&(_, opened)| opening_bracket(ch) == Some(opened)) =>
                {
                    open.pop();
                }
                _ => {}
            }
        }
        let &(at, opened) = open.first()?;
        Some(Self {
            core: title[..at].trim_end(),
            inner: title[at + opened.len_utf8()..].trim_end_matches(char::is_alphanumeric),
        })
        .filter(|group| !group.core.is_empty())
    }

    /// The trimmed text before the group; never empty.
    #[must_use]
    pub const fn core(&self) -> &'title str {
        self.core
    }

    /// Whether the group names, or may name, a different recording: it holds a
    /// `VERSION_WORDS` word or a word with a non-ASCII letter (text the English
    /// list cannot judge), is not one of the `PRIMARY_RECORDING_GROUPS`, and
    /// is no guest credit (`feat`, or `con` with no version word), whose words
    /// are names.
    #[must_use]
    pub fn names_a_version(&self) -> bool {
        !self.version_evidence().is_empty()
    }

    /// The words that make the group [name a version](Self::names_a_version),
    /// lowercase and in order: its `VERSION_WORDS` words and its words with a
    /// non-ASCII letter.
    #[must_use]
    pub fn version_evidence(&self) -> Vec<String> {
        self.judged_words()
            .into_iter()
            .filter(|word| {
                VERSION_WORDS.contains(&word.as_str())
                    || word.chars().any(|ch| !ch.is_ascii() && ch.is_alphabetic())
            })
            .collect()
    }

    /// The `VERSION_WORDS` words the group holds, lowercase and in order —
    /// none for a guest credit or one of the `PRIMARY_RECORDING_GROUPS`. Words
    /// only their non-ASCII letters mark as a version are not among them.
    #[must_use]
    pub fn version_words(&self) -> Vec<String> {
        self.judged_words()
            .into_iter()
            .filter(|word| VERSION_WORDS.contains(&word.as_str()))
            .collect()
    }

    fn judged_words(&self) -> Vec<String> {
        let lowered = self.inner.to_lowercase();
        let words: Vec<String> = lowered
            .split(|ch: char| !ch.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect();
        if opens_a_credit(self.inner)
            || PRIMARY_RECORDING_GROUPS.contains(&words.join(" ").as_str())
        {
            Vec::new()
        } else {
            words
        }
    }
}

/// Whether `word`, lowercase, is one of the `VERSION_WORDS`: a word that,
/// in a title, may name a different recording of a track.
#[must_use]
pub fn is_version_word(word: &str) -> bool {
    VERSION_WORDS.contains(&word)
}

/// Whether `token` opens a featured-artist credit inside a bracketed group.
///
/// The keywords are `feat` / `ft` / `featuring`, with an optional trailing `.`,
/// case-insensitive. `ft` is unambiguous inside `(...)` (a `(ft. X)` group is
/// always a credit).
#[must_use]
pub fn is_feat_keyword(token: &str) -> bool {
    let token = token.trim_end_matches('.');
    FEAT_KEYWORDS
        .iter()
        .any(|keyword| token.eq_ignore_ascii_case(keyword))
}

/// Whether the bracketed group whose text is `inner` is a guest credit: it
/// opens with a feat keyword, or with `con` and holds no `VERSION_WORDS` word.
#[must_use]
pub fn opens_a_credit(inner: &str) -> bool {
    inner.split_whitespace().next().is_some_and(|first| {
        is_feat_keyword(first)
            || (first.eq_ignore_ascii_case(GUEST_CREDIT_WORD)
                && !inner
                    .to_lowercase()
                    .split(|ch: char| !ch.is_alphanumeric())
                    .any(is_version_word))
    })
}

const fn opening_bracket(close: char) -> Option<char> {
    match close {
        ')' => Some('('),
        ']' => Some('['),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{TrailingGroup, is_feat_keyword, is_version_word};

    #[test]
    fn split_finds_the_last_balanced_group() {
        let cases: &[(&str, (&str, &str))] = &[
            (
                "At Peace With It (120321_01)",
                ("At Peace With It", "120321_01"),
            ),
            ("Encore [Bonus Track]  ", ("Encore", "Bonus Track")),
            ("Song (Live) [Remastered]", ("Song (Live)", "Remastered")),
            ("Song (Mix (Edit))", ("Song", "Mix (Edit)")),
        ];
        for &(title, expected) in cases {
            assert_eq!(
                Some(expected),
                TrailingGroup::split(title).map(|group| (group.core, group.inner)),
                "{title:?} splits before its last group, nesting and trailing space included",
            );
        }
    }

    #[test]
    fn split_finds_nothing_without_a_balanced_trailing_group() {
        let cases: &[(&str, &str)] = &[
            ("Song (x))", "an unbalanced close"),
            ("Song [Live)", "mismatched brackets"),
            ("(Intro)", "a title that is only a group"),
            ("Song (Part 1) Reprise", "a group that is not trailing"),
            ("Song", "no group"),
            ("", "an empty title"),
        ];
        for &(title, why) in cases {
            assert!(
                TrailingGroup::split(title).is_none(),
                "{title:?} has no trailing group to split off: {why}",
            );
        }
    }

    #[test]
    fn a_group_names_a_version_by_its_words() {
        let cases: &[(&str, bool)] = &[
            ("Song (Extended Mix)", true),
            ("Song [Live at Wembley]", true),
            ("Song (Inst.)", true),
            ("Song (Versi\u{f3}n Ac\u{fa}stica)", true),
            ("Song (\u{30e9}\u{30a4}\u{30d6})", true),
            ("Song (2011 Remaster)", false),
            ("Song (Symphony No. 5)", false),
            ("Song (Original Mix)", false),
            ("Song (feat. Live Crew)", false),
            ("Song (feat. Bj\u{f6}rk)", false),
        ];
        for &(title, names) in cases {
            let group = TrailingGroup::split(title).expect("the title ends in a group");
            assert_eq!(
                names,
                group.names_a_version(),
                "whether the group in {title:?} names a version",
            );
        }
    }

    #[test]
    fn a_group_opening_with_con_names_a_version_only_with_a_version_word() {
        let cases: &[(&str, bool)] = &[
            ("X (con Eli y \u{d1}ame)", false),
            ("X (Con Eli y \u{d1}ame)", false),
            ("X (con orchestra)", true),
            ("X (Versi\u{f3}n Ac\u{fa}stica)", true),
            ("X (Cono \u{d1}ame)", true),
        ];
        for &(title, names) in cases {
            let group = TrailingGroup::split(title).expect("the title ends in a group");
            assert_eq!(
                names,
                group.names_a_version(),
                "whether the group in {title:?} names a version",
            );
        }
    }

    #[test]
    fn a_groups_version_words_are_its_listed_words_alone() {
        let cases: &[(&str, &[&str])] = &[
            ("Song (Extended Mix)", &["extended", "mix"]),
            ("Song [Live at Wembley, 1986]", &["live"]),
            ("Song (Versi\u{f3}n Ac\u{fa}stica)", &[]),
            ("Song (Arvo P\u{e4}rt)", &[]),
            ("Song (Original Mix)", &[]),
            ("Song (feat. Live Crew)", &[]),
        ];
        for &(title, words) in cases {
            let group = TrailingGroup::split(title).expect("the title ends in a group");
            assert_eq!(
                words,
                group.version_words().as_slice(),
                "the version words of the group in {title:?}",
            );
        }
    }

    #[test]
    fn a_groups_version_evidence_adds_its_words_with_a_non_ascii_letter() {
        let cases: &[(&str, &[&str])] = &[
            ("Song (Extended Mix)", &["extended", "mix"]),
            (
                "Song (Versi\u{f3}n Ac\u{fa}stica)",
                &["versi\u{f3}n", "ac\u{fa}stica"],
            ),
            ("Song (Original Mix)", &[]),
            ("Song (feat. Bj\u{f6}rk)", &[]),
            ("Song (2011 Remaster)", &[]),
        ];
        for &(title, words) in cases {
            let group = TrailingGroup::split(title).expect("the title ends in a group");
            assert_eq!(
                words,
                group.version_evidence().as_slice(),
                "the version evidence of the group in {title:?}",
            );
        }
    }

    #[test]
    fn a_version_word_is_a_listed_lowercase_word() {
        for word in ["live", "remix", "pt"] {
            assert!(is_version_word(word), "{word:?} is a version word");
        }
        for word in ["life", "Live", "", "live mix"] {
            assert!(!is_version_word(word), "{word:?} is no version word");
        }
    }

    #[test]
    fn a_feat_keyword_is_read_case_and_dot_insensitively() {
        for token in ["feat", "Feat.", "FT", "ft.", "Featuring"] {
            assert!(is_feat_keyword(token), "{token:?} opens a feat credit");
        }
        for token in ["feature", "fort", "f"] {
            assert!(!is_feat_keyword(token), "{token:?} opens no feat credit");
        }
    }
}
