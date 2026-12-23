use crate::{similarity, title_agreement};

const LEADING_THE: &str = "the ";

const WORD_SEPARATOR: char = ' ';

const AMPERSAND: char = '&';
const AMPERSAND_READ: &str = " and ";

/// A name as someone typed it, ready to be compared with stored ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameQuery {
    folded: String,
}

impl NameQuery {
    /// The query `typed` asks, or `None` when it is blank.
    #[must_use]
    pub fn parse(typed: &str) -> Option<Self> {
        let folded = fold(typed);
        (!folded.is_empty()).then_some(Self { folded })
    }

    /// How well `name` answers the query, or `None` when it does not.
    ///
    /// It does when the typed words stand in it as one run, or when each of
    /// them begins one of its words. Accents, case, punctuation and
    /// apostrophes never count, and `&` reads as `and`.
    #[must_use]
    pub fn rank(&self, name: &SearchName) -> Option<NameMatch> {
        let typed = self.folded.as_str();
        name.holds(typed).then(|| {
            if name.is_exactly(typed) {
                NameMatch::Exact
            } else if name.starts_with(typed) {
                NameMatch::Starts
            } else {
                NameMatch::Words
            }
        })
    }
}

/// How well a stored name answers a [`NameQuery`], the best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NameMatch {
    /// The title, the original title, or the title and its artist in either
    /// order.
    Exact,
    /// The title or the original title starts so, a leading "The" aside.
    Starts,
    Words,
}

/// A stored title with what else names it, ready to answer a [`NameQuery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchName {
    title: String,
    beside: Beside,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Beside {
    Nothing,
    Original(String),
    Credit(String),
}

impl SearchName {
    #[must_use]
    pub fn new(title: &str) -> Self {
        Self {
            title: fold(title),
            beside: Beside::Nothing,
        }
    }

    /// `title`, also known by its original title when it has one.
    #[must_use]
    pub fn with_original(title: &str, original: Option<&str>) -> Self {
        Self {
            title: fold(title),
            beside: original.map_or(Beside::Nothing, |original| Beside::Original(fold(original))),
        }
    }

    /// `title` by the artist `credit`.
    #[must_use]
    pub fn with_credit(title: &str, credit: &str) -> Self {
        Self {
            title: fold(title),
            beside: Beside::Credit(fold(credit)),
        }
    }

    /// The title as names are compared and ordered.
    #[must_use]
    pub fn folded_title(&self) -> &str {
        &self.title
    }

    fn beside(&self) -> Option<&str> {
        match &self.beside {
            Beside::Nothing => None,
            Beside::Original(name) | Beside::Credit(name) => Some(name),
        }
    }

    fn original(&self) -> Option<&str> {
        match &self.beside {
            Beside::Original(original) => Some(original),
            Beside::Nothing | Beside::Credit(_) => None,
        }
    }

    fn holds(&self, typed: &str) -> bool {
        self.title.contains(typed)
            || self.beside().is_some_and(|beside| beside.contains(typed))
            || typed
                .split(WORD_SEPARATOR)
                .all(|word| self.words().any(|own| own.starts_with(word)))
    }

    fn words(&self) -> impl Iterator<Item = &str> + use<'_> {
        std::iter::once(self.title.as_str())
            .chain(self.beside())
            .flat_map(|name| name.split(WORD_SEPARATOR))
    }

    fn is_exactly(&self, typed: &str) -> bool {
        self.title == typed
            || match &self.beside {
                Beside::Nothing => false,
                Beside::Original(original) => original == typed,
                Beside::Credit(credit) => {
                    is_one_after_the_other(typed, credit, &self.title)
                        || is_one_after_the_other(typed, &self.title, credit)
                }
            }
    }

    fn starts_with(&self, typed: &str) -> bool {
        [Some(self.title.as_str()), self.original()]
            .into_iter()
            .flatten()
            .any(|name| {
                name.starts_with(typed)
                    || name
                        .strip_prefix(LEADING_THE)
                        .is_some_and(|rest| rest.starts_with(typed))
            })
    }
}

fn is_one_after_the_other(typed: &str, first: &str, second: &str) -> bool {
    typed
        .strip_prefix(first)
        .and_then(|rest| rest.strip_prefix(WORD_SEPARATOR))
        == Some(second)
}

// A name of symbols alone (`∆`, `!!!`) folds to no word, so it is compared as written.
fn fold(name: &str) -> String {
    let words = fold_words(name);
    if words.is_empty() {
        name.trim().to_lowercase()
    } else {
        words
    }
}

