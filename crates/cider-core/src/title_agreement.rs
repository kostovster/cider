use std::collections::BTreeSet;
use std::ops::ControlFlow;

use unicode_normalization::UnicodeNormalization as _;

use crate::TrailingGroup;

mod file_name;

/// The spaced dashes a title's trailing qualifier may follow (`Song - Live`).
pub const QUALIFIER_DASHES: [&str; 3] = [" - ", " \u{2013} ", " \u{2014} "];

// Colloquial contractions MusicBrainz prints as released while a rip's tag spells them out, or the reverse (`"I Don't Wanna See You"` against `"I Don't Want To See You"`).
const CONTRACTIONS: [(&str, &str); 3] = [
    ("wanna", "want to"),
    ("gonna", "going to"),
    ("gotta", "got to"),
];

// The letters Unicode decomposition leaves whole, each with the ASCII letters the accent fold reads it as — `Bjørndal` against `Björndal`. `ŀ` stays out: it decomposes to `l·`, which the import reads as a word break, as it reads `l·l`.
const LETTER_FOLDS: [(char, &str); 21] = [
    ('\u{f8}', "o"),
    ('\u{d8}', "O"),
    ('\u{e6}', "ae"),
    ('\u{c6}', "AE"),
    ('\u{153}', "oe"),
    ('\u{152}', "OE"),
    ('\u{df}', "ss"),
    ('\u{1e9e}', "SS"),
    ('\u{142}', "l"),
    ('\u{141}', "L"),
    ('\u{111}', "d"),
    ('\u{110}', "D"),
    ('\u{fe}', "th"),
    ('\u{de}', "TH"),
    ('\u{f0}', "d"),
    ('\u{d0}', "D"),
    ('\u{127}', "h"),
    ('\u{126}', "H"),
    ('\u{167}', "t"),
    ('\u{166}', "T"),
    ('\u{131}', "i"),
];

const ABBREVIATIONS: [(&str, &str); 2] = [("pt", "part"), ("rmx", "remix")];

const PART_NUMBER_WORDS: [(&str, &str); 10] = [
    ("one", "1"),
    ("two", "2"),
    ("three", "3"),
    ("four", "4"),
    ("five", "5"),
    ("six", "6"),
    ("seven", "7"),
    ("eight", "8"),
    ("nine", "9"),
    ("ten", "10"),
];

// A credit inside a kept group (`(DJ Sabo ft. Dario Boente Remix)`) is spelled any of the keyword's ways.
const FEAT_WORD: &str = "feat";

// Shorter words (`Side A` / `Side B`) are too often different words.
const MIN_TYPO_WORD_LETTERS: usize = 4;

const PLACEHOLDER_TITLE: &str = "[untitled]";

const TRACK_NUMBER_SEPARATORS: [char; 4] = ['.', '-', ')', '_'];

// A title tag is untrusted input of any length, so it is cut here (at a character boundary) before a key is built.
pub const MAX_TITLE_BYTES: usize = 512;

const MAX_DECORATIONS: usize = 3;

const MIX_WORDS: [&str; 2] = ["mix", "remix"];

const MIX_DESCRIPTORS: [&str; 15] = [
    "album",
    "club",
    "dub",
    "edit",
    "extended",
    "inch",
    "instrumental",
    "long",
    "mono",
    "original",
    "radio",
    "short",
    "single",
    "stereo",
    "vocal",
];

const WORD_SEPARATOR: char = ' ';

const MIN_RESPACED_WORD_LETTERS: usize = 2;

/// A file's title, prepared for agreement with track titles.
///
/// Two titles agree as written once case, punctuation, accents, a guest credit
/// and spelling variants are neutralised, or once up to three trailing groups
/// that name no version, or a leading copy of the file's own track number, are
/// set aside on one side. Only the first 512 bytes of a title are read.
#[derive(Debug, PartialEq, Eq)]
pub struct FileTitle {
    readings: Vec<TitleReading>,
}

impl FileTitle {
    /// Prepare `title` for agreement at the file's `track_number` (`None` when no
    /// number resolved). `None` when the title has no comparable text left.
    pub fn new(title: &str, track_number: Option<u16>) -> Option<Self> {
        let title = capped(title);
        let tagged = TitleReading::new(title, 0);
        let unnumbered = track_number
            .and_then(|number| strip_track_number_prefix(title, number))
            .map(|rest| TitleReading::new(rest, 1));
        tagged.has_text().then(|| Self {
            readings: std::iter::once(tagged).chain(unnumbered).collect(),
        })
    }

    /// How many decorations must be set aside, from whichever title carries
    /// them, for this title to agree with `slot_title`: `Some(0)` when the two
    /// agree as written, `None` when they never agree. Groups are only ever set
    /// aside from one of the two titles, so two titles naming different versions
    /// (`"Song (Live)"` / `"Song (Acoustic)"`) never agree.
    pub fn decorations_to_agree(&self, slot_title: &SlotTitle) -> Option<usize> {
        self.readings
            .iter()
            .filter_map(|reading| reading.decorations_to_agree(&slot_title.levels))
            .min()
    }

    /// Whether this title reads as `slot_title`: as written, or once the spaces
    /// between their words (`Greensand` / `Green Sand`) or a named remix
    /// qualifier's `Remix` against `Mix` (`X (Y Remix)` / `X (Y Mix)`) are set
    /// aside. The full titles are compared, never one with decorations set aside.
    pub fn reads_alike(&self, slot_title: &SlotTitle) -> bool {
        slot_title.levels.first().is_some_and(|slot| {
            self.readings
                .iter()
                .filter_map(|reading| reading.levels.first())
                .any(|file| file.reads_alike(slot))
        })
    }

    /// Whether this title, as tagged or without a copy of the file's own track
    /// number leading it, differs from `slot_title` by one letter in a single
    /// word of at least four letters, holding no digit and no version word,
    /// every other word equal (`Knows` / `Know`).
    pub fn one_letter_from(&self, slot_title: &SlotTitle) -> bool {
        slot_title.levels.first().is_some_and(|slot| {
            self.readings
                .iter()
                .filter_map(|reading| reading.levels.first())
                .any(|file| one_word_one_letter_apart(&file.spaced, &slot.spaced))
        })
    }

    /// Whether this title's last qualifier, bracketed or after a spaced dash,
    /// names the version `slot_title`'s last qualifier names, one of the two
    /// adding only words that name no version, such as a remixer's name (`Song -
    /// Instrumental` / `Song (Leo Zero Instrumental)`), after titles that agree
    /// as written.
    pub fn credits_the_same_version(&self, slot_title: &SlotTitle) -> bool {
        slot_title.qualifier.as_ref().is_some_and(|slot| {
            self.readings
                .iter()
                .filter_map(|reading| reading.qualifier.as_ref())
                .any(|file| file.credits(slot))
        })
    }
}

