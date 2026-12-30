//! How long a step that keeps failing waits for its next try.

use jiff::SignedDuration;

const FIRST_WAITS: [SignedDuration; 4] = [
    SignedDuration::from_hours(1),
    SignedDuration::from_hours(6),
    SignedDuration::from_hours(24),
    SignedDuration::from_hours(7 * 24),
];
const EVERY_LATER_WAIT: SignedDuration = SignedDuration::from_hours(30 * 24);

/// How long to wait for the next try after `tries` tries before this one: an
/// hour, six hours, a day and a week, then thirty days each time.
pub fn again_in(tries: u32) -> SignedDuration {
    usize::try_from(tries)
        .ok()
        .and_then(|tries| FIRST_WAITS.get(tries))
        .copied()
        .unwrap_or(EVERY_LATER_WAIT)
}

#[cfg(test)]
mod test {
    use super::again_in;

    #[test]
    fn a_wait_grows_from_an_hour_to_thirty_days() {
        assert_eq!(
            [1, 6, 24, 168, 720, 720],
            [0, 1, 2, 3, 4, u32::MAX].map(|tries| again_in(tries).as_hours()),
        );
    }
}
