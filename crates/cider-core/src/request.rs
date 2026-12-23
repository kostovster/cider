//! User-request domain.
//!
//! These are pure domain data: the orchestration that approves a request and
//! creates the corresponding [`crate::Movie`] / [`crate::Series`] lives in
//! `cider-requests`, and persistence lives in `cider-storage`.

use std::collections::BTreeSet;
use std::fmt;

use crate::identifiers::{TmdbId, TvdbId};
use crate::{MediaType, SPECIALS_SEASON_NUMBER};

/// Storage discriminator for a [`RequestTarget`].
///
/// Each [`Self::as_str`] is the exact string persisted in the
/// `requests.target_kind` column — these strings are the storage contract and
/// must not drift without a migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RequestTargetKind {
    /// A movie request, keyed by TMDB id.
    Movie,
    /// A series request, keyed by TVDB id with an optional TMDB cross-reference.
    Series,
}

const TARGET_KIND_MOVIE: &str = "movie";
const TARGET_KIND_SERIES: &str = "series";

impl RequestTargetKind {
    /// Every kind, in declaration order.
    pub const ALL: [Self; 2] = [Self::Movie, Self::Series];

    /// The storage-contract string for this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movie => TARGET_KIND_MOVIE,
            Self::Series => TARGET_KIND_SERIES,
        }
    }

    /// Parse a storage `target_kind` string back into a kind. Returns [`None`]
    /// for an unrecognised string so the storage layer surfaces a clean error
    /// rather than panicking on bad data.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

impl fmt::Display for RequestTargetKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a [`Request`] asks for.
///
/// Closed and exhaustively matched. The external ids are the validated
/// newtypes, so a target can never carry a zero or negative id. A movie is
/// keyed by its TMDB id; a series by its TVDB id with an optional TMDB
/// cross-reference (mirroring [`crate::Series`], where either id may be set).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RequestTarget {
    /// A movie, identified by TMDB id.
    Movie {
        /// TMDB id of the requested movie.
        tmdb_id: TmdbId,
    },
    /// A series, identified by TVDB id with an optional TMDB cross-reference.
    Series {
        /// TVDB id of the requested series.
        tvdb_id: TvdbId,
        /// Optional TMDB cross-reference.
        tmdb_id: Option<TmdbId>,
    },
}

impl RequestTarget {
    /// The storage discriminator for this target.
    #[must_use]
    pub const fn kind(&self) -> RequestTargetKind {
        match self {
            Self::Movie { .. } => RequestTargetKind::Movie,
            Self::Series { .. } => RequestTargetKind::Series,
        }
    }

    /// The library this target is added to.
    #[must_use]
    pub const fn media_type(self) -> MediaType {
        match self {
            Self::Movie { .. } => MediaType::Movies,
            Self::Series { .. } => MediaType::Tv,
        }
    }

    /// The target by its own id alone, equal for every request of one title: a
    /// series without its TMDB cross-reference.
    #[must_use]
    pub const fn by_own_id(self) -> Self {
        match self {
            Self::Movie { .. } => self,
            Self::Series { tvdb_id, .. } => Self::Series {
                tvdb_id,
                tmdb_id: None,
            },
        }
    }
}

/// Where a [`Request`] sits in its approval lifecycle.
///
/// Each [`Self::as_str`] is the exact string persisted in the
/// `requests.status` column — the storage contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RequestStatus {
    /// Awaiting an admin decision.
    Pending,
    /// Approved; the orchestrator monitors the target and the search loop
    /// picks it up.
    Approved,
    /// Declined by an admin, optionally with a reason.
    Declined,
    /// Approved and since fully satisfied by an import.
    Completed,
}

const STATUS_PENDING: &str = "pending";
const STATUS_APPROVED: &str = "approved";
const STATUS_DECLINED: &str = "declined";
const STATUS_COMPLETED: &str = "completed";

