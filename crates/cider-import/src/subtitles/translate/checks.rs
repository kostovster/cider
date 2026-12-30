//! What a program can see is wrong with a translation.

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

fn is_of_a_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}
