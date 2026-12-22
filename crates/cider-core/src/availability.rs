use core::cmp::Ordering;

use jiff::{SignedDuration, Timestamp};

// TMDB lists no home date for many older films that have long been out at home.
const CINEMA_ONLY_AT_MOST: SignedDuration = SignedDuration::from_hours(24 * 365 * 3);

/// A movie's stored release dates, each when known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleaseDates {
    pub(crate) cinema: Option<Timestamp>,
    pub(crate) digital: Option<Timestamp>,
    pub(crate) physical: Option<Timestamp>,
}

impl ReleaseDates {
    /// When the movie's search opens, as of `now`: on its first release, the
    /// earliest of the three; [`SearchOpening::Undated`] while none is known.
    #[must_use]
    pub fn opening(self, now: Timestamp) -> SearchOpening {
        match self.days().min_by_key(|day| day.at) {
            Some(first) if first.at <= now => SearchOpening::Open,
            Some(first) => SearchOpening::On(first),
            None => SearchOpening::Undated,
        }
    }

    /// Whether the movie's search is open at `now`.
    #[must_use]
    pub fn is_open(self, now: Timestamp) -> bool {
        matches!(self.opening(now), SearchOpening::Open)
    }

    /// The movie's release days: its cinema release, then its first home
    /// release (the earlier of digital and physical), each when known.
    pub fn days(self) -> impl Iterator<Item = ReleaseDate> + use<> {
        self.cinema
            .map(|at| ReleaseDate {
                release: MovieRelease::Cinema,
                at,
            })
            .into_iter()
            .chain(self.first_home_release())
    }

    /// The first of the movie's release days still ahead at `now`.
    #[must_use]
    pub fn next_after(self, now: Timestamp) -> Option<ReleaseDate> {
        self.days()
            .filter(|day| day.at > now)
            .min_by_key(|day| day.at)
    }

    /// Whether a home release (digital or physical) has come out by `now`.
    #[must_use]
    pub fn home_release_out(self, now: Timestamp) -> bool {
        self.first_home_release().is_some_and(|home| home.at <= now)
    }

    /// The latest of the movie's release days that has come out by `now`.
    #[must_use]
    pub fn latest_out(self, now: Timestamp) -> Option<Timestamp> {
        self.days().map(|day| day.at).filter(|at| *at <= now).max()
    }

    /// Since when the movie is out in cinemas alone: its cinema date, once it
    /// has come out and while no home release has. `None` for a cinema date
    /// over three years old.
    #[must_use]
    pub fn only_in_cinemas_since(self, now: Timestamp) -> Option<Timestamp> {
        self.cinema.filter(|&since| {
            since <= now
                && now.duration_since(since) <= CINEMA_ONLY_AT_MOST
                && !self.home_release_out(now)
        })
    }

    fn first_home_release(self) -> Option<ReleaseDate> {
        match (self.digital, self.physical) {
            (Some(digital), Some(physical)) => Some(match digital.cmp(&physical) {
                Ordering::Less => (MovieRelease::Digital, digital),
                Ordering::Equal => (MovieRelease::DigitalAndPhysical, digital),
                Ordering::Greater => (MovieRelease::Physical, physical),
            }),
            (Some(digital), None) => Some((MovieRelease::Digital, digital)),
            (None, Some(physical)) => Some((MovieRelease::Physical, physical)),
            (None, None) => None,
        }
        .map(|(release, at)| ReleaseDate { release, at })
    }
}

/// A release a movie comes out with on a day of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MovieRelease {
    Cinema,
    Digital,
    Physical,
    /// Its digital and physical releases, out on the same day.
    DigitalAndPhysical,
}

/// A release of a movie and the day it comes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleaseDate {
    pub release: MovieRelease,
    pub at: Timestamp,
}

