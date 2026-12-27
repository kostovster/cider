// The `GET /api/calendar.ics` feed is public and carries ONLY the `?token=` it was issued — never an api key.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

use cider_api::series_routes::port::{CalendarEntry, SeriesLibrary};
use cider_api::series_routes::test_fake::FakeSeriesLibrary;
use cider_api::test_util::{bearer, seed_admin_key};
use cider_api::{ClientQueue, EventHub, RouterDeps, build_router};
use cider_common::rfc3339;
use cider_core::{
    Episode, EpisodeHistoryKind, GrabTargetKind, PartialDate, Series, SeriesStatus, TvdbId,
};
use cider_search::{QueueItemView, QueueStateView};
use cider_storage::test_util::{self, Placement, TestStorage, storage};
use cider_storage::{GrabTarget, NewEpisode, NewEpisodeHistory, NewGrab, NewTrack, Storage};
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt as _;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};

struct Harness {
    router: axum::Router,
    key: String,
    storage: Storage,
    hub: EventHub,
    _dir: TempDir,
}

fn seed_entry(aired_at: Timestamp) -> CalendarEntry {
    let series = Series {
        id: 7,
        tvdb_id: TvdbId::try_from(81_189_u32).expect("tvdb"),
        tmdb_id: None,
        imdb_id: None,
        title: "Breaking Bad".to_owned(),
        original_title: None,
        original_language: None,
        year: Some(2008),
        status: SeriesStatus::Ended,
        overview: Some("A teacher, a comma, a; semicolon.".to_owned()),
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
    };
    let episode = Episode {
        id: 42,
        series_id: 7,
        season_id: 9,
        number: 7,
        absolute_number: Some(27),
        title: Some("One Minute".to_owned()),
        aired_at: Some(aired_at),
        monitored: true,
    };
    CalendarEntry {
        episode,
        series,
        season_number: 3,
        has_file: false,
        size_bytes: None,
        season_episode_count: 13,
        last_search_at: None,
    }
}

