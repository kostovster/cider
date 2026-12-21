// A small release's titles say little, so its Soulseek copy must also name whose it is, read as the search text reads the artist, so a copy that text finds is not thrown out again.

use std::collections::HashSet;

use cider_core::Artist;

use super::wording;

/// Whose name a Soulseek copy of a small release must carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credit(Who);

impl Credit {
    /// The album artist's credit; a Various Artists album's names nobody.
    #[must_use]
    pub fn of(artist: &Artist) -> Self {
        if artist.is_various_artists() {
            Self(Who::Various)
        } else {
            Self::named(&artist.name)
        }
    }

    fn named(name: &str) -> Self {
        let words: Vec<String> = wording::soulseek_words(name)
            .iter()
            .flat_map(|word| folded_words(word))
            .collect();
        if words.is_empty() {
            Self(Who::Written(name.trim().to_lowercase()))
        } else {
            Self(Who::Words {
                joined: words.concat(),
                words,
            })
        }
    }

    // Whole words only, so a short name never matches inside a longer word (`DVA` in `Dvanced`); its words written as one count too (`KDA` for `K/DA`).
    pub(super) fn is_named_in<'text, I>(&self, texts: I) -> bool
    where
        I: IntoIterator<Item = &'text str>,
    {
        match &self.0 {
            Who::Various => true,
            Who::Words { words, joined } => {
                let written: HashSet<String> = texts.into_iter().flat_map(folded_words).collect();
                words.iter().all(|word| written.contains(word)) || written.contains(joined)
            }
            Who::Written(name) => {
                !name.is_empty()
                    && texts
                        .into_iter()
                        .any(|text| text.to_lowercase().contains(name.as_str()))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Who {
    // Never empty: a name no word is left of (`!!!`) is `Written`.
    Words { words: Vec<String>, joined: String },
    // Looked for as written, lower-cased, so it never names every folder.
    Written(String),
    Various,
}

// Accents fold as the import folds them, and the letters of every script stay, lower-cased, so a Cyrillic or Japanese name is compared as whole words in its own script.
fn folded_words(text: &str) -> Vec<String> {
    cider_core::fold_to_base_letters(text)
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::Credit;

    #[test]
    fn a_short_name_is_named_only_as_whole_words() {
        let dva = Credit::named("DVA");
        let es_k = Credit::named("Es-K");
        assert_eq!(
            [false, true, true, true],
            [
                dva.is_named_in(["Music\\Dvanced - Pressure", "01 Pressure.flac"]),
                dva.is_named_in(["Music\\DVA - Lolin Scratchin", "01 Lolin.flac"]),
                es_k.is_named_in(["Music\\Es-K - About This", "01 Intro.flac"]),
                es_k.is_named_in(["Music\\EsK About This", "01 Intro.flac"]),
            ],
            "a name is found as whole words, or its words written as one",
        );
    }

    #[test]
    fn a_name_in_another_script_is_named_only_where_it_is_written() {
        let kino = Credit::named("\u{41a}\u{438}\u{43d}\u{43e}");
        let utada = Credit::named("\u{5b87}\u{591a}\u{7530}\u{30d2}\u{30ab}\u{30eb}");
        assert_eq!(
            [false, true, true, false],
            [
                kino.is_named_in(["Music\\Other Band - Zvezda", "01 Zvezda.flac"]),
                kino.is_named_in([
                    "Music\\\u{41a}\u{418}\u{41d}\u{41e} - Zvezda",
                    "01 Zvezda.flac"
                ]),
                utada.is_named_in([
                    "Music\\\u{5b87}\u{591a}\u{7530}\u{30d2}\u{30ab}\u{30eb} - First Love",
                    "01 First Love.flac",
                ]),
                utada.is_named_in(["Music\\Other - First Love", "01 First Love.flac"]),
            ],
            "a Cyrillic or Japanese name is compared as whole words in its own script",
        );
    }

    #[test]
    fn a_name_of_no_word_is_named_only_where_it_is_written() {
        let chk = Credit::named("!!!");
        assert_eq!(
            [true, false],
            [
                chk.is_named_in(["Music\\!!! - Myth Takes", "01 Myth Takes.flac"]),
                chk.is_named_in(["Music\\Other - Myth Takes", "01 Myth Takes.flac"]),
            ],
            "a name no word is left of never names every folder",
        );
    }
}
