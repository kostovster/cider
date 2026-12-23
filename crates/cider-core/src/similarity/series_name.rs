use super::{PREFIX_SAFE_TITLE_TOKENS, WORD_SEPARATOR};

// Country codes a release writes after a series title to tell a remake from the same-named original (`The.Office.US`, `Shameless.UK`) — the ones scene naming uses.
const SERIES_COUNTRY_TOKENS: &[&str] = &["us", "uk", "au", "nz", "ca"];

// How far a year written beside a series title may sit from the library's first-air year and still name the same series: a premiere that straddles the new year, or a pilot aired the year before its series.
const SERIES_YEAR_TOLERANCE: u16 = 1;

// The word a RuTracker-style release name puts between the alternate names of one series (`Очень странные дела / Stranger Things / S4E1-9 …`).
const ALTERNATE_NAME_SEPARATOR: &str = "/";

// Length of the country code a library title may carry in trailing parentheses (`The Office (US)`).
const QUALIFIER_COUNTRY_CODE_LEN: usize = 2;

const QUALIFIER_OPEN: char = '(';

const QUALIFIER_CLOSE: char = ')';

// The longest alias an operator may store: the bound the title agreement folds its titles under.
const MAX_ALIAS_BYTES: usize = crate::title_agreement::MAX_TITLE_BYTES;

/// A series as the TV identity rule compares it: the titles a release of it may
/// carry, plus the first-air year that tells same-titled shows apart.
#[derive(Debug, Clone, Copy)]
pub struct TitledSeries<'series> {
    /// The library's display title. A trailing parenthesised year or two-letter
    /// country code (`Doctor Who (2005)`, `The Office (US)`) is a qualifier a
    /// release may omit or repeat, not title words.
    pub title: &'series str,
    /// The original-language title, when known: a release named in it
    /// (`La.Casa.de.Papel.S01E01` for *Money Heist*) is still the series.
    pub original_title: Option<&'series str>,
    /// The first-air year, when known.
    pub year: Option<u16>,
    /// The extra release names the operator gave the series.
    pub aliases: &'series [SeriesAlias],
}

impl<'series> TitledSeries<'series> {
    /// Whether a title of the series carrying `year` names `release_name`: its
    /// own titles carry the first-air year, or the year in brackets in the title
    /// when the series has none; an alias its own year.
    #[must_use]
    pub fn is_named_in_year(self, release_name: &str, year: u16) -> bool {
        let names = alternate_names(release_name);
        self.titles()
            .iter()
            .filter(|title| title.year == Some(year))
            .any(|title| names.iter().any(|name| title.is_named_by(name)))
    }

    fn titles(self) -> Vec<SeriesTitle<'series>> {
        std::iter::once(self.title)
            .chain(self.original_title)
            .map(|title| SeriesTitle::of_series(title, self.year))
            .chain(self.aliases.iter().map(SeriesTitle::of_alias))
            .collect()
    }
}

/// An extra release name of a series: a whole title, and the year a release
/// may write beside it, when one is set.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "SeriesAliasFields")
)]
pub struct SeriesAlias {
    title: String,
    year: Option<u16>,
}

impl SeriesAlias {
    /// The alias `title` names, its whitespace trimmed and collapsed, with `year`.
    pub fn new(title: &str, year: Option<u16>) -> Result<Self, SeriesAliasError> {
        let title = title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(WORD_SEPARATOR);
        if MAX_ALIAS_BYTES < title.len() {
            Err(SeriesAliasError::TooLong)
        } else if split_qualifier(&title).is_some() {
            Err(SeriesAliasError::CarriesQualifier)
        } else if super::series_tokens(&title).is_empty() {
            Err(SeriesAliasError::Empty)
        } else if let Some(bad) = year.filter(|year| !super::is_four_digit_year(&year.to_string()))
        {
            Err(SeriesAliasError::BadYear(bad))
        } else {
            let alias = Self { title, year };
            debug_assert!(alias.invariant_held());
            Ok(alias)
        }
    }

