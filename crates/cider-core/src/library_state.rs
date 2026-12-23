//! Unified library state — the single per-title status vocabulary the whole app
//! reads.
//!
//! Container grains (season,
//! series, artist) [`rollup`] the states of their **monitored** children,
//! keeping the worst under the precedence
//!
//! ```text
//! downloading > missing > upcoming > available
//! ```
//!
//! The one TV predicate the acquisition loop shares —
//! [`episode_is_wanted`] — lives here too, so the dot the operator sees and the
//! episode the RSS loop hunts are computed from one definition.

use std::collections::HashMap;

use jiff::Timestamp;

use crate::{BetterCopy, EditionExtra, Episode, SPECIALS_SEASON_NUMBER};

/// The unified per-title library state.
///
/// Ordered by precedence for the worst-of-children [`rollup`]:
/// `downloading > missing > upcoming > available`. A leaf title carries exactly
/// one; a container carries the worst of its monitored children.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum LibraryState {
    /// A grab is in flight: an open (`grabbed`) grab whose `external_id` matches
    /// an in-flight (`Queued | Downloading | Paused`) queue item.
    Downloading,
    /// Wanted right now: a monitored, aired/released, file-less child that is not
    /// downloading — the same predicate the acquisition loops hunt.
    Missing,
    /// Nothing wanted or downloading, but a monitored future item exists: an
    /// unaired episode, a future-dated or track-less album, or a movie not out
    /// yet (unknown release date included).
    Upcoming,
    /// Every monitored child has files and nothing is pending.
    Available,
}

impl LibraryState {
    const fn worst(self, other: Self) -> Self {
        if self.severity() >= other.severity() {
            self
        } else {
            other
        }
    }

    const fn severity(self) -> u8 {
        match self {
            Self::Downloading => 3,
            Self::Missing => 2,
            Self::Upcoming => 1,
            Self::Available => 0,
        }
    }
}

/// A child grain paired with its own monitored flag, for [`rollup`]. Unmonitored
/// children are excluded from the parent's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitoredChild {
    /// The child's own-row state (computed ignoring its monitored flag).
    pub state: LibraryState,
    /// Whether the child is monitored — the filter the rollup applies.
    pub monitored: bool,
}

/// When an episode airs, as the TV wanted predicates read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpisodeAiring {
    /// The episode's own air date.
    Dated(Timestamp),
    /// No air date of its own: the episode airs with its season.
    Undated {
        /// The earliest air date among the season's dated episodes; `None`
        /// while none is dated.
        season_first_aired: Option<Timestamp>,
    },
}

impl EpisodeAiring {
    /// An episode's airing from its own air date and its season's first air
    /// date.
    #[must_use]
    pub const fn new(aired_at: Option<Timestamp>, season_first_aired: Option<Timestamp>) -> Self {
        match aired_at {
            Some(aired_at) => Self::Dated(aired_at),
            None => Self::Undated { season_first_aired },
        }
    }

    /// When the episode counts as aired: its own air date, or an undated
    /// episode's season's first air date; `None` while nothing dates it.
    #[must_use]
    pub const fn aired_from(self) -> Option<Timestamp> {
        match self {
            Self::Dated(aired_at) => Some(aired_at),
            Self::Undated { season_first_aired } => season_first_aired,
        }
    }

    /// Whether the episode has aired at `now`.
    #[must_use]
    pub fn has_aired(self, now: Timestamp) -> bool {
        self.aired_from().is_some_and(|aired| aired <= now)
    }

    /// Since when the episode has been missing: the later of when it aired and
    /// `series_added_at`, the day its series was added.
    #[must_use]
    pub fn missing_since(self, series_added_at: Timestamp) -> Timestamp {
        crate::search_cadence::missing_since(self.aired_from(), series_added_at)
    }
}

/// Each season's first air date: the earliest air date among its dated
/// episodes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeasonAirDates {
    first_aired: HashMap<i64, Timestamp>,
}

impl SeasonAirDates {
    /// The first air dates of the seasons among `episodes`.
    #[must_use]
    pub fn from_episodes<'episodes>(
        episodes: impl IntoIterator<Item = &'episodes Episode>,
    ) -> Self {
        let mut first_aired: HashMap<i64, Timestamp> = HashMap::new();
        for episode in episodes {
            if let Some(aired_at) = episode.aired_at {
                first_aired
                    .entry(episode.season_id)
                    .and_modify(|first| *first = (*first).min(aired_at))
                    .or_insert(aired_at);
            }
        }
        Self { first_aired }
    }

    /// The airing of an episode of season `season_id` whose own air date is
    /// `aired_at`.
    #[must_use]
    pub fn airing(&self, season_id: i64, aired_at: Option<Timestamp>) -> EpisodeAiring {
        EpisodeAiring::new(aired_at, self.first_aired.get(&season_id).copied())
    }
}

