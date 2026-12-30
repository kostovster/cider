use std::collections::BTreeSet;
use std::fmt::{self, Display, Write as _};
use std::iter;
use std::str::FromStr;

use crate::Language;

const NAME_ENGLISH: &str = "English";
const NAME_SPANISH: &str = "Spanish";
const NAME_GERMAN: &str = "German";
const NAME_BULGARIAN: &str = "Bulgarian";

// The ISO 639-2 codes of each language; German has two.
const ISO2_ENGLISH: &[&str] = &["eng"];
const ISO2_SPANISH: &[&str] = &["spa"];
const ISO2_GERMAN: &[&str] = &["ger", "deu"];
const ISO2_BULGARIAN: &[&str] = &["bul"];

// Parts a language tag from its region: `en-US`, `es-419`.
const REGION_MARK: char = '-';

// The stored form of a source: changing one needs a migration.
const SOURCE_TRACK: &str = "track";
const SOURCE_CAPTIONS: &str = "captions";
const SOURCE_SOUND: &str = "sound";

const STAMP_SEPARATOR: char = ' ';

/// A language cider makes subtitles in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SubtitleLanguage {
    English,
    Spanish,
    German,
    Bulgarian,
}

impl SubtitleLanguage {
    /// Every language, in the order they are shown and made in.
    pub const ALL: [Self; 4] = [Self::English, Self::Spanish, Self::German, Self::Bulgarian];

    /// This language among those a release name can state.
    #[must_use]
    pub const fn language(self) -> Language {
        match self {
            Self::English => Language::English,
            Self::Spanish => Language::Spanish,
            Self::German => Language::German,
            Self::Bulgarian => Language::Bulgarian,
        }
    }

    /// The lowercase ISO 639-1 code of this language.
    #[must_use]
    pub const fn code(self) -> &'static str {
        self.language().iso_639_1()
    }

    /// The language whose [code](Self::code) is `code` exactly, or [`None`] for
    /// any other string.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|language| language.code() == code)
    }

    /// The English name of this language.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::English => NAME_ENGLISH,
            Self::Spanish => NAME_SPANISH,
            Self::German => NAME_GERMAN,
            Self::Bulgarian => NAME_BULGARIAN,
        }
    }

    /// The language a track's tag or a word of a file name states: an ISO 639-1
    /// or 639-2 code or the English name, in any letter case, with or without a
    /// region (`en-US`).
    #[must_use]
    pub fn of_tag(tag: &str) -> Option<Self> {
        let stated = tag
            .split_once(REGION_MARK)
            .map_or(tag, |(language, _region)| language);
        Self::ALL.into_iter().find(|language| {
            iter::once(language.code())
                .chain(iter::once(language.name()))
                .chain(language.iso_639_2().iter().copied())
                .any(|spelling| spelling.eq_ignore_ascii_case(stated))
        })
    }

    const fn iso_639_2(self) -> &'static [&'static str] {
        match self {
            Self::English => ISO2_ENGLISH,
            Self::Spanish => ISO2_SPANISH,
            Self::German => ISO2_GERMAN,
            Self::Bulgarian => ISO2_BULGARIAN,
        }
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for SubtitleLanguage {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.code())
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for SubtitleLanguage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let code = String::deserialize(deserializer)?;
        Self::from_code(&code).ok_or_else(|| {
            serde::de::Error::invalid_value(
                serde::de::Unexpected::Str(&code),
                &"the code of a subtitle language",
            )
        })
    }
}

/// Where cider can take a video's English from, inside the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnglishSource {
    /// A text track.
    Track,
    /// Captions inside the picture.
    Captions,
    /// The spoken English.
    Sound,
}

impl EnglishSource {
    const ALL: [Self; 3] = [Self::Track, Self::Captions, Self::Sound];

    /// The storage-contract string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Track => SOURCE_TRACK,
            Self::Captions => SOURCE_CAPTIONS,
            Self::Sound => SOURCE_SOUND,
        }
    }

    /// The source `value` names exactly, or [`None`] for any other string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|source| source.as_str() == value)
    }

    const fn is_text(self) -> bool {
        matches!(self, Self::Track | Self::Captions)
    }
}

