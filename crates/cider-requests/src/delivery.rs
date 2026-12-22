//! How far a series request has arrived.

use std::collections::BTreeMap;

use cider_core::{SPECIALS_SEASON_NUMBER, SeasonDelivery, SeasonPartial};

/// How far the seasons a series request asks for have arrived.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeriesRequestDelivery {
    episodes: SeasonDelivery,
    complete_seasons: u32,
}

impl SeriesRequestDelivery {
    /// The delivery of the seasons `partial` names, or of every regular season
    /// in `seasons` for a whole-series request; a requested season missing
    /// from `seasons` has nothing aired.
    #[must_use]
    pub fn new(partial: Option<&SeasonPartial>, seasons: &BTreeMap<u16, SeasonDelivery>) -> Self {
        let requested = || {
            seasons
                .iter()
                .filter(|&(&number, _season)| asks_for(partial, number))
                .map(|(_number, &season)| season)
        };
        Self {
            episodes: requested().sum(),
            complete_seasons: requested()
                .filter(|season| season.is_complete())
                .fold(0_u32, |count, _season| count.strict_add(1)),
        }
    }

    /// Whether the request is delivered: an episode of its seasons has aired,
    /// and every one that has aired holds a file.
    #[must_use]
    pub const fn is_delivered(self) -> bool {
        self.episodes.is_complete()
    }

    /// The episodes of the requested seasons, all together.
    #[must_use]
    pub const fn episodes(self) -> SeasonDelivery {
        self.episodes
    }

    /// How many requested seasons hold a file for each aired episode.
    #[must_use]
    pub const fn complete_seasons(self) -> u32 {
        self.complete_seasons
    }
}

/// Whether a request for `partial`'s seasons, or for the whole series when
/// `None`, asks for season `number`: a whole-series one never for the specials.
#[must_use]
pub fn asks_for(partial: Option<&SeasonPartial>, number: u16) -> bool {
    partial.map_or(number != SPECIALS_SEASON_NUMBER, |partial| {
        partial.season_numbers.contains(&number)
    })
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::collections::{BTreeMap, BTreeSet};

    use cider_core::{EpisodeAiring, SeasonDelivery, SeasonPartial};
    use cider_storage::test_util::at;
    use proptest::prelude::*;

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
            (false, 1),
            (delivery.is_delivered(), delivery.complete_seasons()),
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
            (false, 0, Some(at(2_000))),
            (
                delivery.is_delivered(),
                delivery.episodes().aired(),
                delivery.episodes().next_airing()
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

    #[test]
    fn a_request_counts_the_ready_and_aired_episodes_of_its_seasons_only() {
        let seasons = BTreeMap::from([
            (0, season(&[(100, true)])),
            (1, season(&[(100, true), (200, false), (300, true)])),
            (2, season(&[(400, true), (2_000, false)])),
            (3, season(&[(500, false)])),
        ]);
        let counts = |partial: Option<&SeasonPartial>| {
            let episodes = SeriesRequestDelivery::new(partial, &seasons).episodes();
            (episodes.ready(), episodes.aired(), episodes.next_airing())
        };
        assert_eq!(
            [
                (3, 5, Some(at(2_000))),
                (2, 3, None),
                (2, 2, Some(at(2_000))),
            ],
            [
                counts(None),
                counts(Some(&partial(&[1]))),
                counts(Some(&partial(&[0, 2]))),
            ],
            "the whole series without the specials, season 1, then the specials and season 2",
        );
    }

    proptest! {
        #[test]
        fn a_request_is_delivered_once_a_season_aired_and_every_aired_one_is_complete(
            shapes in prop::collection::vec(
                prop::collection::vec((0_i64..2_000, any::<bool>()), 0..5),
                0..5,
            ),
        ) {
            let seasons: BTreeMap<u16, SeasonDelivery> = (1_u16..)
                .zip(&shapes)
                .map(|(number, episodes)| (number, season(episodes)))
                .collect();
            let aired: Vec<&SeasonDelivery> =
                seasons.values().filter(|season| season.has_aired()).collect();
            prop_assert_eq!(
                !aired.is_empty() && aired.iter().all(|season| season.is_complete()),
                SeriesRequestDelivery::new(None, &seasons).is_delivered()
            );
        }
    }
}
