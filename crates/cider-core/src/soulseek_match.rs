//! What a Soulseek search matched of one peer copy.

use std::collections::BTreeSet;

/// The audio files a Soulseek search matched of one peer copy: how many, and
/// the peer folders holding them, at least one and none of them empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoulseekMatch {
    audio_files: u32,
    folders: BTreeSet<String>,
}

impl SoulseekMatch {
    /// One audio file in `folder`, which is not empty.
    #[must_use]
    pub fn one_file(folder: String) -> Self {
        debug_assert!(!folder.is_empty(), "precondition: a file's folder is named");
        Self {
            audio_files: 1,
            folders: BTreeSet::from([folder]),
        }
    }

    /// `audio_files` audio files in `folders`, or `None` when `folders` is
    /// empty or names an empty folder.
    #[must_use]
    pub fn of_folders(audio_files: u32, folders: BTreeSet<String>) -> Option<Self> {
        (!folders.is_empty() && !folders.contains("")).then_some(Self {
            audio_files,
            folders,
        })
    }

    /// How many audio files the search matched.
    #[must_use]
    pub const fn audio_files(&self) -> u32 {
        self.audio_files
    }

    /// The peer folders holding the matched files, each once, in order.
    pub fn folders(&self) -> impl Iterator<Item = &str> + use<'_> {
        self.folders.iter().map(String::as_str)
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;

    use super::SoulseekMatch;

    fn folders(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn named(found: &SoulseekMatch) -> (u32, Vec<&str>) {
        (found.audio_files(), found.folders().collect())
    }

    #[test]
    fn a_match_names_each_folder_once_and_none_without_a_folder() {
        let split = SoulseekMatch::of_folders(3, folders(&[r"A\CD2", r"A\CD1"]))
            .expect("two disc folders make a match");
        assert_eq!(
            (None, None, (3, vec![r"A\CD1", r"A\CD2"]), (1, vec!["A"])),
            (
                SoulseekMatch::of_folders(3, BTreeSet::new()),
                SoulseekMatch::of_folders(3, folders(&["", "A"])),
                named(&split),
                named(&SoulseekMatch::one_file("A".to_owned())),
            ),
            "no folder, or an empty one, makes no match; each folder is named once, in order",
        );
    }
}