impl RequestStatus {
    /// Every status, in lifecycle order.
    pub const ALL: [Self; 4] = [
        Self::Pending,
        Self::Approved,
        Self::Declined,
        Self::Completed,
    ];

    /// The storage-contract string for this status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => STATUS_PENDING,
            Self::Approved => STATUS_APPROVED,
            Self::Declined => STATUS_DECLINED,
            Self::Completed => STATUS_COMPLETED,
        }
    }

    /// Parse a storage `status` string back into a status. Returns [`None`]
    /// for an unrecognised string so the storage layer surfaces a clean error
    /// rather than panicking on bad data.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

impl fmt::Display for RequestStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The specific seasons of a partial-series request.
///
/// A [`Request`] for a whole series carries no [`SeasonPartial`]; one that
/// asks for particular seasons carries this with the requested season numbers.
/// The set is sorted and deduplicated by construction, so it serializes to a
/// stable JSON array for the storage `season_partial` column.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SeasonPartial {
    /// The requested season numbers (0 for specials).
    pub season_numbers: BTreeSet<u16>,
}

/// Whether a request for `partial`'s seasons, or for the whole series when
/// `None`, asks for season `number`: a whole-series one never for the specials.
#[must_use]
pub fn asks_for_season(partial: Option<&SeasonPartial>, number: u16) -> bool {
    partial.map_or(number != SPECIALS_SEASON_NUMBER, |partial| {
        partial.season_numbers.contains(&number)
    })
}

/// A snapshot of a request target's display metadata, captured once at create
/// time so request listings render a card (title, year, poster) without a
/// per-row metadata lookup.
///
/// The metadata port returns this for an existing target; the value is stored
/// verbatim on the [`Request`] row. `title` is required (an existing target
/// always has one); `year` and `poster_url` are best-effort.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TargetSummary {
    /// Display title.
    pub title: String,
    /// Release / first-air year, when the provider knows one.
    pub year: Option<u16>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<String>,
}

