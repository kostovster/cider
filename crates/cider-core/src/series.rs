// Fields are public per the DTO exception to *Encapsulate struct data* — these records carry no invariant beyond what their construction site and the schema's foreign keys enforce.

use core::fmt;
use std::collections::HashMap;

use jiff::Timestamp;
use url::Url;

use crate::ImdbId;
use crate::LanguageCode;
use crate::QualityTier;
use crate::SeriesAlias;
use crate::SeriesStatus;
use crate::TitledSeries;
use crate::TmdbId;
use crate::TvdbId;

/// The season number TV metadata providers file specials under.
///
/// The library's season count and episode totals leave this season out; its
/// episodes are still listed, monitored, and acquired like any other season's.
pub const SPECIALS_SEASON_NUMBER: u16 = 0;

/// A TV series tracked in the library.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Series {
    /// Surrogate primary key.
    pub id: i64,
    /// TVDB identifier — the natural key, unique across the library.
    pub tvdb_id: TvdbId,
    /// TMDB identifier, when cross-referenced.
    pub tmdb_id: Option<TmdbId>,
    /// IMDb identifier, when linked.
    pub imdb_id: Option<ImdbId>,
    /// Display title.
    pub title: String,
    /// Original-language title, when it differs.
    pub original_title: Option<String>,
    /// The language the series was made in, when known.
    pub original_language: Option<LanguageCode>,
    /// First-air year, when known.
    pub year: Option<u16>,
    /// Broadcast lifecycle status.
    pub status: SeriesStatus,
    /// Synopsis, when present.
    pub overview: Option<String>,
    /// Originating network / broadcaster, when known.
    pub network: Option<String>,
    pub poster_url: Option<Url>,
    pub backdrop_url: Option<Url>,
    /// Whether the search loop includes this series.
    pub monitored: bool,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Root folder the series' files live under.
    pub root_folder_id: i64,
    /// Absolute path of the series' library folder, when laid down.
    pub path: Option<String>,
    /// When the series was added to the library.
    pub added_at: Timestamp,
    /// Last time the search loop ran for this series, when ever.
    pub last_search_at: Option<Timestamp>,
    /// The extra release names the operator gave the series, in the order set.
    pub aliases: Vec<SeriesAlias>,
}

impl Series {
    /// The titles, aliases and first-air year a release of this series is
    /// judged against.
    #[must_use]
    pub fn titled(&self) -> TitledSeries<'_> {
        TitledSeries {
            title: &self.title,
            original_title: self.original_title.as_deref(),
            year: self.year,
            aliases: &self.aliases,
        }
    }
}

/// A season of a [`Series`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Season {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning series.
    pub series_id: i64,
    /// Season number (`0` for specials). Unique within its series.
    pub number: u16,
    /// Whether the search loop includes this season.
    pub monitored: bool,
}

/// A series' season numbers, by season id.
#[derive(Debug)]
pub struct SeasonNumbers {
    numbers: HashMap<i64, u16>,
}

impl SeasonNumbers {
    /// The number of season `season_id`, or `None` for a season this series
    /// does not list.
    #[must_use]
    pub fn number_of(&self, season_id: i64) -> Option<u16> {
        self.numbers.get(&season_id).copied()
    }
}

impl FromIterator<Season> for SeasonNumbers {
    fn from_iter<I>(seasons: I) -> Self
    where
        I: IntoIterator<Item = Season>,
    {
        Self {
            numbers: seasons
                .into_iter()
                .map(|season| (season.id, season.number))
                .collect(),
        }
    }
}

/// An episode of a [`Season`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Episode {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning series (denormalised from the season for direct per-series reads).
    pub series_id: i64,
    /// Owning season.
    pub season_id: i64,
    /// Episode number within its season. Unique within that season.
    pub number: u16,
    /// Series-absolute episode number, when the provider tracks one.
    pub absolute_number: Option<u16>,
    pub title: Option<String>,
    /// First-aired timestamp, when known.
    pub aired_at: Option<Timestamp>,
    /// Whether the search loop includes this episode.
    pub monitored: bool,
}