/// A track slot's title, prepared once for agreement with any number of
/// [`FileTitle`]s. Only the first 512 bytes of the title are read.
#[derive(Debug, PartialEq, Eq)]
pub struct SlotTitle {
    levels: Vec<TitleKey>,
    qualifier: Option<LastQualifier>,
    placeholder: bool,
}

impl SlotTitle {
    pub fn new(title: &str) -> Self {
        Self {
            levels: decoration_levels(capped(title)),
            qualifier: LastQualifier::read(capped(title)),
            placeholder: title.trim().eq_ignore_ascii_case(PLACEHOLDER_TITLE),
        }
    }

    /// Whether the title is MusicBrainz's `[untitled]` placeholder, which names
    /// no recording.
    pub const fn is_placeholder(&self) -> bool {
        self.placeholder
    }
}

#[derive(Debug, PartialEq, Eq)]
struct TitleReading {
    levels: Vec<TitleKey>,
    qualifier: Option<LastQualifier>,
    set_aside: usize,
}

impl TitleReading {
    fn new(title: &str, set_aside: usize) -> Self {
        Self {
            levels: decoration_levels(title),
            qualifier: LastQualifier::read(title),
            set_aside,
        }
    }

    fn has_text(&self) -> bool {
        self.levels
            .first()
            .is_some_and(|key| !key.spaced.is_empty())
    }

    fn decorations_to_agree(&self, slot: &[TitleKey]) -> Option<usize> {
        levels_to_agree(&self.levels, slot).map(|peeled| self.set_aside + peeled)
    }
}

// `spaced` and `scene` are free of credits, and neither subsumes the other — `Rice'n'Beans` / `Rice 'n' Beans` agree only under the first, `Dont` / `Don't` and `&` / `and` only under the second — so two keys agree when either form does. `whole` keeps the credits: `ft` is never taken for one after other words, so `(X remix ft. Y)` / `(X remix feat. Y)` agree only under it. `remix` and `elided_remix` read a named remix under the same two folds, each compared only with its own.
#[derive(Debug, PartialEq, Eq)]
struct TitleKey {
    whole: String,
    spaced: String,
    scene: String,
    remix: Option<NamedRemix>,
    elided_remix: Option<NamedRemix>,
}

impl TitleKey {
    fn new(title: &str) -> Self {
        let credit_free = strip_feat_credit(title);
        let spaced = canonical_words(&normalise_for_match(&credit_free));
        Self {
            whole: canonical_words(&normalise_for_match(title)),
            spaced,
            scene: canonical_words(&elided(&credit_free)),
            remix: named_remix(&credit_free, normalise_for_match),
            elided_remix: named_remix(&credit_free, elided),
        }
    }

    fn agrees_with(&self, other: &Self) -> bool {
        [
            (&self.whole, &other.whole),
            (&self.spaced, &other.spaced),
            (&self.scene, &other.scene),
        ]
        .iter()
        .any(|(own, others)| !own.is_empty() && own == others)
    }

    fn reads_alike(&self, other: &Self) -> bool {
        self.agrees_with(other)
            || respaced(&self.spaced, &other.spaced)
            || same_remix(self.remix.as_ref(), other.remix.as_ref())
            || same_remix(self.elided_remix.as_ref(), other.elided_remix.as_ref())
    }
}

#[derive(Debug, PartialEq, Eq)]
struct NamedRemix {
    head: String,
    name: String,
}

struct Qualified<'title> {
    head: &'title str,
    qualifier: &'title str,
}

