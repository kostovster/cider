//! A settings-row cadence: whole seconds at or above its field's floor.

use std::num::NonZeroU64;
use std::time::Duration;

use crate::error::CiderError;
use crate::settings_validation;

/// `reconcile_interval_secs`: a zero request is refused, below 10 s is floored with a warning.
pub const RECONCILE_INTERVAL: CadenceField = CadenceField::new(
    "reconcile_interval_secs",
    seconds(10),
    WriteRule::RefusesZero,
);

/// `health_reprobe_secs`: a zero request is refused, below 60 s is floored with a warning.
pub const HEALTH_REPROBE: CadenceField =
    CadenceField::new("health_reprobe_secs", seconds(60), WriteRule::RefusesZero);

/// `import_poll_secs`: a zero request is refused, below 5 s is floored with a warning.
pub const IMPORT_POLL: CadenceField =
    CadenceField::new("import_poll_secs", seconds(5), WriteRule::RefusesZero);

/// `rss_sync_secs`: a zero request is refused, below 60 s is floored with a warning.
pub const RSS_SYNC: CadenceField =
    CadenceField::new("rss_sync_secs", seconds(60), WriteRule::RefusesZero);

/// `orphan_sweep_interval_secs`: below 1 s, zero included, is floored silently.
pub const ORPHAN_SWEEP_INTERVAL: CadenceField = CadenceField::new(
    "orphan_sweep_interval_secs",
    seconds(1),
    WriteRule::FloorsSilently,
);

/// `orphan_tmp_min_age_secs`: below 60 s, zero included, is floored silently.
pub const ORPHAN_TMP_MIN_AGE: CadenceField = CadenceField::new(
    "orphan_tmp_min_age_secs",
    seconds(60),
    WriteRule::FloorsSilently,
);

/// A floored settings field: its wire name, its floor and how a write request
/// below the floor is treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CadenceField {
    name: &'static str,
    floor: NonZeroU64,
    write: WriteRule,
}

impl CadenceField {
    #[must_use]
    pub const fn floor(self) -> Cadence {
        Cadence(self.floor)
    }

    const fn new(name: &'static str, floor: NonZeroU64, write: WriteRule) -> Self {
        Self { name, floor, write }
    }

    fn floored_request(self, secs: u64) -> Cadence {
        let field = self.name;
        if matches!(self.write, WriteRule::RefusesZero) {
            tracing::warn!(
                configured = secs,
                floored_to = self.floor.get(),
                "{field} below the minimum; flooring"
            );
        }
        self.floor()
    }

    fn floored_row(self, stored: i64) -> Cadence {
        tracing::warn!(
            field = self.name,
            stored,
            floored_to = self.floor.get(),
            "settings row value below the write-boundary floor; clamping (a non-REST writer \
             bypassed validation)",
        );
        self.floor()
    }
}

/// Whole seconds at or above its field's floor, so never zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cadence(NonZeroU64);

impl Cadence {
    /// A cadence from a write request; a value below the field's floor is raised to it.
    ///
    /// # Errors
    /// [`CiderError::BadRequest`] for a zero the field refuses, or a value too large to store.
    pub fn from_request(secs: u64, field: CadenceField) -> Result<Self, CiderError> {
        if secs == 0 && matches!(field.write, WriteRule::RefusesZero) {
            return Err(CiderError::BadRequest(format!(
                "{} must be non-zero",
                field.name
            )));
        }
        settings_validation::secs_to_i64(secs, field.name)
            .map(|_fits| Self::at_least(secs, field).unwrap_or_else(|| field.floored_request(secs)))
    }

    /// A cadence read from a stored row; a value below the field's floor, zero or
    /// negative included, is raised to it with a warning.
    #[must_use]
    pub fn from_row(stored: i64, field: CadenceField) -> Self {
        u64::try_from(stored)
            .ok()
            .and_then(|secs| Self::at_least(secs, field))
            .unwrap_or_else(|| field.floored_row(stored))
    }

    /// The whole seconds.
    #[must_use]
    pub const fn secs(self) -> i64 {
        // Exact: both constructors keep the seconds within `i64`.
        self.0.get().cast_signed()
    }

    #[must_use]
    pub const fn duration(self) -> Duration {
        Duration::from_secs(self.0.get())
    }