/// An imported file backing one or more [`Episode`]s.
///
/// A multi-episode release (e.g. a two-parter in a single file) is one
/// `EpisodeFile` linked to several episodes through the storage layer's join
/// table; the link is not a field here, so the same file is shared rather than
/// duplicated.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EpisodeFile {
    /// Surrogate primary key.
    pub id: i64,
    /// Absolute path of the imported file.
    pub path: String,
    pub size_bytes: u64,
    /// The tier the import resolved, when classified.
    pub quality: Option<QualityTier>,
    /// Parsed-release metadata as a JSON document, when present.
    pub parsed: Option<String>,
    pub imported_at: Timestamp,
    /// The grab whose download the file landed from, or `None` when none is
    /// known: a file no grab produced, or one recorded before files kept the
    /// link.
    pub grab_id: Option<i64>,
}

/// What happened in an [`EpisodeHistory`] row. Closed enum — a new event is a
/// new variant the compiler checks, never a free-form string.
///
/// Each [`Self::as_str`] is the exact string persisted in the
/// `episode_history.kind` column; the storage contract is frozen without a
/// migration. [`Self::parse`] returns [`None`] for an unrecognised string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EpisodeHistoryKind {
    /// A release was sent to the download client.
    Grabbed,
    /// A downloaded release was imported into the library.
    Imported,
    /// A better-quality release replaced an existing file.
    Upgraded,
    /// An import or grab failed (includes import conflicts).
    Failed,
    /// The episode's file was removed from the library.
    Deleted,
}

const EVENT_GRABBED: &str = "grabbed";
const EVENT_IMPORTED: &str = "imported";
const EVENT_UPGRADED: &str = "upgraded";
const EVENT_FAILED: &str = "failed";
const EVENT_DELETED: &str = "deleted";

impl EpisodeHistoryKind {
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

    /// Parse a storage `kind` string. Returns [`None`] for an unrecognised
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

impl fmt::Display for EpisodeHistoryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One row of an episode's audit trail.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EpisodeHistory {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning episode.
    pub episode_id: i64,
    /// What happened.
    pub kind: EpisodeHistoryKind,
    /// The release title involved, when relevant.
    pub release_title: Option<String>,
    /// The quality tier involved, when relevant.
    pub quality: Option<QualityTier>,
    /// Error message, when the event is a failure.
    pub error: Option<String>,
    /// When the event occurred.
    pub created_at: Timestamp,
}

#[cfg(test)]
mod test {
    use super::{EpisodeHistoryKind, Season, SeasonNumbers};

    #[test]
    fn season_numbers_name_each_listed_season_and_no_other() {
        let season = |id, number| Season {
            id,
            series_id: 1,
            number,
            monitored: true,
        };
        let numbers: SeasonNumbers = [season(10, 1), season(20, 0)].into_iter().collect();

        assert_eq!(
            (Some(1), Some(0), None),
            (
                numbers.number_of(10),
                numbers.number_of(20),
                numbers.number_of(99)
            ),
            "each listed season reads its own number, specials included, and no other season reads one",
        );
    }

    #[test]
    fn history_kind_round_trips_through_storage_string() {
        for kind in EpisodeHistoryKind::ALL {
            assert_eq!(Some(kind), EpisodeHistoryKind::parse(kind.as_str()));
        }
    }

    #[test]
    fn unknown_history_kind_string_does_not_parse() {
        assert_eq!(None, EpisodeHistoryKind::parse("renamed"));
        assert_eq!(None, EpisodeHistoryKind::parse(""));
    }

    #[test]
    fn history_kind_display_matches_storage_string() {
        assert_eq!("grabbed", EpisodeHistoryKind::Grabbed.to_string());
        assert_eq!("imported", EpisodeHistoryKind::Imported.to_string());
        assert_eq!("upgraded", EpisodeHistoryKind::Upgraded.to_string());
        assert_eq!("failed", EpisodeHistoryKind::Failed.to_string());
        assert_eq!("deleted", EpisodeHistoryKind::Deleted.to_string());
    }
}
