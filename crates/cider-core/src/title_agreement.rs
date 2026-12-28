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

// Joins two guests, as `&` does, which is no word.
const AND: &str = "and";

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

/// Whether `file_title` credits a guest `slot_title` does not name.
///
/// A credit is read as the agreement of two titles sets one aside. Its guests
/// are looked for word by word, accents folded, in what `slot_title` holds
/// beside the song's own title.
pub fn names_a_guest_beyond(file_title: &str, slot_title: &str) -> bool {
    let song = compared_words(&strip_feat_credit(capped(file_title)));
    let named = words_beside(&song, slot_title);
    words_beside(&song, file_title).iter().any(|word| {
        !(word == AND || crate::title_decoration::opens_a_credit(word)) && !named.contains(word)
    })
}

// Each word of the song's own title is set aside once, since a guest can be called what the song is.
fn words_beside(song: &[String], title: &str) -> Vec<String> {
    song.iter()
        .fold(compared_words(capped(title)), |mut words, own| {
            if let Some(at) = words.iter().position(|word| word == own) {
                words.remove(at);
            }
            words
        })
}

fn beyond(evidence: impl IntoIterator<Item = String>, slot_title: &str) -> bool {
    let carried: BTreeSet<String> = compared_words(slot_title).into_iter().collect();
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

fn compared_words(text: &str) -> Vec<String> {
    lowercase_words(text)
        .iter()
        .map(|word| compared_word(word))
        .collect()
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
mod tests;
