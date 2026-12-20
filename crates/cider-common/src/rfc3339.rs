use jiff::Timestamp;
use jiff::fmt::temporal::DateTimePrinter;
use jiff::tz::Offset;
use serde::Serializer;

const NANOS_PER_MILLI: u32 = 1_000_000;
const NANOS_PER_MICRO: u32 = 1_000;
const WHOLE_SECOND_DIGITS: u8 = 0;
const MILLI_DIGITS: u8 = 3;
const MICRO_DIGITS: u8 = 6;
const NANO_DIGITS: u8 = 9;

/// `at` as RFC 3339 with the offset `+00:00` and its fraction in 3, 6 or 9
/// digits, none for a whole second.
#[must_use]
pub fn print(at: Timestamp) -> String {
    printer(at).timestamp_with_offset_to_string(&at, Offset::UTC)
}

/// Serializes `at` as RFC 3339 ending in `Z`, its fraction in 3, 6 or 9
/// digits, none for a whole second.
///
/// # Errors
/// The serializer's own error.
pub fn serialize_zulu<S>(at: &Timestamp, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.serialize_str(&printer(*at).timestamp_to_string(at))
}

fn printer(at: Timestamp) -> DateTimePrinter {
    let nanos = at.subsec_nanosecond().unsigned_abs();
    let digits = if nanos == 0 {
        WHOLE_SECOND_DIGITS
    } else if nanos.is_multiple_of(NANOS_PER_MILLI) {
        MILLI_DIGITS
    } else if nanos.is_multiple_of(NANOS_PER_MICRO) {
        MICRO_DIGITS
    } else {
        NANO_DIGITS
    };
    DateTimePrinter::new().precision(Some(digits))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::print;

    #[test]
    fn an_instant_prints_its_fraction_in_three_six_or_nine_digits_and_a_utc_offset() {
        assert_eq!(
            [
                "2023-11-14T22:13:20+00:00",
                "2023-11-14T22:13:20.500+00:00",
                "2023-11-14T22:13:20.123+00:00",
                "2023-11-14T22:13:20.123400+00:00",
                "2023-11-14T22:13:20.123456+00:00",
                "2023-11-14T22:13:20.123456780+00:00",
                "2023-11-14T22:13:20.123456789+00:00",
                "1970-01-01T00:00:00+00:00",
                "0001-01-01T00:00:00+00:00",
            ]
            .map(str::to_owned),
            [
                "2023-11-14T22:13:20Z",
                "2023-11-14T22:13:20.5Z",
                "2023-11-14T22:13:20.123Z",
                "2023-11-14T22:13:20.1234Z",
                "2023-11-14T22:13:20.123456Z",
                "2023-11-14T22:13:20.12345678Z",
                "2023-11-14T22:13:20.123456789Z",
                "1970-01-01T00:00:00Z",
                "0001-01-01T00:00:00Z",
            ]
            .map(|instant| print(instant.parse().expect("the instant parses"))),
            "whole seconds print no fraction, and the epoch and year 1 print in full",
        );
    }
}
