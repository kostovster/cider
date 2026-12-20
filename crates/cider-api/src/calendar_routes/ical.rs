//! The public iCal feed, `GET /api/calendar.ics?token=…`.
//!
//! A window's monitored releases and the ones holding a file (default
//! now-7d .. now+28d, `?start=` / `?end=` RFC3339) as an RFC 5545 `VCALENDAR`:
//! one `VEVENT` per episode, all-day when its air date carries no time, and one
//! all-day `VEVENT` per movie release day and album. A missing, invalid, expired
//! or revoked calendar token is a `401`.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;

use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_core::{DAY, Episode, MovieRelease, SearchOpening};
use cider_storage::AlbumRelease;
use cider_storage::Storage;

use crate::calendar_routes::items::{self, CalendarItem, MovieDay};
use crate::config_routes::time::parse_rfc3339;
use crate::series_routes::port::{CalendarEntry, SeriesLibrary};
use crate::state::ApiKeyVerifier;

const DEFAULT_WINDOW_PAST_DAYS: i32 = 7;
const DEFAULT_WINDOW_FUTURE_DAYS: i32 = 28;
// RFC 5545 needs a `DTEND` or duration; a 30-minute block is a sensible default for a TV slot.
const EVENT_DURATION_MINUTES: i64 = 30;
const ICAL_CONTENT_TYPE: &str = "text/calendar; charset=utf-8";
const PRODID: &str = "-//cider//calendar//EN";
// UID host part, making each episode, movie-day and album UID globally unique
// and stable.
const UID_DOMAIN: &str = "cider.local";
// RFC 5545 §3.1 line-folding limit: a content line is at most this many OCTETS (UTF-8 bytes, excluding the CRLF).
const MAX_LINE_OCTETS: usize = 75;

/// Query parameters for `GET /api/calendar.ics`.
#[derive(Deserialize)]
pub struct IcalParams {
    /// The calendar-feed token authorising the feed.
    ///
    /// Optional at the deserialisation layer so an absent token is answered by
    /// the same `401` as a wrong one, rather than a `400` that distinguishes
    /// the two.
    #[serde(default)]
    pub token: Option<String>,
    /// Optional inclusive window start, RFC3339. Defaults to now − 7d.
    #[serde(default)]
    pub start: Option<String>,
    /// Optional exclusive window end, RFC3339. Defaults to now + 28d.
    #[serde(default)]
    pub end: Option<String>,
}

struct AllDayEvent {
    uid: String,
    on: Date,
    summary: String,
    description: Option<String>,
}

/// `GET /api/calendar.ics?token=…` — the public iCal feed.
///
/// Not annotated with `#[utoipa::path]`: it is a public, non-JSON endpoint
/// (`text/calendar`) authenticated by a query-string token rather than the
/// `api_key` security scheme, so it does not belong in the JSON API spec.
pub async fn calendar_ics(
    State(storage): State<Storage>,
    State(verifier): State<ApiKeyVerifier>,
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    params: AppQuery<IcalParams>,
) -> Result<Response, CiderError> {
    let params = params.into_inner();
    let token = params.token.as_deref().ok_or(CiderError::Unauthorized)?;
    let now = Timestamp::now();
    let token_match = storage
        .calendar_tokens()
        .verify(token, verifier.hmac_key(), now.as_second())
        .await?;
    if token_match.is_none() {
        return Err(CiderError::Unauthorized);
    }
    let (start, end) = window(&params, now)?;
    let items = items::in_window(&storage, library.as_deref(), start..end, true).await?;
    Ok(ical_response(render_calendar(&items, now)))
}

fn window(params: &IcalParams, now: Timestamp) -> Result<(Timestamp, Timestamp), CiderError> {
    let start = match &params.start {
        Some(raw) => parse_rfc3339("start", raw)?,
        None => now - DAY * DEFAULT_WINDOW_PAST_DAYS,
    };
    let end = match &params.end {
        Some(raw) => parse_rfc3339("end", raw)?,
        None => now + DAY * DEFAULT_WINDOW_FUTURE_DAYS,
    };
    Ok((start, end))
}

