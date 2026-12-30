//! The texts of the requests.

use cider_core::SubtitleLanguage;

const STORY: &str = include_str!("prompts/story.txt");
const SPEAKERS: &str = include_str!("prompts/speakers.txt");
const TRANSLATE: &str = include_str!("prompts/translate.txt");
const SHORTEN: &str = include_str!("prompts/shorten.txt");
const SAMPLE: &str = include_str!("prompts/sample.txt");

/// Asks for the story up to and with one part of a script, and who talks to
/// whom in it.
pub struct Story<'text> {
    pub name: &'text str,
    pub about: &'text str,
    pub cast: &'text str,
    pub so_far: &'text str,
    pub part: usize,
    pub parts: usize,
    pub text: &'text str,
}

impl Story<'_> {
    pub fn prompt(&self) -> String {
        let so_far = line_if("What happened so far: ", self.so_far);
        filled(
            STORY,
            &[
                ("name", self.name),
                ("about", self.about),
                ("cast", self.cast),
                ("so_far", &so_far),
                ("part", &self.part.to_string()),
                ("parts", &self.parts.to_string()),
                ("text", self.text),
            ],
        )
    }
}

/// Asks who speaks to whom in some rows.
pub struct Speakers<'text> {
    pub name: &'text str,
    pub story: &'text str,
    pub cast: &'text str,
    pub before: &'text str,
    pub after: &'text str,
    pub rows: &'text str,
}

impl Speakers<'_> {
    pub fn prompt(&self) -> String {
        let before = line_if(
            "The rows just before, with who speaks to whom:\n",
            self.before,
        );
        let after = line_if("The rows after, only for the sense: ", self.after);
        filled(
            SPEAKERS,
            &[
                ("name", self.name),
                ("story", self.story),
                ("cast", self.cast),
                ("before", &before),
                ("after", &after),
                ("rows", self.rows),
            ],
        )
    }
}

/// Asks for `lines` in `language`; `notes` is what is said of them all.
pub fn translate(language: SubtitleLanguage, notes: &str, lines: &str) -> String {
    filled(
        TRANSLATE,
        &[
            ("language", language.name()),
            ("code", locale(language)),
            ("notes", notes),
            ("lines", lines),
        ],
    )
}

/// Asks for `lines`, which are in `language` already, in fewer characters.
pub fn shorten(language: SubtitleLanguage, lines: &str) -> String {
    filled(
        SHORTEN,
        &[
            ("language", language.name()),
            ("code", locale(language)),
            ("lines", lines),
        ],
    )
}

/// Asks for one sentence in each of `languages`.
pub fn sample(languages: &[SubtitleLanguage]) -> String {
    let languages: Vec<String> = languages
        .iter()
        .map(|language| format!("{} ({})", language.name(), language.code()))
        .collect();
    filled(SAMPLE, &[("languages", &languages.join(", "))])
}

// In one pass over the template: a value comes from a model, a file or the film database and can look like a place.
fn filled(template: &str, values: &[(&str, &str)]) -> String {
    let mut parts = template.split('{');
    let opening = parts.next().unwrap_or_default().to_owned();
    parts.fold(opening, |text, part| {
        let (place, after) = part.split_once('}').unwrap_or_default();
        let value = values.iter().find(|(name, _value)| *name == place);
        debug_assert!(value.is_some(), "nothing goes to the place {place}");
        text + value.map_or("", |(_name, value)| value) + after
    })
}

fn line_if(opening: &str, text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        format!("{opening}{text}\n")
    }
}

const fn locale(language: SubtitleLanguage) -> &'static str {
    match language {
        SubtitleLanguage::English => "en-US",
        SubtitleLanguage::Spanish => "es-ES",
        SubtitleLanguage::German => "de-DE",
        SubtitleLanguage::Bulgarian => "bg-BG",
    }
}
