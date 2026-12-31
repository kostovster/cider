//! What a program can see is wrong with a translation.

use std::collections::BTreeSet;

use cider_core::SubtitleLanguage;

use super::address::Form;

const NUMBER_DIGITS: usize = 2;
const NUMBER_SEPARATORS: [char; 4] = ['.', ',', ' ', '\u{a0}'];
const DIGITS_AFTER_A_SEPARATOR: usize = 3;
// Under so many hundredths of the English length something is left out.
const SHORTEST_PERCENT: usize = 35;

// How much a text differs from the English of a line, and how much better a slip must fit.
const OTHER_QUESTION: f64 = 2.0;
const OTHER_EXCLAMATION: f64 = 0.5;
const OTHER_NUMBERS: f64 = 3.0;
const OTHER_LENGTH: f64 = 2.0;
const USUAL_GROWTH: f64 = 1.1;
const SHORT_LINE: f64 = 12.0;
const SLIP: f64 = 2.5;
const SLIP_LINES: usize = 3;

const ONLY_RUSSIAN: &[&str] = &[
    "его",
    "что",
    "чтобы",
    "если",
    "только",
    "очень",
    "сейчас",
    "здесь",
    "когда",
    "почему",
    "ничего",
    "хорошо",
    "спасибо",
    "пожалуйста",
    "тебя",
    "тоже",
];

const FAMILIAR_SPANISH: &[&str] = &[
    "tú", "te", "ti", "tu", "tus", "contigo", "tuyo", "tuya", "eres", "estás", "tienes", "puedes",
    "quieres", "sabes", "vas",
];
const POLITE_SPANISH: &[&str] = &["usted", "ustedes"];
const FAMILIAR_GERMAN: &[&str] = &[
    "du", "dich", "dir", "dein", "deine", "deinen", "deinem", "deiner", "bist", "hast", "kannst",
    "willst", "weißt", "musst", "sollst", "wirst", "darfst", "warst",
];
const POLITE_GERMAN: &[&str] = &["Sie", "Ihnen", "Ihr", "Ihre", "Ihren", "Ihrem", "Ihrer"];
// `те` alone is also `they`.
const FAMILIAR_BULGARIAN: &[&str] = &[
    "ти",
    "теб",
    "тебе",
    "твой",
    "твоя",
    "твое",
    "твои",
    "твоят",
    "твоята",
    "твоето",
    "твоите",
    "да те",
    "ще те",
    "не те",
    "аз те",
    "и те",
    "ми те",
];
const POLITE_BULGARIAN: &[&str] = &[
    "вие",
    "вас",
    "ваш",
    "ваша",
    "ваше",
    "ваши",
    "вашият",
    "вашата",
    "вашето",
    "вашите",
];
// How a verb ends that says ти.
const FAMILIAR_VERBS_BULGARIAN: [&str; 4] = ["аш", "еш", "иш", "яш"];
const SHORTEST_VERB: usize = 4;

/// What a line can lack beside its English.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lack {
    Number,
    Length,
    Language,
}

/// What `text`, the translation of `english`, lacks for a program to see:
/// every number of its English, most of its length, or its own language.
pub fn lack(english: &str, text: &str, language: SubtitleLanguage) -> Option<Lack> {
    let numbers = numbers(english);
    if !numbers.is_empty() && numbers.is_disjoint(&self::numbers(text)) {
        Some(Lack::Number)
    } else if 100 * text.chars().count() < SHORTEST_PERCENT * english.chars().count() {
        Some(Lack::Length)
    } else if matches!(language, SubtitleLanguage::Bulgarian) && is_foreign_to_bulgarian(text) {
        Some(Lack::Language)
    } else {
        None
    }
}

/// `text` without a number of two digits or more at its end, bare or in round
/// brackets, that none of `sources` holds.
pub fn without_count<'text>(text: &'text str, sources: [&str; 2]) -> &'text str {
    text.rsplit_once(' ')
        .filter(|(_said, end)| {
            let number = end
                .strip_prefix('(')
                .and_then(|number| number.strip_suffix(')'))
                .unwrap_or(end);
            // The `000` of `1 000` is no number of the text.
            numbers(text).contains(number)
                && !sources
                    .iter()
                    .any(|source| numbers(source).contains(number))
        })
        .map_or(text, |(said, _end)| said)
}

/// The places from which on three `texts` fit the English of the lines just
/// above or below them clearly better than their own.
pub fn slipped(english: &[&str], texts: &[&str]) -> Vec<usize> {
    let texts: Vec<&[&str]> = texts.windows(SLIP_LINES).collect();
    english
        .windows(SLIP_LINES)
        .zip(&texts)
        .enumerate()
        .filter(|(at, (english, own))| {
            let own = distance(english, own);
            [at.checked_sub(1), at.checked_add(1)]
                .into_iter()
                .flatten()
                .filter_map(|near| texts.get(near))
                .any(|near| SLIP < own - distance(english, near))
        })
        .map(|(at, _lines)| at)
        .collect()
}

