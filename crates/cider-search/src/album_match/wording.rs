// A Soulseek peer answers only when every word of the search is in the path of one of its files, so the text is spelled as folder names are.

// A folder name writes these as words of their own or leaves them out, so each parts two words.
const BREAKS: [char; 3] = ['&', '+', '\u{2026}'];

const AND_WORD: &str = "and";

const WORD_SEPARATOR: &str = " ";

/// The text a Soulseek search sends for an artist and a title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoulseekQuery(String);

impl SoulseekQuery {
    /// The artist's words, then the title's, each part without `&`, `+`,
    /// `and` and the words holding an apostrophe, and without the words
    /// holding a letter outside ASCII while a plain one is left.
    #[must_use]
    pub fn of(artist: &str, title: &str) -> Self {
        Self(
            soulseek_words(artist)
                .into_iter()
                .chain(soulseek_words(title))
                .collect::<Vec<_>>()
                .join(WORD_SEPARATOR),
        )
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

// A part none of whose words is left keeps them all, split at its apostrophes (`90's` reads `90 s`).
pub(super) fn soulseek_words(part: &str) -> Vec<String> {
    let spaced = part.replace(BREAKS, WORD_SEPARATOR);
    let kept: Vec<String> = spaced
        .split_whitespace()
        .filter(|word| !word.contains(cider_core::is_apostrophe))
        .flat_map(scene_words)
        .filter(|word| !word.eq_ignore_ascii_case(AND_WORD))
        .collect();
    let any_plain = kept.iter().any(|word| is_plain(word));
    let kept: Vec<String> = kept
        .into_iter()
        .filter(|word| !any_plain || is_plain(word))
        .collect();
    if kept.is_empty() {
        scene_words(&spaced.replace(cider_core::is_apostrophe, WORD_SEPARATOR))
    } else {
        kept
    }
}

fn scene_words(text: &str) -> Vec<String> {
    cider_core::clean_title(text)
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

fn is_plain(word: &str) -> bool {
    !word.chars().any(|ch| ch.is_alphabetic() && !ch.is_ascii())
}

#[cfg(test)]
mod tests {
    use super::SoulseekQuery;

    fn queries(parts: &[(&str, &str)]) -> Vec<String> {
        parts
            .iter()
            .map(|(artist, title)| SoulseekQuery::of(artist, title).as_str().to_owned())
            .collect()
    }

    #[test]
    fn the_soulseek_query_leaves_out_and_words_apostrophe_words_and_accented_words() {
        assert_eq!(
            vec![
                "Brock Berrigan Neck Brace",
                "Kraak Smaak Chrome Waves",
                "Wolf Lamb X",
                "Erlend DJ-Kicks",
                "Trentemøller The Last Resort",
                "Jazz Liberatorz Clin",
                "K DA MORE",
                "X Wait For It",
                "Nightmares on Wax Back Forth",
            ],
            queries(&[
                ("Brock Berrigan", "April's Neck Brace"),
                ("Kraak & Smaak", "Chrome Waves"),
                ("Wolf + Lamb", "X"),
                ("Erlend Øye", "DJ-Kicks"),
                ("Trentemøller", "The Last Resort"),
                ("Jazz Liberatorz", "Clin d\u{2019}\u{153}il"),
                ("K/DA", "MORE"),
                ("X", "Wait\u{2026}For It"),
                ("Nightmares on Wax", "Back and Forth"),
            ]),
            "`&`, `+` and `and` go, a word holding an apostrophe goes, a word with a letter \
             outside ASCII goes while a plain one is left, `…` and a slash part words",
        );
    }

    #[test]
    fn a_part_left_empty_keeps_its_words_split_at_the_apostrophe() {
        assert_eq!(
            vec!["DVA Lolin Scratchin", "DJ Cam 90 s"],
            queries(&[("DVA", "Lolin' & Scratchin'"), ("DJ Cam", "90's")]),
            "a title every word of which holds an apostrophe keeps its words, split there",
        );
    }
}
