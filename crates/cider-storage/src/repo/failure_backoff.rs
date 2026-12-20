//! Shared shape for the automatic acquisition loop's per-target consecutive-
//! failure backoff.
//!
//! A chronically-failing child target (an episode / movie / album whose every
//! grab stalls or vanishes) is otherwise re-grabbed every scope cadence forever.

use cider_core::{EpisodeHistoryKind, MovieHistoryKind, TrackHistoryKind};
use jiff::{SignedDuration, Timestamp};

use super::convert;
use crate::error::StorageError;

// A streak ends at the newest row that gave the title the file it wanted. A
// track's `Upgraded` row replaces a file the track already held with a better
// copy, so it fills nothing its album wants and the album's streak runs on.
pub(super) const MOVIE_STREAK_ENDS: [MovieHistoryKind; 2] =
    [MovieHistoryKind::Imported, MovieHistoryKind::Upgraded];
pub(super) const EPISODE_STREAK_ENDS: [EpisodeHistoryKind; 2] =
    [EpisodeHistoryKind::Imported, EpisodeHistoryKind::Upgraded];
pub(super) const TRACK_STREAK_END: TrackHistoryKind = TrackHistoryKind::Imported;

#[derive(Debug, sqlx::FromRow)]
pub(super) struct StoredStreak {
    #[sqlx(rename = "streak")]
    pub(super) count: u32,
    #[sqlx(rename = "streak_last")]
    pub(super) last_failed_at: Option<i64>,
}

// Named constants, not a config key — the damper is intentionally not operator-tunable.
const BACKOFF_BASE: SignedDuration = SignedDuration::from_hours(4);
const BACKOFF_CAP: SignedDuration = SignedDuration::from_hours(48);

// Doubles structurally from the base and stops at the cap, so the base↔cap relationship needs no derived guard constant and the multiply cannot overflow — the loop exits at the cap before the window can grow past one doubling beyond it.
fn backoff_window(consecutive_failures: u32) -> SignedDuration {
    debug_assert!(
        consecutive_failures >= 1,
        "backoff_window is defined for n >= 1; the caller returns early on a zero streak",
    );
    let mut window = BACKOFF_BASE;
    for _ in 1..consecutive_failures {
        if window >= BACKOFF_CAP {
            return BACKOFF_CAP;
        }
        window *= 2;
    }
    window.min(BACKOFF_CAP)
}

/// A library child's consecutive import/grab failures since its last successful
/// import, paired with the most recent failure's timestamp.
///
/// The invariant `count == 0 ⇔ last_failed_at == None` holds by construction:
/// the fields are private and the only constructors are [`Self::none`] (no
/// failure — no backoff), [`Self::since`] (a non-zero streak, which requires a
/// timestamp), and [`Self::worst`] (which preserves it). A `count > 0` with no
/// timestamp — which would silently fail OPEN in the engine's backoff window —
/// is unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsecutiveFailures {
    count: u32,
    last_failed_at: Option<Timestamp>,
}

