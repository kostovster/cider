#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use jiff::{SignedDuration, Timestamp};

use crate::{Movie, TmdbId};

use super::{
    NextSearch, RetryAtOnce, SearchCadence, SearchTier, SearchTurn, SearchedItem, Sought,
    missing_since,
};

const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;

fn at(secs: i64) -> Timestamp {
    Timestamp::from_second(secs).expect("fixed timestamp is valid")
}

fn cadence() -> SearchCadence {
    SearchCadence::new(SignedDuration::from_hours(4))
}

fn item(last_search_at: Option<i64>, missing_since: i64) -> SearchedItem {
    SearchedItem {
        last_search_at: last_search_at.map(at),
        sought: Sought::Missing {
            since: at(missing_since),
        },
        owes_retry: false,
    }
}

#[test]
fn an_item_owed_a_retry_is_due_now_on_either_tier() {
    let owed = |last, since| SearchedItem {
        owes_retry: true,
        ..item(Some(last), since)
    };
    assert_eq!(
        [
            NextSearch {
                at: at(40 * DAY + HOUR),
                tier: SearchTier::Regular,
            },
            NextSearch {
                at: at(40 * DAY + HOUR),
                tier: SearchTier::Daily,
            },
            NextSearch {
                at: at(39 * DAY),
                tier: SearchTier::Daily,
            },
        ],
        [
            cadence().next_search(owed(40 * DAY, 20 * DAY), at(40 * DAY + HOUR)),
            cadence().next_search(owed(40 * DAY, 0), at(40 * DAY + HOUR)),
            cadence().next_search(owed(38 * DAY, 0), at(40 * DAY + HOUR)),
        ],
        "the third was overdue before the retry, and stays so",
    );
}

#[test]
fn a_retry_is_owed_until_the_next_search_and_for_a_day_at_most() {
    let retry = |last_search_at: Option<i64>| RetryAtOnce {
        asked_at: at(10 * DAY),
        last_search_at: last_search_at.map(at),
    };
    assert_eq!(
        [true, true, true, false, false],
        [
            retry(None).is_owed(at(10 * DAY + HOUR)),
            retry(Some(10 * DAY - HOUR)).is_owed(at(11 * DAY - 1)),
            retry(Some(10 * DAY)).is_owed(at(10 * DAY)),
            retry(Some(10 * DAY + 1)).is_owed(at(10 * DAY + HOUR)),
            retry(Some(10 * DAY - HOUR)).is_owed(at(11 * DAY)),
        ],
    );
}

#[test]
fn an_item_missing_for_less_than_thirty_days_is_searched_every_base_interval() {
    assert_eq!(
        NextSearch {
            at: at(10 * DAY + 4 * HOUR),
            tier: SearchTier::Regular,
        },
        cadence().next_search(item(Some(10 * DAY), 0), at(10 * DAY + HOUR)),
    );
}

#[test]
fn an_item_missing_for_thirty_days_is_searched_daily() {
    assert_eq!(
        [
            NextSearch {
                at: at(30 * DAY - HOUR),
                tier: SearchTier::Regular,
            },
            NextSearch {
                at: at(31 * DAY - 4 * HOUR),
                tier: SearchTier::Daily,
            },
        ],
        [
            cadence().next_search(item(Some(30 * DAY - 5 * HOUR), 0), at(30 * DAY)),
            cadence().next_search(item(Some(30 * DAY - 4 * HOUR), 0), at(30 * DAY)),
        ],
        "the base interval's next search falls short of day 30, then reaches it",
    );
}

#[test]
fn an_item_never_searched_is_due_now_on_its_tier() {
    assert_eq!(
        [
            NextSearch {
                at: at(40 * DAY),
                tier: SearchTier::Regular,
            },
            NextSearch {
                at: at(40 * DAY),
                tier: SearchTier::Daily,
            },
        ],
        [
            cadence().next_search(item(None, 20 * DAY), at(40 * DAY)),
            cadence().next_search(item(None, 0), at(40 * DAY)),
        ],
    );
}

#[test]
fn an_item_sought_for_a_better_copy_is_searched_once_a_day_from_its_first_search() {
    let better = |last_search_at: Option<i64>| SearchedItem {
        last_search_at: last_search_at.map(at),
        sought: Sought::BetterCopy,
        owes_retry: false,
    };
    assert_eq!(
        [
            NextSearch {
                at: at(41 * DAY),
                tier: SearchTier::Daily,
            },
            NextSearch {
                at: at(40 * DAY + 2 * HOUR),
                tier: SearchTier::Daily,
            },
        ],
        [
            cadence().next_search(better(Some(40 * DAY)), at(40 * DAY + 2 * HOUR)),
            cadence().next_search(better(None), at(40 * DAY + 2 * HOUR)),
        ],
        "a better copy is sought a day after its last search, and now when never sought",
    );
}

#[test]
fn a_base_interval_longer_than_a_day_stays_the_daily_gap() {
    assert_eq!(
        at(40 * DAY + 2 * DAY),
        SearchCadence::new(SignedDuration::from_hours(24 * 2))
            .next_search(item(Some(40 * DAY), 0), at(40 * DAY))
            .at,
    );
}

