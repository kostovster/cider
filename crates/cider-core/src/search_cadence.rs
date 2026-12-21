use jiff::{SignedDuration, Timestamp};

/// 24 hours: an absolute day, not a calendar day.
pub const DAY: SignedDuration = SignedDuration::from_hours(24);

const DAILY_AFTER: SignedDuration = SignedDuration::from_hours(24 * 30);

/// Which interval an item is searched again on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchTier {
    /// The base interval: the item has been missing for less than 30 days.
    Regular,
    /// Once a day: the item has been missing for 30 days or more, or is
    /// sought for a better copy.
    Daily,
}

/// When the automatic search next searches an item, and on which tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NextSearch {
    /// The earliest instant the item is due.
    pub at: Timestamp,
    /// The tier that instant comes from.
    pub tier: SearchTier,
}

/// How long a search owed at once stays owed, and over how long
/// [`MAX_RETRIES_AT_ONCE`] counts.
pub const RETRY_WINDOW: SignedDuration = DAY;

/// How many searches at once an item is owed within [`RETRY_WINDOW`].
pub const MAX_RETRIES_AT_ONCE: u32 = 7;

/// The search at once an item's newest dead Usenet post asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryAtOnce {
    /// When the download of the dead post ended.
    pub asked_at: Timestamp,
    /// When the automatic search last searched the item; `None` when it never
    /// did.
    pub last_search_at: Option<Timestamp>,
}

impl RetryAtOnce {
    /// Whether the item is still owed that search as of `now`: not once a
    /// search ran after it was asked for, nor once [`RETRY_WINDOW`] has passed.
    #[must_use]
    pub fn is_owed(self, now: Timestamp) -> bool {
        // A stamp in the second the download ended is the search that grabbed it.
        now.duration_since(self.asked_at) < RETRY_WINDOW
            && self.last_search_at.is_none_or(|last| last <= self.asked_at)
    }
}

/// Why the automatic search visits a movie, series or artist, or searches for
/// items of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchTurn {
    /// A re-search interval has passed.
    Scheduled,
    /// Only a search owed at once asks for it.
    OutOfTurn,
}

/// What the automatic search looks for in an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sought {
    /// A file, for an item holding none and missing since `since`.
    Missing { since: Timestamp },
    /// A copy better than the file the item holds.
    BetterCopy,
}

/// One item as the cadence reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchedItem {
    /// When the automatic search last searched the item; `None` when it never
    /// did.
    pub last_search_at: Option<Timestamp>,
    /// What the search looks for in the item.
    pub sought: Sought,
    /// Whether the item is owed a search at once, whatever its tier.
    pub owes_retry: bool,
}

/// When an item became missing: the later of when it came out and when it
/// joined the library; the day it was added when its release date is unknown.
#[must_use]
pub fn missing_since(came_out: Option<Timestamp>, added_at: Timestamp) -> Timestamp {
    came_out.map_or(added_at, |came_out| came_out.max(added_at))
}

/// The re-search cadence over a base interval.
///
/// A missing item is searched every `base` until it has been missing for 30
/// days, then once a day (or every `base`, when longer); an item sought for a
/// better copy is searched on that daily gap from its first search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchCadence {
    base: SignedDuration,
}

impl SearchCadence {
    #[must_use]
    pub const fn new(base: SignedDuration) -> Self {
        Self { base }
    }

    #[must_use]
    pub const fn base(self) -> SignedDuration {
        self.base
    }

    /// When `item` is next searched, as of `now`: no later than `now` when it
    /// was never searched or is owed a search at once. The tier is daily for
    /// an item sought for a better copy, and for a missing one once the base
    /// interval's next search falls 30 days or more after it went missing. An
    /// instant past [`Timestamp::MAX`] counts as later than every instant.
    #[must_use]
    pub fn next_search(self, item: SearchedItem, now: Timestamp) -> NextSearch {
        let scheduled = self.scheduled(item, now);
        if item.owes_retry {
            NextSearch {
                at: scheduled.at.min(now),
                ..scheduled
            }
        } else {
            scheduled
        }
    }

    fn scheduled(self, item: SearchedItem, now: Timestamp) -> NextSearch {
        let next_after = |gap| {
            item.last_search_at
                .map_or(now, |last| last.checked_add(gap).unwrap_or(Timestamp::MAX))
        };
        let daily = || NextSearch {
            at: next_after(self.base.max(DAY)),
            tier: SearchTier::Daily,
        };
        match item.sought {
            Sought::Missing { since } => {
                let regular = next_after(self.base);
                let daily_from = since.checked_add(DAILY_AFTER).ok();
                if daily_from.is_none_or(|daily_from| regular < daily_from) {
                    NextSearch {
                        at: regular,
                        tier: SearchTier::Regular,
                    }
                } else {
                    daily()
                }
            }
            Sought::BetterCopy => daily(),
        }
    }

    /// Why the automatic search takes up `items`, which one search covers
    /// together, on `visit` as of `now`: scheduled when the visit is and the
    /// interval of any of them has passed, else out of turn when every one of
    /// them is owed a search at once, else `None`.
    #[must_use]
    pub fn takes_up(
        self,
        items: &[SearchedItem],
        visit: SearchTurn,
        now: Timestamp,
    ) -> Option<SearchTurn> {
        let interval_passed = || {
            items
                .iter()
                .any(|item| self.scheduled(*item, now).at <= now)
        };
        // One owed item alone takes up no wider search: it would stamp the
        // others, which would then wait out an interval they had not reached.
        let all_owed = || !items.is_empty() && items.iter().all(|item| item.owes_retry);
        if visit == SearchTurn::Scheduled && interval_passed() {
            Some(SearchTurn::Scheduled)
        } else {
            all_owed().then_some(SearchTurn::OutOfTurn)
        }
    }
}

#[cfg(test)]
mod tests {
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
}