fn ical_response(body: String) -> Response {
    let mut response = (StatusCode::OK, body).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(ICAL_CONTENT_TYPE),
    );
    response
}

// Hand-rendered rather than through a crate: the format is small, and no crate
// joins the dependency graph.
fn render_calendar(items: &[CalendarItem], now: Timestamp) -> String {
    // CRLF per RFC 5545 §3.1; pre-size to roughly one VEVENT (~7 lines) each.
    let mut out = String::with_capacity(64 + items.len() * 256);
    push_line(&mut out, "BEGIN:VCALENDAR");
    push_line(&mut out, "VERSION:2.0");
    push_line(&mut out, &format!("PRODID:{PRODID}"));
    push_line(&mut out, "CALSCALE:GREGORIAN");
    push_line(&mut out, "METHOD:PUBLISH");
    for item in items {
        match item {
            CalendarItem::Episode(entry) => render_event(&mut out, entry, now),
            CalendarItem::Movie(day) => render_movie_day(&mut out, day, now),
            CalendarItem::Album(album) => render_album(&mut out, &album.release, now),
        }
    }
    push_line(&mut out, "END:VCALENDAR");
    out
}

fn render_event(out: &mut String, entry: &CalendarEntry, now: Timestamp) {
    let Some(aired_at) = entry.episode.aired_at else {
        return;
    };
    // A bare air date (TMDB gives no time) is stored at midnight UTC.
    let aired = aired_at.to_zoned(TimeZone::UTC);
    if aired.time() == Time::midnight() {
        render_episode_day(out, entry, aired.date(), now);
    } else {
        render_timed_event(out, entry, aired_at, now);
    }
}

fn render_episode_day(out: &mut String, entry: &CalendarEntry, on: Date, now: Timestamp) {
    render_all_day(
        out,
        &AllDayEvent {
            uid: event_uid(&entry.episode),
            on,
            summary: event_summary(entry),
            description: episode_description(entry),
        },
        now,
    );
}

fn render_timed_event(out: &mut String, entry: &CalendarEntry, starts: Timestamp, now: Timestamp) {
    let end = starts + SignedDuration::from_mins(EVENT_DURATION_MINUTES);
    let summary = event_summary(entry);
    push_line(out, "BEGIN:VEVENT");
    push_line(out, &format!("UID:{}", event_uid(&entry.episode)));
    push_line(out, &format!("DTSTAMP:{}", format_utc(now)));
    push_line(out, &format!("DTSTART:{}", format_utc(starts)));
    push_line(out, &format!("DTEND:{}", format_utc(end)));
    push_line(out, &format!("SUMMARY:{}", escape_text(&summary)));
    if let Some(overview) = episode_description(entry) {
        push_line(out, &format!("DESCRIPTION:{}", escape_text(&overview)));
    }
    push_line(out, "END:VEVENT");
}

// The UID keys on cinema or home, so a home release that changes kind (digital
// moved onto the physical day) updates the same event.
fn render_movie_day(out: &mut String, day: &MovieDay, now: Timestamp) {
    let movie = &day.movie.movie;
    let (slot, what) = match day.day.release {
        MovieRelease::Cinema => ("cinema", "In cinemas"),
        MovieRelease::Digital => ("home", "Digital release"),
        MovieRelease::Physical => ("home", "Physical release"),
        MovieRelease::DigitalAndPhysical => ("home", "Digital and physical release"),
    };
    let on = day.day.at.to_zoned(TimeZone::UTC).date();
    let description = day.search_opening(now).map_or_else(
        || "In the library.".to_owned(),
        |opening| search_line(opening, on),
    );
    render_all_day(
        out,
        &AllDayEvent {
            uid: format!("movie-{}-{slot}@{UID_DOMAIN}", movie.id),
            on,
            summary: format!("{} - {what}", movie.title),
            description: Some(description),
        },
        now,
    );
}