#[test]
fn an_item_is_due_once_its_next_search_has_come() {
    let searched = [item(Some(40 * DAY), 0)];
    let takes_up = |now| cadence().takes_up(&searched, SearchTurn::Scheduled, at(now));
    assert_eq!(
        (None, Some(SearchTurn::Scheduled)),
        (takes_up(40 * DAY + 5 * HOUR), takes_up(41 * DAY)),
    );
}

#[test]
fn a_search_of_several_items_is_taken_up_out_of_turn_only_when_each_is_owed_one() {
    const SCHEDULED: Option<SearchTurn> = Some(SearchTurn::Scheduled);
    const OUT_OF_TURN: Option<SearchTurn> = Some(SearchTurn::OutOfTurn);
    let now = 40 * DAY + 5 * HOUR;
    let waiting = item(Some(40 * DAY), 0);
    let due = item(Some(39 * DAY), 0);
    let owed = SearchedItem {
        owes_retry: true,
        ..waiting
    };
    let on = |visit, items: &[SearchedItem]| cadence().takes_up(items, visit, at(now));
    assert_eq!(
        [
            [None, SCHEDULED, SCHEDULED, None, OUT_OF_TURN],
            [None, None, None, None, OUT_OF_TURN],
        ],
        [SearchTurn::Scheduled, SearchTurn::OutOfTurn].map(|visit| {
            [
                on(visit, &[waiting]),
                on(visit, &[waiting, due]),
                on(visit, &[owed, due]),
                on(visit, &[owed, waiting]),
                on(visit, &[owed, owed]),
            ]
        }),
    );
}

#[test]
fn a_next_search_past_the_last_instant_is_never_due() {
    let cadence = SearchCadence::new(SignedDuration::from_secs(i64::MAX));
    let searched = item(Some(40 * DAY), 0);
    assert_eq!(
        (Timestamp::MAX, None),
        (
            cadence.next_search(searched, at(41 * DAY)).at,
            cadence.takes_up(&[searched], SearchTurn::Scheduled, at(41 * DAY)),
        ),
    );
}

#[test]
fn an_item_missing_since_the_last_month_of_the_range_stays_on_the_regular_tier() {
    let missing_since = Timestamp::MAX - SignedDuration::from_hours(24);
    assert_eq!(
        NextSearch {
            at: at(40 * DAY + 4 * HOUR),
            tier: SearchTier::Regular,
        },
        cadence().next_search(
            SearchedItem {
                last_search_at: Some(at(40 * DAY)),
                sought: Sought::Missing {
                    since: missing_since,
                },
                owes_retry: false,
            },
            at(40 * DAY),
        ),
    );
}

#[test]
fn an_item_is_missing_from_the_later_of_its_release_and_its_add() {
    assert_eq!(
        [at(500), at(900), at(900)],
        [
            missing_since(Some(at(500)), at(100)),
            missing_since(Some(at(500)), at(900)),
            missing_since(None, at(900)),
        ],
    );
}

#[test]
fn a_digital_release_dated_9999_12_30_does_not_panic_the_search_cadence() {
    let digital: Timestamp = "9999-12-30T00:00:00.000Z".parse().expect("jiff reads it");
    let now: Timestamp = "2026-11-17T00:00:00Z"
        .parse()
        .expect("the fixed now parses");
    let movie = Movie {
        digital_release_at: Some(digital),
        ..movie(now)
    };
    let item = SearchedItem {
        last_search_at: movie.last_search_at,
        sought: Sought::Missing {
            since: movie.missing_since(now),
        },
        owes_retry: false,
    };
    let outcome = std::panic::catch_unwind(|| {
        SearchCadence::new(SignedDuration::from_hours(4)).next_search(item, now)
    });
    assert!(
        outcome.is_ok(),
        "the search cadence answers for a movie whose digital release is 9999-12-30",
    );
}

#[test]
fn a_movie_is_missing_again_from_its_first_home_release_once_it_came_out() {
    let movie = Movie {
        in_cinemas_at: Some(at(10 * DAY)),
        digital_release_at: Some(at(50 * DAY)),
        physical_release_at: Some(at(70 * DAY)),
        ..movie(at(0))
    };
    assert_eq!(
        [at(0), at(10 * DAY), at(50 * DAY), at(50 * DAY)],
        [
            movie.missing_since(at(9 * DAY)),
            movie.missing_since(at(49 * DAY)),
            movie.missing_since(at(50 * DAY)),
            movie.missing_since(at(80 * DAY)),
        ],
    );
}

#[test]
fn a_movie_added_after_its_releases_is_missing_from_its_add() {
    let movie = Movie {
        in_cinemas_at: Some(at(10 * DAY)),
        digital_release_at: Some(at(50 * DAY)),
        ..movie(at(60 * DAY))
    };
    assert_eq!(at(60 * DAY), movie.missing_since(at(90 * DAY)));
}

fn movie(added_at: Timestamp) -> Movie {
    Movie {
        id: 1,
        tmdb_id: TmdbId::try_from(550_i64).expect("550 is a valid TMDB id"),
        imdb_id: None,
        title: "x".to_owned(),
        original_title: None,
        original_language: None,
        year: None,
        runtime_minutes: None,
        overview: None,
        genres: Vec::new(),
        poster_url: None,
        backdrop_url: None,
        monitored: true,
        root_folder_id: 1,
        quality_profile_id: 1,
        in_cinemas_at: None,
        digital_release_at: None,
        physical_release_at: None,
        added_at,
        last_search_at: None,
    }
}
