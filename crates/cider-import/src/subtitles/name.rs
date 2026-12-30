//! The name of a subtitle cider made, which tells it from anybody else's.

use std::ffi::OsStr;
use std::fmt::{self, Display};
use std::path::Path;

use cider_core::SubtitleLanguage;

// What stands before and behind the language in the name of cider's own file.
const MARK: &str = ".cider.";
const EXTENSION: &str = ".srt";

/// The name of a subtitle cider made: `<stem>.cider.<code>.srt`, the stem its
/// video's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleName {
    stem: String,
    language: SubtitleLanguage,
}

impl SubtitleName {
    /// The name of cider's subtitle of the file `video` in `language`; [`None`]
    /// when that has no name in UTF-8.
    #[must_use]
    pub fn of(video: &Path, language: SubtitleLanguage) -> Option<Self> {
        video.file_stem().and_then(OsStr::to_str).map(|stem| Self {
            stem: stem.to_owned(),
            language,
        })
    }

    /// The name `name` is, exactly as cider writes one; [`None`] for any other
    /// file's.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        name.strip_suffix(EXTENSION)
            .and_then(|named| named.rsplit_once(MARK))
            .filter(|(stem, _code)| !stem.is_empty())
            .and_then(|(stem, code)| {
                SubtitleLanguage::from_code(code).map(|language| Self {
                    stem: stem.to_owned(),
                    language,
                })
            })
    }

    #[must_use]
    pub fn stem(&self) -> &str {
        &self.stem
    }

    #[must_use]
    pub const fn language(&self) -> SubtitleLanguage {
        self.language
    }
}

impl Display for SubtitleName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        [&self.stem, MARK, self.language.code(), EXTENSION]
            .into_iter()
            .try_for_each(|part| f.write_str(part))
    }
}

#[cfg(test)]
mod test {
    use std::path::PathBuf;

    use cider_core::SubtitleLanguage;
    use proptest::prelude::proptest;
    use proptest::prop_assert_eq;
    use proptest::sample::select;

    use super::SubtitleName;

    proptest! {
        #[test]
        fn a_name_parses_to_what_made_it(
            stem in "[^/\0]{1,40}",
            language in select(&SubtitleLanguage::ALL[..]),
        ) {
            let video = PathBuf::from(format!("/films/{stem}.mkv"));
            let name = SubtitleName::of(&video, language).expect("a name in UTF-8");

            prop_assert_eq!((stem.as_str(), language), (name.stem(), name.language()));
            prop_assert_eq!(Some(name.clone()), SubtitleName::parse(&name.to_string()));
        }
    }

    #[test]
    fn a_name_that_is_not_exactly_cider_s_is_somebody_else_s() {
        for name in [
            "Harbor Lights.en.srt",
            "Harbor Lights.cider.srt",
            "Harbor Lights.cider.fr.srt",
            "Harbor Lights.cider.EN.srt",
            "Harbor Lights.Cider.en.srt",
            "Harbor Lights.cider.en.SRT",
            "Harbor Lights.cider.en.ass",
            "Harbor Lights.cider.en.forced.srt",
            "Harbor Lights.cider.en.srt.tmp.1.deadbeefdeadbeef",
            ".cider.en.srt",
        ] {
            assert_eq!(None, SubtitleName::parse(name), "{name} is not cider's");
        }
    }

    #[test]
    fn a_longer_stem_is_another_video_s() {
        let name =
            SubtitleName::parse("Harbor Lights.Extended.cider.en.srt").expect("cider's own name");

        assert_eq!(
            ("Harbor Lights.Extended", SubtitleLanguage::English),
            (name.stem(), name.language()),
        );
    }
}
