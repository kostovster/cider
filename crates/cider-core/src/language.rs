//! Release language: the languages a release name can state, a title's
//! original-language code, the language a quality profile admits, and the rule
//! that admits or refuses a release under that profile.

use std::collections::BTreeSet;

// The ISO codes and `any` are the stored form of a profile's language: changing
// one needs a migration.
const ISO_ENGLISH: &str = "en";
const ISO_FRENCH: &str = "fr";
const ISO_GERMAN: &str = "de";
const ISO_ITALIAN: &str = "it";
const ISO_SPANISH: &str = "es";
const ISO_RUSSIAN: &str = "ru";
const ISO_JAPANESE: &str = "ja";
const ISO_KOREAN: &str = "ko";
const ISO_CHINESE: &str = "zh";
const ISO_PORTUGUESE: &str = "pt";
const ISO_HINDI: &str = "hi";
const ISO_UKRAINIAN: &str = "uk";
const ISO_BULGARIAN: &str = "bg";
const PROFILE_ANY: &str = "any";
const LANGUAGE_CODE_LEN: usize = 2;

/// A language the release-name vocabulary can state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Language {
    /// English (`en`).
    English,
    /// French (`fr`).
    French,
    /// German (`de`).
    German,
    /// Italian (`it`).
    Italian,
    /// Spanish (`es`).
    Spanish,
    /// Russian (`ru`).
    Russian,
    /// Japanese (`ja`).
    Japanese,
    /// Korean (`ko`).
    Korean,
    /// Chinese (`zh`).
    Chinese,
    /// Portuguese (`pt`).
    Portuguese,
    /// Hindi (`hi`).
    Hindi,
    /// Ukrainian (`uk`).
    Ukrainian,
    /// Bulgarian (`bg`).
    Bulgarian,
}

impl Language {
    /// Every language, in declaration order.
    pub const ALL: [Self; 13] = [
        Self::English,
        Self::French,
        Self::German,
        Self::Italian,
        Self::Spanish,
        Self::Russian,
        Self::Japanese,
        Self::Korean,
        Self::Chinese,
        Self::Portuguese,
        Self::Hindi,
        Self::Ukrainian,
        Self::Bulgarian,
    ];

    /// The lowercase ISO 639-1 code of this language.
    #[must_use]
    pub const fn iso_639_1(self) -> &'static str {
        match self {
            Self::English => ISO_ENGLISH,
            Self::French => ISO_FRENCH,
            Self::German => ISO_GERMAN,
            Self::Italian => ISO_ITALIAN,
            Self::Spanish => ISO_SPANISH,
            Self::Russian => ISO_RUSSIAN,
            Self::Japanese => ISO_JAPANESE,
            Self::Korean => ISO_KOREAN,
            Self::Chinese => ISO_CHINESE,
            Self::Portuguese => ISO_PORTUGUESE,
            Self::Hindi => ISO_HINDI,
            Self::Ukrainian => ISO_UKRAINIAN,
            Self::Bulgarian => ISO_BULGARIAN,
        }
    }

    /// The language whose lowercase ISO 639-1 code is `code`, or [`None`] for
    /// any other string.
    #[must_use]
    pub fn from_iso_639_1(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|language| language.iso_639_1() == code)
    }
}

/// A title's original-language code: two ASCII letters, lowercase.
///
/// Any such code is accepted, including codes no [`Language`] carries.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "String")
)]
pub struct LanguageCode(String);

impl LanguageCode {
    /// `value` lowercased when it is exactly two ASCII letters, else [`None`].
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        (value.len() == LANGUAGE_CODE_LEN && value.bytes().all(|byte| byte.is_ascii_alphabetic()))
            .then(|| Self(value.to_ascii_lowercase()))
    }

    /// The lowercase two-letter code.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for LanguageCode {
    type Error = LanguageError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value).ok_or(LanguageError::ParseLanguageCode(value))
    }
}

/// The language facts a release name states, subtitle groups excluded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseLanguages {
    /// The languages the name states as audio.
    pub audio: BTreeSet<Language>,
    /// Whether the name states multiple or dual audio (`MULTI`, `DUAL`, `DL`).
    pub multi: bool,
    /// Whether the name states that the original audio is present
    /// (`Original`, `VOSTFR`).
    pub original: bool,
    /// Whether the name carries a dub or voice-over marker (`DUB`, `MVO`, `VO`).
    pub dubbed: bool,
}

impl ReleaseLanguages {
    /// Whether the name states a second audio language: multiple or dual
    /// audio, or two languages or more.
    #[must_use]
    pub fn names_a_second_language(&self) -> bool {
        self.multi || 1 < self.audio.len()
    }
}

/// The release language a quality profile admits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "String", into = "&'static str")
)]
pub enum ProfileLanguage {
    /// Every release is admitted.
    Any,
    /// A release is admitted when it states this language or the title's
    /// original language, states multiple or original audio, or states no
    /// language at all.
    Only(Language),
}

