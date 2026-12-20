//! Grab-target discriminator — which library entity a grab was recorded for.
//!
//! A grab pushed for a tracked movie / series / album records this kind plus
//! the library row id, so the import loop can resolve a completed download back
//! to its target by the download client's `external_id` rather than re-parsing
//! the torrent name.

use crate::MediaType;

/// The kind of library entity a grab targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GrabTargetKind {
    /// A tracked movie (the target id is a `movies.id`).
    Movie,
    /// A tracked series (the target id is a `series.id`).
    Series,
    /// A tracked album (the target id is an `albums.id`).
    Album,
}

const TARGET_MOVIE: &str = "movie";
const TARGET_SERIES: &str = "series";
const TARGET_ALBUM: &str = "album";

impl GrabTargetKind {
    /// The name of this target kind (`movie`, `series` or `album`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movie => TARGET_MOVIE,
            Self::Series => TARGET_SERIES,
            Self::Album => TARGET_ALBUM,
        }
    }

    /// The [`MediaType`] whose import loop owns this target kind — the link the
    /// loops use to claim only their own completed downloads.
    #[must_use]
    pub const fn media_type(self) -> MediaType {
        match self {
            Self::Movie => MediaType::Movies,
            Self::Series => MediaType::Tv,
            Self::Album => MediaType::Music,
        }
    }
}

/// Where a grab is in its lifecycle: open while its download is in flight,
/// then imported or failed for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GrabStatus {
    /// Its download is in flight.
    Grabbed,
    /// Its files landed in the library.
    Imported,
    /// It was retired without landing.
    Failed,
}

const STATUS_GRABBED: &str = "grabbed";
const STATUS_IMPORTED: &str = "imported";
const STATUS_FAILED: &str = "failed";

impl GrabStatus {
    const ALL: [Self; 3] = [Self::Grabbed, Self::Imported, Self::Failed];

    /// The stored name of this status (`grabbed`, `imported` or `failed`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Grabbed => STATUS_GRABBED,
            Self::Imported => STATUS_IMPORTED,
            Self::Failed => STATUS_FAILED,
        }
    }

    /// The status a stored name names, or `None` for any other string.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.as_str() == name)
    }

    /// Whether the grab has left `grabbed`: nothing further is owed on it.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Grabbed)
    }
}

#[cfg(test)]
mod test {
    use super::{GrabStatus, GrabTargetKind};
    use crate::MediaType;

    #[test]
    fn maps_to_its_owning_media_type() {
        assert_eq!(MediaType::Movies, GrabTargetKind::Movie.media_type());
        assert_eq!(MediaType::Tv, GrabTargetKind::Series.media_type());
        assert_eq!(MediaType::Music, GrabTargetKind::Album.media_type());
    }

    #[test]
    fn every_status_reads_back_from_its_stored_name() {
        let statuses = [
            GrabStatus::Grabbed,
            GrabStatus::Imported,
            GrabStatus::Failed,
        ];

        assert_eq!(
            statuses.map(Some),
            statuses.map(|status| GrabStatus::parse(status.as_str())),
            "a stored name parses back to the status that wrote it",
        );
    }

    #[test]
    fn the_stored_names_are_the_lifecycle_words() {
        assert_eq!(
            ["grabbed", "imported", "failed"],
            [
                GrabStatus::Grabbed,
                GrabStatus::Imported,
                GrabStatus::Failed
            ]
            .map(GrabStatus::as_str),
            "the stored names stay the words every stored row already holds",
        );
    }

    #[test]
    fn a_name_the_lifecycle_never_writes_names_no_status() {
        assert_eq!(
            [None, None, None],
            ["downloading", "Grabbed", ""].map(GrabStatus::parse),
            "only the exact stored names parse",
        );
    }

    #[test]
    fn only_grabbed_is_open() {
        assert_eq!(
            [false, true, true],
            [
                GrabStatus::Grabbed,
                GrabStatus::Imported,
                GrabStatus::Failed
            ]
            .map(GrabStatus::is_terminal),
            "a grab is terminal once imported or failed",
        );
    }
}
