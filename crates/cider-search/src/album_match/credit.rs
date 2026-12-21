// A small release's titles say little, so its Soulseek copy must also name whose it is, read as the search text reads the artist, so a copy that text finds is not thrown out again.

use std::collections::HashSet;

use cider_core::Artist;

use super::wording;

/// Whose name a Soulseek copy of a small release must carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credit(Who);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Who {
    Artist { words: Vec<String>, joined: String },
    Various,
}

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

    /// The credit of an artist called `name`.
    #[must_use]
    pub fn named(name: &str) -> Self {
        let words: Vec<String> = wording::soulseek_words(name)
            .iter()
            .flat_map(|word| folded_words(word))
            .collect();
        Self(Who::Artist {
            joined: words.concat(),
            words,
        })
    }

    // Whole words only, so a short name never matches inside a longer word (`DVA` in `Dvanced`); its words written as one count too (`KDA` for `K/DA`).
    pub(super) fn is_named_in<'text, I>(&self, texts: I) -> bool
    where
        I: IntoIterator<Item = &'text str>,
    {
        match &self.0 {
            Who::Various => true,
            Who::Artist { words, joined } => {
                let written: HashSet<String> = texts.into_iter().flat_map(folded_words).collect();
                words.iter().all(|word| written.contains(word)) || written.contains(joined)
            }
        }
    }
}

fn folded_words(text: &str) -> Vec<String> {
    cider_core::normalise_for_match(text)
        .split_whitespace()
        .map(str::to_owned)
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
}
