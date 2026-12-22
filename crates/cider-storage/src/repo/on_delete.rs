//! What the recorded delete of a movie, episode or track file writes beside its
//! history row.

use super::blocklist::NewBlocklistEntry;

/// What an operator asked for with the delete of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDelete<'entry> {
    /// The release the file came from is blocklisted.
    Blocklist(&'entry NewBlocklistEntry),
    /// Another copy: everything the file backed is monitored, and its release
    /// blocklisted when it is known.
    GetAnother(Option<&'entry NewBlocklistEntry>),
}

impl<'entry> OnDelete<'entry> {
    pub(super) const fn blocklisted(self) -> Option<&'entry NewBlocklistEntry> {
        match self {
            Self::Blocklist(entry) => Some(entry),
            Self::GetAnother(entry) => entry,
        }
    }

    pub(super) const fn monitors(self) -> bool {
        matches!(self, Self::GetAnother(_))
    }
}
