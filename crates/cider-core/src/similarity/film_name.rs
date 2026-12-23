use super::PREFIX_SAFE_TITLE_TOKENS;

// A word landing in this list only ever makes the predicate more permissive, which is the side to err on: a false reject stops a legitimate acquisition, a false accept leaves the pre-existing behaviour.
// The release-language vocabulary `cider-parser` reads after the title is a
// separate, narrower table; one shared table would change what this predicate
// ignores.
const IGNORABLE_TITLE_TOKENS: &[&str] = &[
    "extended",
    "edition",
    "cut",
    "director",
    "directors",
    "theatrical",
    "unrated",
    "uncut",
    "uncensored",
    "remastered",
    "restored",
    "criterion",
    "imax",
    "special",
    "collectors",
    "collector",
    "anniversary",
    "ultimate",
    "definitive",
    "redux",
    "final",
    "complete",
    "open",
    "matte",
    "limited",
    "proper",
    "repack",
    "version",
    "hybrid",
    "the",
    "a",
    "an",
    "multi",
    "multi3",
    "multi6",
    "dual",
    "audio",
    "subbed",
    "dubbed",
    "subs",
    "sub",
    "dl",
    "french",
    "truefrench",
    "subfrench",
    "vf",
    "vff",
    "vfq",
    "vfi",
    "vo",
    "vost",
    "vostfr",
    "german",
    "italian",
    "ita",
    "spanish",
    "castellano",
    "latino",
    "english",
    "eng",
    "dutch",
    "nordic",
    "swedish",
    "danish",
    "norwegian",
    "finnish",
    "polish",
    "russian",
    "rus",
    "ukrainian",
    "czech",
    "hungarian",
    "romanian",
    "greek",
    "turkish",
    "hebrew",
    "arabic",
    "portuguese",
    "brazilian",
    "korean",
    "japanese",
    "chinese",
    "hindi",
];

// `AKA` is an uploader's claim; these are the words that contradict it outright.
const SEQUEL_MARKER_TOKENS: &[&str] = &["part", "ii", "iii", "iv", "chapter"];

// How far two years may disagree and still pin the same work — a theatrical release and its rerelease or festival year routinely differ by one.
const RERELEASE_YEAR_TOLERANCE: u16 = 1;

/// A work as the title matcher compares it: the words, plus the year that pins
/// which work those words name.
#[derive(Debug, Clone, Copy)]
pub struct TitledWork<'work> {
    /// The title — the library's own, or the run recovered from a release name
    /// (`cider_parser::title_of`).
    pub title: &'work str,
    /// The year, when known.
    pub year: Option<u16>,
}

/// Whether `release` names something other than `library` by carrying extra
/// title words around it.
///
/// The rule is **positional**, and position is the whole of its precision.
///
/// - the release title must **open with** the library title's token run, or
///   with a run of `PREFIX_SAFE_TITLE_TOKENS` (articles and a year) followed
///   by it.
/// - **a leading language tag is rejected by design.**
/// - only the **residual** after that prefix may be ignorable.
/// - a residual that opens `AKA …` is the same feature under its alternate or
///   original-language title when the years corroborate within
///   `RERELEASE_YEAR_TOLERANCE`, the run after the marker does not
///   re-contain the library title, and it carries no `SEQUEL_MARKER_TOKENS`.
/// - a release sharing no run at all answers `false` — the caller cannot tell an
///   unrelated title from a localised one, so it must not guess.
///
/// Both sides run through [`clean_title`](super::clean_title) and lowercase
/// first, so punctuation and case cannot hide the relationship.
#[must_use]
pub fn title_carries_extra_tokens(library: TitledWork<'_>, release: TitledWork<'_>) -> bool {
    let library_tokens = super::title_tokens(library.title);
    let release_tokens = super::title_tokens(release.title);
    if library_tokens.is_empty()
        || release_tokens.is_empty()
        || release_tokens.len() <= library_tokens.len()
    {
        return false;
    }
    let Some(start) = super::window_start(&library_tokens, &release_tokens) else {
        // No run at all: unplaceable, and guessing costs a legitimate grab.
        return false;
    };
    if !release_tokens[..start]
        .iter()
        .all(|token| is_prefix_safe_title_token(token))
    {
        return true;
    }
    let residual = &release_tokens[start + library_tokens.len()..];
    !renames_the_same_work(&library_tokens, residual, library.year, release.year)
        && residual
            .iter()
            .any(|token| !is_ignorable_title_token(token))
}