/// What a video file itself carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitlesInFile {
    languages: BTreeSet<SubtitleLanguage>,
    english: Option<EnglishSource>,
}

impl SubtitlesInFile {
    /// The subtitles in `languages`, and English as well when `english` is a
    /// text.
    #[must_use]
    pub fn new(languages: BTreeSet<SubtitleLanguage>, english: Option<EnglishSource>) -> Self {
        Self {
            languages: with_english(languages, english.is_some_and(EnglishSource::is_text)),
            english,
        }
    }

    /// The languages the file has subtitles in.
    #[must_use]
    pub const fn languages(&self) -> &BTreeSet<SubtitleLanguage> {
        &self.languages
    }

    /// Where the file's English can be taken from; [`None`] when it holds none.
    #[must_use]
    pub const fn english(&self) -> Option<EnglishSource> {
        self.english
    }
}

/// What lies beside a video: other people's subtitle files and cider's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitlesBeside {
    others: BTreeSet<SubtitleLanguage>,
    others_english_text: bool,
    own: BTreeSet<SubtitleLanguage>,
}

impl SubtitlesBeside {
    /// Other people's files in `others`, English among them when
    /// `others_english_text` says one is an English text, and cider's in `own`.
    #[must_use]
    pub fn new(
        others: BTreeSet<SubtitleLanguage>,
        others_english_text: bool,
        own: BTreeSet<SubtitleLanguage>,
    ) -> Self {
        Self {
            others: with_english(others, others_english_text),
            others_english_text,
            own,
        }
    }

    /// The languages of other people's files.
    #[must_use]
    pub const fn others(&self) -> &BTreeSet<SubtitleLanguage> {
        &self.others
    }

    /// Whether one of other people's files is an English text.
    #[must_use]
    pub const fn others_english_text(&self) -> bool {
        self.others_english_text
    }

    /// The languages of cider's own files.
    #[must_use]
    pub const fn own(&self) -> &BTreeSet<SubtitleLanguage> {
        &self.own
    }
}

// A text to translate from is itself a subtitle in English.
fn with_english(
    languages: BTreeSet<SubtitleLanguage>,
    has_english_text: bool,
) -> BTreeSet<SubtitleLanguage> {
    languages
        .into_iter()
        .chain(has_english_text.then_some(SubtitleLanguage::English))
        .collect()
}

/// The size and the time of the last change of a video file, by which a look
/// tells whether it still is the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    size: u64,
    changed_at: i64,
}

impl Stamp {
    #[must_use]
    pub const fn new(size: u64, changed_at: i64) -> Self {
        Self { size, changed_at }
    }

    /// Whether the two files differ in size, whatever their times say.
    #[must_use]
    pub const fn is_of_another_size(self, other: Self) -> bool {
        self.size != other.size
    }
}

impl Display for Stamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.size
            .fmt(f)
            .and_then(|()| f.write_char(STAMP_SEPARATOR))
            .and_then(|()| self.changed_at.fmt(f))
    }
}

impl FromStr for Stamp {
    type Err = StampError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.split_once(STAMP_SEPARATOR)
            .and_then(|(size, changed_at)| {
                size.parse()
                    .ok()
                    .zip(changed_at.parse().ok())
                    .map(|(size, changed_at)| Self::new(size, changed_at))
            })
            .ok_or_else(|| StampError(text.to_owned()))
    }
}

/// A text that is no [`Stamp`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a file's stamp is its size and the time of its last change, got {0:?}")]
pub struct StampError(String);

#[cfg(test)]
mod test {
    use std::collections::BTreeSet;

    use proptest::prelude::{any, proptest};

    use super::{
        EnglishSource, Stamp, StampError, SubtitleLanguage, SubtitlesBeside, SubtitlesInFile,
    };