    /// The alias as the operator wrote it.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The year a release may write beside the alias, when set.
    #[must_use]
    pub const fn year(&self) -> Option<u16> {
        self.year
    }

    /// Whether a release this alias names could also name `series`, or one a
    /// name of `series` names could name this alias, whatever the years.
    #[must_use]
    pub fn collides_with(&self, series: TitledSeries<'_>) -> bool {
        let names: Vec<&str> = std::iter::once(series.title)
            .chain(series.original_title)
            .chain(series.aliases.iter().map(Self::title))
            .collect();
        let titles: Vec<SeriesTitle<'_>> = names
            .iter()
            .map(|name| SeriesTitle::undated(name))
            .collect();
        let own = SeriesTitle::undated(&self.title);
        alternate_names(&self.title)
            .iter()
            .any(|name| titles.iter().any(|title| title.is_named_by(name)))
            || names.iter().any(|name| {
                alternate_names(name)
                    .iter()
                    .any(|name| own.is_named_by(name))
            })
    }

    fn invariant_held(&self) -> bool {
        self.title.len() <= MAX_ALIAS_BYTES
            && self
                .title
                .split_whitespace()
                .eq(self.title.split(WORD_SEPARATOR))
            && split_qualifier(&self.title).is_none()
            && !super::series_tokens(&self.title).is_empty()
            && self
                .year
                .is_none_or(|year| super::is_four_digit_year(&year.to_string()))
    }
}

/// Why a [`SeriesAlias`] was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SeriesAliasError {
    /// The title holds no word.
    #[error("a release name needs at least one word")]
    Empty,
    /// The title is longer than 512 bytes.
    #[error("a release name is at most {MAX_ALIAS_BYTES} bytes")]
    TooLong,
    /// The title ends in a parenthesised year or country code.
    #[error("a release name ends in no parenthesised year or country; set the year on its own")]
    CarriesQualifier,
    /// The year is not a four-digit year.
    #[error("{0} is not a four-digit year")]
    BadYear(u16),
}

/// The fold under which two series titles or aliases claim the same releases.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SeriesTitleKey(String);

impl SeriesTitleKey {
    /// The key of `title`: its words as the series rule reads them, without a
    /// parenthesised year or country and without leading articles.
    #[must_use]
    pub fn of(title: &str) -> Self {
        let words = SeriesTitle::undated(title).words;
        let articles = words
            .iter()
            .take_while(|word| PREFIX_SAFE_TITLE_TOKENS.contains(&word.as_str()))
            .count();
        Self(words[articles..].join(WORD_SEPARATOR))
    }
}

#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct SeriesAliasFields {
    title: String,
    year: Option<u16>,
}

#[cfg(feature = "serde")]
impl TryFrom<SeriesAliasFields> for SeriesAlias {
    type Error = SeriesAliasError;

    fn try_from(fields: SeriesAliasFields) -> Result<Self, Self::Error> {
        Self::new(&fields.title, fields.year)
    }
}

/// Whether `release_name` names `series` rather than another show.
///
/// `release_name` is the run a TV release carries **before** its season marker,
/// qualifiers included.
///
/// The run names the series when
///
/// - it **opens with** one of the series' titles — the display title, the
///   original-language title or an alias — behind nothing but articles.
/// - and everything after that title is a **qualifier**, never a word: a
///   four-digit year that [`series_years_agree`] with the first-air year (an
///   alias's own year), or a country code (`SERIES_COUNTRY_TOKENS`).
/// - a qualifier the library title carries in parentheses pins that dimension.
///
/// A RuTracker-style run lists several names of one series separated by ` / `
/// (`Очень странные дела / Stranger Things`); it names the series when any one
/// of them does.
#[must_use]
pub fn release_names_the_series(series: TitledSeries<'_>, release_name: &str) -> bool {
    let titles = series.titles();
    alternate_names(release_name)
        .iter()
        .any(|name| titles.iter().any(|title| title.is_named_by(name)))
}