fn renames_the_same_work(
    library_tokens: &[String],
    residual: &[String],
    library_year: Option<u16>,
    release_year: Option<u16>,
) -> bool {
    alternate_title_run(residual).is_some_and(|alternate| {
        years_corroborate(library_year, release_year)
            // A run that spells the library title again is not another name for
            // it — it is the same title plus a distinguishing tail, which is
            // exactly how a sequel is written.
            && super::window_start(library_tokens, alternate).is_none()
            && !alternate
                .iter()
                .any(|token| SEQUEL_MARKER_TOKENS.contains(&token.as_str()))
    })
}

// A missing year on either side fails: an `AKA` residual is an uploader's unverified claim, and the year is the only independent evidence the title matcher has for it.
fn years_corroborate(library: Option<u16>, release: Option<u16>) -> bool {
    match (library, release) {
        (Some(library), Some(release)) => library.abs_diff(release) <= RERELEASE_YEAR_TOLERANCE,
        _ => false,
    }
}

// The marker is written solid (`AKA`) or dotted (`a.k.a.`, which [`clean_title`] splits into three single letters).
fn alternate_title_run(residual: &[String]) -> Option<&[String]> {
    match residual {
        [first, rest @ ..] if first == "aka" => Some(rest),
        [a, k, second_a, rest @ ..] if a == "a" && k == "k" && second_a == "a" => Some(rest),
        _ => None,
    }
}

fn is_prefix_safe_title_token(token: &str) -> bool {
    PREFIX_SAFE_TITLE_TOKENS.contains(&token) || super::is_four_digit_year(token)
}

fn is_ignorable_title_token(token: &str) -> bool {
    IGNORABLE_TITLE_TOKENS.contains(&token) || super::is_four_digit_year(token)
}

#[cfg(test)]
mod tests {
    use super::{TitledWork, title_carries_extra_tokens};