/// Normalise a music title/name for case-, accent- and punctuation-insensitive
/// matching.
///
/// `"The Beatles"`, `"the  beatles"`, and `"The Beatles!"`
/// all normalise equal.
#[must_use]
pub fn normalise_for_match(value: &str) -> String {
    let folded = fold_to_base_letters(value);
    let mut out = String::with_capacity(folded.len());
    let mut last_was_space = false;
    for ch in folded.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_was_space = false;
        } else if !last_was_space && !out.is_empty() {
            out.push(' ');
            last_was_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// `value` with its accents folded away.
///
/// Compatibility forms are decomposed, combining marks dropped, and the letters
/// no decomposition reaches (`ø`, `ß`, `ð`, `ı`, …) spelled in ASCII of their
/// case. Every other character is kept.
#[must_use]
pub fn fold_to_base_letters(value: &str) -> String {
    // Each table letter is its own decomposition, so one lookup after decomposing also reaches the table letters an accent sits on (`ǿ`).
    value
        .nfkd()
        .filter(|&ch| !unicode_normalization::char::is_combining_mark(ch))
        .fold(String::with_capacity(value.len()), |mut folded, ch| {
            match LETTER_FOLDS.iter().find(|&&(letter, _)| letter == ch) {
                Some((_, ascii)) => folded.push_str(ascii),
                None => folded.push(ch),
            }
            folded
        })
}

fn strip_feat_credit(title: &str) -> String {
    strip_bare_feat(&strip_parenthesised_credit(title))
}

// Bare `ft` is EXCLUDED: unparenthesised, it collides with the "Ft." (Fort) place abbreviation, so treating it as a credit would wrongly truncate real titles.
fn is_bare_feat_keyword(token: &str) -> bool {
    const BARE_FEAT_KEYWORDS: [&str; 2] = ["feat", "featuring"];
    let token = token.trim_end_matches('.');
    BARE_FEAT_KEYWORDS
        .iter()
        .any(|keyword| token.eq_ignore_ascii_case(keyword))
}

fn strip_parenthesised_credit(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut rest = title;
    while let Some(open) = rest.find('(') {
        let (before, from_open) = rest.split_at(open);
        out.push_str(before);
        let Some(close) = from_open.find(')') else {
            out.push_str(from_open);
            return out;
        };
        if !crate::title_decoration::opens_a_credit(&from_open[1..close]) {
            out.push_str(&from_open[..=close]);
        }
        rest = &from_open[close + 1..];
    }
    out.push_str(rest);
    out
}

// Outside a bracket, a credit with a trailing qualifier (`Song feat. X (Live)`) is left untouched so the `(Live)` qualifier the parenthesised pass deliberately preserved is never dropped (a symmetric mismatch is the safe outcome).
fn strip_bare_feat(title: &str) -> String {
    let mut title = title.trim_end().to_owned();
    let mut from = 0;
    while let Some(at) = bare_feat_credit(&title, from) {
        let before = title[..at].trim_end().len();
        match closing_bracket(&title, at) {
            // The credit names who made the version: `(DJ Sabo Feat Dario Boente Remix)`.
            Some(close) if holds_a_version_word(&title[at..close]) => from = at + 1,
            Some(close) => {
                title.replace_range(before..close, "");
                from = before;
            }
            None => {
                if !title[at..].contains('(') {
                    title.truncate(before);
                }
                break;
            }
        }
    }
    title
}

fn bare_feat_credit(title: &str, from: usize) -> Option<usize> {
    title
        .split(' ')
        .scan(0, |next, token| {
            let start = *next;
            *next += token.len() + 1;
            Some((start, token))
        })
        .find(|&(start, token)| from <= start && is_bare_feat_keyword(token))
        .map(|(start, _)| start)
}

// `None` also for a tag cut off at a length limit, which leaves its bracket open.
fn closing_bracket(title: &str, at: usize) -> Option<usize> {
    let mut open = Vec::new();
    for ch in title[..at].chars() {
        match ch {
            '(' => open.push(('(', ')')),
            '[' => open.push(('[', ']')),
            _ if open.last().is_some_and(|&(_, close)| close == ch) => {
                open.pop();
            }
            _ => {}
        }
    }
    let (opening, closing) = open.pop()?;
    title[at..]
        .char_indices()
        .scan(1_usize, |depth, (index, ch)| {
            if ch == opening {
                *depth += 1;
            } else if ch == closing {
                *depth -= 1;
            }
            Some((index, *depth))
        })
        .find(|&(_, depth)| depth == 0)
        .map(|(index, _)| at + index)
}

fn holds_a_version_word(text: &str) -> bool {
    lowercase_words(text)
        .iter()
        .any(|word| crate::is_version_word(word))
}

fn decoration_levels(title: &str) -> Vec<TitleKey> {
    std::iter::successors(Some(title), |level| set_aside_trailing_group(level))
        .take(MAX_DECORATIONS + 1)
        .map(TitleKey::new)
        .collect()
}

/// Whether album titles `first` and `second` name the same album.
///
/// Up to three trailing bracketed groups may be set aside on one side, none
/// of them naming a version: `Crème 2 la crème` and `Crème 2 la crème
/// (Summertape)` agree, `Home` and `Home (Remixes)` do not.
pub fn album_titles_agree(first: &str, second: &str) -> bool {
    let (first, second) = (album_title_levels(first), album_title_levels(second));
    first.first().is_some_and(|whole| second.contains(whole))
        || second.first().is_some_and(|whole| first.contains(whole))
}

/// Whether `file_title` names a version with a word `slot_title` lacks.
///
/// Only its last three trailing groups, or a spaced-dash qualifier read as
/// one, are read; `pt` and `rmx` read as `part` and `remix`, and accents are
/// folded, on both sides.
pub fn names_a_version_beyond(file_title: &str, slot_title: &str) -> bool {
    let bracketed = bracketed(capped(file_title));
    let evidence = std::iter::successors(TrailingGroup::split(&bracketed), |group| {
        TrailingGroup::split(group.core())
    })
    .take(MAX_DECORATIONS)
    .flat_map(|group| group.version_evidence());
    beyond(evidence, slot_title)
}

/// Whether the group `file_title` leaves open names a version `slot_title` lacks.
///
/// The open group is read as a closed group is, but a last word the cut may
/// have shortened is not read.
pub fn cut_group_names_a_version_beyond(file_title: &str, slot_title: &str) -> bool {
    TrailingGroup::cut(capped(file_title))
        .is_some_and(|group| beyond(group.version_evidence(), slot_title))
}

fn beyond(evidence: impl IntoIterator<Item = String>, slot_title: &str) -> bool {
    let carried: BTreeSet<String> = lowercase_words(slot_title)
        .iter()
        .map(|word| compared_word(word))
        .collect();
    evidence
        .into_iter()
        .any(|word| !carried.contains(&compared_word(&word)))
}

#[derive(Debug, PartialEq, Eq)]
struct LastQualifier {
    head: TitleKey,
    words: BTreeSet<String>,
    version: BTreeSet<String>,
}

impl LastQualifier {
    fn read(title: &str) -> Option<Self> {
        let bracketed = bracketed(title);
        let group = TrailingGroup::split(&bracketed)?;
        let qualifier = &bracketed.trim_end()[group.core().len()..];
        Some(Self {
            head: TitleKey::new(group.core()),
            words: lowercase_words(qualifier)
                .into_iter()
                .map(|word| {
                    if crate::is_feat_keyword(&word) {
                        FEAT_WORD.to_owned()
                    } else {
                        word
                    }
                })
                .collect(),
            version: group.version_words().into_iter().collect(),
        })
    }

    // Without a version word on both sides, a subset of words is only a shorter credit.
    fn credits(&self, slot: &Self) -> bool {
        !self.version.is_empty()
            && self.version == slot.version
            && (self.words.is_subset(&slot.words) || slot.words.is_subset(&self.words))
            && self.head.agrees_with(&slot.head)
    }
}

fn lowercase_words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn bracketed(title: &str) -> String {
    match (TrailingGroup::split(title), trailing_qualifier(title)) {
        (None, Some(dashed)) => format!("{} ({})", dashed.head, dashed.qualifier),
        _ => title.to_owned(),
    }
}

fn album_title_levels(title: &str) -> Vec<String> {
    std::iter::successors(Some(title), |level| set_aside_trailing_group(level))
        .take(MAX_DECORATIONS + 1)
        .map(normalise_for_match)
        .collect()
}

fn set_aside_trailing_group(title: &str) -> Option<&str> {
    TrailingGroup::split(title)
        .filter(|group| !group.names_a_version())
        .map(|group| group.core())
}

fn capped(title: &str) -> &str {
    &title[..title.floor_char_boundary(MAX_TITLE_BYTES)]
}

fn levels_to_agree(file: &[TitleKey], slot: &[TitleKey]) -> Option<usize> {
    let (file_title, slot_title) = (file.first()?, slot.first()?);
    let file_side = file.iter().position(|level| level.agrees_with(slot_title));
    let slot_side = slot.iter().position(|level| level.agrees_with(file_title));
    file_side.into_iter().chain(slot_side).min()
}

// The scene fold, which elides an apostrophe where `normalise_for_match` breaks the word at it.
fn elided(text: &str) -> String {
    normalise_for_match(&crate::clean_title(text))
}

fn named_remix(title: &str, fold: fn(&str) -> String) -> Option<NamedRemix> {
    trailing_qualifier(title).and_then(|qualified| {
        let qualifier = fold(qualified.qualifier);
        qualifier
            .rsplit_once(WORD_SEPARATOR)
            .filter(|&(name, last)| {
                MIX_WORDS.contains(&last)
                    && name
                        .split(WORD_SEPARATOR)
                        .any(|word| !describes_the_mix(word))
            })
            .map(|(name, _last)| NamedRemix {
                head: canonical_words(&fold(qualified.head)),
                name: name.to_owned(),
            })
    })
}

fn same_remix(own: Option<&NamedRemix>, other: Option<&NamedRemix>) -> bool {
    own.is_some_and(|remix| other == Some(remix))
}

fn describes_the_mix(word: &str) -> bool {
    crate::is_version_word(word)
        || MIX_DESCRIPTORS.contains(&word)
        || word.bytes().any(|byte| byte.is_ascii_digit())
}

fn trailing_qualifier(title: &str) -> Option<Qualified<'_>> {
    let title = title.trim_end();
    TrailingGroup::split(title)
        .map(|group| Qualified {
            head: group.core(),
            qualifier: &title[group.core().len()..],
        })
        .or_else(|| {
            QUALIFIER_DASHES
                .iter()
                .filter_map(|dash| title.rsplit_once(dash))
                .max_by_key(|(head, _qualifier)| head.len())
                .map(|(head, qualifier)| Qualified { head, qualifier })
        })
}