/// Whether a year written in a release name agrees with a series' first-air
/// year: within `SERIES_YEAR_TOLERANCE` of it, or trivially when either is
/// unknown.
///
/// The one year check the TV acquisition rule and the TV import match share, so
/// a release one side takes for the series cannot be refused by the other for
/// its year.
#[must_use]
pub fn series_years_agree(series_year: Option<u16>, written_year: Option<u16>) -> bool {
    match (series_year, written_year) {
        (Some(series), Some(written)) => series.abs_diff(written) <= SERIES_YEAR_TOLERANCE,
        _ => true,
    }
}

struct SeriesTitle<'title> {
    words: Vec<String>,
    qualifier: Option<SeriesQualifier<'title>>,
    year: Option<u16>,
}

#[derive(Debug, Clone, Copy)]
enum SeriesQualifier<'title> {
    Year(u16),
    Country(&'title str),
}

impl<'title> SeriesTitle<'title> {
    // A series title stands in its parenthesised year for a first-air year it lacks.
    fn of_series(title: &'title str, year: Option<u16>) -> Self {
        let undated = Self::undated(title);
        Self {
            year: year.or_else(|| undated.qualifier_year()),
            ..undated
        }
    }

    fn of_alias(alias: &'title SeriesAlias) -> Self {
        Self {
            year: alias.year,
            ..Self::undated(&alias.title)
        }
    }

    fn undated(title: &'title str) -> Self {
        split_qualifier(title).map_or_else(
            || Self {
                words: super::series_tokens(title),
                qualifier: None,
                year: None,
            },
            |(words, qualifier)| Self {
                words: super::series_tokens(words),
                qualifier: Some(qualifier),
                year: None,
            },
        )
    }

    fn is_named_by(&self, name: &[String]) -> bool {
        if self.words.is_empty() {
            return false;
        }
        super::window_start(&self.words, name).is_some_and(|start| {
            name[..start]
                .iter()
                .all(|token| PREFIX_SAFE_TITLE_TOKENS.contains(&token.as_str()))
                && name[start + self.words.len()..]
                    .iter()
                    .all(|token| self.admits_qualifier(token))
        })
    }

    fn admits_qualifier(&self, token: &str) -> bool {
        if super::is_four_digit_year(token) {
            series_years_agree(self.year, token.parse().ok())
        } else {
            match self.qualifier {
                Some(SeriesQualifier::Country(code)) => token.eq_ignore_ascii_case(code),
                Some(SeriesQualifier::Year(_)) | None => SERIES_COUNTRY_TOKENS.contains(&token),
            }
        }
    }

    const fn qualifier_year(&self) -> Option<u16> {
        match self.qualifier {
            Some(SeriesQualifier::Year(year)) => Some(year),
            Some(SeriesQualifier::Country(_)) | None => None,
        }
    }
}

impl<'title> SeriesQualifier<'title> {
    fn parse(text: &'title str) -> Option<Self> {
        if super::is_four_digit_year(text) {
            text.parse().ok().map(Self::Year)
        } else if text.len() == QUALIFIER_COUNTRY_CODE_LEN
            && text.bytes().all(|b| b.is_ascii_alphabetic())
        {
            Some(Self::Country(text))
        } else {
            None
        }
    }
}

// A parenthesised tail that is neither a year nor a country code (`Cosmos (A Spacetime Odyssey)`) is part of the title.
fn split_qualifier(title: &str) -> Option<(&str, SeriesQualifier<'_>)> {
    title
        .trim_end()
        .strip_suffix(QUALIFIER_CLOSE)
        .and_then(|open| open.rsplit_once(QUALIFIER_OPEN))
        .and_then(|(words, inner)| {
            SeriesQualifier::parse(inner.trim()).map(|qualifier| (words, qualifier))
        })
}

fn alternate_names(release_name: &str) -> Vec<Vec<String>> {
    let words: Vec<&str> = release_name.split_whitespace().collect();
    words
        .split(|word| *word == ALTERNATE_NAME_SEPARATOR)
        .map(|name| super::series_tokens(&name.join(WORD_SEPARATOR)))
        .filter(|tokens| !tokens.is_empty())
        .collect()
}

#[cfg(test)]
mod tests;