impl ConsecutiveFailures {
    /// The empty state — no failure since the last import, so no backoff.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            count: 0,
            last_failed_at: None,
        }
    }

    /// A streak of `count` consecutive failures whose most recent happened at
    /// `last_failed_at`. `count == 0` normalizes to [`Self::none`] (a zero
    /// streak has no meaningful failure time).
    #[must_use]
    pub const fn since(count: u32, last_failed_at: Timestamp) -> Self {
        if count == 0 {
            return Self::none();
        }
        Self {
            count,
            last_failed_at: Some(last_failed_at),
        }
    }

    pub(super) fn from_stored(
        count: u32,
        last_failed_at: Option<i64>,
    ) -> Result<Self, StorageError> {
        last_failed_at
            .map(|at| convert::unix_to_datetime(at, "last_failed_at"))
            .transpose()
            .map(|at| at.map_or_else(Self::none, |at| Self::since(count, at)))
    }

    /// The streak as `(count, latest failure)`, or `None` when there is no
    /// failure since the last import. `count >= 1` is guaranteed on `Some`, so
    /// a consumer computing a backoff window cannot reach a count-without-
    /// timestamp fail-open state.
    #[must_use]
    pub const fn failure(&self) -> Option<(u32, Timestamp)> {
        match self.last_failed_at {
            Some(at) => Some((self.count, at)),
            None => None,
        }
    }

    /// The stronger backoff of two streaks: the larger count with the later
    /// failure time. Used by an aggregating consumer (a TV season pack over its
    /// covered episodes). Preserves the invariant — a non-zero combined count
    /// always carries the later (necessarily present) timestamp.
    #[must_use]
    pub fn worst(self, other: Self) -> Self {
        Self {
            count: self.count.max(other.count),
            last_failed_at: self.last_failed_at.max(other.last_failed_at),
        }
    }

    /// The instant this streak's failure backoff clears, or `None` when there is
    /// no failure since the last import. The automatic loop skips the target
    /// while `now` is before this instant: `last_failed_at +
    /// min(4h * 2^(count-1), 48h)`.
    #[must_use]
    pub fn backoff_until(self) -> Option<Timestamp> {
        self.failure()
            .map(|(count, last_failed_at)| last_failed_at + backoff_window(count))
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{BACKOFF_CAP, ConsecutiveFailures, backoff_window};
    use crate::error::StorageError;
    use crate::test_util::at;
    use jiff::SignedDuration;

    #[test]
    fn backoff_window_doubles_from_the_base_and_caps() {
        // min(BACKOFF_BASE * 2^(n-1), BACKOFF_CAP), base 4h, cap 48h.
        assert_eq!(SignedDuration::from_hours(4), backoff_window(1));
        assert_eq!(SignedDuration::from_hours(8), backoff_window(2));
        assert_eq!(SignedDuration::from_hours(16), backoff_window(3));
        assert_eq!(SignedDuration::from_hours(32), backoff_window(4));
        assert_eq!(BACKOFF_CAP, backoff_window(5), "5th failure hits the cap");
        assert_eq!(
            BACKOFF_CAP,
            backoff_window(50),
            "a large count stays at the cap"
        );
    }

    #[test]
    fn backoff_until_is_none_without_a_failure() {
        assert_eq!(None, ConsecutiveFailures::none().backoff_until());
        // A zero streak normalizes to none() at construction, so the fail-open
        // count-without-timestamp shape is unrepresentable.
        assert_eq!(None, ConsecutiveFailures::since(0, at(1)).backoff_until());
        assert_eq!(
            Some(at(1) + SignedDuration::from_hours(4)),
            ConsecutiveFailures::since(1, at(1)).backoff_until(),
        );
        assert_eq!(
            Some(at(1) + SignedDuration::from_hours(16)),
            ConsecutiveFailures::since(3, at(1)).backoff_until(),
            "the window doubles per consecutive failure",
        );
    }

    #[test]
    fn since_zero_normalizes_to_none() {
        assert_eq!(
            ConsecutiveFailures::none(),
            ConsecutiveFailures::since(0, at(100)),
            "a zero streak carries no failure time",
        );
        assert_eq!(None, ConsecutiveFailures::since(0, at(100)).failure());
    }

    #[test]
    fn a_stored_streak_decodes_its_count_and_newest_failure() {
        assert_eq!(
            [
                ConsecutiveFailures::none(),
                ConsecutiveFailures::none(),
                ConsecutiveFailures::since(3, at(100)),
            ],
            [
                ConsecutiveFailures::from_stored(0, None).expect("no failure decodes"),
                ConsecutiveFailures::from_stored(0, Some(100)).expect("a zero count decodes"),
                ConsecutiveFailures::from_stored(3, Some(100)).expect("a streak decodes"),
            ],
            "no failure time and a zero count read as no failure; a count with a time is a streak",
        );
    }

    #[test]
    fn a_stored_failure_time_out_of_range_is_malformed_data() {
        let decoded = ConsecutiveFailures::from_stored(1, Some(i64::MAX));

        assert!(
            matches!(decoded, Err(StorageError::MalformedData(_))),
            "an out-of-range failure time decoded as {decoded:?}",
        );
    }

    #[test]
    fn failure_exposes_the_streak() {
        assert_eq!(
            Some((3, at(100))),
            ConsecutiveFailures::since(3, at(100)).failure(),
        );
        assert_eq!(None, ConsecutiveFailures::none().failure());
    }

    #[test]
    fn worst_takes_the_max_count_and_latest_failure() {
        let a = ConsecutiveFailures::since(3, at(100));
        let b = ConsecutiveFailures::since(1, at(900));
        assert_eq!(Some((3, at(900))), a.worst(b).failure());
        assert_eq!(a, a.worst(ConsecutiveFailures::none()));
        assert_eq!(
            ConsecutiveFailures::none(),
            ConsecutiveFailures::none().worst(ConsecutiveFailures::none()),
        );
    }
}
