use core::str::FromStr;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

const YEAR_DIGITS: usize = 4;
const MONTH_OR_DAY_DIGITS: usize = 2;
const FIRST: &str = "01";
// How MusicBrainz writes a month it does not know before a day it does.
const UNKNOWN: &str = "??";

/// A date a provider may know to the month or to the year alone, read as the
/// first day it can mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartialDate {
    year: u16,
    first_day: Timestamp,
}

impl PartialDate {
    /// The date `text` writes as `YYYY`, `YYYY-MM` or `YYYY-MM-DD`, known up to
    /// the first part written `??`; `None` when it is no date.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let known: Vec<&str> = text
            .split('-')
            .take_while(|part| *part != UNKNOWN)
            .collect();
        let (year, month, day) = match known.as_slice() {
            [year] => (*year, FIRST, FIRST),
            [year, month] => (*year, *month, FIRST),
            [year, month, day] => (*year, *month, *day),
            _ => return None,
        };
        let year = number(year, YEAR_DIGITS).filter(|year| 0 < *year)?;
        let first_day = Date::new(
            i16::try_from(year).ok()?,
            number(month, MONTH_OR_DAY_DIGITS)?,
            number(day, MONTH_OR_DAY_DIGITS)?,
        );
        first_day
            .and_then(|date| date.to_zoned(TimeZone::UTC))
            .ok()
            .map(|day| Self {
                year,
                first_day: day.timestamp(),
            })
    }

    #[must_use]
    pub const fn year(self) -> u16 {
        self.year
    }

    /// The first day the date can mean, at midnight UTC.
    #[must_use]
    pub const fn first_day(self) -> Timestamp {
        self.first_day
    }
}

fn number<T>(part: &str, digits: usize) -> Option<T>
where
    T: FromStr,
{
    Some(part)
        .filter(|part| part.len() == digits && part.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|part| part.parse().ok())
}

#[cfg(test)]
mod test {
    use super::PartialDate;

    fn read(text: &str) -> Option<(u16, String)> {
        PartialDate::parse(text).map(|date| (date.year(), date.first_day().to_string()))
    }

    #[test]
    fn a_date_reads_as_the_first_day_it_can_mean() {
        let first_day = |year, day: &str| Some((year, format!("{day}T00:00:00Z")));
        assert_eq!(
            [
                first_day(2027, "2027-01-08"),
                first_day(2024, "2024-02-29"),
                first_day(2009, "2009-07-01"),
                first_day(2001, "2001-01-01"),
                first_day(2001, "2001-05-01"),
                first_day(2001, "2001-01-01"),
                first_day(1, "0001-01-01"),
            ],
            [
                "2027-01-08",
                "2024-02-29",
                "2009-07",
                "2001",
                "2001-05-??",
                "2001-??-15",
                "0001",
            ]
            .map(read),
        );
    }

    #[test]
    fn what_is_no_date_reads_as_none() {
        for text in [
            "",
            "????",
            "????-05-01",
            "??",
            "0000",
            "0000-01-01",
            "2001-13-40",
            "2001-00",
            "2023-02-29",
            "2001-1",
            "01-08",
            "20010108",
            "+201",
            "-2001",
            "2001-01-08-01",
            "2001-01-08T00:00:00Z",
            "someday",
            "9999-12-31",
        ] {
            assert_eq!(None, read(text), "{text:?} is no date");
        }
    }
}
