#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use jiff::Timestamp;

use super::{
    EpisodeAiring, LeafWant, LibraryState, MonitoredChild, NewSeasons, SeasonAirDates,
    SeasonDelivery, SeasonStart, TrackState, album_state, episode_accepts_import,
    episode_is_wanted, episode_state, leaf_want, movie_state, rollup, track_state,
};
use crate::{
    EditionExtra, Episode, MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseDates,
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
    let season =
        SeasonDelivery::from_episodes([(dated(100), true), (undated(Some(at(100))), false)], now);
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
