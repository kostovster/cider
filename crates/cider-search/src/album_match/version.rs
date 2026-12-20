// An `(Extended Mix)` or `(Instrumental)` folder for the plain album clears the fuzzy gate by construction, so without this screen it would be downloaded in full and then refused file by file at import.

use std::collections::HashSet;

use cider_core::TrailingGroup;

// A file name is peer- or tracker-authored, so the walk is bounded; the import still refuses a file whose version group sits further back, since it never sets that group aside.
const MAX_GROUPS: usize = 3;

// Version words a file name's credit group carries for a performer or an instrument as often as a version group does.
// `recording` stays judged, since `(Re-Recording)` names another version.
const CREDIT_WORDS: [&str; 4] = ["orchestra", "piano", "vocal", "vocals"];

/// The words an album's own track titles carry, or a wanted track's title, its
/// album's and its artist's.
pub(super) struct AlbumVersions {
    carried: HashSet<String>,
}

impl AlbumVersions {
    /// The words of `titles`, read the way a group's version words are:
    /// lowercase, split at every non-alphanumeric character.
    pub(super) fn of(titles: &[String]) -> Self {
        let carried = titles
            .iter()
            .flat_map(|title| {
                title
                    .to_lowercase()
                    .split(|ch: char| !ch.is_alphanumeric())
                    .filter(|word| !word.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect();
        Self { carried }
    }

    /// Whether `filename`'s last [`MAX_GROUPS`] trailing groups hold a version
    /// word, other than a [`CREDIT_WORDS`] one, that none of the album's titles
    /// carries. Carried is judged across the whole album, not per track.
    pub(super) fn names_another(&self, filename: &str) -> bool {
        let stem = filename.rsplit_once('.').map_or(filename, |(stem, _)| stem);
        std::iter::successors(TrailingGroup::split(stem), |group| {
            TrailingGroup::split(group.core())
        })
        .take(MAX_GROUPS)
        .flat_map(|group| group.version_words())
        .any(|word| self.names(&word))
    }

    /// Whether any word of `name`, a folder path or a release name, bracketed
    /// or not, is a version word, other than a [`CREDIT_WORDS`] one, that none
    /// of the titles carries.
    pub(super) fn names_another_anywhere(&self, name: &str) -> bool {
        name.to_lowercase()
            .split(|ch: char| !ch.is_alphanumeric())
            .filter(|word| cider_core::is_version_word(word))
            .any(|word| self.names(word))
    }

    fn names(&self, word: &str) -> bool {
        !CREDIT_WORDS.contains(&word) && !self.carried.contains(word)
    }
}
