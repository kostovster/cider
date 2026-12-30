//! The texts of the requests.

use cider_core::SubtitleLanguage;

const SAMPLE: &str = include_str!("prompts/sample.txt");

/// Asks for one sentence in each of `languages`.
pub fn sample(languages: &[SubtitleLanguage]) -> String {
    let languages: Vec<String> = languages
        .iter()
        .map(|language| format!("{} ({})", language.name(), language.code()))
        .collect();
    filled(SAMPLE, &[("languages", &languages.join(", "))])
}

fn filled(template: &str, values: &[(&str, &str)]) -> String {
    values
        .iter()
        .fold(template.to_owned(), |text, (name, value)| {
            let place = format!("{{{name}}}");
            debug_assert!(text.contains(&place), "the template has no {place}");
            text.replace(&place, value)
        })
}
