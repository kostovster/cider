//! How far a series request has arrived.

use std::collections::BTreeMap;

use cider_core::{SPECIALS_SEASON_NUMBER, SeasonDelivery, SeasonPartial};
use jiff::Timestamp;

/// How far the seasons a series request asks for have arrived.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeriesRequestDelivery {
    requested: u32,
    aired: u32,
    complete: u32,
    next_airing: Option<Timestamp>,
}

impl SeriesRequestDelivery {
    /// The delivery of the seasons `partial` names, or of every regular season
    /// in `seasons` for a whole-series request; a requested season missing
    /// from `seasons` has nothing aired.
    #[must_use]
    pub fn new(partial: Option<&SeasonPartial>, seasons: &BTreeMap<u16, SeasonDelivery>) -> Self {
        let requested: Vec<SeasonDelivery> = partial.map_or_else(
            || {
                seasons
                    .iter()
                    .filter(|(number, _)| **number != SPECIALS_SEASON_NUMBER)
                    .map(|(_, season)| *season)
                    .collect()
            },
            |partial| {
                partial
                    .season_numbers
                    .iter()
                    .map(|number| seasons.get(number).copied().unwrap_or_default())
                    .collect()
            },
        );
        let count = |keep: fn(&SeasonDelivery) -> bool| {
            requested
                .iter()
                .filter(|season| keep(season))
                .fold(0_u32, |count, _season| count.strict_add(1))
        };
        Self {
            requested: count(|_season| true),
            aired: count(|season| season.has_aired()),
            complete: count(|season| season.is_complete()),
            next_airing: requested
                .iter()
                .copied()
                .sum::<SeasonDelivery>()
                .next_airing(),
        }
    }

    /// Whether the request is delivered: a requested season has aired, and
    /// every requested season that has aired holds a file for each aired
    /// episode.
    #[must_use]
    pub const fn is_delivered(self) -> bool {
        0 < self.aired && self.complete == self.aired
    }

    /// How many seasons the request asks for.
    #[must_use]
    pub const fn requested(self) -> u32 {
        self.requested
    }

    /// How many requested seasons hold a file for each aired episode.
    #[must_use]
    pub const fn complete(self) -> u32 {
        self.complete
    }

    /// Whether any requested season has an aired episode.
    #[must_use]
    pub const fn has_aired(self) -> bool {
        0 < self.aired
    }

    /// When the next episode of a requested season airs; `None` when none is
    /// dated to air later.
    #[must_use]
    pub const fn next_airing(self) -> Option<Timestamp> {
        self.next_airing
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::collections::{BTreeMap, BTreeSet};

    use cider_core::{EpisodeAiring, SeasonDelivery, SeasonPartial};
    use cider_storage::test_util::at;

    use super::SeriesRequestDelivery;

    // A season of episodes aired at `aired` (seconds), each with a file or not,
    // read at 1 000.
    fn season(episodes: &[(i64, bool)]) -> SeasonDelivery {
        SeasonDelivery::from_episodes(
            episodes
                .iter()
                .map(|&(aired, has_file)| (EpisodeAiring::Dated(at(aired)), has_file)),
            at(1_000),
        )
    }

    fn partial(seasons: &[u16]) -> SeasonPartial {
        SeasonPartial {
            season_numbers: seasons.iter().copied().collect::<BTreeSet<u16>>(),
        }
    }

    #[test]
    fn a_whole_series_request_waits_for_every_aired_regular_episode_but_never_specials() {
        let seasons = BTreeMap::from([
            (0, season(&[(100, false)])),
            (1, season(&[(100, true), (200, true)])),
            (2, season(&[(300, true), (400, false)])),
        ]);
        let delivery = SeriesRequestDelivery::new(None, &seasons);
        assert_eq!(
            (false, 2, 1),
            (
                delivery.is_delivered(),
                delivery.requested(),
                delivery.complete()
            ),
        );
        let seasons = BTreeMap::from([
            (0, season(&[(100, false)])),
            (1, season(&[(100, true), (200, true)])),
            (2, season(&[(300, true), (2_000, false)])),
        ]);
        assert!(
            SeriesRequestDelivery::new(None, &seasons).is_delivered(),
            "an unaired episode and the Specials never hold a request open",
        );
    }

    #[test]
    fn a_request_whose_seasons_have_not_aired_stays_open() {
        let seasons = BTreeMap::from([(1, season(&[(100, true)])), (2, season(&[(2_000, false)]))]);
        let delivery = SeriesRequestDelivery::new(Some(&partial(&[2])), &seasons);
        assert_eq!(
            (false, false, Some(at(2_000))),
            (
                delivery.is_delivered(),
                delivery.has_aired(),
                delivery.next_airing()
            ),
        );
        assert!(
            !SeriesRequestDelivery::new(Some(&partial(&[5])), &seasons).is_delivered(),
            "a requested season the library does not list has nothing aired",
        );
    }

    #[test]
    fn a_season_request_is_delivered_once_its_aired_seasons_are() {
        let seasons = BTreeMap::from([
            (1, season(&[(100, false)])),
            (2, season(&[(100, true), (200, true)])),
            (3, season(&[(2_000, false)])),
        ]);
        assert!(
            SeriesRequestDelivery::new(Some(&partial(&[2, 3])), &seasons).is_delivered(),
            "season 2 is complete and season 3 has not aired; season 1 was not asked for",
        );
    }
}
