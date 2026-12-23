//! Release-language extractor.
//!
//! Reads the language facts a release name states from the tokens after its
//! title: the audio languages it names, and whether it marks multiple audio,
//! the original audio or a dub. Hyphen-glued tokens are read piece by piece
//! and bracket, parenthesis and comma edges are ignored. Subtitle groups are
//! not read: a `SUB` run up to the next `+`, the token closing a bracket or the
//! end; a `+`-segment closed by `Sub` or `Subs`; and the piece before a `SUBS`
//! or `SUBBED`. `DL` marks dual audio except after `WEB`. A name stating none
//! of these reads as [`None`].

use cider_core::{Language, ReleaseLanguages};

use crate::{GROUP_SEPARATOR, normalise};

const PLUS: &str = "+";
const SUB: &str = "SUB";
const SUBS: &str = "SUBS";
const SUBBED: &str = "SUBBED";
const WEB: &str = "WEB";
const DUAL_LANGUAGE: &str = "DL";
const COMMA: char = ',';
const BRACKET_CLOSERS: [char; 2] = [')', ']'];

// The movie identity predicate keeps its own, wider language list
// (`IGNORABLE_TITLE_TOKENS` in cider-core `similarity/film_name.rs`): sharing
// one table would change what that predicate ignores.
const LANGUAGE_SPELLINGS: &[(&str, Language)] = &[
    ("ENGLISH", Language::English),
    ("ENG", Language::English),
    ("FRENCH", Language::French),
    ("TRUEFRENCH", Language::French),
    ("VFF", Language::French),
    ("VFQ", Language::French),
    ("VFI", Language::French),
    ("VF2", Language::French),
    ("FRE", Language::French),
    ("FRA", Language::French),
    ("GERMAN", Language::German),
    ("GER", Language::German),
    ("ITALIAN", Language::Italian),
    ("ITA", Language::Italian),
    ("SPANISH", Language::Spanish),
    ("SPA", Language::Spanish),
    ("LATINO", Language::Spanish),
    ("CASTELLANO", Language::Spanish),
    ("RUSSIAN", Language::Russian),
    ("RUS", Language::Russian),
    ("JAPANESE", Language::Japanese),
    ("JAP", Language::Japanese),
    ("KOREAN", Language::Korean),
    ("CHINESE", Language::Chinese),
    ("PORTUGUESE", Language::Portuguese),
    ("HINDI", Language::Hindi),
    ("UKR", Language::Ukrainian),
    ("BG", Language::Bulgarian),
];
const MULTI_MARKERS: &[&str] = &["MULTI", "MULTI3", "DUAL"];
const ORIGINAL_MARKERS: &[&str] = &["ORIGINAL", "ORIG", "VOST", "VOSTFR"];
const DUB_MARKERS: &[&str] = &["DUB", "DUBBED", "MVO", "AVO", "DVO", "VO"];

#[derive(Debug, Clone, Copy)]
enum Piece<'tags> {
    Plus,
    Word(Word<'tags>),
}

#[derive(Debug, Clone, Copy)]
struct Word<'tags> {
    text: &'tags str,
    closes_bracket: bool,
}

// One piece of a release's tags, with its neighbours in reach.
#[derive(Debug, Clone, Copy)]
struct Cursor<'pieces, 'tags> {
    pieces: &'pieces [Piece<'tags>],
    index: usize,
}

impl<'tags> Cursor<'_, 'tags> {
    fn piece(self) -> Piece<'tags> {
        self.pieces[self.index]
    }

    fn closes_segment(self) -> bool {
        self.pieces
            .get(self.index + 1)
            .is_none_or(|next| matches!(next, Piece::Plus))
    }

    fn follows_web(self) -> bool {
        self.index
            .checked_sub(1)
            .and_then(|previous| self.pieces.get(previous))
            .is_some_and(|previous| matches!(previous, Piece::Word(word) if word.text.eq_ignore_ascii_case(WEB)))
    }
}

#[derive(Debug, Clone, Copy)]
enum Fact {
    Audio(Language),
    Multi,
    Original,
    Dubbed,
}