impl ProfileLanguage {
    /// The storage-contract string: `any`, or the language's ISO 639-1 code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Any => PROFILE_ANY,
            Self::Only(language) => language.iso_639_1(),
        }
    }

    /// Parse a storage string written by [`Self::as_str`]; [`None`] for any
    /// other string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        (value == PROFILE_ANY)
            .then_some(Self::Any)
            .or_else(|| Language::from_iso_639_1(value).map(Self::Only))
    }

    /// Whether a release reading `release` is admitted for a title whose
    /// original language is `original`.
    ///
    /// [`Self::Any`] admits every release. [`Self::Only`] admits a release that
    /// states no language ([`None`]), states multiple or original audio, or
    /// names the profile language or the original language as audio; a release
    /// stating only other languages, or only a dub, is refused. An `original`
    /// that is unknown or outside [`Language`] admits nothing on its own.
    #[must_use]
    pub fn admits(
        self,
        release: Option<&ReleaseLanguages>,
        original: Option<&LanguageCode>,
    ) -> bool {
        match self {
            Self::Any => true,
            Self::Only(language) => release.is_none_or(|release| {
                let original = original.and_then(|code| Language::from_iso_639_1(code.as_str()));
                release.multi
                    || release.original
                    || release.audio.contains(&language)
                    || original.is_some_and(|original| release.audio.contains(&original))
            }),
        }
    }
}

impl TryFrom<String> for ProfileLanguage {
    type Error = LanguageError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value).ok_or(LanguageError::ParseProfileLanguage(value))
    }
}

impl From<ProfileLanguage> for &'static str {
    fn from(language: ProfileLanguage) -> Self {
        language.as_str()
    }
}