fn search_line(opening: SearchOpening, on: Date) -> String {
    match opening {
        SearchOpening::Open => "cider already searches for it.".to_owned(),
        SearchOpening::On(date) if date.at.to_zoned(TimeZone::UTC).date() == on => {
            "Searching starts that day.".to_owned()
        }
        SearchOpening::On(date) => {
            let why = match date.release {
                MovieRelease::Cinema => "when it reaches cinemas",
                MovieRelease::Digital => "with its digital release",
                MovieRelease::Physical => "with its physical release",
                MovieRelease::DigitalAndPhysical => "with its digital and physical release",
            };
            format!("Searching starts {}, {why}.", date.at.strftime("%-d %b %Y"))
        }
        SearchOpening::Undated => "Searching starts once a release date is known.".to_owned(),
    }
}

fn render_album(out: &mut String, release: &AlbumRelease, now: Timestamp) {
    let description = match release.track_count {
        0 => None,
        1 => Some("1 track".to_owned()),
        tracks => Some(format!("{tracks} tracks")),
    };
    render_all_day(
        out,
        &AllDayEvent {
            uid: format!("album-{}@{UID_DOMAIN}", release.album.id),
            on: release.released_at.to_zoned(TimeZone::UTC).date(),
            summary: format!("{} - {}", release.artist_name, release.album.title),
            description,
        },
        now,
    );
}

// A date-only `DTSTART` with no `DTEND` lasts the one day (RFC 5545 §3.6.1).
fn render_all_day(out: &mut String, event: &AllDayEvent, now: Timestamp) {
    push_line(out, "BEGIN:VEVENT");
    push_line(out, &format!("UID:{}", event.uid));
    push_line(out, &format!("DTSTAMP:{}", format_utc(now)));
    push_line(
        out,
        &format!("DTSTART;VALUE=DATE:{}", event.on.strftime("%Y%m%d")),
    );
    push_line(out, &format!("SUMMARY:{}", escape_text(&event.summary)));
    if let Some(description) = &event.description {
        push_line(out, &format!("DESCRIPTION:{}", escape_text(description)));
    }
    push_line(out, "END:VEVENT");
}

// Keyed on the surrogate episode id so re-fetching the feed updates the same event rather than creating a duplicate.
fn event_uid(episode: &Episode) -> String {
    format!("episode-{}@{UID_DOMAIN}", episode.id)
}

fn event_summary(entry: &CalendarEntry) -> String {
    let tag = format!(
        "{} - S{:02}E{:02}",
        entry.series.title, entry.season_number, entry.episode.number
    );
    match &entry.episode.title {
        Some(title) if !title.is_empty() => format!("{tag} - {title}"),
        _ => tag,
    }
}

fn episode_description(entry: &CalendarEntry) -> Option<String> {
    entry
        .series
        .overview
        .as_ref()
        .filter(|text| !text.is_empty())
        .cloned()
}

fn push_line(out: &mut String, line: &str) {
    fold_line(out, line);
    out.push_str("\r\n");
}

// Each continuation reserves one octet for its leading space, so it carries up to `MAX_LINE_OCTETS - 1` content octets.
fn fold_line(out: &mut String, line: &str) {
    let mut remaining = line;
    let mut budget = MAX_LINE_OCTETS;
    loop {
        let take = char_boundary_within(remaining, budget);
        out.push_str(&remaining[..take]);
        remaining = &remaining[take..];
        if remaining.is_empty() {
            return;
        }
        // A continuation line: CRLF, a single leading space, and a budget one
        // octet smaller to account for that space.
        out.push_str("\r\n ");
        budget = MAX_LINE_OCTETS - 1;
    }
}

// At least one character is always taken (a `budget` smaller than the next character's width still advances by that whole character) so folding cannot loop forever.
fn char_boundary_within(value: &str, budget: usize) -> usize {
    if value.len() <= budget {
        return value.len();
    }
    let mut last = 0;
    for (index, _) in value.char_indices() {
        if index > budget {
            break;
        }
        last = index;
    }
    if last == 0 {
        // The first character alone exceeds the budget; take it whole rather
        // than emit an empty chunk (keeps the output valid UTF-8 and terminating).
        value
            .char_indices()
            .nth(1)
            .map_or(value.len(), |(next, _)| next)
    } else {
        last
    }
}

fn format_utc(at: Timestamp) -> String {
    at.strftime("%Y%m%dT%H%M%SZ").to_string()
}

// CRs are dropped so a CRLF in the source collapses to a single `\n`.
fn escape_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod test {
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
}