/// One user request for a movie or a series.
///
/// A pure data-transfer record (public fields per the DTO exception to
/// *Encapsulate struct data*).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Request {
    /// Surrogate primary key.
    pub id: i64,
    /// The `users` row who made this request.
    pub requester_id: i64,
    /// What was requested.
    pub target: RequestTarget,
    /// The target's title, snapshotted at create time.
    pub target_title: String,
    /// The target's year, snapshotted at create time, when known.
    pub target_year: Option<u16>,
    /// The target's poster URL, snapshotted at create time, when known.
    pub target_poster_url: Option<String>,
    /// Where the request sits in its lifecycle.
    pub status: RequestStatus,
    /// The specific seasons asked for, or `None` for a whole-series / movie
    /// request.
    pub partial: Option<SeasonPartial>,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// When an admin decided the request, Unix seconds, or `None` while pending.
    pub decided_at: Option<i64>,
    /// The `users` id of the deciding admin, or `None` while pending.
    pub decided_by: Option<i64>,
    /// Reason recorded on a decline, or `None`.
    pub decline_reason: Option<String>,
    /// Whether the series' New seasons switch is on through this approved request
    /// or another, and nobody set it by hand since.
    pub turned_on_new_seasons: bool,
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;

    use super::{
        Request, RequestStatus, RequestTarget, RequestTargetKind, SeasonPartial, asks_for_season,
    };
    use crate::MediaType;
    use crate::identifiers::{TmdbId, TvdbId};

    #[test]
    fn a_whole_series_asks_for_all_but_the_specials_and_chosen_seasons_for_themselves() {
        let chosen = SeasonPartial {
            season_numbers: BTreeSet::from([0, 2]),
        };

        let asked = [None, Some(&chosen)].map(|partial| {
            (0..4)
                .filter(|&number| asks_for_season(partial, number))
                .collect::<Vec<_>>()
        });

        assert_eq!([vec![1, 2, 3], vec![0, 2]], asked);
    }

    #[test]
    fn a_series_own_id_leaves_out_its_cross_reference() {
        let movie = RequestTarget::Movie { tmdb_id: tmdb() };
        let series = |tmdb_id| RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id,
        };

        assert_eq!(
            (movie, series(None)),
            (movie.by_own_id(), series(Some(tmdb())).by_own_id()),
        );
    }

    fn tmdb() -> TmdbId {
        TmdbId::try_from(550_u32).expect("valid tmdb id")
    }

    fn tvdb() -> TvdbId {
        TvdbId::try_from(81189_u32).expect("valid tvdb id")
    }

    #[test]
    fn status_round_trips_through_storage_string() {
        for status in RequestStatus::ALL {
            assert_eq!(Some(status), RequestStatus::parse(status.as_str()));
        }
    }

    #[test]
    fn unknown_status_string_does_not_parse() {
        assert_eq!(None, RequestStatus::parse("rejected"));
        assert_eq!(None, RequestStatus::parse(""));
    }

    #[test]
    fn target_kind_round_trips_through_storage_string() {
        for kind in RequestTargetKind::ALL {
            assert_eq!(Some(kind), RequestTargetKind::parse(kind.as_str()));
        }
    }

    #[test]
    fn unknown_target_kind_string_does_not_parse() {
        assert_eq!(None, RequestTargetKind::parse("album"));
        assert_eq!(None, RequestTargetKind::parse(""));
    }

    #[test]
    fn target_kind_matches_variant() {
        assert_eq!(
            RequestTargetKind::Movie,
            RequestTarget::Movie { tmdb_id: tmdb() }.kind()
        );
        assert_eq!(
            RequestTargetKind::Series,
            RequestTarget::Series {
                tvdb_id: tvdb(),
                tmdb_id: None,
            }
            .kind()
        );
    }

    #[test]
    fn a_target_is_added_to_its_media_type_library() {
        assert_eq!(
            MediaType::Movies,
            RequestTarget::Movie { tmdb_id: tmdb() }.media_type()
        );
        assert_eq!(
            MediaType::Tv,
            RequestTarget::Series {
                tvdb_id: tvdb(),
                tmdb_id: Some(tmdb()),
            }
            .media_type()
        );
    }

    #[test]
    fn series_target_carries_optional_tmdb_cross_reference() {
        let with = RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: Some(tmdb()),
        };
        let without = RequestTarget::Series {
            tvdb_id: tvdb(),
            tmdb_id: None,
        };
        assert_ne!(with, without);
        assert_eq!(RequestTargetKind::Series, with.kind());
    }

    #[test]
    fn season_partial_holds_a_sorted_deduplicated_set() {
        let partial = SeasonPartial {
            season_numbers: BTreeSet::from([3, 1, 1, 2]),
        };
        let ordered: Vec<u16> = partial.season_numbers.iter().copied().collect();
        assert_eq!(vec![1, 2, 3], ordered);
    }

    #[test]
    fn status_display_is_the_storage_string() {
        assert_eq!("pending", RequestStatus::Pending.to_string());
        assert_eq!("completed", RequestStatus::Completed.to_string());
    }

    #[test]
    fn request_links_requester_target_and_status() {
        let request = Request {
            id: 7,
            requester_id: 1,
            target: RequestTarget::Movie { tmdb_id: tmdb() },
            target_title: "Fight Club".to_owned(),
            target_year: Some(1999),
            target_poster_url: Some("https://image.example/poster.jpg".to_owned()),
            status: RequestStatus::Pending,
            partial: None,
            created_at: 100,
            decided_at: None,
            decided_by: None,
            decline_reason: None,
            turned_on_new_seasons: false,
        };
        assert_eq!(RequestStatus::Pending, request.status);
        assert_eq!(RequestTargetKind::Movie, request.target.kind());
        assert_eq!(None, request.partial);
        assert_eq!("Fight Club", request.target_title);
        assert_eq!(Some(1999), request.target_year);
    }
}
