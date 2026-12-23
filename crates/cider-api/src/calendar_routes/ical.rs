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
use cider_storage::Storage;

use crate::calendar_routes::items::{self, AlbumDay, CalendarItem, MovieDay};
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
            CalendarItem::Album(album) => render_album(&mut out, album, now),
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

fn render_album(out: &mut String, AlbumDay { release, facets }: &AlbumDay, now: Timestamp) {
    let description = match facets.total {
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
mod test;
