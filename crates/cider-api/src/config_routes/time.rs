//! Clock and timestamp helpers for the HTTP layer.
//!
//! Timestamps live at the edge: the repos take an `i64` Unix-seconds value
//! supplied by the caller (see `cider-storage`'s repo module docs), so the
//! side-effecting `now()` stays in the HTTP layer. Parsing an inbound RFC3339
//! query parameter is the same edge concern, and lives here so every route
//! rejects a malformed timestamp with one message.

use cider_common::error::CiderError;
use cider_storage::repo::DayOffset;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

const RFC3339_EXAMPLE: &str = "2026-07-01T00:00:00Z";

/// The current instant, truncated to the whole second.
#[must_use]
pub fn now_whole_second() -> Timestamp {
    let now = Timestamp::now();
    now - SignedDuration::from_nanos(i64::from(now.subsec_nanosecond()))
}

/// Where the server's local days are cut at `now`. A day on the other side of a
/// clock change is cut an hour off.
#[must_use]
pub fn day_offset(now: Timestamp) -> DayOffset {
    DayOffset::of(TimeZone::system().to_offset(now))
}

/// Parse an RFC3339 timestamp from a query parameter named `field`, or a `400`
/// naming the expected shape when it is malformed.
pub fn parse_rfc3339(field: &str, raw: &str) -> Result<Timestamp, CiderError> {
    raw.parse::<Timestamp>().map_err(|_| {
        CiderError::BadRequest(format!(
            "invalid {field} timestamp: expected RFC3339, e.g. {RFC3339_EXAMPLE}"
        ))
    })
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used)]
    use jiff::{SignedDuration, Timestamp};

    use super::{now_whole_second, parse_rfc3339};

    fn instant(text: &str) -> Timestamp {
        text.parse().expect("the instant parses")
    }

    #[test]
    fn a_query_timestamp_reads_as_the_rfc3339_instant_it_names() {
        assert_eq!(
            [
                Some("2026-07-01T00:00:00Z"),
                Some("2026-07-01T00:00:00Z"),
                Some("2026-07-01T00:00:00Z"),
                Some("2026-07-01T00:00:00Z"),
                Some("2026-07-01T00:00:00Z"),
                Some("2026-07-01T00:00:00Z"),
                Some("2026-06-30T22:00:00Z"),
                Some("2026-07-01T00:00:00.123456789Z"),
                None,
                Some("2016-12-31T23:59:60Z"),
                Some("0000-01-01T00:00:00Z"),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some("2026-07-01T00:00:00Z"),
                Some("2026-06-30T22:00:00Z"),
                Some("2026-07-01T00:00:00Z"),
                Some("2026-07-01T00:00:00.5Z"),
                Some("2026-07-01T00:00:00Z"),
                Some("2026-07-01T00:00:00Z"),
                Some("2026-07-01T00:00:00Z"),
                Some("2026-06-30T00:00:00Z"),
            ]
            .map(|expected| expected.map(instant)),
            [
                "2026-07-01T00:00:00Z",
                "2026-07-01T00:00:00.000Z",
                "2026-07-01t00:00:00z",
                "2026-07-01 00:00:00Z",
                "2026-07-01T00:00:00-00:00",
                "2026-07-01T00:00:00+00:00",
                "2026-07-01T00:00:00+02:00",
                "2026-07-01T00:00:00.123456789Z",
                "2026-07-01T00:00:00.1234567891Z",
                "2016-12-31T23:59:60Z",
                "0000-01-01T00:00:00Z",
                "9999-12-31T23:59:59Z",
                "2026-07-01T00:00:00",
                "2026-07-01",
                " 2026-07-01T00:00:00Z",
                "2026-07-01T00:00:00Z ",
                "2026-07-01_00:00:00Z",
                "2026-07-01T00:00:00.Z",
                "2026-02-30T00:00:00Z",
                "2026-07-01T24:00:00Z",
                "2026-07-01T00:00:00+0000",
                "2026-07-01T00:00:00+02",
                "2026-07-01T00:00Z",
                "2026-07-01T00:00:00,5Z",
                "2026-07-01T00:00:00Z[UTC]",
                "20260701T000000Z",
                "+002026-07-01T00:00:00Z",
                "2026-07-01T00:00:00+24:00",
            ]
            .map(|raw| parse_rfc3339("start", raw).ok()),
        );
    }

    #[test]
    fn the_whole_second_clock_reads_the_current_second() {
        let before = Timestamp::now();
        let whole = now_whole_second();
        let after = Timestamp::now();
        assert_eq!(
            0,
            whole.subsec_nanosecond(),
            "the whole-second clock carries no fraction: {whole}",
        );
        assert!(
            before - SignedDuration::from_secs(1) < whole && whole <= after,
            "the whole-second clock reads the current second: {whole} between {before} and {after}",
        );
    }

    #[test]
    fn parses_a_well_formed_rfc3339_timestamp() {
        let parsed = parse_rfc3339("start", "2026-07-01T00:00:00Z").expect("parses");
        assert_eq!(1_782_864_000, parsed.as_second());
    }

    #[test]
    fn a_date_without_a_time_names_the_expected_format() {
        let err = parse_rfc3339("start", "2026-07-01").expect_err("a bare date is not RFC3339");
        let message = err.to_string();
        assert!(message.contains("expected RFC3339"), "got {message}");
        assert!(
            !message.contains("failed to find time component"),
            "the parser's diagnosis reached the caller: {message}"
        );
    }
}