/// A season as the New seasons switch of its series sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeasonStart {
    /// The season's number, 0 for the specials.
    pub number: u16,
    /// Whether the season itself is monitored.
    pub monitored: bool,
    /// Whether an episode of it has aired.
    pub started: bool,
}

/// A series' New seasons switch: whether it is on, and the season it speaks of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewSeasons {
    monitored: bool,
    number: u32,
}

impl NewSeasons {
    /// The switch of a series holding `seasons`. It speaks of the first regular
    /// season yet to start whose own monitoring agrees with it, else of the one
    /// after the last season listed.
    #[must_use]
    pub fn of<S>(monitored: bool, seasons: S) -> Self
    where
        S: IntoIterator<Item = SeasonStart>,
    {
        let regular: Vec<SeasonStart> = seasons
            .into_iter()
            .filter(|season| season.number != SPECIALS_SEASON_NUMBER)
            .collect();
        let listed = regular
            .iter()
            .filter(|season| !season.started && season.monitored == monitored)
            .map(|season| u32::from(season.number))
            .min();
        let next = || {
            regular
                .iter()
                .map(|season| u32::from(season.number))
                .max()
                .unwrap_or_default()
                .strict_add(1)
        };
        Self {
            monitored,
            number: listed.unwrap_or_else(next),
        }
    }

    /// Whether the seasons yet to start download when they air.
    #[must_use]
    pub const fn monitored(self) -> bool {
        self.monitored
    }

    /// The number of the season the switch speaks of.
    #[must_use]
    pub const fn number(self) -> u32 {
        self.number
    }
}

/// How far one season, or several together, has arrived at a moment: its
/// aired episodes, how many of them hold a file, and when the next one airs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeasonDelivery {
    aired: u32,
    aired_with_file: u32,
    next_airing: Option<Timestamp>,
}

impl SeasonDelivery {
    /// The delivery at `now` of a season whose episodes air as given, each
    /// paired with whether it holds a file.
    #[must_use]
    pub fn from_episodes<E>(episodes: E, now: Timestamp) -> Self
    where
        E: IntoIterator<Item = (EpisodeAiring, bool)>,
    {
        episodes
            .into_iter()
            .fold(Self::default(), |delivery, (airing, has_file)| {
                if airing.has_aired(now) {
                    Self {
                        aired: delivery.aired.strict_add(1),
                        aired_with_file: delivery.aired_with_file.strict_add(u32::from(has_file)),
                        ..delivery
                    }
                } else {
                    Self {
                        next_airing: earliest(delivery.next_airing, airing.aired_from()),
                        ..delivery
                    }
                }
            })
    }

    /// How many episodes have aired.
    #[must_use]
    pub const fn aired(self) -> u32 {
        self.aired
    }

    /// How many aired episodes hold a file; never more than have aired.
    #[must_use]
    pub const fn ready(self) -> u32 {
        self.aired_with_file
    }

    /// Whether at least one episode has aired.
    #[must_use]
    pub const fn has_aired(self) -> bool {
        0 < self.aired
    }

    /// Whether at least one episode has aired and every aired episode holds a
    /// file.
    #[must_use]
    pub const fn is_complete(self) -> bool {
        0 < self.aired && self.aired_with_file == self.aired
    }

    /// Whether some aired episodes hold a file, but not all.
    #[must_use]
    pub const fn is_partial(self) -> bool {
        0 < self.aired_with_file && self.aired_with_file < self.aired
    }

    /// When the next episode airs; `None` when none is dated to air later.
    #[must_use]
    pub const fn next_airing(self) -> Option<Timestamp> {
        self.next_airing
    }
}

impl core::iter::Sum for SeasonDelivery {
    fn sum<I>(seasons: I) -> Self
    where
        I: Iterator<Item = Self>,
    {
        seasons.fold(Self::default(), |total, season| Self {
            aired: total.aired.strict_add(season.aired),
            aired_with_file: total.aired_with_file.strict_add(season.aired_with_file),
            next_airing: earliest(total.next_airing, season.next_airing),
        })
    }
}