/// Reason a language string failed to parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LanguageError {
    /// A profile language was neither `any` nor the ISO 639-1 code of a
    /// [`Language`].
    #[error("profile language must be `any` or a supported ISO 639-1 code, got {0:?}")]
    ParseProfileLanguage(String),
    /// A language code was not two ASCII letters.
    #[error("language code must be two ASCII letters, got {0:?}")]
    ParseLanguageCode(String),
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used)]
    use std::collections::BTreeSet;

    use super::{Language, LanguageCode, LanguageError, ProfileLanguage, ReleaseLanguages};

    const ENGLISH: ProfileLanguage = ProfileLanguage::Only(Language::English);

    #[test]
    fn any_admits_every_release() {
        let dub_only = ReleaseLanguages {
            dubbed: true,
            ..ReleaseLanguages::default()
        };
        let italian = audio(&[Language::Italian]);
        assert!(
            [None, Some(&dub_only), Some(&italian)]
                .into_iter()
                .all(|release| ProfileLanguage::Any.admits(release, None)),
            "an any profile admits untagged, dub-only and foreign releases",
        );
    }

    #[test]
    fn an_untagged_release_is_admitted() {
        assert!(
            ENGLISH.admits(None, None),
            "a release stating no language counts as the original audio",
        );
    }

    #[test]
    fn the_profile_language_is_admitted() {
        assert!(
            ENGLISH.admits(Some(&audio(&[Language::English])), None),
            "an English release is admitted under an English profile",
        );
    }

    #[test]
    fn the_original_language_is_admitted() {
        assert!(
            ENGLISH.admits(Some(&audio(&[Language::Korean])), Some(&code("ko"))),
            "a Korean release of a Korean-original title is admitted",
        );
    }

    #[test]
    fn only_other_languages_are_refused() {
        assert!(
            !ENGLISH.admits(Some(&audio(&[Language::Italian])), Some(&code("en"))),
            "an Italian-only release of an English-original title is refused",
        );
    }

    #[test]
    fn another_language_is_refused_when_the_original_is_unknown() {
        assert!(
            !ENGLISH.admits(Some(&audio(&[Language::Korean])), None),
            "a Korean release is refused while the original language is unknown",
        );
    }

    #[test]
    fn an_original_outside_the_vocabulary_adds_no_pass() {
        assert!(
            !ENGLISH.admits(Some(&audio(&[Language::Italian])), Some(&code("nl"))),
            "a Dutch original matches no release language",
        );
    }

    #[test]
    fn multi_and_dual_markers_are_admitted() {
        let multi_italian = ReleaseLanguages {
            audio: BTreeSet::from([Language::Italian]),
            multi: true,
            ..ReleaseLanguages::default()
        };
        assert!(
            ENGLISH.admits(Some(&multi_italian), Some(&code("en"))),
            "a multi-audio release is admitted whatever languages it names",
        );
    }

    #[test]
    fn an_original_marker_is_admitted_beside_a_dub() {
        let dub_with_original = ReleaseLanguages {
            original: true,
            dubbed: true,
            ..ReleaseLanguages::default()
        };
        assert!(
            ENGLISH.admits(Some(&dub_with_original), None),
            "a dub carrying the original track is admitted",
        );
    }

    #[test]
    fn an_unnamed_dub_is_refused() {
        let dub_only = ReleaseLanguages {
            dubbed: true,
            ..ReleaseLanguages::default()
        };
        assert!(
            !ENGLISH.admits(Some(&dub_only), Some(&code("en"))),
            "a dub naming no language and no original track is refused",
        );
    }

    #[test]
    fn a_dub_beside_a_passing_language_is_admitted() {
        let dub_with_english = ReleaseLanguages {
            audio: BTreeSet::from([Language::English, Language::Ukrainian]),
            dubbed: true,
            ..ReleaseLanguages::default()
        };
        assert!(
            ENGLISH.admits(Some(&dub_with_english), None),
            "a dub that also lists an English track is admitted",
        );
    }

    #[test]
    fn a_name_stating_two_languages_or_multi_audio_states_a_second_language() {
        let multi = ReleaseLanguages {
            multi: true,
            ..ReleaseLanguages::default()
        };
        let original = ReleaseLanguages {
            original: true,
            ..ReleaseLanguages::default()
        };
        assert_eq!(
            [true, true, false, false, false, false],
            [
                audio(&[Language::English, Language::Hindi]),
                multi,
                ReleaseLanguages::default(),
                audio(&[Language::English]),
                audio(&[Language::Italian]),
                original,
            ]
            .each_ref()
            .map(ReleaseLanguages::names_a_second_language),
            "two audio languages or a multi-audio marker state a second language; one \
             language, an original-audio marker alone or no tag state none",
        );
    }

    #[test]
    fn language_codes_accept_two_ascii_letters_lowercased() {
        let codes = ["EN", "ko", "xX"].map(LanguageCode::parse);
        assert_eq!(
            [Some("en"), Some("ko"), Some("xx")],
            codes
                .each_ref()
                .map(|code| code.as_ref().map(LanguageCode::as_str)),
        );
    }

    #[test]
    fn language_codes_reject_other_shapes() {
        assert_eq!(
            [None, None, None, None, None, None],
            ["", "e", "eng", "en-US", "e1", "ü"].map(LanguageCode::parse),
        );
        assert_eq!(
            Err(LanguageError::ParseLanguageCode("eng".to_owned())),
            LanguageCode::try_from("eng".to_owned()),
        );
    }

    #[test]
    fn every_language_round_trips_its_iso_code() {
        assert_eq!(
            Language::ALL.map(Some),
            Language::ALL.map(|language| Language::from_iso_639_1(language.iso_639_1())),
        );
        assert_eq!(
            [
                "en", "fr", "de", "it", "es", "ru", "ja", "ko", "zh", "pt", "hi", "uk", "bg"
            ],
            Language::ALL.map(Language::iso_639_1),
        );
        assert_eq!(
            [None, None, None],
            ["EN", "english", "nl"].map(Language::from_iso_639_1),
        );
    }

    #[test]
    fn profile_language_round_trips_its_stored_form() {
        assert_eq!(
            [Some(ProfileLanguage::Any), Some(ENGLISH)],
            ["any", "en"].map(ProfileLanguage::parse),
        );
        assert_eq!(
            ["any", "en", "bg"],
            [
                ProfileLanguage::Any,
                ENGLISH,
                ProfileLanguage::Only(Language::Bulgarian)
            ]
            .map(ProfileLanguage::as_str),
        );
        assert_eq!(
            [None, None, None],
            ["english", "xx", ""].map(ProfileLanguage::parse),
        );
        assert_eq!(
            Err(LanguageError::ParseProfileLanguage("xx".to_owned())),
            ProfileLanguage::try_from("xx".to_owned()),
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn profile_language_serializes_as_its_stored_form() {
        assert_eq!(
            "\"en\"",
            serde_json::to_string(&ENGLISH).expect("an English profile language serializes"),
        );
        assert_eq!(
            ProfileLanguage::Any,
            serde_json::from_str::<ProfileLanguage>("\"any\"")
                .expect("the any profile language deserializes"),
        );
        assert!(
            serde_json::from_str::<ProfileLanguage>("\"english\"").is_err(),
            "a language name is not a stored profile language",
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn language_code_serializes_as_its_code() {
        assert_eq!(
            "\"ko\"",
            serde_json::to_string(&code("ko")).expect("a language code serializes"),
        );
        assert_eq!(
            code("ko"),
            serde_json::from_str::<LanguageCode>("\"KO\"").expect("a two-letter code deserializes"),
        );
        assert!(
            serde_json::from_str::<LanguageCode>("\"kor\"").is_err(),
            "a three-letter code is rejected",
        );
    }

    fn audio(languages: &[Language]) -> ReleaseLanguages {
        ReleaseLanguages {
            audio: languages.iter().copied().collect(),
            ..ReleaseLanguages::default()
        }
    }

    fn code(value: &str) -> LanguageCode {
        LanguageCode::parse(value).expect("test codes are two ASCII letters")
    }
}
