#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use jiff::tz::TimeZone;
use jiff::{Timestamp, civil};

use cider_core::{Episode, Series, SeriesStatus, TvdbId};

use cider_core::{MovieRelease, ReleaseDate, SearchOpening};

use super::{
    AllDayEvent, MAX_LINE_OCTETS, escape_text, event_summary, event_uid, format_utc, push_line,
    render_all_day, render_calendar, search_line,
};
use crate::calendar_routes::items::CalendarItem;
use crate::series_routes::port::CalendarEntry;

fn render(entries: Vec<CalendarEntry>) -> String {
    let items: Vec<CalendarItem> = entries
        .into_iter()
        .map(|entry| CalendarItem::Episode(Box::new(entry)))
        .collect();
    render_calendar(&items, Timestamp::from_second(0).expect("ts"))
}

fn unfold(folded: &str) -> String {
    folded.replace("\r\n ", "")
}

fn all_lines_within_limit(folded: &str) -> bool {
    folded
        .split("\r\n")
        .all(|line| line.len() <= MAX_LINE_OCTETS)
}

fn series() -> Series {
    Series {
        id: 7,
        tvdb_id: TvdbId::try_from(81_189_u32).expect("tvdb"),
        tmdb_id: None,
        imdb_id: None,
        title: "Breaking Bad".to_owned(),
        original_title: None,
        original_language: None,
        year: Some(2008),
        status: SeriesStatus::Ended,
        overview: Some("A chemistry teacher turns to crime.".to_owned()),
        network: None,
        poster_url: None,
        backdrop_url: None,
        monitored: true,
        quality_profile_id: 1,
        root_folder_id: 1,
        path: None,
        added_at: Timestamp::from_second(1_000).expect("ts"),
        last_search_at: None,
        aliases: Vec::new(),
    }
}

fn episode(id: i64, number: u16, title: Option<&str>, aired: Option<i64>) -> Episode {
    Episode {
        id,
        series_id: 7,
        season_id: 9,
        number,
        absolute_number: None,
        title: title.map(str::to_owned),
        aired_at: aired.and_then(|s| Timestamp::from_second(s).ok()),
        monitored: true,
    }
}

fn entry(episode: Episode) -> CalendarEntry {
    CalendarEntry {
        episode,
        series: series(),
        season_number: 3,
        has_file: false,
        size_bytes: None,
        season_episode_count: 1,
        last_search_at: None,
    }
}

#[test]
fn summary_uses_the_series_episode_title_format() {
    let summary = event_summary(&entry(episode(3, 7, Some("One Minute"), Some(0))));
    assert_eq!("Breaking Bad - S03E07 - One Minute", summary);
}

#[test]
fn summary_drops_the_title_segment_when_absent() {
    let summary = event_summary(&entry(episode(3, 7, None, Some(0))));
    assert_eq!("Breaking Bad - S03E07", summary);
}

#[test]
fn summary_tags_a_special_as_season_zero() {
    let special = CalendarEntry {
        season_number: 0,
        ..entry(episode(3, 7, None, Some(0)))
    };
    assert_eq!("Breaking Bad - S00E07", event_summary(&special));
}

#[test]
fn uid_is_stable_per_episode_id() {
    let uid = event_uid(&episode(42, 1, None, Some(0)));
    assert_eq!("episode-42@cider.local", uid);
}

#[test]
fn format_utc_is_basic_zulu() {
    let at = Timestamp::from_second(1_700_000_000).expect("ts");
    assert_eq!("20231114T221320Z", format_utc(at));
}

#[test]
fn escape_text_escapes_special_characters() {
    assert_eq!("a\\,b\\;c\\\\d\\ne", escape_text("a,b;c\\d\ne"));
    assert_eq!("ab", escape_text("a\rb"), "CR is dropped");
}

#[test]
fn push_line_leaves_a_short_line_unfolded() {
    let mut out = String::new();
    push_line(&mut out, "SUMMARY:Breaking Bad - S03E07 - One Minute");
    assert_eq!("SUMMARY:Breaking Bad - S03E07 - One Minute\r\n", out);
    assert!(!out.trim_end().contains("\r\n"), "no fold for a short line");
}

