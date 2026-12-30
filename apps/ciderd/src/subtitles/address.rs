//! The two addresses subtitles need, the models' and TMDB's, and how long all
//! work waits for one that does not answer.

use std::time::Duration;

use tokio::time::Instant;

const FIRST_WAITS: [Duration; 4] = [
    Duration::from_mins(1),
    Duration::from_mins(2),
    Duration::from_mins(4),
    Duration::from_mins(8),
];
const EVERY_LATER_WAIT: Duration = Duration::from_mins(15);

// Three minutes of waiting lie between them, longer than a model takes to load.
const A_TITLE_S_OWN: u32 = 3;

/// What is known of both addresses since they were last saved or cider started.
#[derive(Debug, Default)]
pub struct Addresses {
    models: Silence,
    tmdb: Silence,
    drew_the_last: Option<Drew>,
}

/// What a request the models did not answer tells beside the ones before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unanswered {
    /// They answered until now, or were never asked.
    First,
    Again,
    /// One title drew this failure and at least the two before it, so the fault
    /// may be the title's.
    ByOneTitle,
}

impl Addresses {
    /// What is left at `now` of the longer wait; `None` when neither address is
    /// waited for.
    pub fn wait_left(&self, now: Instant) -> Option<Duration> {
        self.models.left(now).max(self.tmdb.left(now))
    }

    /// Note that the models did not answer at `now` when asked for `title`.
    pub fn models_failed(&mut self, title: i64, now: Instant) -> Unanswered {
        let in_a_row = match self.drew_the_last {
            Some(drew) if drew.title == title => drew.in_a_row.saturating_add(1),
            Some(_) | None => 1,
        };
        self.drew_the_last = Some(Drew { title, in_a_row });
        let is_first = self.models.lasts(now);
        if A_TITLE_S_OWN <= in_a_row {
            Unanswered::ByOneTitle
        } else if is_first {
            Unanswered::First
        } else {
            Unanswered::Again
        }
    }

    /// Note that the models answered; whether they had not before.
    pub fn models_answered(&mut self) -> bool {
        self.drew_the_last = None;
        self.models.ends()
    }

    /// Note that TMDB did not answer at `now`; whether it had before.
    pub fn tmdb_failed(&mut self, now: Instant) -> bool {
        self.tmdb.lasts(now)
    }

    /// Note that TMDB answered; whether it had not before.
    pub fn tmdb_answered(&mut self) -> bool {
        self.tmdb.ends()
    }
}

// The title that drew the models' last failure, and how many in a row.
#[derive(Debug, Clone, Copy)]
struct Drew {
    title: i64,
    in_a_row: u32,
}

#[derive(Debug, Default)]
struct Silence {
    failures: usize,
    until: Option<Instant>,
}

impl Silence {
    fn left(&self, now: Instant) -> Option<Duration> {
        self.until
            .and_then(|until| until.checked_duration_since(now))
            .filter(|left| !left.is_zero())
    }

    // Whether it began with this failure.
    fn lasts(&mut self, now: Instant) -> bool {
        let wait = FIRST_WAITS
            .get(self.failures)
            .copied()
            .unwrap_or(EVERY_LATER_WAIT);
        self.until = Some(now + wait);
        self.failures += 1;
        self.failures == 1
    }

    // Whether there was one.
    fn ends(&mut self) -> bool {
        std::mem::take(self).until.is_some()
    }
}

#[cfg(test)]
mod test {
    use std::time::Duration;

    use tokio::time::Instant;

    use super::{Addresses, Unanswered};

    const HARBOR_LIGHTS: i64 = 1;
    const PAPER_LANTERNS: i64 = 2;

    #[test]
    fn a_wait_grows_from_a_minute_to_fifteen_and_starts_anew_after_an_answer() {
        let mut addresses = Addresses::default();
        let now = Instant::now();
        let mut minutes = Vec::new();
        for title in 0..6 {
            addresses.models_failed(title, now);
            minutes.push(minutes_left(&addresses, now));
        }

        assert_eq!([1, 2, 4, 8, 15, 15].map(Some).to_vec(), minutes);
        assert_eq!(
            None,
            minutes_left(&addresses, now + Duration::from_mins(15)),
            "a wait ends at its time",
        );
        assert_eq!(
            (true, false),
            (addresses.models_answered(), addresses.models_answered()),
            "only the first answer ends a silence",
        );
        assert_eq!(None, minutes_left(&addresses, now));
        assert_eq!(
            Unanswered::First,
            addresses.models_failed(HARBOR_LIGHTS, now)
        );
        assert_eq!(Some(1), minutes_left(&addresses, now));
    }

    #[test]
    fn the_longer_of_two_waits_counts() {
        let mut addresses = Addresses::default();
        let now = Instant::now();

        assert_eq!(
            (true, false),
            (addresses.tmdb_failed(now), addresses.tmdb_failed(now))
        );
        addresses.models_failed(HARBOR_LIGHTS, now);
        assert_eq!(Some(2), minutes_left(&addresses, now));

        assert!(addresses.tmdb_answered(), "TMDB was silent");
        assert_eq!(Some(1), minutes_left(&addresses, now));
    }

    #[test]
    fn three_failures_of_one_title_ask_for_a_sample() {
        let mut addresses = Addresses::default();
        let now = Instant::now();

        assert_eq!(
            [
                Unanswered::First,
                Unanswered::Again,
                Unanswered::ByOneTitle,
                Unanswered::ByOneTitle,
            ],
            [(); 4].map(|()| addresses.models_failed(HARBOR_LIGHTS, now)),
        );

        addresses.models_answered();
        assert_eq!(
            Unanswered::First,
            addresses.models_failed(HARBOR_LIGHTS, now),
            "an answer in between ends the row",
        );
    }

    #[test]
    fn failures_of_different_titles_are_the_address_s() {
        let mut addresses = Addresses::default();
        let now = Instant::now();

        assert_eq!(
            [
                Unanswered::First,
                Unanswered::Again,
                Unanswered::Again,
                Unanswered::Again,
            ],
            [HARBOR_LIGHTS, HARBOR_LIGHTS, PAPER_LANTERNS, HARBOR_LIGHTS]
                .map(|title| addresses.models_failed(title, now)),
        );
    }

    fn minutes_left(addresses: &Addresses, now: Instant) -> Option<u64> {
        addresses
            .wait_left(now)
            .map(|left| left.as_secs().div_ceil(60))
    }
}