async fn seed_series_and_season(storage: &Storage) -> (i64, i64) {
    let root = storage
        .root_folders()
        .create(&cider_storage::NewRootFolder {
            path: "/tv".to_owned(),
            media_type: cider_core::MediaType::Tv,
            created_at: Timestamp::now(),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&cider_storage::NewQualityProfile {
            profile: cider_core::QualityProfile {
                upgrade_allowed: false,
                ..test_util::quality_profile(
                    "tv",
                    cider_core::MediaType::Tv,
                    &[],
                    cider_core::QualityTier::WebDl1080p,
                )
            },
            created_at: Timestamp::now(),
        })
        .await
        .expect("profile");
    let placement = Placement {
        root_folder_id: root.id,
        quality_profile_id: profile.id,
    };
    let series = storage
        .series()
        .create(&cider_storage::NewSeries {
            year: Some(2008),
            status: SeriesStatus::Ended,
            added_at: Timestamp::now(),
            ..test_util::new_series(81_189, "Breaking Bad", placement)
        })
        .await
        .expect("series");
    let season = storage
        .seasons()
        .create(&cider_storage::NewSeason {
            series_id: series.id,
            number: 3,
            monitored: true,
        })
        .await
        .expect("season");
    (series.id, season.id)
}

async fn harness(entries: Vec<CalendarEntry>) -> Harness {
    harness_inner(Some(entries)).await
}

async fn harness_disabled() -> Harness {
    harness_inner(None).await
}

async fn harness_inner(entries: Option<Vec<CalendarEntry>>) -> Harness {
    let TestStorage { storage, dir } = storage().await;
    let key = seed_admin_key(&storage).await;
    // Seed a series + season (number 3) so the feed's season-number lookup
    // resolves S03, then rebind the seeded entries onto those real row ids.
    let (series_id, season_id) = seed_series_and_season(&storage).await;
    let library = entries.map(|entries| -> Arc<dyn SeriesLibrary> {
        let calendar = entries
            .into_iter()
            .map(|mut e| {
                e.series.id = series_id;
                e.episode.series_id = series_id;
                e.episode.season_id = season_id;
                e
            })
            .collect();
        Arc::new(FakeSeriesLibrary::default().seed_calendar(calendar))
    });
    let hub = EventHub::new();
    let (router, _token) = build_router(RouterDeps {
        series: library,
        events: hub.clone(),
        ..RouterDeps::for_tests(storage.clone())
    });
    Harness {
        router,
        key,
        storage,
        hub,
        _dir: dir,
    }
}

impl Harness {
    async fn send(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        cider_api::test_util::send(&self.router, method, uri, &[bearer(&self.key)], body).await
    }

    async fn fetch_ics(&self, query: &str) -> (StatusCode, Option<String>, String) {
        let request = Request::builder()
            .method("GET")
            .uri(format!("/api/calendar.ics{query}"))
            .body(Body::empty())
            .expect("request");
        let resp = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("response");
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        (
            status,
            content_type,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    async fn close(self) {
        self.storage.close().await;
    }
}

fn assert_valid_icalendar(doc: &str) {
    assert!(
        doc.starts_with("BEGIN:VCALENDAR\r\n"),
        "must open VCALENDAR: {doc}"
    );
    assert!(
        doc.trim_end_matches("\r\n").ends_with("END:VCALENDAR"),
        "must close VCALENDAR: {doc}",
    );
    assert_eq!(1, doc.matches("BEGIN:VCALENDAR\r\n").count());
    assert_eq!(1, doc.matches("END:VCALENDAR\r\n").count());
    assert!(doc.contains("VERSION:2.0\r\n"), "VERSION required");
    assert!(doc.contains("PRODID:"), "PRODID required");
    // Balanced VEVENT blocks, each with a UID + DTSTART (RFC 5545 §3.6.1).
    let begins = doc.matches("BEGIN:VEVENT\r\n").count();
    let ends = doc.matches("END:VEVENT\r\n").count();
    assert_eq!(begins, ends, "VEVENT BEGIN/END must balance");
    assert_eq!(
        begins,
        doc.matches("UID:").count(),
        "each VEVENT needs a UID"
    );
    assert_eq!(
        begins,
        doc.matches("\r\nDTSTART").count(),
        "each VEVENT needs DTSTART"
    );
    // Every physical line is CRLF-terminated (no lone LF anywhere).
    for line in doc.split("\r\n") {
        assert!(!line.contains('\n'), "lone LF found in line: {line:?}");
    }
}

#[tokio::test]
async fn mint_then_subscribe_feed_returns_valid_ical_with_the_episode() {
    let now = Timestamp::now();
    let harness = harness(vec![seed_entry(now)]).await;

    // Mint a token via the authenticated endpoint; the plaintext comes back once.
    let (status, body) = harness
        .send(
            "POST",
            "/api/calendar/tokens",
            Some(serde_json::json!({ "name": "phone" })),
        )
        .await;
    assert_eq!(StatusCode::CREATED, status, "mint: {body}");
    let token = body["token"].as_str().expect("plaintext token").to_owned();
    assert!(token.starts_with("cal_"), "token carries the cal_ marker");
    assert_eq!("phone", body["name"].as_str().expect("name"));
    assert!(body["expires_at"].is_null(), "no expiry by default");

    // Subscribe to the PUBLIC feed with that token only (no api key).
    let (status, content_type, doc) = harness.fetch_ics(&format!("?token={token}")).await;
    assert_eq!(StatusCode::OK, status, "feed body: {doc}");
    assert_eq!(
        Some("text/calendar; charset=utf-8".to_owned()),
        content_type,
    );
    assert_valid_icalendar(&doc);
    // The seeded episode is rendered as a VEVENT with the SxxEyy summary.
    assert!(
        doc.contains("SUMMARY:Breaking Bad - S03E07 - One Minute\r\n"),
        "feed must contain the seeded episode: {doc}",
    );
    assert!(doc.contains("UID:episode-42@cider.local\r\n"));
    // The DESCRIPTION's comma + semicolon are RFC-5545-escaped.
    assert!(
        doc.contains("DESCRIPTION:A teacher\\, a comma\\, a\\; semicolon.\r\n"),
        "special chars must be escaped: {doc}",
    );
    harness.close().await;
}

#[tokio::test]
async fn feed_without_a_token_is_rejected() {
    let harness = harness(vec![seed_entry(Timestamp::now())]).await;
    // No `?token=` at all → the query extractor rejects the request (400).
    let (status, _ct, _doc) = harness.fetch_ics("").await;
    assert!(
        status == StatusCode::BAD_REQUEST || status == StatusCode::UNAUTHORIZED,
        "missing token must not serve a feed, got {status}",
    );
    harness.close().await;
}

#[tokio::test]
async fn feed_with_a_bogus_token_is_401() {
    let harness = harness(vec![seed_entry(Timestamp::now())]).await;
    let (status, _ct, _doc) = harness
        .fetch_ics("?token=cal_not-a-real-token-000000000000")
        .await;
    assert_eq!(StatusCode::UNAUTHORIZED, status);
    harness.close().await;
}

#[tokio::test]
async fn feed_with_a_revoked_token_is_401() {
    let harness = harness(vec![seed_entry(Timestamp::now())]).await;
    let (_status, body) = harness
        .send("POST", "/api/calendar/tokens", Some(serde_json::json!({})))
        .await;
    let id = body["id"].as_i64().expect("id");
    let token = body["token"].as_str().expect("token").to_owned();

    // Works before revoke.
    let (status, _ct, _doc) = harness.fetch_ics(&format!("?token={token}")).await;
    assert_eq!(StatusCode::OK, status);

    // Revoke it, then the same token is rejected.
    let (status, _) = harness
        .send("DELETE", &format!("/api/calendar/tokens/{id}"), None)
        .await;
    assert_eq!(StatusCode::NO_CONTENT, status);
    let (status, _ct, _doc) = harness.fetch_ics(&format!("?token={token}")).await;
    assert_eq!(StatusCode::UNAUTHORIZED, status, "revoked token must 401");
    harness.close().await;
}

#[tokio::test]
async fn feed_with_an_expired_token_is_401() {
    // A 1-second lifetime; the token is minted then waited past.
    let harness = harness(vec![seed_entry(Timestamp::now())]).await;
    let (_status, body) = harness
        .send(
            "POST",
            "/api/calendar/tokens",
            Some(serde_json::json!({"expires_in_secs": 1})),
        )
        .await;
    let token = body["token"].as_str().expect("token").to_owned();
    let expires_at = body["expires_at"].as_i64().expect("expiry applied");
    assert!(expires_at > 0, "the requested lifetime was applied");

    // Sleep just past the 1s expiry window, then the feed rejects it.
    tokio::time::sleep(std::time::Duration::try_from(SignedDuration::from_secs(2)).expect("dur"))
        .await;
    let (status, _ct, _doc) = harness.fetch_ics(&format!("?token={token}")).await;
    assert_eq!(StatusCode::UNAUTHORIZED, status, "expired token must 401");
    harness.close().await;
}

#[tokio::test]
async fn feed_with_the_series_port_unwired_still_carries_movie_releases() {
    let harness = harness_disabled().await;
    seed_movie_released_tomorrow(&harness.storage).await;
    let (_status, minted) = harness
        .send("POST", "/api/calendar/tokens", Some(serde_json::json!({})))
        .await;
    let token = minted["token"].as_str().expect("token").to_owned();

    let (status, _ct, doc) = harness.fetch_ics(&format!("?token={token}")).await;

    assert_eq!(StatusCode::OK, status, "feed body: {doc}");
    assert_valid_icalendar(&doc);
    assert_eq!(
        vec![vec![
            "UID:movie-1-home@cider.local".to_owned(),
            format!(
                "DTSTART;VALUE=DATE:{}",
                day_of(Timestamp::now() + SignedDuration::from_hours(24))
            ),
            "SUMMARY:Fight Club - Digital release".to_owned(),
            "DESCRIPTION:Searching starts that day.".to_owned(),
        ]],
        events(&doc),
        "an all-day event saying when the search opens: {doc}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_feed_never_says_cider_searches_for_a_movie_it_already_holds() {
    let harness = harness_disabled().await;
    seed_movie_released_tomorrow(&harness.storage).await;
    let digital = Timestamp::now() - SignedDuration::from_hours(24 * 2);
    set_release_dates(&harness.storage, None, digital).await;
    import_the_movies_file(&harness.storage).await;
    let (_status, minted) = harness
        .send("POST", "/api/calendar/tokens", Some(serde_json::json!({})))
        .await;
    let token = minted["token"].as_str().expect("token").to_owned();

    let (status, _ct, doc) = harness.fetch_ics(&format!("?token={token}")).await;

    assert_eq!(StatusCode::OK, status, "feed body: {doc}");
    assert_eq!(
        vec![vec![
            "UID:movie-1-home@cider.local".to_owned(),
            format!("DTSTART;VALUE=DATE:{}", day_of(digital)),
            "SUMMARY:Fight Club - Digital release".to_owned(),
            "DESCRIPTION:In the library.".to_owned(),
        ]],
        events(&doc),
        "a movie cider already holds is not being searched for: {doc}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_calendar_serves_no_search_opening_for_a_movie_it_already_holds() {
    let harness = harness_disabled().await;
    seed_movie_released_tomorrow(&harness.storage).await;
    let digital = whole_second(Timestamp::now() - SignedDuration::from_hours(24 * 2));
    set_release_dates(&harness.storage, None, digital).await;
    import_the_movies_file(&harness.storage).await;

    let (status, body) = harness
        .send("GET", &format!("/api/calendar?{}", calendar_window()), None)
        .await;

    assert_eq!(StatusCode::OK, status, "calendar: {body}");
    // The movie view's other fields are left out: they depend on the time of
    // the request.
    assert_eq!(
        vec![serde_json::json!([
            "movie",
            "Fight Club",
            "digital",
            rfc3339::print(digital),
            null,
            "available",
        ])],
        body.as_array()
            .expect("items")
            .iter()
            .map(|item| {
                serde_json::json!([
                    item["kind"],
                    item["movie"]["title"],
                    item["release"],
                    item["date"],
                    item["search"],
                    item["movie"]["state"],
                ])
            })
            .collect::<Vec<_>>(),
        "a movie cider already holds has no search opening: {body}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_monitored_calendar_keeps_a_held_movie_cider_stopped_watching() {
    let harness = harness_disabled().await;
    seed_movie_released_tomorrow(&harness.storage).await;
    let digital = Timestamp::now() - SignedDuration::from_hours(24 * 2);
    set_release_dates(&harness.storage, None, digital).await;
    import_the_movies_file(&harness.storage).await;
    harness
        .storage
        .movies()
        .set_monitored(1, false)
        .await
        .expect("unmonitor");

    let (status, body) = harness
        .send("GET", &format!("/api/calendar?{}", calendar_window()), None)
        .await;

    assert_eq!(StatusCode::OK, status, "calendar: {body}");
    assert_eq!(
        vec![serde_json::json!(["Fight Club", "available"])],
        body.as_array()
            .expect("items")
            .iter()
            .map(|item| serde_json::json!([item["movie"]["title"], item["movie"]["state"]]))
            .collect::<Vec<_>>(),
        "a movie unmonitored once its file arrived stays on the calendar: {body}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_monitored_calendar_leaves_out_an_unmonitored_movie_without_its_file() {
    let harness = harness_disabled().await;
    seed_movie_released_tomorrow(&harness.storage).await;
    harness
        .storage
        .movies()
        .set_monitored(1, false)
        .await
        .expect("unmonitor");

    let (status, body) = harness
        .send("GET", &format!("/api/calendar?{}", calendar_window()), None)
        .await;

    assert_eq!(
        (StatusCode::OK, serde_json::json!([])),
        (status, body),
        "an unmonitored movie cider does not hold is off the monitored calendar",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_feed_keeps_a_held_movie_cider_stopped_watching() {
    let harness = harness_disabled().await;
    seed_movie_released_tomorrow(&harness.storage).await;
    let digital = Timestamp::now() - SignedDuration::from_hours(24 * 2);
    set_release_dates(&harness.storage, None, digital).await;
    import_the_movies_file(&harness.storage).await;
    harness
        .storage
        .movies()
        .set_monitored(1, false)
        .await
        .expect("unmonitor");
    let (_status, minted) = harness
        .send("POST", "/api/calendar/tokens", Some(serde_json::json!({})))
        .await;
    let token = minted["token"].as_str().expect("token").to_owned();

    let (status, _ct, doc) = harness.fetch_ics(&format!("?token={token}")).await;

    assert_eq!(StatusCode::OK, status, "feed body: {doc}");
    assert_eq!(
        vec![vec![
            "UID:movie-1-home@cider.local".to_owned(),
            format!("DTSTART;VALUE=DATE:{}", day_of(digital)),
            "SUMMARY:Fight Club - Digital release".to_owned(),
            "DESCRIPTION:In the library.".to_owned(),
        ]],
        events(&doc),
        "the feed carries what arrived after cider stopped watching it: {doc}",
    );
    harness.close().await;
}

#[tokio::test]
async fn list_is_redacted_and_round_trips_the_minted_tokens() {
    let harness = harness(Vec::new()).await;
    let (_s, first) = harness
        .send(
            "POST",
            "/api/calendar/tokens",
            Some(serde_json::json!({ "name": "a" })),
        )
        .await;
    let (_s, second) = harness
        .send(
            "POST",
            "/api/calendar/tokens",
            Some(serde_json::json!({ "name": "b" })),
        )
        .await;
    let first_token = first["token"].as_str().expect("token").to_owned();

    let (status, list) = harness.send("GET", "/api/calendar/tokens", None).await;
    assert_eq!(StatusCode::OK, status);
    let rows = list.as_array().expect("array");
    assert_eq!(2, rows.len());
    for row in rows {
        // The redacted view carries no hash and no plaintext.
        assert!(row.get("token").is_none(), "list must not carry plaintext");
        assert!(
            row.get("token_hash").is_none(),
            "list must not carry a hash"
        );
        let rendered = row.to_string();
        assert!(
            !rendered.contains(&first_token),
            "list row must not leak the plaintext: {rendered}",
        );
        assert!(
            row.get("prefix").is_some(),
            "prefix is shown for identification"
        );
    }
    assert_eq!("a", first["name"].as_str().expect("name"));
    assert_eq!("b", second["name"].as_str().expect("name"));
    harness.close().await;
}
#[tokio::test]
async fn the_calendar_settings_route_is_gone() {
    let harness = harness(Vec::new()).await;

    let (status, body) = harness
        .send(
            "PUT",
            "/api/calendar-settings",
            Some(serde_json::json!({"default_token_expiry_secs": 3_600})),
        )
        .await;

    assert_eq!(
        (StatusCode::NOT_FOUND, serde_json::json!("not_found")),
        (status, body["code"].clone()),
        "calendar-feed links take no default expiry, so the setting's route is gone: {body}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_calendar_lists_a_movies_release_beside_the_episodes() {
    let harness = harness(vec![seed_entry(Timestamp::now())]).await;
    seed_movie_released_tomorrow(&harness.storage).await;

    let (status, body) = harness
        .send("GET", &format!("/api/calendar?{}", calendar_window()), None)
        .await;

    assert_eq!(StatusCode::OK, status, "calendar: {body}");
    // Each item by its kind, title and release; the dates and the views'
    // other fields depend on the time of the request.
    assert_eq!(
        vec![
            serde_json::json!(["episode", "Breaking Bad", null]),
            serde_json::json!(["movie", "Fight Club", "digital"]),
        ],
        body.as_array()
            .expect("items")
            .iter()
            .map(|item| {
                let title = item["series"]["title"]
                    .as_str()
                    .or_else(|| item["movie"]["title"].as_str());
                serde_json::json!([item["kind"], title, item.get("release")])
            })
            .collect::<Vec<_>>(),
        "the movie's digital release beside the episode: {body}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_calendar_serves_an_episodes_season_total_and_its_own_last_search() {
    let mut entry = seed_entry(Timestamp::now());
    let series_searched = Timestamp::from_second(2_000).expect("ts");
    let episode_searched = Timestamp::from_second(1_000).expect("ts");
    entry.series.last_search_at = Some(series_searched);
    entry.last_search_at = Some(episode_searched);
    let harness = harness(vec![entry]).await;

    let (status, body) = harness
        .send("GET", &format!("/api/calendar?{}", calendar_window()), None)
        .await;

    assert_eq!(StatusCode::OK, status, "calendar: {body}");
    let episode = body
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["kind"] == "episode")
        .expect("the episode");
    // Left out: `kind`, `season_number`, the episode view and the series' other
    // fields; the episode's `state` depends on the time of the request.
    assert_eq!(
        serde_json::json!([
            13,
            rfc3339::print(episode_searched),
            rfc3339::print(series_searched)
        ]),
        serde_json::json!([
            episode.get("season_episode_count"),
            episode.get("last_search_at"),
            episode["series"]["last_search_at"],
        ]),
        "the season's total and the episode's own search, beside its series': {body}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_calendar_without_the_tv_library_lists_a_movies_two_days_and_when_its_search_opens() {
    let harness = harness_disabled().await;
    seed_movie_released_tomorrow(&harness.storage).await;
    let digital = whole_second(Timestamp::now() + SignedDuration::from_hours(24));
    set_release_dates(
        &harness.storage,
        Some(Timestamp::now() - SignedDuration::from_hours(24 * 2)),
        digital,
    )
    .await;

    let (status, body) = harness
        .send("GET", &format!("/api/calendar?{}", calendar_window()), None)
        .await;

    assert_eq!(StatusCode::OK, status, "calendar: {body}");
    let open = serde_json::json!({ "kind": "open" });
    // The movie view's other fields and the items' `date` are left out: they
    // depend on the time of the request.
    let items: Vec<Value> = body
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            serde_json::json!([
                item["kind"],
                item["movie"]["title"],
                item["release"],
                item["search"],
                item["movie"]["state"],
            ])
        })
        .collect();
    assert_eq!(
        vec![
            serde_json::json!(["movie", "Fight Club", "cinema", open, "missing"]),
            serde_json::json!(["movie", "Fight Club", "digital", open, "missing"]),
        ],
        items,
        "a movie in cinemas is searched before its digital release, on both of its days: {body}",
    );
    harness.close().await;
}

#[tokio::test]
async fn a_cinema_day_carries_since_when_the_movie_is_only_in_cinemas() {
    let harness = harness_disabled().await;
    seed_movie_released_tomorrow(&harness.storage).await;
    let since = whole_second(Timestamp::now() - SignedDuration::from_hours(24 * 2));
    set_release_dates(
        &harness.storage,
        Some(since),
        whole_second(Timestamp::now() + SignedDuration::from_hours(24)),
    )
    .await;

    let (status, body) = harness
        .send("GET", &format!("/api/calendar?{}", calendar_window()), None)
        .await;

    assert_eq!(StatusCode::OK, status, "calendar: {body}");
    let served = serde_json::json!(cider_common::rfc3339::print(since));
    assert_eq!(
        vec![served.clone(), served],
        body.as_array()
            .expect("items")
            .iter()
            .map(|item| item["movie"]["only_in_cinemas_since"].clone())
            .collect::<Vec<_>>(),
        "on its cinema day and on its digital day still ahead: {body}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_feed_carries_a_movies_release() {
    let aired_at = Timestamp::now();
    let harness = harness(vec![seed_entry(aired_at)]).await;
    seed_movie_released_tomorrow(&harness.storage).await;
    let (_status, minted) = harness
        .send(
            "POST",
            "/api/calendar/tokens",
            Some(serde_json::json!({ "name": "phone" })),
        )
        .await;
    let token = minted["token"].as_str().expect("token").to_owned();

    let (status, _content_type, doc) = harness.fetch_ics(&format!("?token={token}")).await;

    assert_eq!(StatusCode::OK, status, "feed body: {doc}");
    assert_eq!(
        vec![
            vec![
                "UID:episode-42@cider.local".to_owned(),
                format!("DTSTART:{}", aired_at.strftime("%Y%m%dT%H%M%SZ")),
                format!(
                    "DTEND:{}",
                    (aired_at + SignedDuration::from_mins(30)).strftime("%Y%m%dT%H%M%SZ")
                ),
                "SUMMARY:Breaking Bad - S03E07 - One Minute".to_owned(),
                "DESCRIPTION:A teacher\\, a comma\\, a\\; semicolon.".to_owned(),
            ],
            vec![
                "UID:movie-1-home@cider.local".to_owned(),
                format!(
                    "DTSTART;VALUE=DATE:{}",
                    day_of(Timestamp::now() + SignedDuration::from_hours(24))
                ),
                "SUMMARY:Fight Club - Digital release".to_owned(),
                "DESCRIPTION:Searching starts that day.".to_owned(),
            ],
        ],
        events(&doc),
        "the subscribed calendar shows the episode and the movie's digital release: {doc}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_feed_writes_an_episode_aired_on_a_date_only_as_an_all_day_event() {
    let aired_on = Timestamp::now().to_zoned(TimeZone::UTC).date();
    let harness = harness(vec![seed_entry(
        aired_on
            .to_zoned(TimeZone::UTC)
            .expect("midnight")
            .timestamp(),
    )])
    .await;
    let (_status, minted) = harness
        .send(
            "POST",
            "/api/calendar/tokens",
            Some(serde_json::json!({ "name": "phone" })),
        )
        .await;
    let token = minted["token"].as_str().expect("token").to_owned();

    let (status, _content_type, doc) = harness.fetch_ics(&format!("?token={token}")).await;

    assert_eq!(StatusCode::OK, status, "feed body: {doc}");
    assert_eq!(
        vec![vec![
            "UID:episode-42@cider.local".to_owned(),
            format!("DTSTART;VALUE=DATE:{}", aired_on.strftime("%Y%m%d")),
            "SUMMARY:Breaking Bad - S03E07 - One Minute".to_owned(),
            "DESCRIPTION:A teacher\\, a comma\\, a\\; semicolon.".to_owned(),
        ]],
        events(&doc),
        "an air date without a time is the whole day: {doc}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_calendar_lists_an_albums_release() {
    let harness = harness(vec![seed_entry(Timestamp::now())]).await;
    let released_at = whole_second(Timestamp::now() + SignedDuration::from_hours(24 * 3));
    let (album, artist) = seed_album_releasing_on(&harness.storage, released_at).await;

    let (status, body) = harness
        .send("GET", &format!("/api/calendar?{}", calendar_window()), None)
        .await;

    assert_eq!(StatusCode::OK, status, "calendar: {body}");
    assert_eq!(
        Some(&serde_json::json!({
            "kind": "album",
            "id": album,
            "title": "Low Season",
            "release_type": "Ep",
            "cover_art_url": null,
            "monitored": true,
            "artist_id": artist,
            "artist_name": "Axel Boman",
            "date": rfc3339::print(released_at),
            "track_count": 0,
            "state": "upcoming",
        })),
        body.as_array().expect("items").get(1),
        "the album's release follows the episode: {body}",
    );
    harness.close().await;
}

#[tokio::test]
async fn an_album_stands_on_the_day_it_comes_out_and_not_on_new_years_day() {
    let harness = harness(Vec::new()).await;
    let its_day = PartialDate::parse("2027-01-08")
        .expect("a date")
        .first_day();
    seed_album_releasing_on(&harness.storage, its_day).await;
    let (_status, minted) = harness
        .send("POST", "/api/calendar/tokens", Some(serde_json::json!({})))
        .await;
    let token = minted["token"].as_str().expect("token").to_owned();

    let mut days = Vec::new();
    for window in [
        "start=2027-01-01T00:00:00Z&end=2027-01-02T00:00:00Z",
        "start=2027-01-08T00:00:00Z&end=2027-01-09T00:00:00Z",
    ] {
        let (_status, body) = harness
            .send("GET", &format!("/api/calendar?{window}"), None)
            .await;
        let (_status, _ct, doc) = harness.fetch_ics(&format!("?token={token}&{window}")).await;
        let served: Vec<Value> = body
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["date"].clone())
            .collect();
        let fed: Vec<String> = events(&doc)
            .into_iter()
            .flatten()
            .filter(|line| line.starts_with("DTSTART"))
            .collect();
        days.push((served, fed));
    }

    assert_eq!(
        vec![
            (Vec::new(), Vec::new()),
            (
                vec![serde_json::json!("2027-01-08T00:00:00+00:00")],
                vec!["DTSTART;VALUE=DATE:20270108".to_owned()],
            ),
        ],
        days,
        "New Year's Day lists nothing, and its own day lists the album, in the page and the feed",
    );
    harness.close().await;
}

#[tokio::test]
async fn an_episode_a_movie_and_an_album_downloading_now_read_so_on_the_calendar() {
    let day = SignedDuration::from_hours(24);
    let aired_at = Timestamp::now() - day * 2;
    // The first episode the empty database takes.
    let mut downloading = seed_entry(aired_at);
    downloading.episode.id = 1;
    let harness = harness(vec![downloading, seed_entry(aired_at)]).await;
    let storage = &harness.storage;
    let season = storage
        .seasons()
        .by_series(1)
        .await
        .expect("seasons")
        .remove(0);
    let episode = storage
        .episodes()
        .create(&NewEpisode {
            series_id: season.series_id,
            season_id: season.id,
            number: 7,
            absolute_number: None,
            title: None,
            aired_at: Some(aired_at),
            monitored: true,
        })
        .await
        .expect("episode");
    seed_movie_released_tomorrow(storage).await;
    let released_at = Timestamp::now() - day;
    set_release_dates(storage, None, released_at).await;
    let (album, _artist) = seed_album_releasing_on(storage, released_at).await;
    storage
        .tracks()
        .create(&NewTrack {
            album_id: album,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Low Season".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("track");
    let uri = format!("/api/calendar?{}", calendar_window());

    let (_, idle) = harness.send("GET", &uri, None).await;
    let mut in_flight = Vec::new();
    for (kind, id) in [
        (GrabTargetKind::Series, season.series_id),
        (GrabTargetKind::Movie, 1),
        (GrabTargetKind::Album, album),
    ] {
        let covered = (kind == GrabTargetKind::Series).then_some(episode.id);
        in_flight.push(start_download(storage, GrabTarget { kind, id }, covered).await);
    }
    harness
        .hub
        .publish_client_queue(1, ClientQueue::answering(in_flight));
    let (_, busy) = harness.send("GET", &uri, None).await;
    harness.hub.publish_client_queue(1, ClientQueue::Unread);
    let (_, unread) = harness.send("GET", &uri, None).await;

    let missing = vec![
        "episode missing",
        "episode missing",
        "movie missing",
        "album missing",
    ];
    assert_eq!(
        [
            missing.clone(),
            vec![
                "episode downloading",
                "episode missing",
                "movie downloading",
                "album downloading",
            ],
            missing,
        ],
        [&idle, &busy, &unread].map(served_states),
        "before the grabs, while their client lists them, and once it cannot be read: {busy}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_calendar_prints_a_release_date_as_rfc3339_with_a_utc_offset() {
    let harness = harness_disabled().await;
    seed_album_releasing_on(
        &harness.storage,
        "2026-12-08T00:00:00Z".parse().expect("the instant parses"),
    )
    .await;

    let (status, body) = harness
        .send(
            "GET",
            "/api/calendar?start=2026-12-01T00:00:00Z&end=2026-12-31T00:00:00Z",
            None,
        )
        .await;

    assert_eq!(StatusCode::OK, status, "calendar: {body}");
    assert_eq!(
        vec![serde_json::json!("2026-12-08T00:00:00+00:00")],
        body.as_array()
            .expect("items")
            .iter()
            .map(|item| item["date"].clone())
            .collect::<Vec<_>>(),
        "the album's release date: {body}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_feed_lists_a_movies_cinema_and_home_days_and_an_album_as_all_day_events() {
    let harness = harness_disabled().await;
    seed_movie_released_tomorrow(&harness.storage).await;
    let cinema = Timestamp::now() - SignedDuration::from_hours(24 * 2);
    set_release_dates(
        &harness.storage,
        Some(cinema),
        Timestamp::now() + SignedDuration::from_hours(24),
    )
    .await;
    let released_at = Timestamp::now() + SignedDuration::from_hours(24 * 3);
    let (album, _artist) = seed_album_releasing_on(&harness.storage, released_at).await;
    let (_status, minted) = harness
        .send("POST", "/api/calendar/tokens", Some(serde_json::json!({})))
        .await;
    let token = minted["token"].as_str().expect("token").to_owned();

    let (status, _ct, doc) = harness.fetch_ics(&format!("?token={token}")).await;

    assert_eq!(StatusCode::OK, status, "feed body: {doc}");
    assert_valid_icalendar(&doc);
    assert_eq!(
        vec![
            vec![
                "UID:movie-1-cinema@cider.local".to_owned(),
                format!("DTSTART;VALUE=DATE:{}", day_of(cinema)),
                "SUMMARY:Fight Club - In cinemas".to_owned(),
                "DESCRIPTION:cider already searches for it.".to_owned(),
            ],
            vec![
                "UID:movie-1-home@cider.local".to_owned(),
                format!(
                    "DTSTART;VALUE=DATE:{}",
                    day_of(Timestamp::now() + SignedDuration::from_hours(24))
                ),
                "SUMMARY:Fight Club - Digital release".to_owned(),
                "DESCRIPTION:cider already searches for it.".to_owned(),
            ],
            vec![
                format!("UID:album-{album}@cider.local"),
                format!("DTSTART;VALUE=DATE:{}", day_of(released_at)),
                "SUMMARY:Axel Boman - Low Season".to_owned(),
            ],
        ],
        events(&doc),
        "the cinema day, the home day and the album, each an all-day event: {doc}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_monitored_calendar_leaves_out_an_unmonitored_album_without_its_files() {
    let harness = harness_disabled().await;
    let released_at = whole_second(Timestamp::now() - SignedDuration::from_hours(24 * 2));
    let (album, _artist) = seed_album_releasing_on(&harness.storage, released_at).await;
    harness
        .storage
        .tracks()
        .create(&cider_storage::NewTrack {
            album_id: album,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Low Season".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("track");
    harness
        .storage
        .albums()
        .set_monitored(album, false)
        .await
        .expect("unmonitor");

    let (status, body) = harness
        .send("GET", &format!("/api/calendar?{}", calendar_window()), None)
        .await;

    assert_eq!(
        (StatusCode::OK, serde_json::json!([])),
        (status, body),
        "an unmonitored album cider holds no track of is off the monitored calendar",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_monitored_calendar_keeps_a_held_album_cider_stopped_watching() {
    let harness = harness_disabled().await;
    let released_at = whole_second(Timestamp::now() - SignedDuration::from_hours(24 * 2));
    let (album, _artist) = seed_album_releasing_on(&harness.storage, released_at).await;
    let track = harness
        .storage
        .tracks()
        .create(&cider_storage::NewTrack {
            album_id: album,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Low Season".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("track");
    harness
        .storage
        .track_files()
        .insert(&cider_storage::NewTrackFile {
            track_id: track.id,
            path: "/music/Axel Boman/Low Season/01 Low Season.flac".to_owned(),
            size_bytes: 40_000_000,
            quality: Some(cider_core::QualityTier::Flac),
            parsed: None,
            imported_at: Timestamp::now() - SignedDuration::from_hours(24),
            grab_id: None,
        })
        .await
        .expect("track file");
    harness
        .storage
        .albums()
        .set_monitored(album, false)
        .await
        .expect("unmonitor");

    let (status, body) = harness
        .send("GET", &format!("/api/calendar?{}", calendar_window()), None)
        .await;

    assert_eq!(StatusCode::OK, status, "calendar: {body}");
    assert_eq!(
        vec![serde_json::json!(["album", "Low Season", 1, "available"])],
        body.as_array()
            .expect("items")
            .iter()
            .map(|item| {
                serde_json::json!([
                    item["kind"],
                    item["title"],
                    item["track_count"],
                    item["state"]
                ])
            })
            .collect::<Vec<_>>(),
        "an album unmonitored once its files arrived stays on the calendar: {body}",
    );
    harness.close().await;
}

#[tokio::test]
async fn the_calendar_and_the_feed_count_every_track_of_an_album_of_optional_tracks_alone() {
    let harness = harness_disabled().await;
    let released_at = whole_second(Timestamp::now() + SignedDuration::from_hours(24 * 3));
    let (album, _artist) = seed_album_releasing_on(&harness.storage, released_at).await;
    let tracks = harness.storage.tracks();
    let mut ids = Vec::new();
    for track_number in 1..=2 {
        let track = tracks
            .create(&NewTrack {
                album_id: album,
                mb_id: None,
                disc_number: 1,
                track_number,
                title: format!("Remix {track_number}"),
                duration_ms: None,
            })
            .await
            .expect("track");
        ids.push(track.id);
    }
    tracks
        .mark_edition_extras(album, &ids, Timestamp::now())
        .await
        .expect("mark");
    let (_status, minted) = harness
        .send("POST", "/api/calendar/tokens", Some(serde_json::json!({})))
        .await;
    let token = minted["token"].as_str().expect("token").to_owned();

    let (status, body) = harness
        .send("GET", &format!("/api/calendar?{}", calendar_window()), None)
        .await;
    let (_status, _ct, doc) = harness.fetch_ics(&format!("?token={token}")).await;

    assert_eq!(StatusCode::OK, status, "calendar: {body}");
    assert_eq!(serde_json::json!(2), body[0]["track_count"], "{body}");
    assert_eq!(
        vec![vec![
            format!("UID:album-{album}@cider.local"),
            format!("DTSTART;VALUE=DATE:{}", day_of(released_at)),
            "SUMMARY:Axel Boman - Low Season".to_owned(),
            "DESCRIPTION:2 tracks".to_owned(),
        ]],
        events(&doc),
        "{doc}",
    );
    harness.close().await;
}

async fn seed_album_releasing_on(storage: &Storage, released_at: Timestamp) -> (i64, i64) {
    let now = Timestamp::now();
    let root = storage
        .root_folders()
        .create(&cider_storage::NewRootFolder {
            path: "/music".to_owned(),
            media_type: cider_core::MediaType::Music,
            created_at: now,
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&cider_storage::NewQualityProfile {
            profile: cider_core::QualityProfile {
                upgrade_allowed: false,
                ..test_util::quality_profile(
                    "music",
                    cider_core::MediaType::Music,
                    &[cider_core::QualityTier::Flac],
                    cider_core::QualityTier::Flac,
                )
            },
            created_at: now,
        })
        .await
        .expect("profile");
    let metadata_profile = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    let artist = storage
        .artists()
        .create(&cider_storage::NewArtist {
            sort_name: "Boman, Axel".to_owned(),
            added_at: now,
            ..test_util::new_artist(
                "Axel Boman",
                Placement {
                    root_folder_id: root.id,
                    quality_profile_id: profile.id,
                },
                metadata_profile,
            )
        })
        .await
        .expect("artist");
    let album = storage
        .albums()
        .create(&cider_storage::NewAlbum {
            artist_id: artist.id,
            mb_id: None,
            title: "Low Season".to_owned(),
            release_type: cider_core::ReleaseType::Ep,
            released_at: Some(released_at),
            monitored: true,
        })
        .await
        .expect("album");
    (album.id, artist.id)
}

// Each item as its kind and the state it is served in.
fn served_states(body: &Value) -> Vec<String> {
    body.as_array()
        .expect("items")
        .iter()
        .map(|item| {
            let state = [&item["episode"], &item["movie"], item]
                .iter()
                .find_map(|view| view["state"].as_str())
                .expect("a served state");
            format!("{} {state}", item["kind"].as_str().expect("a kind"))
        })
        .collect()
}

// An open grab for `target`, of its episode `covered`, and its download as a client lists it.
async fn start_download(
    storage: &Storage,
    target: GrabTarget,
    covered: Option<i64>,
) -> QueueItemView {
    let handle = format!("{:?}", target.kind);
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(handle.clone()),
            media_target: Some(target),
            ..test_util::new_grab(&handle, &handle, 1_000)
        })
        .await
        .expect("grab");
    if let Some(episode_id) = covered {
        storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: None,
                quality: None,
                error: None,
                grab_id: Some(grab.id),
                created_at: Timestamp::now(),
            })
            .await
            .expect("the episode the grab covers");
    }
    downloading_item(&handle)
}

fn downloading_item(handle: &str) -> QueueItemView {
    QueueItemView {
        id: handle.to_owned(),
        client_id: 1,
        name: handle.to_owned(),
        client: "qbittorrent".to_owned(),
        category: "cider".to_owned(),
        progress: 0.5,
        state: QueueStateView::Downloading,
        size_bytes: 1_000,
        downloaded_bytes: 500,
        speed_bytes_per_sec: 10,
        eta_secs: None,
        save_path: "/downloads".to_owned(),
        movie_id: None,
        series_id: None,
        poster_url: None,
        album_id: None,
        artist_id: None,
        title: None,
        artist: None,
    }
}

fn whole_second(at: Timestamp) -> Timestamp {
    Timestamp::from_second(at.as_second()).expect("a whole second")
}

async fn set_release_dates(
    storage: &Storage,
    in_cinemas_at: Option<Timestamp>,
    digital_release_at: Timestamp,
) {
    let movies = storage.movies();
    let movie = movies
        .list(&cider_storage::MovieFilter::default())
        .await
        .expect("movies")
        .remove(0)
        .movie;
    movies
        .update_metadata(
            movie.id,
            &cider_storage::MovieMetadataPatch {
                imdb_id: None,
                title: movie.title.clone(),
                original_title: None,
                original_language: None,
                year: movie.year,
                runtime_minutes: None,
                overview: None,
                genres: Vec::new(),
                poster_url: None,
                backdrop_url: None,
                in_cinemas_at,
                digital_release_at: Some(digital_release_at),
                physical_release_at: None,
            },
            Timestamp::now(),
        )
        .await
        .expect("dates");
}

// Each VEVENT's lines but its `DTSTAMP`, which is the time of the request.
fn events(doc: &str) -> Vec<Vec<String>> {
    doc.split("BEGIN:VEVENT\r\n")
        .skip(1)
        .map(|event| {
            event
                .split("END:VEVENT")
                .next()
                .unwrap_or_default()
                .split("\r\n")
                .filter(|line| !line.is_empty() && !line.starts_with("DTSTAMP:"))
                .map(str::to_owned)
                .collect()
        })
        .collect()
}

fn day_of(at: Timestamp) -> String {
    at.strftime("%Y%m%d").to_string()
}

async fn seed_movie_released_tomorrow(storage: &Storage) {
    let now = Timestamp::now();
    let root = storage
        .root_folders()
        .create(&cider_storage::NewRootFolder {
            path: "/movies".to_owned(),
            media_type: cider_core::MediaType::Movies,
            created_at: now,
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&cider_storage::NewQualityProfile {
            profile: cider_core::QualityProfile {
                upgrade_allowed: false,
                ..test_util::quality_profile(
                    "movies",
                    cider_core::MediaType::Movies,
                    &[],
                    cider_core::QualityTier::WebDl1080p,
                )
            },
            created_at: now,
        })
        .await
        .expect("profile");
    let placement = Placement {
        root_folder_id: root.id,
        quality_profile_id: profile.id,
    };
    storage
        .movies()
        .create(&cider_storage::NewMovie {
            year: Some(1999),
            digital_release_at: Some(now + SignedDuration::from_hours(24)),
            added_at: now,
            ..test_util::new_movie(550, "Fight Club", placement)
        })
        .await
        .expect("movie");
}

fn calendar_window() -> String {
    let now = Timestamp::now();
    let start = (now - SignedDuration::from_hours(24 * 7)).strftime("%Y-%m-%dT%H:%M:%SZ");
    let end = (now + SignedDuration::from_hours(24 * 28)).strftime("%Y-%m-%dT%H:%M:%SZ");
    format!("start={start}&end={end}")
}

async fn import_the_movies_file(storage: &Storage) {
    storage
        .movie_files()
        .insert(&cider_storage::NewMovieFile {
            movie_id: 1,
            path: "/movies/Fight Club (1999)/Fight Club.mkv".to_owned(),
            size_bytes: 4_000_000_000,
            quality: cider_core::QualityTier::WebDl720p,
            added_at: Timestamp::now() - SignedDuration::from_hours(24),
            grab_id: None,
        })
        .await
        .expect("file");
}