fn earliest(a: Option<Timestamp>, b: Option<Timestamp>) -> Option<Timestamp> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Whether an episode is a search candidate at `now`.
///
/// The pure form of the TV RSS loop's candidate filter (`tv/rss.rs`):
/// monitored, file-less, and aired. An undated episode counts as aired once
/// its season has an aired episode.
#[must_use]
pub fn episode_is_wanted(
    monitored: bool,
    has_file: bool,
    airing: EpisodeAiring,
    now: Timestamp,
) -> bool {
    monitored && !has_file && airing.has_aired(now)
}

/// Whether a completed download may land a file for an episode.
///
/// Monitoring is leaf-owned, so the episode's OWN `monitored`
/// decides — never its season's or its series' derived aggregate. An episode
/// the producing grab covered (`covered_by_grab`) takes its file whatever its
/// flag.
///
/// File presence and air date are deliberately not inputs.
#[must_use]
pub const fn episode_accepts_import(monitored: bool, covered_by_grab: bool) -> bool {
    // A recorded grab is intent of its own — the operator's pick in the picker, or the acquisition decision taken before a mid-download unmonitor.
    monitored || covered_by_grab
}

/// The state of a movie leaf.
///
/// Computed as-if-monitored: `file → available`; else
/// `in-flight grab → downloading`; else the release gate decides: search open
/// → `missing` (wanted), shut → `upcoming`. `gate_satisfied` says whether the
/// movie's search is open, so an undated movie, whose search stays shut, reads
/// `upcoming`.
#[must_use]
pub const fn movie_state(
    has_file: bool,
    is_downloading: bool,
    gate_satisfied: bool,
) -> LibraryState {
    if has_file {
        LibraryState::Available
    } else if is_downloading {
        LibraryState::Downloading
    } else if gate_satisfied {
        LibraryState::Missing
    } else {
        LibraryState::Upcoming
    }
}

/// What the automatic search looks for in a leaf: a file, or a copy better than
/// the file it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeafWant {
    /// A file, for a missing leaf.
    File,
    /// A copy better than the file an available leaf holds.
    BetterCopy(BetterCopy),
}

/// What the automatic search looks for in a leaf of `state` whose held files
/// may take `better`; `None` when it looks for nothing.
#[must_use]
pub fn leaf_want(state: LibraryState, better: Option<BetterCopy>) -> Option<LeafWant> {
    match (state, better) {
        (LibraryState::Missing, _) => Some(LeafWant::File),
        (LibraryState::Available, Some(better)) => Some(LeafWant::BetterCopy(better)),
        (LibraryState::Available, None)
        | (LibraryState::Downloading | LibraryState::Upcoming, _) => None,
    }
}

/// The state of an episode leaf (own-row, ignoring its monitored flag).
///
/// `file → available`; else `in-flight grab → downloading`; else not aired
/// ([`EpisodeAiring::has_aired`]) → `upcoming`; else `missing`. An undated
/// episode of a season with no aired episode reads `upcoming`.
#[must_use]
pub fn episode_state(
    has_file: bool,
    is_downloading: bool,
    airing: EpisodeAiring,
    now: Timestamp,
) -> LibraryState {
    if has_file {
        LibraryState::Available
    } else if is_downloading {
        LibraryState::Downloading
    } else if airing.has_aired(now) {
        LibraryState::Missing
    } else {
        LibraryState::Upcoming
    }
}

/// The state of one track row. A track has no release date of its own, so it is
/// never `upcoming`; it can instead be `optional`, which no other grain has and
/// which never reaches a rollup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackState {
    /// The album's grab is in flight and the track has no file yet.
    Downloading,
    /// A wanted track with no file.
    Missing,
    /// A file-less track off the album's standard edition that is not wanted
    /// ([`EditionExtra::Optional`]): it never makes its album missing and is
    /// never searched for.
    Optional,
    /// At least one imported file backs the track.
    Available,
}

/// The state of a track leaf.
///
/// `file → available`; else an [`EditionExtra::Optional`] mark → `optional`,
/// even while the album's grab is in flight, since nothing is fetching the
/// track for its own sake; else the album's in-flight grab → `downloading`;
/// else `missing`.
#[must_use]
pub const fn track_state(
    has_file: bool,
    edition_extra: Option<EditionExtra>,
    album_is_downloading: bool,
) -> TrackState {
    if has_file {
        TrackState::Available
    } else if matches!(edition_extra, Some(EditionExtra::Optional)) {
        TrackState::Optional
    } else if album_is_downloading {
        TrackState::Downloading
    } else {
        TrackState::Missing
    }
}