    fn at_least(secs: u64, field: CadenceField) -> Option<Self> {
        NonZeroU64::new(secs)
            .filter(|secs| field.floor <= *secs)
            .map(Self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteRule {
    // A zero request is a 400; a request below the floor is floored with a warning.
    RefusesZero,
    // A request below the floor, zero included, is floored without a warning.
    FloorsSilently,
}

const fn seconds(secs: u64) -> NonZeroU64 {
    assert!(0 < secs, "precondition: a cadence floor is non-zero");
    NonZeroU64::MIN.saturating_add(secs - 1)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::time::Duration;

    use crate::error::CiderError;

    use super::{
        Cadence, CadenceField, HEALTH_REPROBE, IMPORT_POLL, ORPHAN_SWEEP_INTERVAL,
        ORPHAN_TMP_MIN_AGE, RECONCILE_INTERVAL, RSS_SYNC,
    };

    const REFUSING_ZERO: [CadenceField; 4] =
        [RECONCILE_INTERVAL, HEALTH_REPROBE, IMPORT_POLL, RSS_SYNC];
    const ALL: [CadenceField; 6] = [
        RECONCILE_INTERVAL,
        HEALTH_REPROBE,
        IMPORT_POLL,
        RSS_SYNC,
        ORPHAN_SWEEP_INTERVAL,
        ORPHAN_TMP_MIN_AGE,
    ];

    #[test]
    fn a_zero_request_is_refused_for_the_four_loop_cadences() {
        assert_eq!(
            [
                "reconcile_interval_secs must be non-zero",
                "health_reprobe_secs must be non-zero",
                "import_poll_secs must be non-zero",
                "rss_sync_secs must be non-zero",
            ],
            REFUSING_ZERO.map(|field| refusal(0, field)),
            "each loop cadence refuses a zero by its own name",
        );
    }

    #[test]
    fn a_zero_request_is_floored_for_the_two_orphan_values() {
        assert_eq!(
            [1, 60],
            [ORPHAN_SWEEP_INTERVAL, ORPHAN_TMP_MIN_AGE].map(|field| stored(0, field)),
            "the orphan sweep interval floors a zero to 1 s and the min age to 60 s",
        );
    }

    #[test]
    fn a_request_below_the_floor_is_raised_to_it() {
        assert_eq!(
            [10, 60, 5, 60, 1, 60],
            ALL.map(|field| stored(1, field)),
            "a 1 s request reads each field's floor",
        );
        assert_eq!(
            [10, 60, 60],
            [
                stored(3, RECONCILE_INTERVAL),
                stored(5, HEALTH_REPROBE),
                stored(5, ORPHAN_TMP_MIN_AGE),
            ],
            "a request between zero and the floor reads the floor",
        );
    }

    #[test]
    fn a_request_at_or_above_the_floor_is_kept() {
        assert_eq!(
            [10, 120, 900, 30, 300, 1_800, 7_200],
            [
                stored(10, RECONCILE_INTERVAL),
                stored(120, RECONCILE_INTERVAL),
                stored(900, HEALTH_REPROBE),
                stored(30, IMPORT_POLL),
                stored(300, RSS_SYNC),
                stored(1_800, ORPHAN_SWEEP_INTERVAL),
                stored(7_200, ORPHAN_TMP_MIN_AGE),
            ],
            "a request at or above its floor is stored as asked",
        );
    }

    #[test]
    fn a_request_too_large_to_store_is_refused() {
        assert_eq!(
            [
                "reconcile_interval_secs is too large",
                "health_reprobe_secs is too large",
                "import_poll_secs is too large",
                "rss_sync_secs is too large",
                "orphan_sweep_interval_secs is too large",
                "orphan_tmp_min_age_secs is too large",
            ],
            ALL.map(|field| refusal(u64::MAX, field)),
            "a value past what storage holds is refused by the field's name",
        );
    }

    #[test]
    fn a_stored_row_below_the_floor_reads_at_it() {
        assert_eq!(
            [1, 1, 60, 60, 900],
            [
                Cadence::from_row(0, ORPHAN_SWEEP_INTERVAL),
                Cadence::from_row(-5, ORPHAN_SWEEP_INTERVAL),
                Cadence::from_row(1, HEALTH_REPROBE),
                Cadence::from_row(-5, HEALTH_REPROBE),
                Cadence::from_row(900, HEALTH_REPROBE),
            ]
            .map(Cadence::secs),
            "zero, negative and sub-floor rows read at the floor; a row above it is kept",
        );
    }

    #[test]
    fn a_cadence_is_whole_seconds() {
        assert_eq!(
            [
                Duration::from_secs(1),
                Duration::from_mins(15),
                Duration::from_secs(5)
            ],
            [
                Cadence::from_row(0, ORPHAN_SWEEP_INTERVAL),
                Cadence::from_row(900, HEALTH_REPROBE),
                IMPORT_POLL.floor(),
            ]
            .map(Cadence::duration),
            "a cadence sleeps its whole seconds",
        );
    }

    fn stored(secs: u64, field: CadenceField) -> i64 {
        Cadence::from_request(secs, field)
            .expect("the request is stored")
            .secs()
    }

    fn refusal(secs: u64, field: CadenceField) -> String {
        match Cadence::from_request(secs, field) {
            Err(CiderError::BadRequest(message)) => message,
            other => panic!("a 400 was expected, got {other:?}"),
        }
    }
}