#[test]
fn push_line_folds_a_long_line_into_limited_continuations() {
    // A SUMMARY well over 75 octets must fold; each physical line stays
    // within the limit and every continuation begins with a single space.
    let long_title = "A".repeat(200);
    let logical = format!("SUMMARY:{long_title}");
    let mut out = String::new();
    push_line(&mut out, &logical);

    let body = out.strip_suffix("\r\n").expect("trailing CRLF");
    assert!(
        all_lines_within_limit(body),
        "every physical line must be <= {MAX_LINE_OCTETS} octets:\n{body:?}",
    );
    let lines: Vec<&str> = body.split("\r\n").collect();
    assert!(lines.len() > 1, "a 208-octet line must fold");
    for continuation in &lines[1..] {
        assert!(
            continuation.starts_with(' '),
            "each continuation begins with a space: {continuation:?}",
        );
    }
    // The unfolded value round-trips to the original logical line.
    assert_eq!(logical, unfold(body));
}

#[test]
fn push_line_never_splits_a_multibyte_char() {
    // A run of 3-byte characters (each "あ" is 3 UTF-8 octets); folding on an
    // octet boundary must fall between characters, never inside one — so the
    // unfolded result is still valid and byte-identical to the input.
    let value = "DESCRIPTION:".to_owned() + &"あ".repeat(60);
    let mut out = String::new();
    push_line(&mut out, &value);
    let body = out.strip_suffix("\r\n").expect("trailing CRLF");
    assert!(
        all_lines_within_limit(body),
        "multibyte folding stays within the octet limit",
    );
    // The recovered value is byte-identical: no character was split (a split
    // would have produced a replacement char or a shifted byte sequence).
    let recovered = unfold(body);
    assert_eq!(value, recovered);
    assert_eq!(60, recovered.matches('あ').count(), "all chars intact");
}

#[test]
fn render_calendar_folds_an_over_long_summary() {
    // A series + episode title long enough to push SUMMARY past 75 octets
    // must come out folded in the rendered VEVENT.
    let mut s = series();
    s.title = "A Very Long Running Series Title That Goes On".to_owned();
    let long_episode_title = "An Exceptionally Verbose Episode Title For Folding".to_owned();
    let entries = vec![CalendarEntry {
        episode: episode(1, 1, Some(&long_episode_title), Some(1_700_000_000)),
        series: s,
        season_number: 3,
        has_file: false,
        size_bytes: None,
        season_episode_count: 1,
        last_search_at: None,
    }];
    let doc = render(entries);
    assert!(
        all_lines_within_limit(&doc),
        "no rendered line exceeds the octet limit:\n{doc}",
    );
    // The folded SUMMARY unfolds back to the full logical value.
    assert!(
        unfold(&doc).contains(
            "SUMMARY:A Very Long Running Series Title That Goes On - S03E01 - \
                 An Exceptionally Verbose Episode Title For Folding"
        ),
        "the folded summary round-trips:\n{}",
        unfold(&doc),
    );
}

#[test]
fn render_calendar_is_well_formed_with_crlf_and_one_vevent_per_episode() {
    let entries = vec![
        entry(episode(1, 1, Some("Pilot"), Some(1_700_000_000))),
        entry(episode(
            2,
            2,
            Some("Gray Matter, Revisited"),
            Some(1_700_100_000),
        )),
    ];
    let doc = render(entries);
    assert!(doc.starts_with("BEGIN:VCALENDAR\r\n"));
    assert!(doc.trim_end().ends_with("END:VCALENDAR"));
    assert!(doc.contains("VERSION:2.0\r\n"));
    assert_eq!(2, doc.matches("BEGIN:VEVENT\r\n").count());
    assert_eq!(2, doc.matches("END:VEVENT\r\n").count());
    assert!(doc.contains("UID:episode-1@cider.local\r\n"));
    assert!(doc.contains("DTSTART:20231114T221320Z\r\n"));
    assert!(doc.contains("SUMMARY:Breaking Bad - S03E01 - Pilot\r\n"));
    // The comma in the second title is RFC-5545-escaped.
    assert!(doc.contains("SUMMARY:Breaking Bad - S03E02 - Gray Matter\\, Revisited\r\n"));
    // Every line is CRLF-terminated (no lone LF).
    assert!(
        !doc.contains('\n') || doc.split("\r\n").all(|seg| !seg.contains('\n')),
        "all line breaks must be CRLF",
    );
}