/// The state of an album leaf.
///
/// File-completeness is decided first: a tracked album
/// with every track filed → `available`; else an in-flight grab →
/// `downloading`; else a track-less album or a strictly-future `released_at` →
/// `upcoming` (the pending action is the track-refresh loop, or the release
/// itself); else `missing`. A track-less album is never `available` — an empty
/// track list makes the file check vacuously true, not satisfied.
///
/// A `NULL` `released_at` is not future, so a released, file-less album reads
/// `missing`.
#[must_use]
pub fn album_state(
    released_at: Option<Timestamp>,
    now: Timestamp,
    has_tracks: bool,
    all_tracks_have_files: bool,
    is_downloading: bool,
) -> LibraryState {
    if has_tracks && all_tracks_have_files {
        LibraryState::Available
    } else if is_downloading {
        LibraryState::Downloading
    } else if !has_tracks || released_at.is_some_and(|released| released > now) {
        LibraryState::Upcoming
    } else {
        LibraryState::Missing
    }
}

/// The fewest monitored episodes a season holds for the automatic search to
/// take it up as a season pack.
pub const SEASON_PACK_MIN_EPISODES: usize = 2;

// The automatic search passes that must find nothing for a season's missing
// episodes, since its last grab, before its next search asks for the whole
// season.
const PACK_FALLBACK_EMPTY_CYCLES: u32 = 2;

/// Whether a season's next automatic search asks for a season pack.
///
/// True when its missing episodes found nothing in two automatic passes since
/// the season's last grab and `monitored`, the state of each of its monitored
/// episodes, holds at least [`SEASON_PACK_MIN_EPISODES`], every one aired, one
/// missing and none downloading.
#[must_use]
pub fn takes_pack_fallback<I>(empty_search_cycles: u32, monitored: I) -> bool
where
    I: IntoIterator<Item = LibraryState>,
{
    if empty_search_cycles < PACK_FALLBACK_EMPTY_CYCLES {
        return false;
    }
    monitored
        .into_iter()
        .try_fold((0_usize, false), |(episodes, missing), state| match state {
            LibraryState::Missing => Some((episodes + 1, true)),
            LibraryState::Available => Some((episodes + 1, missing)),
            LibraryState::Downloading | LibraryState::Upcoming => None,
        })
        .is_some_and(|(episodes, missing)| missing && SEASON_PACK_MIN_EPISODES <= episodes)
}

/// The empty automatic search passes since its last grab after which a season
/// searched as a pack is also searched for releases spanning several seasons:
/// two more than the pack fallback waits for.
pub const SPAN_FALLBACK_EMPTY_CYCLES: u32 = PACK_FALLBACK_EMPTY_CYCLES + 2;

// The album searches that must find nothing, since an album grab last gave a
// track its file, before the album's missing tracks are searched one by one.
const ITEM_FILL_EMPTY_CYCLES: u32 = 2;

// The wanted tracks of a one-song album.
const ONE_SONG: usize = 1;

/// Whether an album's missing tracks are searched for one by one.
///
/// True when its own searches found nothing `empty_cycles` times, at least two,
/// and `tracks`, the state of each of its tracks, holds a missing one and none
/// downloading, and an available one or no other wanted one.
#[must_use]
pub fn takes_item_fill<I>(empty_cycles: u32, tracks: I) -> bool
where
    I: IntoIterator<Item = TrackState>,
{
    if empty_cycles < ITEM_FILL_EMPTY_CYCLES {
        return false;
    }
    tracks
        .into_iter()
        .try_fold((false, 0_usize), |(held, missing), state| match state {
            TrackState::Available => Some((true, missing)),
            TrackState::Missing => Some((held, missing + 1)),
            TrackState::Optional => Some((held, missing)),
            TrackState::Downloading => None,
        })
        .is_some_and(|(held, missing)| 0 < missing && (held || missing == ONE_SONG))
}

/// The container state: the worst state among its **monitored** children.
///
/// Worst under `downloading > missing > upcoming > available`. Unmonitored
/// children are excluded; a container with no monitored children
/// reads `available`.
#[must_use]
pub fn rollup(children: impl IntoIterator<Item = MonitoredChild>) -> LibraryState {
    children
        .into_iter()
        .filter(|child| child.monitored)
        .map(|child| child.state)
        .fold(LibraryState::Available, LibraryState::worst)
}

#[cfg(test)]
mod tests;