fn fold_words(name: &str) -> String {
    let letters: String = title_agreement::fold_to_base_letters(name)
        .chars()
        .filter(|&ch| !similarity::is_apostrophe(ch))
        .collect();
    letters
        .to_lowercase()
        .replace(AMPERSAND, AMPERSAND_READ)
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .fold(String::with_capacity(name.len()), |mut words, word| {
            if !words.is_empty() {
                words.push(WORD_SEPARATOR);
            }
            words.push_str(word);
            words
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic)]

    use proptest::prelude::{any, prop_assert_eq, prop_assume, proptest};
    use serde_json::Value;

    use super::{NameMatch, NameQuery, SearchName, fold, fold_words};

    const SHARED_CASES: &str = include_str!("../tests/name_search_cases.json");

    #[test]
    fn the_shared_cases_fold_and_match_as_written() {
        let cases: Value = serde_json::from_str(SHARED_CASES).expect("the case file is JSON");
        for case in rows(&cases, "folds") {
            assert_eq!(
                text(&case[1]),
                fold(text(&case[0])),
                "how {} is folded",
                case[0]
            );
        }
        for case in rows(&cases, "matches") {
            assert_eq!(
                named_match(&case["match"]),
                rank(text(&case["typed"]), &stored(case)),
                "{case}",
            );
        }
    }

    #[test]
    fn an_exact_title_goes_before_one_that_starts_with_it() {
        let mut found = vec![
            rank("home", &SearchName::new("Coming Home")),
            rank("home", &SearchName::new("Homeland")),
            rank("home", &SearchName::new("Home")),
        ];
        found.sort_unstable();

        assert_eq!(
            vec![
                Some(NameMatch::Exact),
                Some(NameMatch::Starts),
                Some(NameMatch::Words),
            ],
            found,
        );
    }

    #[test]
    fn artist_and_title_together_are_exact_in_either_order() {
        let album = SearchName::with_credit("Strobelite Seduction", "Kaskade");

        assert_eq!(
            (Some(NameMatch::Exact), Some(NameMatch::Exact)),
            (
                rank("Kaskade: Strobelite Seduction", &album),
                rank("Strobelite Seduction (Kaskade)", &album),
            ),
        );
    }

    #[test]
    fn a_leading_the_does_not_stop_a_title_from_starting() {
        assert_eq!(
            Some(NameMatch::Starts),
            rank("beatles", &SearchName::new("The Beatles"))
        );
    }

    #[test]
    fn a_blank_query_is_no_query() {
        assert_eq!(
            (None, None),
            (NameQuery::parse(""), NameQuery::parse(" \t"))
        );
    }

    #[test]
    fn a_name_of_symbols_is_found_as_written() {
        assert_eq!(
            Some(NameMatch::Exact),
            rank(" ∆ ", &SearchName::with_credit("∆", "Mistabishi"))
        );
    }

    proptest! {
        #[test]
        fn folding_twice_changes_nothing(name in any::<String>()) {
            let folded = fold(&name);
            prop_assert_eq!(fold(&folded), folded);
        }

        #[test]
        fn a_name_typed_whole_is_an_exact_match(title in any::<String>(), beside in any::<String>()) {
            prop_assume!(!fold(&title).is_empty());
            for name in [
                SearchName::new(&title),
                SearchName::with_original(&title, Some(&beside)),
                SearchName::with_original(&beside, Some(&title)),
                SearchName::with_credit(&title, &beside),
            ] {
                prop_assert_eq!(rank(&title, &name), Some(NameMatch::Exact));
            }
        }

        #[test]
        fn artist_and_title_typed_whole_are_exact_whichever_comes_first(
            title in r"[\p{L}\p{N}][\p{L}\p{N} '&.-]{0,20}",
            artist in r"[\p{L}\p{N}][\p{L}\p{N} '&.-]{0,20}",
        ) {
            // `ʼ` is a letter and an apostrophe: a name of it alone holds no word.
            prop_assume!(!fold_words(&title).is_empty() && !fold_words(&artist).is_empty());
            let album = SearchName::with_credit(&title, &artist);
            for typed in [format!("{artist} {title}"), format!("{title} {artist}")] {
                prop_assert_eq!(rank(&typed, &album), Some(NameMatch::Exact));
            }
        }

        #[test]
        fn the_start_of_a_title_finds_it(
            title in r"[a-zA-Zàéîøß0-9][a-zA-Zàéîøß0-9 '&.-]{0,20}",
            kept in 1_usize..20,
        ) {
            let start: String = title.chars().take(kept).collect();
            let found = rank(&start, &SearchName::new(&title));
            prop_assert_eq!(found.is_some(), true);
        }
    }

    fn rank(typed: &str, name: &SearchName) -> Option<NameMatch> {
        NameQuery::parse(typed).and_then(|query| query.rank(name))
    }

    fn rows<'cases>(cases: &'cases Value, key: &str) -> &'cases Vec<Value> {
        cases[key].as_array().expect("a list of cases")
    }

    fn text(value: &Value) -> &str {
        value.as_str().expect("a text")
    }

    fn stored(case: &Value) -> SearchName {
        let title = text(&case["title"]);
        match (case["original"].as_str(), case["credit"].as_str()) {
            (Some(original), None) => SearchName::with_original(title, Some(original)),
            (None, Some(credit)) => SearchName::with_credit(title, credit),
            (None, None) => SearchName::new(title),
            (Some(_), Some(_)) => panic!("a case names an original title or an artist: {case}"),
        }
    }

    fn named_match(value: &Value) -> Option<NameMatch> {
        value.as_str().map(|word| match word {
            "exact" => NameMatch::Exact,
            "starts" => NameMatch::Starts,
            "words" => NameMatch::Words,
            other => panic!("an unknown match {other}"),
        })
    }
}