impl Fact {
    fn of(text: &str, follows_web: bool) -> Option<Self> {
        LANGUAGE_SPELLINGS
            .iter()
            .find(|(spelling, _)| text.eq_ignore_ascii_case(spelling))
            .map(|&(_, language)| Self::Audio(language))
            .or_else(|| is_one_of(text, MULTI_MARKERS).then_some(Self::Multi))
            .or_else(|| {
                (text.eq_ignore_ascii_case(DUAL_LANGUAGE) && !follows_web).then_some(Self::Multi)
            })
            .or_else(|| is_one_of(text, ORIGINAL_MARKERS).then_some(Self::Original))
            .or_else(|| is_one_of(text, DUB_MARKERS).then_some(Self::Dubbed))
    }

    fn apply(self, mut languages: ReleaseLanguages) -> ReleaseLanguages {
        match self {
            Self::Audio(language) => {
                languages.audio.insert(language);
            }
            Self::Multi => languages.multi = true,
            Self::Original => languages.original = true,
            Self::Dubbed => languages.dubbed = true,
        }
        languages
    }
}

// The facts read so far, one slot per piece, with the subtitle bookkeeping the
// next piece needs.
#[derive(Debug, Default)]
struct Reading {
    facts: Vec<Option<Fact>>,
    subtitle_run: bool,
    segment_start: Option<usize>,
}

impl Reading {
    fn read(self, at: Cursor<'_, '_>) -> Self {
        match at.piece() {
            Piece::Plus => {
                let segment_start = Some(self.facts.len() + 1);
                Self {
                    subtitle_run: false,
                    segment_start,
                    ..self.push(None)
                }
            }
            Piece::Word(word) => self.read_word(word, at),
        }
    }

    fn read_word(self, word: Word<'_>, at: Cursor<'_, '_>) -> Self {
        let Word {
            text,
            closes_bracket,
        } = word;
        if self.subtitle_run {
            Self {
                subtitle_run: !closes_bracket,
                ..self.push(None)
            }
        } else if let Some(segment_start) = self.segment_start
            && is_one_of(text, &[SUB, SUBS])
            && at.closes_segment()
        {
            self.blank_from(segment_start).push(None)
        } else if text.eq_ignore_ascii_case(SUB) {
            Self {
                subtitle_run: !closes_bracket,
                ..self.push(None)
            }
        } else if is_one_of(text, &[SUBS, SUBBED]) {
            self.blank_last().push(None)
        } else {
            self.push(Fact::of(text, at.follows_web()))
        }
    }

    fn push(mut self, fact: Option<Fact>) -> Self {
        self.facts.push(fact);
        self
    }

    fn blank_from(mut self, start: usize) -> Self {
        debug_assert!(
            start <= self.facts.len(),
            "precondition: a segment starts within the facts read"
        );
        self.facts[start..].fill(None);
        self
    }

    fn blank_last(mut self) -> Self {
        if let Some(last) = self.facts.last_mut() {
            *last = None;
        }
        self
    }

    fn languages(self) -> Option<ReleaseLanguages> {
        self.facts
            .into_iter()
            .flatten()
            .fold(None, |languages, fact| {
                Some(fact.apply(languages.unwrap_or_default()))
            })
    }
}

/// The language facts stated by `tags`, the tokens after a release's title, or
/// [`None`] when they state none.
#[must_use]
pub fn extract(tags: &[String]) -> Option<ReleaseLanguages> {
    let pieces: Vec<Piece<'_>> = tags.iter().flat_map(|token| pieces_of(token)).collect();
    (0..pieces.len())
        .fold(Reading::default(), |reading, index| {
            reading.read(Cursor {
                pieces: &pieces,
                index,
            })
        })
        .languages()
}

fn pieces_of(token: &str) -> Vec<Piece<'_>> {
    if token == PLUS {
        return vec![Piece::Plus];
    }
    let closes_bracket = token.trim_end_matches(COMMA).ends_with(BRACKET_CLOSERS);
    let last = token.split(GROUP_SEPARATOR).count() - 1;
    token
        .split(GROUP_SEPARATOR)
        .enumerate()
        .map(|(index, part)| Word {
            text: normalise::trim_bracket_edges(part),
            closes_bracket: closes_bracket && index == last,
        })
        .filter(|word| !word.text.is_empty())
        .map(Piece::Word)
        .collect()
}

fn is_one_of(text: &str, spellings: &[&str]) -> bool {
    spellings
        .iter()
        .any(|spelling| text.eq_ignore_ascii_case(spelling))
}

#[cfg(test)]
mod test;