fn respaced(first: &str, second: &str) -> bool {
    joins_adjacent_words(first, second) || joins_adjacent_words(second, first)
}

fn joins_adjacent_words(coarse: &str, fine: &str) -> bool {
    let mut fine_words = fine.split(WORD_SEPARATOR);
    coarse.split(WORD_SEPARATOR).count() < fine.split(WORD_SEPARATOR).count()
        && coarse
            .split(WORD_SEPARATOR)
            .all(|word| spells(word, &mut fine_words))
        && fine_words.next().is_none()
}

fn spells<'words, W>(word: &str, words: &mut W) -> bool
where
    W: Iterator<Item = &'words str>,
{
    words
        .try_fold(Vec::new(), |mut pieces, next| {
            pieces.push(next);
            if pieces.concat().len() < word.len() {
                ControlFlow::Continue(pieces)
            } else {
                ControlFlow::Break(pieces)
            }
        })
        .break_value()
        .is_some_and(|pieces| {
            pieces.concat() == word
                && (matches!(pieces.as_slice(), [_whole])
                    || pieces.iter().all(|piece| may_be_respaced(piece))
                    || pieces.windows(2).all(|pair| {
                        matches!(pair, [first, second] if splits_letter_from_digit(first, second))
                    }))
        })
}

fn may_be_respaced(word: &str) -> bool {
    MIN_RESPACED_WORD_LETTERS <= word.len() && !word.bytes().any(|byte| byte.is_ascii_digit())
}

// `Latin1/4` / `Latin 1/4`: a space between a letter and a digit, never one between two digits (`Part 12` / `Part 1 2`).
fn splits_letter_from_digit(first: &str, second: &str) -> bool {
    first
        .bytes()
        .next_back()
        .zip(second.bytes().next())
        .is_some_and(|(last, next)| {
            (last.is_ascii_alphabetic() && next.is_ascii_digit())
                || (last.is_ascii_digit() && next.is_ascii_alphabetic())
        })
}

fn strip_track_number_prefix(title: &str, track_number: u16) -> Option<&str> {
    let trimmed = title.trim_start();
    let (digits, rest) = trimmed.split_at(trimmed.bytes().take_while(u8::is_ascii_digit).count());
    let body = rest
        .trim_start_matches(|ch: char| ch.is_whitespace() || TRACK_NUMBER_SEPARATORS.contains(&ch));
    let leads_with_number = digits
        .parse::<u16>()
        .is_ok_and(|number| number == track_number);
    (leads_with_number && body.len() < rest.len() && !body.is_empty()).then_some(body)
}

fn canonical_words(key: &str) -> String {
    key.split(' ')
        .fold(Vec::<&str>::new(), |mut words, word| {
            let after_part = words.last() == Some(&"part");
            let canonical = match PART_NUMBER_WORDS
                .iter()
                .find(|(spelled, _)| *spelled == word)
            {
                Some((_, number)) if after_part => number,
                _ if crate::is_feat_keyword(word) => FEAT_WORD,
                _ => CONTRACTIONS
                    .iter()
                    .find(|(contraction, _)| *contraction == word)
                    .map_or_else(|| spelled_out(word), |(_, spelled)| spelled),
            };
            words.push(canonical);
            words
        })
        .join(" ")
}

fn compared_word(word: &str) -> String {
    fold_to_base_letters(spelled_out(word))
}

fn spelled_out(word: &str) -> &str {
    ABBREVIATIONS
        .iter()
        .find(|(abbreviation, _)| *abbreviation == word)
        .map_or(word, |(_, spelled)| spelled)
}

fn one_word_one_letter_apart(file: &str, slot: &str) -> bool {
    let (file_words, slot_words): (Vec<&str>, Vec<&str>) =
        (file.split(' ').collect(), slot.split(' ').collect());
    let mut differing = file_words
        .iter()
        .zip(&slot_words)
        .filter(|(file_word, slot_word)| file_word != slot_word);
    file_words.len() == slot_words.len()
        && differing.next().is_some_and(|(file_word, slot_word)| {
            may_be_misspelt(file_word)
                && may_be_misspelt(slot_word)
                && one_letter_apart(file_word.as_bytes(), slot_word.as_bytes())
        })
        && differing.next().is_none()
}

fn may_be_misspelt(word: &str) -> bool {
    MIN_TYPO_WORD_LETTERS <= word.len()
        && word.bytes().all(|byte| byte.is_ascii_alphabetic())
        && !crate::is_version_word(word)
}

