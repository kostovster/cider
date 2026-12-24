use std::time::Duration;

use cider_storage::CleanupSettings;
use jiff::Zoned;
use jiff::civil::{self, Date, Time, Weekday};
use jiff::tz::TimeZone;

use super::super::{
    CleanupSchedule, MODE_REPORT, RunFailure, aborted_report, duration_until_next, report_date,
    report_to_event, resolve_schedule,
};
use super::settings_row;

#[test]
fn resolve_schedule_reads_daily_and_weekly() {
    let daily = resolve_schedule(&settings_row()).expect("daily");
    assert_eq!(None, daily.weekday);
    let weekly = resolve_schedule(&CleanupSettings {
        cadence: "weekly".to_owned(),
        weekday: Some(6),
        ..settings_row()
    })
    .expect("weekly");
    assert_eq!(Some(Weekday::Sunday), weekly.weekday);
    assert!(
        resolve_schedule(&CleanupSettings {
            cadence: "weekly".to_owned(),
            weekday: None,
            ..settings_row()
        })
        .is_err(),
        "weekly needs a weekday",
    );
}

#[test]
fn the_schedule_time_reads_hours_and_minutes() {
    assert_eq!(
        [
            Some(clock(5, 0)),
            Some(clock(5, 0)),
            Some(clock(5, 7)),
            Some(clock(5, 7)),
            Some(clock(5, 0)),
            None,
            None,
            None,
            None,
        ],
        [
            "05:00", "5:00", "05:7", "5:7", " 05:00 ", "24:00", "05:00:00", "5am", "0500",
        ]
        .map(|time| {
            resolve_schedule(&CleanupSettings {
                schedule_time: time.to_owned(),
                ..settings_row()
            })
            .ok()
            .map(|schedule| schedule.at)
        }),
    );
}

#[test]
fn a_run_is_dated_and_named_by_its_utc_day() {
    assert_eq!(
        [
            ("2026-11-17", "cleanup/2026-11-17"),
            ("2026-11-17", "cleanup/2026-11-17"),
            ("0001-01-01", "cleanup/0001-01-01"),
        ]
        .map(|(date, subject)| (date.to_owned(), subject.to_owned())),
        [
            "2026-11-17T00:00:00Z",
            "2026-11-17T23:59:59.999999999Z",
            "0001-01-01T00:00:00Z",
        ]
        .map(|text| {
            let date = report_date(text.parse().expect("the instant parses"));
            let subject = report_to_event(
                date.clone(),
                MODE_REPORT,
                &aborted_report(Vec::new(), RunFailure::NoAccounts),
            )
            .subject();
            (date, subject)
        }),
    );
}

#[test]
fn duration_until_next_daily_rolls_to_tomorrow_after_the_time() {
    let now = civil::date(2026, 7, 6)
        .at(6, 0, 0, 0)
        .to_zoned(TimeZone::system())
        .expect("now");
    let schedule = CleanupSchedule {
        at: civil::time(5, 0, 0, 0),
        weekday: None,
    };
    // 05:00 already passed today → next fire is 05:00 tomorrow = 23h away.
    assert_eq!(
        Duration::from_hours(23),
        duration_until_next(&schedule, &now),
    );
}

#[test]
fn duration_until_next_weekly_targets_the_weekday() {
    // Monday 2026-07-06 06:00; target Wednesday 05:00 → 2 days minus 1h.
    let now = civil::date(2026, 7, 6)
        .at(6, 0, 0, 0)
        .to_zoned(TimeZone::system())
        .expect("now");
    let schedule = CleanupSchedule {
        at: civil::time(5, 0, 0, 0),
        weekday: Some(Weekday::Wednesday),
    };
    assert_eq!(
        Duration::from_hours(47),
        duration_until_next(&schedule, &now),
    );
}

#[test]
fn a_fire_time_the_spring_change_skips_fires_a_day_after_now() {
    let schedule = CleanupSchedule {
        at: clock(3, 30),
        weekday: None,
    };
    assert_eq!(
        Duration::from_hours(24),
        duration_until_next(&schedule, &sofia(civil::date(2026, 3, 29), 1)),
        "03:30 does not exist on 2026-03-29, so the fire falls back to now and rolls a day",
    );
}

#[test]
fn a_fire_time_the_autumn_change_repeats_fires_a_day_after_now() {
    let schedule = CleanupSchedule {
        at: clock(3, 30),
        weekday: None,
    };
    assert_eq!(
        Duration::from_hours(24),
        duration_until_next(&schedule, &sofia(civil::date(2026, 10, 25), 1)),
        "03:30 happens twice on 2026-10-25, so the fire falls back to now and rolls a day",
    );
}

#[test]
fn a_daily_fire_moves_24_hours_across_the_spring_change() {
    let schedule = CleanupSchedule {
        at: clock(5, 0),
        weekday: None,
    };
    assert_eq!(
        Duration::from_hours(23),
        duration_until_next(&schedule, &sofia(civil::date(2026, 3, 28), 6)),
        "05:00 on 2026-03-28 plus 24 hours is 06:00 the next day, 23 hours after 06:00",
    );
}

#[test]
fn a_daily_fire_moves_24_hours_across_the_autumn_change() {
    let schedule = CleanupSchedule {
        at: clock(5, 0),
        weekday: None,
    };
    assert_eq!(
        Duration::from_hours(23),
        duration_until_next(&schedule, &sofia(civil::date(2026, 10, 24), 6)),
        "05:00 on 2026-10-24 plus 24 hours is 04:00 the next day, 23 hours after 06:00",
    );
}

fn clock(hour: i8, minute: i8) -> Time {
    civil::time(hour, minute, 0, 0)
}

fn sofia(date: Date, hour: i8) -> Zoned {
    date.at(hour, 0, 0, 0)
        .to_zoned(TimeZone::posix(SOFIA_RULE).expect("a POSIX zone rule"))
        .expect("an unambiguous local time")
}

// Europe/Sofia's rule: +02 in winter, +03 from the last Sunday of March at
// 03:00 to the last Sunday of October at 04:00.
const SOFIA_RULE: &str = "EET-2EEST,M3.5.0/3,M10.5.0/4";
