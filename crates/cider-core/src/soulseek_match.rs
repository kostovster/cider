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

    #[test]
    fn a_match_of_no_folder_or_of_an_empty_folder_is_refused() {
        assert_eq!(
            (None, None),
            (
                SoulseekMatch::of_folders(3, BTreeSet::new()),
                SoulseekMatch::of_folders(3, folders(&["", "A"])),
            ),
            "no folder, or an empty one among them, makes no match",
        );
    }

    #[test]
    fn a_match_names_its_count_and_each_folder_once_in_order() {
        let split = SoulseekMatch::of_folders(3, folders(&[r"A\CD2", r"A\CD1", r"A\CD2"]))
            .expect("two disc folders make a match");
        assert_eq!(
            (3, vec![r"A\CD1", r"A\CD2"]),
            named(&split),
            "the count as given and each folder once, in order",
        );
    }

    #[test]
    fn one_file_is_one_audio_file_in_its_folder() {
        assert_eq!(
            (1, vec!["A"]),
            named(&SoulseekMatch::one_file("A".to_owned())),
            "one file, in the folder given",
        );
    }

    fn folders(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn named(found: &SoulseekMatch) -> (u32, Vec<&str>) {
        (found.audio_files(), found.folders().collect())
    }
}
