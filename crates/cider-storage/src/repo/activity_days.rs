//! The local days the timeline and the title pages group their events by.

use jiff::tz::Offset;
use sqlx::{QueryBuilder, Sqlite};

/// Where a day is cut: the local time's offset from UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayOffset(i32);

impl DayOffset {
    #[must_use]
    pub const fn of(offset: Offset) -> Self {
        Self(offset.seconds())
    }

    const fn seconds(self) -> i32 {
        self.0
    }
}

// The number of the local day the Unix seconds of `column` fall on.
pub(super) fn push_day_of(
    builder: &mut QueryBuilder<Sqlite>,
    column: &'static str,
    offset: DayOffset,
) {
    builder.push("(");
    builder.push(column);
    builder.push(" + ");
    builder.push_bind(offset.seconds());
    builder.push(") / 86400");
}