#[test]
fn a_timed_episode_ends_half_an_hour_on_and_is_stamped_in_whole_seconds() {
    let items = vec![CalendarItem::Episode(Box::new(entry(episode(
        1,
        1,
        Some("Pilot"),
        Some(1_700_000_000),
    ))))];
    let doc = render_calendar(
        &items,
        "2026-11-17T10:00:00.987654321Z"
            .parse()
            .expect("the instant parses"),
    );
    assert!(
        doc.contains(
            "BEGIN:VEVENT\r\nUID:episode-1@cider.local\r\nDTSTAMP:20261117T100000Z\r\n\
                 DTSTART:20231114T221320Z\r\nDTEND:20231114T224320Z\r\n"
        ),
        "the stamp drops the fraction and the end is 30 minutes on: {doc}",
    );
}

#[test]
fn render_calendar_skips_undated_episodes() {
    let entries = vec![entry(episode(1, 1, Some("Pilot"), None))];
    let doc = render(entries);
    assert!(
        !doc.contains("BEGIN:VEVENT"),
        "an episode with no air date is not an event",
    );
    assert!(doc.contains("BEGIN:VCALENDAR"));
}

#[test]
fn render_calendar_empty_is_a_valid_empty_document() {
    let doc = render(Vec::new());
    assert!(doc.contains("BEGIN:VCALENDAR\r\n"));
    assert!(doc.contains("END:VCALENDAR\r\n"));
    assert_eq!(0, doc.matches("BEGIN:VEVENT").count());
}

#[test]
fn a_release_day_is_an_all_day_event_without_an_end() {
    let mut doc = String::new();
    render_all_day(
        &mut doc,
        &AllDayEvent {
            uid: "movie-7-home@cider.local".to_owned(),
            on: civil::date(2026, 12, 8),
            summary: "Wildwood - Digital release".to_owned(),
            description: Some("Searching starts that day.".to_owned()),
        },
        Timestamp::from_second(1_700_000_000).expect("ts"),
    );
    assert_eq!(
        "BEGIN:VEVENT\r\nUID:movie-7-home@cider.local\r\nDTSTAMP:20231114T221320Z\r\n\
             DTSTART;VALUE=DATE:20261208\r\nSUMMARY:Wildwood - Digital release\r\n\
             DESCRIPTION:Searching starts that day.\r\nEND:VEVENT\r\n",
        doc,
    );
}

#[test]
fn the_search_line_says_when_the_search_opens() {
    let day = |secs| Timestamp::from_second(secs).expect("ts");
    let on = |release, secs| {
        SearchOpening::On(ReleaseDate {
            release,
            at: day(secs),
        })
    };
    let cinema_day = day(1_700_000_000).to_zoned(TimeZone::UTC).date();
    assert_eq!(
        [
            "cider already searches for it.",
            "Searching starts that day.",
            "Searching starts 12 Feb 2024, when it reaches cinemas.",
            "Searching starts 15 Nov 2023, with its digital release.",
            "Searching starts once a release date is known.",
        ],
        [
            search_line(SearchOpening::Open, cinema_day),
            search_line(on(MovieRelease::Cinema, 1_700_000_000), cinema_day),
            search_line(on(MovieRelease::Cinema, 1_707_776_000), cinema_day),
            search_line(on(MovieRelease::Digital, 1_700_086_400), cinema_day),
            search_line(SearchOpening::Undated, cinema_day),
        ],
    );
}