    fn undated(title: &str) -> TitledWork<'_> {
        TitledWork { title, year: None }
    }

    const fn dated(title: &str, year: u16) -> TitledWork<'_> {
        TitledWork {
            title,
            year: Some(year),
        }
    }

    #[test]
    fn extra_tokens_flag_the_odyssey_making_of_shape() {
        assert!(title_carries_extra_tokens(
            undated("The Odyssey"),
            undated("The Odyssey The Making Of An Epic")
        ));
    }

    #[test]
    fn extra_tokens_ignore_edition_and_packaging_tails() {
        for (library, release) in [
            (
                "The Lord of the Rings: The Fellowship of the Ring",
                "The Lord of the Rings: The Fellowship of the Ring Extended Edition",
            ),
            ("Blade Runner", "Blade Runner - The Final Cut"),
            ("Dune: Part Two", "Dune Part Two IMAX"),
            ("Aliens", "Aliens (1986) Special Edition"),
        ] {
            assert!(
                !title_carries_extra_tokens(undated(library), undated(release)),
                "{release} must stay acquirable for {library}"
            );
        }
    }

    #[test]
    fn extra_tokens_ignore_a_language_run_between_title_and_year() {
        // Scene groups write the language between the title and the year.
        // The caller passes the pre-year run
        // (`cider_parser::title_of`), so the fixtures are that run rather than
        // the whole release name.
        for (library, release) in [
            ("Amelie", "Amelie TRUEFRENCH"),
            ("Downfall", "Downfall German DL"),
            ("Parasite", "Parasite MULTi VFF"),
            ("The Great Beauty", "The Great Beauty ITA Sub"),
            ("Roma", "Roma VOSTFR"),
        ] {
            assert!(
                !title_carries_extra_tokens(undated(library), undated(release)),
                "{release} must stay acquirable for {library}"
            );
        }
    }

    #[test]
    fn extra_tokens_allow_an_article_or_year_before_the_library_title() {
        // A library row titled `Odyssey` still matches the scene form that spells
        // the article; the prefix-safe set is what keeps the position rule from
        // over-rejecting.
        assert!(!title_carries_extra_tokens(
            dated("Odyssey", 2026),
            dated("The Odyssey", 2026)
        ));
        assert!(!title_carries_extra_tokens(
            dated("Odyssey", 2026),
            dated("2026 The Odyssey", 2026)
        ));
    }

    #[test]
    fn extra_tokens_reject_a_leading_language_tag_by_design() {
        // Intended behaviour, not an oversight: nothing distinguishes a leading
        // `TRUEFRENCH` that is a language tag from a leading word that is part of
        // the title, and admitting the trailing vocabulary in front is exactly
        // what accepted `Greek Wedding` for `Wedding`. Scene names put the
        // language AFTER the title, which is the form the acceptance path serves.
        assert!(title_carries_extra_tokens(
            undated("Amelie"),
            undated("TRUEFRENCH Amelie")
        ));
        assert!(title_carries_extra_tokens(
            undated("Amelie"),
            undated("MULTi Amelie")
        ));
        // The trailing form of the same tag stays accepted.
        assert!(!title_carries_extra_tokens(
            undated("Amelie"),
            undated("Amelie TRUEFRENCH")
        ));
    }

    #[test]
    fn extra_tokens_reject_a_release_that_only_contains_the_library_title() {
        // Position is the whole of the rule. `greek`, `italian` and `the`
        // are all legitimate TRAILING tags, so judging the leading tokens by the
        // ignorable list read every one of these as the same film.
        for (library, release) in [
            ("Wedding", "Greek Wedding"),
            ("Job", "The Italian Job"),
            ("Doll", "Russian Doll"),
            ("The Odyssey", "Inside The Odyssey"),
        ] {
            assert!(
                title_carries_extra_tokens(undated(library), undated(release)),
                "{release} must not be accepted for {library}"
            );
        }
    }

    #[test]
    fn extra_tokens_read_a_corroborated_aka_residual_as_an_alternate_title() {
        assert!(!title_carries_extra_tokens(
            dated("The Wages of Fear", 1953),
            dated("The Wages of Fear AKA Le Salaire de la Peur", 1953)
        ));
        assert!(!title_carries_extra_tokens(
            dated("The Handmaiden", 2016),
            dated("The Handmaiden AKA Ah-ga-ssi", 2016)
        ));
        // ±1 absorbs a release/rerelease disagreement.
        assert!(!title_carries_extra_tokens(
            dated("Nightmare City", 1980),
            dated("Nightmare City a.k.a. Incubo sulla citta contaminata", 1981)
        ));
    }

    #[test]
    fn extra_tokens_reject_an_aka_run_that_names_a_sequel() {
        // The years can agree and the claim still be false: a sequel's own title
        // re-contains the original's, or carries a part/chapter marker.
        assert!(title_carries_extra_tokens(
            dated("The Godfather", 1972),
            dated("The Godfather AKA The Godfather Part II", 1972)
        ));
        assert!(title_carries_extra_tokens(
            dated("Dune", 2021),
            dated("Dune AKA Chapter Two", 2021)
        ));
        assert!(title_carries_extra_tokens(
            dated("Kill Bill", 2003),
            dated("Kill Bill AKA Kill Bill Vol 2", 2003)
        ));
    }

    #[test]
    fn extra_tokens_reject_an_uncorroborated_aka_residual() {
        // `AKA` is a claim the uploader makes and nothing in the words checks it,
        // so a sequel or a different film in the series wears exactly its shape.
        // The year is the independent evidence; with none, the claim fails.
        assert!(title_carries_extra_tokens(
            dated("Alien", 1979),
            undated("Alien AKA Aliens")
        ));
        assert!(title_carries_extra_tokens(
            dated("The Godfather", 1972),
            undated("The Godfather AKA The Godfather Part II")
        ));
        assert!(title_carries_extra_tokens(
            dated("The Godfather", 1972),
            dated("The Godfather AKA The Godfather Part II", 1974)
        ));
        // Leading text before the library title is not the AKA shape at all.
        assert!(title_carries_extra_tokens(
            dated("The Odyssey", 2026),
            dated("Inside The Odyssey AKA The Making", 2026)
        ));
    }

    #[test]
    fn extra_tokens_stay_silent_when_the_library_title_is_absent() {
        // An alternate or localised title shares no contiguous run; the caller
        // cannot tell it from junk, so the predicate must not guess.
        assert!(!title_carries_extra_tokens(
            undated("The Odyssey"),
            undated("Odyssee")
        ));
        assert!(!title_carries_extra_tokens(
            undated("The Odyssey"),
            undated("The Odyssey")
        ));
        // A release title shorter than the library title is never "extra".
        assert!(!title_carries_extra_tokens(
            undated("The Odyssey"),
            undated("Odyssey")
        ));
    }

    #[test]
    fn extra_tokens_see_through_punctuation_and_hyphens() {
        assert!(title_carries_extra_tokens(
            undated("The Odyssey"),
            undated("The.Odyssey.Making-of.An.Epic")
        ));
    }
}