/// When a movie's search opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchOpening {
    Open,
    On(ReleaseDate),
    /// No release date is known, so the search stays shut.
    Undated,
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use jiff::Timestamp;

    use super::{MovieRelease, ReleaseDate, ReleaseDates, SearchOpening};

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_second(secs).expect("fixed timestamp is valid")
    }

    fn dates(cinemas: Option<i64>, digital: Option<i64>, physical: Option<i64>) -> ReleaseDates {
        ReleaseDates {
            cinema: cinemas.map(at),
            digital: digital.map(at),
            physical: physical.map(at),
        }
    }

    fn on(release: MovieRelease, secs: i64) -> SearchOpening {
        SearchOpening::On(ReleaseDate {
            release,
            at: at(secs),
        })
    }

    #[test]
    fn the_search_opens_on_the_earliest_release_date_of_each_shape() {
        let now = at(1_000);
        assert_eq!(
            [
                on(MovieRelease::Cinema, 2_000),
                on(MovieRelease::Digital, 1_500),
                on(MovieRelease::Physical, 3_000),
                on(MovieRelease::DigitalAndPhysical, 4_000),
                on(MovieRelease::Cinema, 2_000),
                SearchOpening::Undated,
            ],
            [
                dates(Some(2_000), None, None).opening(now),
                dates(Some(2_000), Some(1_500), Some(5_000)).opening(now),
                dates(None, None, Some(3_000)).opening(now),
                dates(None, Some(4_000), Some(4_000)).opening(now),
                dates(Some(2_000), Some(2_000), None).opening(now),
                dates(None, None, None).opening(now),
            ],
        );
    }

    #[test]
    fn the_search_is_open_once_the_first_release_has_come_out() {
        let now = at(1_000);
        assert_eq!(
            [true, true, true, false, false],
            [
                dates(Some(1_000), None, None).is_open(now),
                dates(Some(9_000), Some(500), None).is_open(now),
                dates(None, Some(9_000), Some(999)).is_open(now),
                dates(Some(1_001), Some(5_000), Some(6_000)).is_open(now),
                dates(None, None, None).is_open(Timestamp::MAX),
            ],
        );
    }

    #[test]
    fn a_digital_release_still_ahead_never_holds_a_movie_out_in_cinemas() {
        assert_eq!(
            SearchOpening::Open,
            dates(Some(100), Some(5_000), None).opening(at(1_000)),
        );
    }

    #[test]
    fn a_home_release_is_out_once_its_digital_or_physical_date_has_passed() {
        let now = at(1_000);
        assert_eq!(
            [false, false, false, true, true],
            [
                dates(None, None, None).home_release_out(now),
                dates(Some(100), None, None).home_release_out(now),
                dates(Some(100), Some(1_001), None).home_release_out(now),
                dates(Some(100), Some(1_000), None).home_release_out(now),
                dates(None, Some(5_000), Some(900)).home_release_out(now),
            ],
        );
    }

    #[test]
    fn the_latest_release_out_is_the_first_home_release_once_it_passed() {
        let now = at(1_000);
        assert_eq!(
            [
                None,
                Some(at(100)),
                Some(at(800)),
                Some(at(800)),
                Some(at(900))
            ],
            [
                dates(Some(1_001), None, None).latest_out(now),
                dates(Some(100), Some(1_001), None).latest_out(now),
                dates(Some(100), Some(800), Some(900)).latest_out(now),
                dates(None, Some(800), None).latest_out(now),
                dates(Some(900), Some(800), None).latest_out(now),
            ],
        );
    }

    #[test]
    fn the_next_release_is_the_first_day_still_ahead() {
        let now = at(1_000);
        let day = |release, secs| {
            Some(ReleaseDate {
                release,
                at: at(secs),
            })
        };
        assert_eq!(
            [
                day(MovieRelease::Cinema, 2_000),
                day(MovieRelease::Digital, 1_500),
                day(MovieRelease::Physical, 3_000),
                None,
                None,
            ],
            [
                dates(Some(2_000), Some(4_000), None).next_after(now),
                dates(Some(2_000), Some(1_500), None).next_after(now),
                dates(Some(100), None, Some(3_000)).next_after(now),
                dates(Some(1_000), Some(900), None).next_after(now),
                dates(None, None, None).next_after(now),
            ],
        );
    }

    #[test]
    fn a_movie_is_only_in_cinemas_from_its_cinema_day_until_a_home_release_is_out() {
        let now = at(1_000);
        let since = |cinemas, digital, physical| {
            dates(cinemas, digital, physical).only_in_cinemas_since(now)
        };
        assert_eq!(
            [
                (None, "the day before"),
                (Some(at(1_000)), "its cinema day"),
                (Some(at(100)), "a home date still ahead"),
                (None, "digital out"),
                (None, "physical out"),
                (None, "digital out before cinemas"),
                (None, "no cinema date"),
                (None, "no date"),
            ],
            [
                (since(Some(1_001), None, None), "the day before"),
                (since(Some(1_000), None, None), "its cinema day"),
                (
                    since(Some(100), Some(1_001), Some(2_000)),
                    "a home date still ahead"
                ),
                (since(Some(100), Some(1_000), None), "digital out"),
                (since(Some(100), Some(1_001), Some(900)), "physical out"),
                (
                    since(Some(900), Some(800), None),
                    "digital out before cinemas"
                ),
                (since(None, Some(2_000), None), "no cinema date"),
                (since(None, None, None), "no date"),
            ],
        );
    }

    #[test]
    fn an_old_movie_with_no_home_date_is_not_only_in_cinemas() {
        const THREE_YEARS_SECS: i64 = 1_095 * 86_400;
        let old = dates(Some(100), None, None);
        assert_eq!(
            [Some(at(100)), None],
            [
                old.only_in_cinemas_since(at(100 + THREE_YEARS_SECS)),
                old.only_in_cinemas_since(at(101 + THREE_YEARS_SECS)),
            ],
        );
    }

    #[test]
    fn release_days_are_the_cinema_release_and_the_first_home_release() {
        let day = |release, secs| ReleaseDate {
            release,
            at: at(secs),
        };
        let days = |cinemas, digital, physical| {
            dates(cinemas, digital, physical).days().collect::<Vec<_>>()
        };
        assert_eq!(
            [
                vec![
                    day(MovieRelease::Cinema, 100),
                    day(MovieRelease::Physical, 200)
                ],
                vec![day(MovieRelease::DigitalAndPhysical, 300)],
                vec![day(MovieRelease::Cinema, 100)],
                Vec::new(),
            ],
            [
                days(Some(100), Some(300), Some(200)),
                days(None, Some(300), Some(300)),
                days(Some(100), None, None),
                days(None, None, None),
            ],
        );
    }
}
