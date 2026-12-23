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
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use jiff::Timestamp;

    use super::{
        EpisodeAiring, LeafWant, LibraryState, MonitoredChild, NewSeasons, SeasonAirDates,
        SeasonDelivery, SeasonStart, TrackState, album_state, episode_accepts_import,
        episode_is_wanted, episode_state, leaf_want, movie_state, rollup, track_state,
    };
    use crate::{
        EditionExtra, Episode, MediaType, ProfileLanguage, QualityProfile, QualityTier,
        ReleaseDates,
    };

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_second(secs).expect("fixed timestamp is valid")
    }

    fn mon(state: LibraryState) -> MonitoredChild {
        MonitoredChild {
            state,
            monitored: true,
        }
    }

    fn unmon(state: LibraryState) -> MonitoredChild {
        MonitoredChild {
            state,
            monitored: false,
        }
    }

    #[test]
    fn downloading_outranks_missing_in_a_rollup() {
        assert_eq!(
            LibraryState::Downloading,
            rollup([mon(LibraryState::Missing), mon(LibraryState::Downloading)]),
        );
    }

    #[test]
    fn missing_outranks_upcoming_in_a_rollup() {
        assert_eq!(
            LibraryState::Missing,
            rollup([mon(LibraryState::Upcoming), mon(LibraryState::Missing)]),
        );
    }

    #[test]
    fn upcoming_outranks_available_in_a_rollup() {
        assert_eq!(
            LibraryState::Upcoming,
            rollup([mon(LibraryState::Available), mon(LibraryState::Upcoming)]),
        );
    }

    #[test]
    fn rollup_of_all_available_children_is_available() {
        assert_eq!(
            LibraryState::Available,
            rollup([mon(LibraryState::Available), mon(LibraryState::Available)]),
        );
    }

    #[test]
    fn rollup_excludes_unmonitored_children() {
        // A series whose monitored episodes are all downloaded (available) and
        // whose only gap is an unmonitored missing episode reads available.
        assert_eq!(
            LibraryState::Available,
            rollup([
                mon(LibraryState::Available),
                mon(LibraryState::Available),
                unmon(LibraryState::Missing),
            ]),
        );
    }

    #[test]
    fn rollup_of_no_children_is_available() {
        assert_eq!(LibraryState::Available, rollup(std::iter::empty()));
    }

    #[test]
    fn rollup_of_only_unmonitored_children_is_available() {
        // A season with episodes but zero monitored ones (all excluded) → the
        // empty-monitored edge → available.
        assert_eq!(
            LibraryState::Available,
            rollup([
                unmon(LibraryState::Missing),
                unmon(LibraryState::Downloading)
            ]),
        );
    }

    #[test]
    fn movie_with_a_file_is_available() {
        assert_eq!(LibraryState::Available, movie_state(true, false, true));
    }

    #[test]
    fn filed_movie_is_available_even_with_an_in_flight_grab() {
        // File presence outranks a lingering (upgrade) grab.
        assert_eq!(LibraryState::Available, movie_state(true, true, true));
    }

    #[test]
    fn movie_with_an_in_flight_grab_is_downloading() {
        assert_eq!(LibraryState::Downloading, movie_state(false, true, true));
    }

    #[test]
    fn released_file_less_movie_is_missing_regardless_of_monitoring() {
        // `movie_state` takes no `monitored` flag by design: a
        // released, file-less, non-downloading movie is Missing whether or not it
        // is monitored.
        assert_eq!(LibraryState::Missing, movie_state(false, false, true));
    }

    #[test]
    fn gated_file_less_movie_is_upcoming() {
        assert_eq!(LibraryState::Upcoming, movie_state(false, false, false));
    }

    #[test]
    fn a_missing_leaf_wants_a_file_and_an_available_one_a_better_copy_it_may_take() {
        let order = [QualityTier::WebDl2160p, QualityTier::BluRay1080p];
        let profile = QualityProfile {
            name: "4K".to_owned(),
            media_type: MediaType::Movies,
            allowed: order.iter().copied().collect(),
            preferred_order: order.to_vec(),
            upgrade_allowed: true,
            cutoff: QualityTier::WebDl2160p,
            language: ProfileLanguage::Any,
        };
        let better = profile
            .better_copy(QualityTier::BluRay1080p)
            .expect("a 4K copy is better than the held Blu-ray 1080p");
        assert_eq!(
            [
                Some(LeafWant::File),
                Some(LeafWant::File),
                Some(LeafWant::BetterCopy(better.clone())),
                None,
                None,
                None,
            ],
            [
                leaf_want(LibraryState::Missing, None),
                leaf_want(LibraryState::Missing, Some(better.clone())),
                leaf_want(LibraryState::Available, Some(better.clone())),
                leaf_want(LibraryState::Available, None),
                leaf_want(LibraryState::Downloading, Some(better)),
                leaf_want(LibraryState::Upcoming, None),
            ],
            "a missing leaf is searched for a file, an available one for the better copy it \
             may take, and nothing else is searched",
        );
    }

    #[test]
    fn movie_with_an_unknown_release_date_is_upcoming() {
        // Composed with the real opening rule so the fail-closed behaviour is
        // exercised end to end.
        let gate = ReleaseDates {
            cinema: None,
            digital: None,
            physical: None,
        }
        .is_open(at(1_000));
        assert!(
            !gate,
            "a movie with no known release date fails the gate closed"
        );
        assert_eq!(LibraryState::Upcoming, movie_state(false, false, gate));
    }

    #[test]
    fn file_less_movie_in_cinemas_is_missing() {
        let gate = ReleaseDates {
            cinema: Some(at(1_000)),
            digital: Some(at(9_000)),
            physical: None,
        }
        .is_open(at(2_000));
        assert_eq!(LibraryState::Missing, movie_state(false, false, gate));
    }

    #[test]
    fn file_less_movie_before_its_first_release_is_upcoming() {
        let gate = ReleaseDates {
            cinema: Some(at(3_000)),
            digital: Some(at(9_000)),
            physical: None,
        }
        .is_open(at(2_000));
        assert_eq!(LibraryState::Upcoming, movie_state(false, false, gate));
    }

    fn dated(secs: i64) -> EpisodeAiring {
        EpisodeAiring::Dated(at(secs))
    }

    fn undated(season_first_aired: Option<i64>) -> EpisodeAiring {
        EpisodeAiring::Undated {
            season_first_aired: season_first_aired.map(at),
        }
    }

    #[test]
    fn episode_with_a_file_is_available() {
        assert_eq!(
            LibraryState::Available,
            episode_state(true, false, dated(500), at(1_000)),
        );
    }

    #[test]
    fn episode_covered_by_an_in_flight_grab_is_downloading() {
        assert_eq!(
            LibraryState::Downloading,
            episode_state(false, true, dated(500), at(1_000)),
        );
    }

    #[test]
    fn unaired_episode_is_upcoming() {
        assert_eq!(
            LibraryState::Upcoming,
            episode_state(false, false, dated(2_000), at(1_000)),
        );
    }

    #[test]
    fn aired_file_less_episode_is_missing() {
        assert_eq!(
            LibraryState::Missing,
            episode_state(false, false, dated(500), at(1_000)),
        );
    }

    #[test]
    fn an_undated_episode_reads_missing_once_its_season_has_an_aired_episode() {
        assert_eq!(
            [
                LibraryState::Missing,
                LibraryState::Upcoming,
                LibraryState::Upcoming
            ],
            [
                episode_state(false, false, undated(Some(500)), at(1_000)),
                episode_state(false, false, undated(Some(2_000)), at(1_000)),
                episode_state(false, false, undated(None), at(1_000)),
            ],
        );
    }

    #[test]
    fn a_seasons_first_air_date_is_its_earliest_dated_episode() {
        let episode = |season_id, aired_at: Option<i64>| Episode {
            id: 0,
            series_id: 1,
            season_id,
            number: 1,
            absolute_number: None,
            title: None,
            aired_at: aired_at.map(at),
            monitored: true,
        };
        let dates = SeasonAirDates::from_episodes(&[
            episode(1, Some(700)),
            episode(1, None),
            episode(1, Some(300)),
            episode(2, None),
        ]);

        assert_eq!(
            [undated(Some(300)), dated(900), undated(None)],
            [
                dates.airing(1, None),
                dates.airing(1, Some(at(900))),
                dates.airing(2, None),
            ],
        );
    }

    #[test]
    fn an_episode_is_missing_from_the_later_of_its_airing_and_its_series_add() {
        assert_eq!(
            [at(500), at(900), at(900)],
            [
                dated(500).missing_since(at(100)),
                undated(Some(500)).missing_since(at(900)),
                undated(None).missing_since(at(900)),
            ],
        );
    }

    #[test]
    fn episode_is_wanted_when_monitored_file_less_and_aired() {
        assert!(episode_is_wanted(true, false, dated(500), at(1_000)));
    }

    #[test]
    fn unmonitored_episode_is_not_wanted() {
        assert!(!episode_is_wanted(false, false, dated(500), at(1_000)));
    }

    #[test]
    fn episode_with_a_file_is_not_wanted() {
        assert!(!episode_is_wanted(true, true, dated(500), at(1_000)));
    }

    #[test]
    fn unaired_episode_is_not_wanted() {
        assert!(!episode_is_wanted(true, false, dated(2_000), at(1_000)));
    }

    #[test]
    fn an_undated_episode_is_wanted_only_once_its_season_has_an_aired_episode() {
        assert_eq!(
            [true, false, false],
            [
                episode_is_wanted(true, false, undated(Some(500)), at(1_000)),
                episode_is_wanted(true, false, undated(Some(2_000)), at(1_000)),
                episode_is_wanted(true, false, undated(None), at(1_000)),
            ],
        );
    }

    #[test]
    fn a_monitored_missing_episode_is_exactly_a_wanted_one() {
        // The acquisition-status read says "the loop wants it" from a monitored
        // episode reading `missing`; the TV loop filters on `episode_is_wanted`.
        let now = at(1_000);
        for monitored in [false, true] {
            for has_file in [false, true] {
                for airing in [
                    undated(None),
                    undated(Some(500)),
                    undated(Some(2_000)),
                    dated(500),
                    dated(1_000),
                    dated(2_000),
                ] {
                    assert_eq!(
                        episode_is_wanted(monitored, has_file, airing, now),
                        monitored
                            && episode_state(has_file, false, airing, now) == LibraryState::Missing,
                        "monitored={monitored} has_file={has_file} airing={airing:?}",
                    );
                }
            }
        }
    }

    #[test]
    fn a_monitored_episode_accepts_an_import() {
        assert!(episode_accepts_import(true, false));
    }

    #[test]
    fn an_unmonitored_episode_its_grab_covered_accepts_an_import() {
        assert!(episode_accepts_import(false, true));
    }

    #[test]
    fn an_unmonitored_episode_no_grab_covered_refuses_an_import() {
        assert!(!episode_accepts_import(false, false));
    }

    #[test]
    fn track_with_a_file_is_available() {
        assert_eq!(TrackState::Available, track_state(true, None, false));
    }

    #[test]
    fn optional_track_with_a_file_is_available() {
        assert_eq!(
            TrackState::Available,
            track_state(true, Some(EditionExtra::Optional), false)
        );
    }

    #[test]
    fn file_less_track_of_a_downloading_album_is_downloading() {
        assert_eq!(TrackState::Downloading, track_state(false, None, true));
    }

    #[test]
    fn file_less_track_of_an_idle_album_is_missing() {
        assert_eq!(TrackState::Missing, track_state(false, None, false));
    }

    #[test]
    fn file_less_optional_track_is_optional_even_while_its_album_downloads() {
        assert_eq!(
            (TrackState::Optional, TrackState::Optional),
            (
                track_state(false, Some(EditionExtra::Optional), false),
                track_state(false, Some(EditionExtra::Optional), true),
            )
        );
    }

    #[test]
    fn file_less_re_wanted_track_is_missing() {
        assert_eq!(
            TrackState::Missing,
            track_state(false, Some(EditionExtra::Wanted), false)
        );
    }

    #[test]
    fn track_less_album_is_upcoming() {
        assert_eq!(
            LibraryState::Upcoming,
            album_state(Some(at(500)), at(1_000), false, false, false),
        );
    }

    #[test]
    fn track_less_album_is_upcoming_even_when_the_file_check_is_vacuously_true() {
        assert_eq!(
            LibraryState::Upcoming,
            album_state(Some(at(500)), at(1_000), false, true, false),
        );
    }

    #[test]
    fn future_released_album_is_upcoming() {
        assert_eq!(
            LibraryState::Upcoming,
            album_state(Some(at(2_000)), at(1_000), true, false, false),
        );
    }

    #[test]
    fn released_album_with_a_file_less_track_is_missing() {
        assert_eq!(
            LibraryState::Missing,
            album_state(Some(at(500)), at(1_000), true, false, false),
        );
    }

    #[test]
    fn album_with_every_track_filed_is_available() {
        assert_eq!(
            LibraryState::Available,
            album_state(Some(at(500)), at(1_000), true, true, false),
        );
    }

    #[test]
    fn released_album_with_an_in_flight_grab_is_downloading() {
        assert_eq!(
            LibraryState::Downloading,
            album_state(Some(at(500)), at(1_000), true, false, true),
        );
    }

    #[test]
    fn null_release_date_album_is_missing_not_upcoming() {
        // A NULL release date is not future — the album stays eligible, so a
        // released-shaped, file-less album reads missing (album_is_wanted parity).
        assert_eq!(
            LibraryState::Missing,
            album_state(None, at(1_000), true, false, false),
        );
    }

    #[test]
    fn fully_filed_album_is_available_even_with_an_in_flight_grab() {
        // Gate order: file-presence is decided before the grab check, so an
        // all-filed album reads available regardless of a lingering grab.
        assert_eq!(
            LibraryState::Available,
            album_state(Some(at(500)), at(1_000), true, true, true),
        );
    }

    #[test]
    fn a_season_is_complete_once_every_aired_episode_holds_a_file() {
        let now = at(1_000);
        let delivery = |episodes: &[(EpisodeAiring, bool)]| {
            let season = SeasonDelivery::from_episodes(episodes.iter().copied(), now);
            (
                season.has_aired(),
                season.is_complete(),
                season.is_partial(),
            )
        };
        assert_eq!(
            [
                (true, true, false),
                (true, false, true),
                (true, false, false),
                (false, false, false),
            ],
            [
                delivery(&[
                    (dated(100), true),
                    (dated(200), true),
                    (dated(2_000), false)
                ]),
                delivery(&[(dated(100), true), (dated(200), false)]),
                delivery(&[(dated(100), false)]),
                delivery(&[(dated(2_000), true)]),
            ],
            "an unaired episode, with a file or not, never counts toward a season's delivery",
        );
    }

    #[test]
    fn an_undated_episode_counts_once_its_season_has_aired() {
        let now = at(1_000);
        let undated = |season_first_aired| EpisodeAiring::Undated { season_first_aired };
        let season = SeasonDelivery::from_episodes(
            [(dated(100), true), (undated(Some(at(100))), false)],
            now,
        );
        assert_eq!(
            (false, true),
            (season.is_complete(), season.is_partial()),
            "an undated episode of an aired season is owed a file",
        );
        assert!(!SeasonDelivery::from_episodes([(undated(None), false)], now).has_aired());
    }

    #[test]
    fn seasons_together_add_up_and_keep_the_earliest_next_airing() {
        let now = at(1_000);
        let total: SeasonDelivery = [
            SeasonDelivery::from_episodes([(dated(100), true), (dated(3_000), false)], now),
            SeasonDelivery::from_episodes([(dated(200), true), (dated(2_000), false)], now),
        ]
        .into_iter()
        .sum();
        assert_eq!(
            (true, 2, 2, Some(at(2_000))),
            (
                total.is_complete(),
                total.ready(),
                total.aired(),
                total.next_airing()
            )
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn library_state_serializes_to_snake_case_discriminants() {
        for (variant, json) in [
            (LibraryState::Downloading, "\"downloading\""),
            (LibraryState::Missing, "\"missing\""),
            (LibraryState::Upcoming, "\"upcoming\""),
            (LibraryState::Available, "\"available\""),
        ] {
            assert_eq!(
                json,
                serde_json::to_string(&variant).expect("serialize library state"),
                "the {variant:?} wire discriminant is the snake_case name",
            );
            let back: LibraryState = serde_json::from_str(json).expect("deserialize library state");
            assert_eq!(variant, back);
        }
    }

    #[test]
    fn a_partly_filed_aired_season_falls_back_to_a_pack_from_its_second_empty_cycle() {
        use super::{LibraryState as S, takes_pack_fallback};
        let cases = [
            (1, vec![S::Available, S::Missing]),
            (2, vec![S::Available, S::Missing]),
            (3, vec![S::Missing, S::Missing]),
            (2, vec![S::Available, S::Missing, S::Upcoming]),
            (2, vec![S::Missing, S::Downloading]),
            (2, vec![S::Available, S::Available]),
            (2, vec![S::Missing]),
        ];
        assert_eq!(
            vec![false, true, true, false, false, false, false],
            cases
                .into_iter()
                .map(|(cycles, states)| takes_pack_fallback(cycles, states))
                .collect::<Vec<_>>(),
            "two empty cycles over an aired season with a missing episode, none downloading \
             and at least two monitored, and nothing else",
        );
    }

    fn started(number: u16) -> SeasonStart {
        SeasonStart {
            number,
            monitored: false,
            started: true,
        }
    }

    fn yet_to_start(number: u16, monitored: bool) -> SeasonStart {
        SeasonStart {
            number,
            monitored,
            started: false,
        }
    }

    fn named(monitored: bool, seasons: &[SeasonStart]) -> (bool, u32) {
        let switch = NewSeasons::of(monitored, seasons.iter().copied());
        (switch.monitored(), switch.number())
    }

    #[test]
    fn the_new_seasons_switch_names_the_first_season_yet_to_start_that_follows_it() {
        let seasons = [
            started(1),
            yet_to_start(4, true),
            yet_to_start(3, true),
            started(2),
        ];
        assert_eq!((true, 3), named(true, &seasons));
        let off = [started(1), yet_to_start(2, false), yet_to_start(3, false)];
        assert_eq!((false, 2), named(false, &off));
    }

    #[test]
    fn the_new_seasons_switch_names_the_next_number_when_every_listed_season_started() {
        assert_eq!(
            (true, 5),
            named(true, &[started(4), started(1), started(2)])
        );
        assert_eq!((true, 65_536), named(true, &[started(u16::MAX)]));
    }

    #[test]
    fn the_new_seasons_switch_names_season_one_with_no_season() {
        assert_eq!((false, 1), named(false, &[]));
    }

    #[test]
    fn the_new_seasons_switch_skips_a_listed_season_set_against_it() {
        let seasons = [started(4), yet_to_start(5, false)];
        assert_eq!((true, 6), named(true, &seasons));
        assert_eq!((false, 5), named(false, &seasons));
    }

    #[test]
    fn the_new_seasons_switch_never_names_the_specials() {
        assert_eq!((true, 1), named(true, &[yet_to_start(0, true)]));
        assert_eq!(
            (false, 2),
            named(false, &[yet_to_start(0, false), started(1)])
        );
    }

    #[test]
    fn takes_item_fill_needs_two_empty_cycles_a_missing_track_and_a_held_one_or_no_other_wanted() {
        use super::{TrackState as T, takes_item_fill};
        let cases = [
            (1, vec![T::Available, T::Missing]),
            (2, vec![T::Available, T::Missing]),
            (3, vec![T::Missing, T::Optional, T::Available, T::Missing]),
            (2, vec![T::Available, T::Optional]),
            (2, vec![T::Missing, T::Missing]),
            (2, vec![T::Available, T::Missing, T::Downloading]),
            (0, vec![]),
            (2, vec![T::Missing]),
            (1, vec![T::Missing]),
            (2, vec![T::Missing, T::Optional]),
            (2, vec![T::Downloading]),
            (2, vec![T::Optional]),
        ];
        assert_eq!(
            vec![
                false, true, true, false, false, false, false, true, false, true, false, false
            ],
            cases
                .into_iter()
                .map(|(cycles, tracks)| takes_item_fill(cycles, tracks))
                .collect::<Vec<_>>(),
            "two empty cycles over an album missing a wanted track, none downloading, that holds \
             a file or wants that track alone, and nothing else",
        );
    }
}