    #[test]
    fn text_in_english_counts_as_having_english() {
        let spanish = BTreeSet::from([SubtitleLanguage::Spanish]);
        let both = BTreeSet::from([SubtitleLanguage::English, SubtitleLanguage::Spanish]);
        for (english, expected) in [
            (Some(EnglishSource::Track), &both),
            (Some(EnglishSource::Captions), &both),
            (Some(EnglishSource::Sound), &spanish),
            (None, &spanish),
        ] {
            let in_file = SubtitlesInFile::new(spanish.clone(), english);
            assert_eq!(
                (expected, english),
                (in_file.languages(), in_file.english()),
                "the languages of a file whose English is {english:?}",
            );
        }
        for (english_text, expected) in [(true, &both), (false, &spanish)] {
            let beside = SubtitlesBeside::new(spanish.clone(), english_text, BTreeSet::new());
            assert_eq!(
                (expected, english_text, &BTreeSet::new()),
                (beside.others(), beside.others_english_text(), beside.own()),
                "other people's files with an English text: {english_text}",
            );
        }
    }

    #[test]
    fn every_code_is_its_language_s() {
        assert_eq!(
            ["en", "es", "de", "bg"],
            SubtitleLanguage::ALL.map(SubtitleLanguage::code),
        );
        assert_eq!(
            SubtitleLanguage::ALL.map(Some),
            SubtitleLanguage::ALL.map(|language| SubtitleLanguage::from_code(language.code())),
        );
        assert_eq!(
            [None, None, None],
            ["EN", "eng", "fr"].map(SubtitleLanguage::from_code),
        );
    }

    #[test]
    fn a_tag_states_its_language_in_every_spelling() {
        let cases: &[(Option<SubtitleLanguage>, &[&str])] = &[
            (
                Some(SubtitleLanguage::English),
                &["en", "eng", "en-US", "English"],
            ),
            (
                Some(SubtitleLanguage::Spanish),
                &["es", "SPA", "es-419", "spanish"],
            ),
            (
                Some(SubtitleLanguage::German),
                &["de", "ger", "deu", "German"],
            ),
            (
                Some(SubtitleLanguage::Bulgarian),
                &["bg", "bul", "BULGARIAN"],
            ),
            (None, &["", "und", "tr", "enm", "forced"]),
        ];
        for &(language, tags) in cases {
            for tag in tags {
                assert_eq!(language, SubtitleLanguage::of_tag(tag), "the tag {tag:?}");
            }
        }
    }

    #[test]
    fn each_source_of_english_parses_back_from_its_string() {
        assert_eq!(
            ["track", "captions", "sound"],
            EnglishSource::ALL.map(EnglishSource::as_str),
        );
        assert_eq!(
            EnglishSource::ALL.map(Some),
            EnglishSource::ALL.map(|source| EnglishSource::parse(source.as_str())),
        );
        assert_eq!(None, EnglishSource::parse("Track"));
    }

    #[test]
    fn a_touched_file_keeps_its_size() {
        let seen = Stamp::new(4_700, 1_700_000_000);
        assert!(
            !seen.is_of_another_size(Stamp::new(4_700, 1_800_000_000)),
            "another time alone is no other size",
        );
        assert!(
            seen.is_of_another_size(Stamp::new(4_701, 1_700_000_000)),
            "one byte more is another size",
        );
    }

    #[test]
    fn a_text_that_is_no_stamp_does_not_read() {
        for text in ["", "4700", "4700 ", "4700 soon", "-1 5", "4700 5 6"] {
            assert_eq!(
                Err(StampError(text.to_owned())),
                text.parse::<Stamp>(),
                "{text:?} is no stamp",
            );
        }
    }

    proptest! {
        #[test]
        fn a_stamp_reads_back(size in any::<u64>(), changed_at in any::<i64>()) {
            let stamp = Stamp::new(size, changed_at);
            assert_eq!(format!("{size} {changed_at}"), stamp.to_string());
            assert_eq!(Ok(stamp), stamp.to_string().parse());
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_language_is_written_as_its_code() {
        assert_eq!(
            r#"["en","es","de","bg"]"#,
            serde_json::to_string(&SubtitleLanguage::ALL).expect("the languages serialize"),
        );
        assert_eq!(
            SubtitleLanguage::Bulgarian,
            serde_json::from_str::<SubtitleLanguage>(r#""bg""#).expect("a code deserializes"),
        );
        assert!(
            serde_json::from_str::<SubtitleLanguage>(r#""fr""#).is_err(),
            "French is no language cider makes subtitles in",
        );
    }
}
