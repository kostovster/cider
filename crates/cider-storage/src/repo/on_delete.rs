//! What the recorded delete of a movie, episode or track file writes beside its
//! history row.

use super::rejection::Rejection;

/// What an operator asked for with the delete of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDelete<'rejection> {
    /// The release the file came from is barred.
    Reject(&'rejection Rejection),
    /// Another copy: everything the file backed is monitored, and its release
    /// barred when it is known.
    GetAnother(Option<&'rejection Rejection>),
}

impl<'rejection> OnDelete<'rejection> {
    pub(super) const fn rejected(self) -> Option<&'rejection Rejection> {
        match self {
            Self::Reject(rejection) => Some(rejection),
            Self::GetAnother(rejection) => rejection,
        }
    }

    pub(super) const fn monitors(self) -> bool {
        matches!(self, Self::GetAnother(_))
    }
}