fn one_letter_apart(first: &[u8], second: &[u8]) -> bool {
    let (short, long) = if first.len() <= second.len() {
        (first, second)
    } else {
        (second, first)
    };
    let common = short
        .iter()
        .zip(long)
        .take_while(|(left, right)| left == right)
        .count();
    match long.len() - short.len() {
        0 => common < short.len() && short.get(common + 1..) == long.get(common + 1..),
        1 => short.get(common..) == long.get(common + 1..),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use proptest::prelude::{any, prop_assert_eq, proptest};

    use super::{
        FileTitle, MAX_DECORATIONS, MAX_TITLE_BYTES, SlotTitle, capped,
        cut_group_names_a_version_beyond, fold_to_base_letters, names_a_version_beyond,
        normalise_for_match, set_aside_trailing_group, strip_feat_credit,
        strip_track_number_prefix,
    };

    proptest! {
        #[test]
        fn fold_to_base_letters_is_idempotent(text in any::<String>()) {
            let folded = fold_to_base_letters(&text);
            prop_assert_eq!(fold_to_base_letters(&folded), folded);
        }
    }

    #[test]
    fn a_title_names_a_version_beyond_its_slot_only_as_the_title_rules_read_one() {
        let cases: &[(&str, &str, bool)] = &[
            ("Song (Original Mix)", "Song", false),
            ("Song (feat. Live Crew)", "Song", false),
            ("Song (Versi\u{f3}n Ac\u{fa}stica)", "Song", true),
            ("Song (Live)", "Song", true),
            ("Song - Live", "Song", true),
            ("Song (Live at Wembley)", "Song (Live)", false),
            ("Live Forever", "Live Forever", false),
        ];
        for &(file_title, slot_title, beyond) in cases {
            assert_eq!(
                beyond,
                names_a_version_beyond(file_title, slot_title),
                "whether {file_title:?} names a version beyond {slot_title:?}",
            );
        }
    }

    #[test]
    fn normalise_for_match_is_case_and_punctuation_insensitive() {
        assert_eq!(
            normalise_for_match("The Beatles"),
            normalise_for_match("the  beatles"),
        );
        assert_eq!(
            normalise_for_match("OK Computer"),
            normalise_for_match("OK Computer!"),
        );
        assert_eq!(
            normalise_for_match("Sgt Pepper's"),
            normalise_for_match("Sgt. Pepper's"),
        );
        assert_eq!("xtal", normalise_for_match("  Xtal  "));
        assert_eq!("", normalise_for_match("   !!!   "));
        assert_ne!(
            normalise_for_match("Airbag"),
            normalise_for_match("Paranoid Android"),
        );
    }

    #[test]
    fn normalise_for_match_folds_accents_and_letters_to_ascii() {
        assert_eq!("telallas", normalise_for_match("Telall\u{e1}s"));
        assert_eq!("telallas", normalise_for_match("Telalla\u{301}s"));
        assert_eq!("bjorndal", normalise_for_match("Bj\u{f8}rndal"));
        assert_eq!("bjorndal", normalise_for_match("Bj\u{f6}rndal"));
        assert_eq!(
            "aero strasse lodz dorde thorn oeuvre",
            normalise_for_match(
                "\u{c6}r\u{f8} Stra\u{df}e \u{141}\u{f3}d\u{17a} \u{110}or\u{111}e \u{de}orn \u{153}uvre"
            ),
        );
        assert_eq!("", normalise_for_match("\u{30e9}\u{30a4}\u{30d6}"));
    }

    #[test]
    fn normalise_for_match_folds_the_letters_no_decomposition_reaches() {
        let misread: Vec<String> = [
            ("\u{d0}or\u{111}e Bala\u{161}evi\u{107}", "dorde balasevic"),
            ("\u{126}al G\u{127}arg\u{127}ur", "hal gharghur"),
            ("K\u{131}rm\u{131}z\u{131}", "kirmizi"),
            ("\u{166}\u{167}", "tt"),
        ]
        .into_iter()
        .filter(|&(title, folded)| normalise_for_match(title) != folded)
        .map(|(title, folded)| {
            format!(
                "{title:?} -> {:?}, not {folded:?}",
                normalise_for_match(title)
            )
        })
        .collect();
        assert!(misread.is_empty(), "misread:\n{}", misread.join("\n"));
    }

    #[test]
    fn fold_to_base_letters_keeps_the_case_of_each_letter() {
        assert_eq!("BJORN", fold_to_base_letters("BJ\u{d8}RN"));
        assert_eq!("AEGIR", fold_to_base_letters("\u{c6}GIR"));
        assert_eq!(
            "Strasse Dorde",
            fold_to_base_letters("Stra\u{df}e \u{d0}or\u{111}e")
        );
    }

    #[test]
    fn normalise_for_match_folds_a_table_letter_under_an_accent() {
        assert_eq!("bjorn", normalise_for_match("Bj\u{1ff}rn"));
        assert_eq!("aeae", normalise_for_match("\u{1e2}\u{1fd}"));
    }

    #[test]
    fn normalise_for_match_reads_the_catalan_middle_dot_as_a_word_break() {
        assert_eq!("col leccio", normalise_for_match("Co\u{140}lecci\u{f3}"));
        assert_eq!("col leccio", normalise_for_match("Col\u{b7}lecci\u{f3}"));
    }

    #[test]
    fn strip_feat_credit_removes_credits_but_keeps_other_parentheticals() {
        // Parenthesised credit, every keyword spelling.
        assert_eq!(
            "Brave the Storm",
            strip_feat_credit("Brave the Storm (feat. DJ Ivan6)"),
        );
        assert_eq!(
            "Brave the Storm",
            strip_feat_credit("Brave the Storm (ft. DJ Ivan6)"),
        );
        assert_eq!(
            "Brave the Storm",
            strip_feat_credit("Brave the Storm (ft DJ Ivan6)"),
        );
        assert_eq!(
            "Brave the Storm",
            strip_feat_credit("Brave the Storm (featuring DJ Ivan6)"),
        );
        assert_eq!(
            "Friday Night",
            strip_feat_credit("Friday Night (feat. Panthurr & Jeff Kaale)"),
        );
        // Bare trailing credit, no parentheses — only feat/feat./featuring, NOT
        // bare ft (which false-positives on the "Ft." Fort abbreviation).
        assert_eq!(
            "Brave the Storm",
            strip_feat_credit("Brave the Storm feat. DJ Ivan6"),
        );
        assert_eq!(
            "High Steppin",
            strip_feat_credit("High Steppin featuring DJ Ivan6"),
        );
        // Bare `ft` is NOT a credit — "Ft." (Fort) must survive, so two Fort
        // titles stay distinct.
        assert_eq!("Live in Ft. Worth", strip_feat_credit("Live in Ft. Worth"),);
        assert_ne!(
            strip_feat_credit("Live in Ft. Worth"),
            strip_feat_credit("Live in Ft. Wayne"),
        );
        // A bare credit followed by a parenthetical qualifier is left untouched —
        // only a true trailing credit (nothing parenthesised after it) is cut, so
        // the "(Live)" qualifier is never dropped.
        assert_eq!(
            "Song feat. X (Live)",
            strip_feat_credit("Song feat. X (Live)"),
        );
        // Inside a bracket that closes after it, a credit before the version
        // word names who made the version and stays; one after it goes.
        assert_eq!(
            "Sabor Tropical (DJ Sabo Feat Dario Boente Remix)",
            strip_feat_credit("Sabor Tropical (DJ Sabo Feat Dario Boente Remix)"),
        );
        assert_eq!(
            "Seaside Suicide (Herma Puma remix)",
            strip_feat_credit(
                "Seaside Suicide (Herma Puma remix feat. Redkin Tha Ancient & Krash Slaughta)"
            ),
        );
        assert_eq!(
            "Song [A feat. B Remix]",
            strip_feat_credit("Song [A feat. B Remix feat. C] feat. D"),
        );
        assert_eq!(
            "Song (A remix) (Live)",
            strip_feat_credit("Song (A remix feat. B (of C)) (Live)"),
        );
        // A tag cut off before its bracket closes ends at the credit.
        assert_eq!(
            "Where's My.. (Megaman Mix",
            strip_feat_credit("Where's My.. (Megaman Mix Feat"),
        );
        // Non-feat parentheticals are preserved verbatim.
        assert_eq!("Song (Remix)", strip_feat_credit("Song (Remix)"));
        assert_eq!("Track (Live)", strip_feat_credit("Track (Live)"));
        assert_eq!(
            "Encore (Bonus Track)",
            strip_feat_credit("Encore (Bonus Track)")
        );
        // A credit-free title is untouched; the Pt./Part abbreviation residual
        // stays a distinct string.
        assert_eq!("Hazel Pt. 2", strip_feat_credit("Hazel Pt. 2"));
    }

    #[test]
    fn a_group_naming_a_version_is_never_set_aside() {
        let titles = [
            "Song (Live)",
            "Song (Live at Wembley)",
            "Song (Instrumental)",
            "Song (Inst.)",
            "Song (Acoustic)",
            "Song (Radio Edit)",
            "Song (Extended Mix)",
            "Song (12\" Mix)",
            "Song (Original Club Mix)",
            "Song [Rufige Kru Remix]",
            "Song (A Cappella)",
            "Song (Demo)",
            "Song (Japanese Ver.)",
            "Song (Peel Session)",
            "Song (Dub)",
            "Song (VIP)",
            "Song (Rework)",
            "Song (Bootleg)",
            "Song (D-Bridge revoice)",
            "Song (VonStroke re-vamp)",
            "Song (Mang\u{2019}s Dumpy Re-Rub)",
            "Song (Octal Industries Reconstruction)",
            "Song (Re-Recorded)",
            "Song (Stripped)",
            "Song (Chopped Not Slopped)",
            "Song (Screwed)",
            "Song (Piano)",
            "Song (Orchestra)",
            "Song (En Vivo)",
            "Song (En Directo)",
            "Song (Director's Cut)",
            "Song (Outtakes)",
            "Song (Versi\u{f3}n Ac\u{fa}stica)",
            "Song (Ao Vivo)",
            "Song (\u{ff2c}\u{ff49}\u{ff56}\u{ff45})",
            "Song (\u{30e9}\u{30a4}\u{30d6})",
        ];
        for title in titles {
            assert_eq!(
                None,
                set_aside_trailing_group(title),
                "the group in {title:?} names a different recording",
            );
        }
    }

    #[test]
    fn a_group_leaving_the_recording_alone_is_set_aside() {
        let titles = [
            "Song (120321_01)",
            "Song (122021_TRC8)",
            "Song (2011)",
            "Song (2011 Remaster)",
            "Song (Remastered)",
            "Song (Rufige Kru vs Submotive)",
            "Song (with Chris Gill)",
            "Song [Bonus Track]",
            "Song (feat. Live Crew)",
            "Song (feat. Bj\u{f6}rk)",
            "Song (Original Mix)",
            "Song (Original Version)",
        ];
        for title in titles {
            assert_eq!(
                Some("Song"),
                set_aside_trailing_group(title),
                "the group in {title:?} leaves the recording alone",
            );
        }
    }

    #[test]
    fn decorations_stop_after_the_most_groups_set_aside() {
        let file = FileTitle::new("Song (a) (b) (c) (d) (e)", Some(1)).expect("a comparable title");
        assert_eq!(
            Some(MAX_DECORATIONS),
            file.decorations_to_agree(&SlotTitle::new("Song (a) (b)")),
            "the slot is reached once the cap's worth of groups is set aside",
        );
        assert_eq!(
            None,
            file.decorations_to_agree(&SlotTitle::new("Song (a)")),
            "a slot one group past the cap is never reached",
        );
    }

    #[test]
    fn a_huge_title_tag_is_read_only_to_the_byte_cap() {
        let huge = format!("Song {}", "(x)".repeat(20_000));
        let file = FileTitle::new(&huge, Some(1)).expect("the title has text");
        assert_eq!(
            None,
            file.decorations_to_agree(&SlotTitle::new("Song")),
            "a 60 KB run of groups is never set aside down to the slot",
        );

        let slot_title = "x".repeat(MAX_TITLE_BYTES);
        let file =
            FileTitle::new(&format!("{slot_title} and more"), Some(1)).expect("the title has text");
        assert_eq!(
            Some(0),
            file.decorations_to_agree(&SlotTitle::new(&slot_title)),
            "text past the byte cap is never read",
        );
    }

    #[test]
    fn capped_cuts_at_a_character_boundary() {
        let title = format!("a{}", "\u{e9}".repeat(600));
        assert_eq!(
            MAX_TITLE_BYTES - 1,
            capped(&title).len(),
            "the cut backs off to the boundary before a two-byte character",
        );
        assert_eq!("Song", capped("Song"), "a short title is untouched");
    }

    #[test]
    fn strip_track_number_prefix_drops_only_the_files_own_number() {
        assert_eq!(
            Some("Pen Ar Bed (Extended Mix)"),
            strip_track_number_prefix("01. Pen Ar Bed (Extended Mix)", 1),
            "a zero-padded number and a dot",
        );
        assert_eq!(
            Some("Tough Times"),
            strip_track_number_prefix("2 - Tough Times", 2),
            "a spaced dash",
        );
        assert_eq!(
            Some("Title"),
            strip_track_number_prefix("  03) Title", 3),
            "leading space and a closing parenthesis",
        );
        assert_eq!(
            None,
            strip_track_number_prefix("02. Tough Times", 1),
            "another track's number stays",
        );
        assert_eq!(
            None,
            strip_track_number_prefix("7Seconds", 7),
            "digits running into letters are part of the title",
        );
        assert_eq!(
            None,
            strip_track_number_prefix("1979", 1979),
            "a numeric title has no body to keep",
        );
        assert_eq!(
            None,
            strip_track_number_prefix("05 - ", 5),
            "nothing follows the separator",
        );
        assert_eq!(
            None,
            strip_track_number_prefix("Pen Ar Bed", 1),
            "no leading number at all",
        );
        assert_eq!(
            None,
            strip_track_number_prefix("99999 Title", 1),
            "a number past u16 is no track number",
        );
    }

    #[test]
    fn file_titles_agree_as_written() {
        let cases: &[(&str, &str)] = &[
            ("I Don't Want To See You", "I Don\u{2019}t Wanna See You"),
            ("Brave the Storm (feat. DJ Ivan6)", "Brave the Storm"),
            ("Breath and Breathe", "Breath & Breathe"),
            (
                "Sabor Tropical (DJ Sabo Feat Dario Boente Remix)",
                "Sabor Tropical (DJ Sabo ft. Dario Boente Remix)",
            ),
            (
                "Sabor Tropical (DJ Sabo ft Dario Boente Instrumental)",
                "Sabor Tropical (DJ Sabo featuring Dario Boente Instrumental)",
            ),
            (
                "Seaside Suicide (Herma Puma remix)",
                "Seaside Suicide (Herma Puma remix feat. Redkin Tha Ancient & Krash Slaughta)",
            ),
            (
                "Seaside Suicide (Herma Puma remix ft. Redkin Tha Ancient & Krash Slaughta)",
                "Seaside Suicide (Herma Puma remix feat. Redkin Tha Ancient & Krash Slaughta)",
            ),
            ("Blue Mist (M40 Mix - Feat Ben Mac)", "Blue Mist (M40 Mix)"),
            (
                "Where's My.. (Megaman Mix Feat",
                "Where\u{2019}s My\u{2026}? (Megaman mix)",
            ),
        ];
        for &(file_title, slot_title) in cases {
            let file = FileTitle::new(file_title, Some(9)).expect("a comparable title");
            assert_eq!(
                Some(0),
                file.decorations_to_agree(&SlotTitle::new(slot_title)),
                "{file_title:?} agrees with {slot_title:?} as written",
            );
        }
    }

    #[test]
    fn file_titles_agree_once_decorations_are_set_aside() {
        let cases: &[(&str, &str, usize)] = &[
            (
                "Siamese Ghost (Rufige Kru vs Submotive)",
                "Siamese Ghost",
                1,
            ),
            ("Wrong Number", "Wrong Number (2011 Remaster)", 1),
            ("Song [Bonus] (2011 Remaster)", "Song", 2),
            ("Song (a) (b) (c)", "Song", MAX_DECORATIONS),
            ("01. Pen Ar Bed", "Pen Ar Bed", 1),
            ("01. Pen Ar Bed (120321_01)", "Pen Ar Bed", 2),
        ];
        for &(file_title, slot_title, decorations) in cases {
            let file = FileTitle::new(file_title, Some(1)).expect("a comparable title");
            assert_eq!(
                Some(decorations),
                file.decorations_to_agree(&SlotTitle::new(slot_title)),
                "{file_title:?} agrees with {slot_title:?} once {decorations} set aside, \
                 the leading track number counting as one",
            );
        }
    }

    #[test]
    fn file_titles_never_agree_across_a_version_or_past_the_cap() {
        let cases: &[(&str, Option<u16>, &str, &str)] = &[
            (
                "Song (Live) [Bonus]",
                Some(1),
                "Song",
                "a version behind a decoration",
            ),
            (
                "Wrong Number",
                Some(1),
                "Wrong Number (extended)",
                "a version on the slot's side",
            ),
            (
                "01. Pen Ar Bed (Extended Mix)",
                Some(1),
                "Pen Ar Bed",
                "a version behind the number",
            ),
            (
                "Song (Live)",
                Some(1),
                "Song (Acoustic)",
                "groups set aside from one side only",
            ),
            (
                "Song (a) (b) (c) (d)",
                Some(1),
                "Song",
                "more groups than the cap",
            ),
            (
                "01. Pen Ar Bed",
                None,
                "Pen Ar Bed",
                "no resolved number to read away",
            ),
            ("Paranoid Android", Some(2), "Airbag", "a different title"),
            (
                "Sabor Tropical (DJ Sabo Feat Dario Boente Remix)",
                Some(7),
                "Sabor Tropical (DJ Sabo Feat Dario Boente Instrumental)",
                "two versions credited alike",
            ),
            (
                "Song (Live in Ft. Worth)",
                Some(1),
                "Song (Live in Ft. Lauderdale)",
                "two places, not one credit",
            ),
            (
                "Seaside Suicide (Herma Puma remix ft. Redkin)",
                Some(11),
                "Seaside Suicide (Herma Puma remix)",
                "a bare ft may be a place, so it is never set aside",
            ),
        ];
        for &(file_title, number, slot_title, why) in cases {
            let file = FileTitle::new(file_title, number).expect("a comparable title");
            assert_eq!(
                None,
                file.decorations_to_agree(&SlotTitle::new(slot_title)),
                "{file_title:?} never agrees with {slot_title:?}: {why}",
            );
        }
    }

    #[test]
    fn part_numbers_agree_however_they_are_spelled() {
        let agree = |file: &str, slot: &str| {
            FileTitle::new(file, None)
                .and_then(|title| title.decorations_to_agree(&SlotTitle::new(slot)))
        };
        assert_eq!(Some(0), agree("Hazel Pt. 2", "Hazel Part Two"));
        assert_eq!(Some(0), agree("Hazel Pt. 1", "Hazel [Part One]"));
        assert_eq!(Some(0), agree("Hazel Part 2", "Hazel, Pt. 2"));
        assert_eq!(None, agree("Hazel Pt. 1", "Hazel Part Two"));
        assert_eq!(
            None,
            agree("One Two", "Pt Two"),
            "only a word after part is a number"
        );
    }

    #[test]
    fn an_rmx_agrees_as_written_with_the_remix_it_abbreviates() {
        let cases: &[(&str, Option<u16>, &str)] = &[
            ("In The End (Club Rmx)", Some(5), "In the End (club remix)"),
            (
                "In The End (Techno Rmx)",
                Some(16),
                "In the End (Techno remix)",
            ),
            ("In The End (Club Rmx)", None, "In the End (club remix)"),
            ("In the End (club remix)", Some(5), "In The End (Club Rmx)"),
        ];
        for &(file_title, number, slot_title) in cases {
            let file = FileTitle::new(file_title, number).expect("a comparable title");
            assert_eq!(
                Some(0),
                file.decorations_to_agree(&SlotTitle::new(slot_title)),
                "{file_title:?} agrees as written with {slot_title:?}",
            );
        }
    }

    #[test]
    fn an_rmx_names_the_version_a_remix_names_and_no_other() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "In The End (Club Rmx)",
                "In the End (Techno remix)",
                "two remixes",
            ),
            ("In The End (Rmx)", "In the End", "a remix and the original"),
            ("In The End", "In the End (Rmx)", "the original and a remix"),
            (
                "By Myself (Marylin Manson Rmx)",
                "By Myself (Marilyn Manson remix)",
                "two remixers' names two letters apart",
            ),
        ];
        for &(file_title, slot_title, why) in cases {
            let file = FileTitle::new(file_title, Some(2)).expect("a comparable title");
            let slot = SlotTitle::new(slot_title);
            assert_eq!(
                (None, false),
                (
                    file.decorations_to_agree(&slot),
                    file.one_letter_from(&slot)
                ),
                "{file_title:?} never agrees with {slot_title:?}, nor is one letter from it: {why}",
            );
        }
    }

    #[test]
    fn an_abbreviation_names_no_version_beyond_the_word_it_abbreviates() {
        let cases: &[(&str, &str, bool)] = &[
            ("In The End (Club Rmx)", "In the End (club remix)", false),
            ("In the End (club remix)", "In The End (Club Rmx)", false),
            (
                "By Myself (Marylin Manson Rmx)",
                "By Myself (Marilyn Manson remix)",
                false,
            ),
            ("Hazel (Pt. 2)", "Hazel (Part 2)", false),
            ("In The End (Club Rmx)", "In the End", true),
            ("In The End (Club Rmx)", "In the End (club mix)", true),
        ];
        for &(file_title, slot_title, beyond) in cases {
            assert_eq!(
                beyond,
                names_a_version_beyond(file_title, slot_title),
                "whether {file_title:?} names a version beyond {slot_title:?}",
            );
        }
    }

    #[test]
    fn a_one_letter_typo_in_one_word_is_told_from_a_different_title() {
        let typo = |file: &str, slot: &str| {
            FileTitle::new(file, None)
                .is_some_and(|title| title.one_letter_from(&SlotTitle::new(slot)))
        };
        assert!(typo("Knows", "Know"));
        assert!(typo("Quiet Down", "Quiet Dawn"));
        assert!(typo("Fontainbleau", "Fontainebleau"));
        assert!(!typo("Know", "Know"), "equal titles are no typo");
        assert!(!typo("Party 1999", "Party 1998"), "a number");
        assert!(!typo("Life", "Live"), "a version word");
        assert!(!typo("Side A", "Side B"), "a short word");
        assert!(!typo("Knows Dawn", "Know Down"), "two differing words");
        assert!(!typo("Knew It", "Know"), "a different word count");
        assert!(!typo("Know", "Knowing"), "two letters apart");
    }

    #[test]
    fn a_title_cut_inside_a_group_names_a_version_only_by_its_whole_words() {
        let cases: &[(&str, &str, bool)] = &[
            ("Paranoid Android (Live at Glas", "Paranoid Android", true),
            (
                "Paranoid Android (Live at Glas",
                "Paranoid Android (Live)",
                false,
            ),
            (
                "Song Title That Runs (Remix by",
                "Song Title That Runs",
                true,
            ),
            (
                "A Song Title That Is Long (Liv",
                "A Song Title That Is Long",
                false,
            ),
            (
                "Trailing in the Wake (Only Chi",
                "Trailing in the Wake",
                false,
            ),
            ("Flashlight (Rae and Christian ", "Flashlight", false),
            ("Let it Go Feat the Pharcyde (G", "Let It Go", false),
            ("Song (feat. Live Crew and Some", "Song", false),
            ("Paranoid Android (2017 Remaste", "Paranoid Android", false),
            ("Song (Live)", "Song", false),
            ("Song - Live", "Song", false),
        ];
        for &(file_title, slot_title, beyond) in cases {
            assert_eq!(
                beyond,
                cut_group_names_a_version_beyond(file_title, slot_title),
                "whether the group {file_title:?} leaves open names a version beyond \
                 {slot_title:?}",
            );
        }
    }

    #[test]
    fn a_typo_behind_the_files_own_track_number_is_a_typo() {
        let file = FileTitle::new("02 Knows", Some(2)).expect("a comparable title");
        assert!(file.one_letter_from(&SlotTitle::new("Know")));
    }

    #[test]
    fn an_accent_never_makes_a_remixer_another_version() {
        assert_eq!(
            [false, true],
            [
                names_a_version_beyond(
                    "Everything Up (Zizou) (d\u{c9}bruit Remix)",
                    "Everything Up (Zizou) (dEbruit remix)",
                ),
                names_a_version_beyond("Song (Versi\u{f3}n Ac\u{fa}stica)", "Song"),
            ],
            "an accented remixer the slot spells without its accent names nothing beyond it, \
             an accented version word the slot lacks still does",
        );
    }

    #[test]
    fn a_named_remix_agrees_with_its_apostrophe_and_mix_word_both_changed() {
        let reads_alike = |file: &str, slot: &str| {
            FileTitle::new(file, None).is_some_and(|title| title.reads_alike(&SlotTitle::new(slot)))
        };
        assert!(
            reads_alike(
                "Let It Go (Groove Armadas Country House Remix)",
                "Let It Go (Groove Armada's Country House mix)",
            ),
            "one remixer read with and without the apostrophe, remix and mix, reads alike",
        );
        assert!(
            !reads_alike(
                "Let It Go (Groove Armadas Remix)",
                "Let It Go (Other Crew Mix)"
            ),
            "two remixers still read apart",
        );
    }

    #[test]
    fn a_space_between_a_letter_and_a_digit_does_not_matter() {
        let reads_alike = |file: &str, slot: &str| {
            FileTitle::new(file, None).is_some_and(|title| title.reads_alike(&SlotTitle::new(slot)))
        };
        assert_eq!(
            [true, true, false, false, false, false],
            [
                reads_alike("Latin1/4", "Latin 1/4"),
                reads_alike("Latin 1/4", "Latin1/4"),
                reads_alike("Part 12", "Part 1 2"),
                reads_alike("Part 1 2", "Part 12"),
                reads_alike("Alive", "A Live"),
                reads_alike("A Live", "Alive"),
            ],
            "a letter joins a digit across a space, never two digits or a one-letter word",
        );
    }

    #[test]
    fn a_con_credit_naming_no_version_is_set_aside_like_feat() {
        let agree = |file: &str, number: Option<u16>, slot: &str| {
            FileTitle::new(file, number)
                .and_then(|title| title.decorations_to_agree(&SlotTitle::new(slot)))
        };
        assert_eq!(
            Some(0),
            agree(
                "016 - radio-chomio (con eli wewentxu y nekul n\u{fa}\u{f1}ez)",
                Some(16),
                "016 - Radio-chomio",
            ),
            "a Spanish guest credit goes whole, so the titles agree as written",
        );
        assert_eq!(
            None,
            agree("Song (con orchestra)", Some(1), "Song"),
            "a group opening with con that holds a version word names a version",
        );
        assert_eq!(
            None,
            agree("Chili Con Carne", Some(1), "Chili Carne"),
            "con outside a bracket is a word of the title",
        );
    }

    #[test]
    fn a_title_without_comparable_text_is_untitled() {
        assert_eq!(
            None,
            FileTitle::new("   !!!   ", Some(1)),
            "a title of punctuation alone",
        );
        assert_eq!(
            None,
            FileTitle::new("(feat. Someone)", Some(1)),
            "a title that is only a feat credit",
        );
        assert!(
            FileTitle::new("Xtal", None).is_some(),
            "a plain title is comparable",
        );
    }
}
