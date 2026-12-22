// Fields are public per the DTO exception to *Encapsulate struct data* — these records carry no invariant beyond what their construction site and the schema's foreign keys enforce.

use core::fmt;

use jiff::Timestamp;
use url::Url;

use crate::ImdbId;
use crate::LanguageCode;
use crate::MediaType;
use crate::QualityTier;
use crate::ReleaseDates;
use crate::TmdbId;

/// A movie tracked in the library.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Movie {
    /// Surrogate primary key.
    pub id: i64,
    /// TMDB identifier — unique across the library.
    pub tmdb_id: TmdbId,
    /// IMDb identifier, when linked.
    pub imdb_id: Option<ImdbId>,
    /// Display title.
    pub title: String,
    /// Original-language title, when it differs.
    pub original_title: Option<String>,
    /// The language the movie was made in, when known.
    pub original_language: Option<LanguageCode>,
    /// Release year, when known.
    pub year: Option<u16>,
    /// Runtime in whole minutes, when known.
    pub runtime_minutes: Option<u16>,
    /// Synopsis, when present.
    pub overview: Option<String>,
    /// TMDB genre names.
    pub genres: Vec<String>,
    pub poster_url: Option<Url>,
    pub backdrop_url: Option<Url>,
    /// Whether the search loop includes this movie.
    pub monitored: bool,
    /// Root folder the movie's files live under.
    pub root_folder_id: i64,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Theatrical release date, when known.
    pub in_cinemas_at: Option<Timestamp>,
    /// Digital release date, when known.
    pub digital_release_at: Option<Timestamp>,
    /// Physical (disc) release date, when known.
    pub physical_release_at: Option<Timestamp>,
    /// When the movie was added to the library.
    pub added_at: Timestamp,
    /// Last time the search loop ran for this movie, when ever.
    pub last_search_at: Option<Timestamp>,
}

impl Movie {
    #[must_use]
    pub const fn release_dates(&self) -> ReleaseDates {
        ReleaseDates {
            cinema: self.in_cinemas_at,
            digital: self.digital_release_at,
            physical: self.physical_release_at,
        }
    }

    /// Since when the movie has been missing, as of `now`: the later of its
    /// latest release day out by then and the day it was added.
    #[must_use]
    pub fn missing_since(&self, now: Timestamp) -> Timestamp {
        crate::search_cadence::missing_since(self.release_dates().latest_out(now), self.added_at)
    }
}

/// An imported file backing a [`Movie`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MovieFile {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning movie.
    pub movie_id: i64,
    /// Absolute path of the imported file.
    pub path: String,
    pub size_bytes: u64,
    /// Quality tier the import resolved to.
    pub quality: QualityTier,
    /// When the file was imported.
    pub added_at: Timestamp,
    /// The grab whose download the file landed from, or `None` when none is
    /// known: a file no grab produced, or one recorded before files kept the
    /// link.
    pub grab_id: Option<i64>,
}

/// What happened in a [`MovieHistory`] row. Closed enum — a new event is a
/// new variant the compiler checks, never a free-form string.
///
/// Each [`Self::as_str`] is the exact string persisted in the
/// `movie_history.event` column; the storage contract is frozen without a
/// migration. [`Self::parse`] returns [`None`] for an unrecognised string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MovieHistoryKind {
    /// A release was sent to the download client.
    Grabbed,
    /// A downloaded release was imported into the library.
    Imported,
    /// A better-quality release replaced an existing file.
    Upgraded,
    /// An import or grab failed (includes import conflicts).
    Failed,
    /// A file was removed from the library — one imported file through the
    /// per-file delete route (the movie itself stays), or the movie and every
    /// file it had through the whole-entity delete. The detail names which.
    Deleted,
}

const EVENT_GRABBED: &str = "grabbed";
const EVENT_IMPORTED: &str = "imported";
const EVENT_UPGRADED: &str = "upgraded";
const EVENT_FAILED: &str = "failed";
const EVENT_DELETED: &str = "deleted";

impl MovieHistoryKind {
    /// Every kind, in declaration order.
    pub const ALL: [Self; 5] = [
        Self::Grabbed,
        Self::Imported,
        Self::Upgraded,
        Self::Failed,
        Self::Deleted,
    ];

    /// The storage-contract string for this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Grabbed => EVENT_GRABBED,
            Self::Imported => EVENT_IMPORTED,
            Self::Upgraded => EVENT_UPGRADED,
            Self::Failed => EVENT_FAILED,
            Self::Deleted => EVENT_DELETED,
        }
    }

    /// Parse a storage `event` string. Returns [`None`] for an unrecognised
    /// string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            EVENT_GRABBED => Some(Self::Grabbed),
            EVENT_IMPORTED => Some(Self::Imported),
            EVENT_UPGRADED => Some(Self::Upgraded),
            EVENT_FAILED => Some(Self::Failed),
            EVENT_DELETED => Some(Self::Deleted),
            _ => None,
        }
    }
}

impl fmt::Display for MovieHistoryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One row of a movie's audit trail.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MovieHistory {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning movie.
    pub movie_id: i64,
    /// What happened.
    pub event: MovieHistoryKind,
    /// Free-form human detail (release name, error message, …), when present.
    pub detail: Option<String>,
    /// When the event occurred.
    pub created_at: Timestamp,
}

/// A filesystem root a library's media lands under.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RootFolder {
    /// Surrogate primary key.
    pub id: i64,
    /// Absolute path of the root folder.
    pub path: String,
    /// Which library this root holds.
    pub media_type: MediaType,
    /// When the root folder was registered.
    pub created_at: Timestamp,
    /// When the operator accepted that imports into it copy instead of
    /// hard-linking, or `None` when not accepted.
    pub copies_accepted_at: Option<Timestamp>,
}

impl RootFolder {
    #[must_use]
    pub fn key(&self) -> RootFolderKey {
        RootFolderKey {
            path: self.path.clone(),
            added_at: self.created_at.as_second(),
        }
    }
}

/// Names one library folder for good. A removed folder's id passes to the next
/// one added, and its path may be added again; its path and the time it was
/// added together name no other.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RootFolderKey {
    path: String,
    added_at: i64,
}

#[cfg(test)]
mod test {
    use super::MovieHistoryKind;

    #[test]
    fn history_kind_round_trips_through_storage_string() {
        for kind in MovieHistoryKind::ALL {
            assert_eq!(Some(kind), MovieHistoryKind::parse(kind.as_str()));
        }
    }

    #[test]
    fn unknown_history_kind_string_does_not_parse() {
        assert_eq!(None, MovieHistoryKind::parse("renamed"));
        assert_eq!(None, MovieHistoryKind::parse(""));
    }

    #[test]
    fn history_kind_display_matches_storage_string() {
        assert_eq!("grabbed", MovieHistoryKind::Grabbed.to_string());
        assert_eq!("imported", MovieHistoryKind::Imported.to_string());
        assert_eq!("upgraded", MovieHistoryKind::Upgraded.to_string());
        assert_eq!("failed", MovieHistoryKind::Failed.to_string());
        assert_eq!("deleted", MovieHistoryKind::Deleted.to_string());
    }
}