/// Whether `text` addresses somebody in another form than `form`.
pub fn breaks_form(text: &str, form: Form, language: SubtitleLanguage) -> bool {
    // A German sentence may open with `Sie`, they; everywhere else its capital tells.
    let compared = if matches!(language, SubtitleLanguage::German) {
        with_first_word_small(text)
    } else {
        text.to_lowercase()
    };
    words_against(form, language)
        .iter()
        .any(|words| holds(&compared, words))
        || matches!(
            (language, form),
            (SubtitleLanguage::Bulgarian, Form::Polite)
        ) && has_familiar_verb(text)
}

/// Whether `words` stand in `text` as whole words, in the same case and one
/// blank apart.
pub fn holds(text: &str, words: &str) -> bool {
    text.match_indices(words).any(|(at, found)| {
        let before = text[..at].chars().next_back();
        let after = text[at + found.len()..].chars().next();
        !before.is_some_and(is_of_a_word) && !after.is_some_and(is_of_a_word)
    })
}

/// The characters of `text`, to reckon with.
pub fn length(text: &str) -> f64 {
    text.chars().map(|_character| 1.0).sum()
}

fn distance(english: &[&str], texts: &[&str]) -> f64 {
    english
        .iter()
        .zip(texts)
        .map(|(english, text)| difference(english, text))
        .sum()
}

fn difference(english: &str, text: &str) -> f64 {
    let (expected, longer) = (
        length(english) * USUAL_GROWTH,
        length(english).max(length(text)),
    );
    [
        (english.contains('?') != text.contains('?'), OTHER_QUESTION),
        (
            english.contains('!') != text.contains('!'),
            OTHER_EXCLAMATION,
        ),
        (
            numbers(english).is_empty() != numbers(text).is_empty(),
            OTHER_NUMBERS,
        ),
    ]
    .into_iter()
    .filter_map(|(differs, weight)| differs.then_some(weight))
    .chain([OTHER_LENGTH * (expected - length(text)).abs() / longer.max(SHORT_LINE)])
    .sum()
}

// The numbers of two digits or more; 1,000 and 1 000 are one number, 1000.
fn numbers(text: &str) -> BTreeSet<String> {
    let characters: Vec<char> = text.chars().collect();
    let digits: String = characters
        .iter()
        .enumerate()
        .filter(|(at, _character)| !is_separator(&characters, *at))
        .map(|(_at, character)| *character)
        .collect();
    digits
        .split(|character: char| !character.is_ascii_digit())
        .filter(|number| NUMBER_DIGITS <= number.len())
        .map(ToOwned::to_owned)
        .collect()
}

fn is_separator(characters: &[char], at: usize) -> bool {
    let is_digit = |at: usize| characters.get(at).is_some_and(char::is_ascii_digit);
    NUMBER_SEPARATORS.contains(&characters[at])
        && at.checked_sub(1).is_some_and(is_digit)
        && (1..=DIGITS_AFTER_A_SEPARATOR).all(|further| is_digit(at + further))
}

fn is_foreign_to_bulgarian(text: &str) -> bool {
    let text = text.to_lowercase();
    text.chars()
        .any(|sign| sign.is_alphabetic() && !is_bulgarian(sign) && !is_latin(sign))
        || ONLY_RUSSIAN.iter().any(|word| holds(&text, word))
}

const fn is_bulgarian(letter: char) -> bool {
    matches!(letter, 'а'..='ъ' | 'ь' | 'ю' | 'я' | 'ѝ')
}

const fn is_latin(letter: char) -> bool {
    matches!(letter, 'a'..='z' | '\u{c0}'..='\u{24f}')
}

const fn words_against(form: Form, language: SubtitleLanguage) -> &'static [&'static str] {
    match (language, form) {
        (SubtitleLanguage::English, _) => &[],
        (SubtitleLanguage::Spanish, Form::Familiar) => POLITE_SPANISH,
        (SubtitleLanguage::Spanish, Form::Polite) => FAMILIAR_SPANISH,
        (SubtitleLanguage::German, Form::Familiar) => POLITE_GERMAN,
        (SubtitleLanguage::German, Form::Polite) => FAMILIAR_GERMAN,
        (SubtitleLanguage::Bulgarian, Form::Familiar) => POLITE_BULGARIAN,
        (SubtitleLanguage::Bulgarian, Form::Polite) => FAMILIAR_BULGARIAN,
    }
}

// Only in small letters: a name can end like a verb.
fn has_familiar_verb(text: &str) -> bool {
    text.split(|character| !is_of_a_word(character))
        .any(|word| {
            FAMILIAR_VERBS_BULGARIAN
                .iter()
                .any(|ending| word.ends_with(ending))
                && SHORTEST_VERB <= word.chars().count()
                && word.chars().all(|letter| matches!(letter, 'а'..='я'))
        })
}

fn with_first_word_small(text: &str) -> String {
    let (before, words) = text.split_at(text.find(is_of_a_word).unwrap_or(text.len()));
    let (first, rest) = words.split_at(
        words
            .find(|character| !is_of_a_word(character))
            .unwrap_or(words.len()),
    );
    format!("{before}{}{rest}", first.to_lowercase())
}

fn is_of_a_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}
