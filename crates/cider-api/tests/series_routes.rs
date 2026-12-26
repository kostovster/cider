// The series routes run behind a seedable `FakeSeriesLibrary` so the status-code mappings and wire shapes are asserted without a real TV orchestration and its metadata / search / download collaborators.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#![allow(clippy::similar_names)]

use std::sync::Arc;
use std::time::Duration;

use cider_api::series_routes::port::{
    CalendarEntry, SearchScope, SeasonWithCounts, SeriesDetail, SeriesLibrary, SeriesPatch,
};
use cider_api::series_routes::test_fake::FakeSeriesLibrary;
use cider_api::test_util::{bearer, seed_admin_key};
use cider_api::{ClientQueue, EventHub, RouterDeps, ServerEvent, build_router};
use cider_common::rfc3339;
use cider_core::{
    Episode, EpisodeHistory, EpisodeHistoryKind, GrabStatus, GrabTargetKind, ImdbId, MediaType,
    QualityTier, ReleaseProtocol, Season, Series, SeriesAlias, SeriesCandidate, SeriesStatus,
    TmdbId, TvdbId,
};
use cider_search::{
    IndexerFailureView, QueueItemView, QueueStateView, ReleaseView, ReleaseViewParts, ScoreView,
};
use cider_storage::AliasRefusal;
use cider_storage::EpisodeWithFile;
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{
    GrabTarget, NewEpisode, NewEpisodeHistory, NewGrab, NewSeason, NewSeries, Storage,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::broadcast::Receiver;

use axum::http::StatusCode;

struct Harness {
    router: axum::Router,
    key: String,
    library: Arc<FakeSeriesLibrary>,
    storage: Storage,
    hub: EventHub,
    _dir: TempDir,
    _dispatcher: tokio::task::JoinHandle<()>,
}

async fn harness(library: Arc<FakeSeriesLibrary>) -> Harness {
    harness_on(storage().await, library).await
}

async fn harness_on(seeded: TestStorage, library: Arc<FakeSeriesLibrary>) -> Harness {
    let TestStorage { storage, dir } = seeded;
    let key = seed_admin_key(&storage).await;
    let (event_bus, dispatcher) = cider_events::EventBus::start(
        cider_events::BusConfig {
            retry_schedule: Vec::new(),
            ..cider_events::BusConfig::default()
        },
        Vec::new(),
    )
    .expect("event bus");
    let hub = EventHub::new();
    let concrete: Arc<FakeSeriesLibrary> = Arc::clone(&library);
    let series: Arc<dyn SeriesLibrary> = concrete;
    let (router, _token) = build_router(RouterDeps {
        event_bus: Arc::new(event_bus),
        events: hub.clone(),
        series: Some(series),
        ..RouterDeps::for_tests(storage.clone())
    });
    Harness {
        router,
        key,
        library,
        storage,
        hub,
        _dir: dir,
        _dispatcher: dispatcher,
    }
}

async fn harness_disabled() -> Harness {
    let TestStorage { storage, dir } = storage().await;
    let key = seed_admin_key(&storage).await;
    let hub = EventHub::new();
    let (event_bus, dispatcher) =
        cider_events::EventBus::start(cider_events::BusConfig::default(), Vec::new())
            .expect("event bus");
    let (router, _token) = build_router(RouterDeps {
        event_bus: Arc::new(event_bus),
        events: hub.clone(),
        ..RouterDeps::for_tests(storage.clone())
    });
    Harness {
        router,
        key,
        library: Arc::new(FakeSeriesLibrary::default()),
        storage,
        hub,
        _dir: dir,
        _dispatcher: dispatcher,
    }
}

impl Harness {
    async fn send(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        cider_api::test_util::send(&self.router, method, uri, &[bearer(&self.key)], body).await
    }

    async fn close(self) {
        self.storage.close().await;
    }
}

fn series(id: i64, title: &str) -> Series {
    Series {
        id,
        tvdb_id: TvdbId::try_from(81_189_u32).expect("tvdb"),
        tmdb_id: Some(TmdbId::try_from(1396_u32).expect("tmdb")),
        imdb_id: Some(ImdbId::try_from("tt0903747").expect("imdb")),
        title: title.to_owned(),
        original_title: None,
        original_language: None,
        year: Some(2008),
        status: SeriesStatus::Continuing,
        overview: Some("…".to_owned()),
        network: None,
        poster_url: url::Url::parse("https://image.example/poster.jpg").ok(),
        backdrop_url: url::Url::parse("https://image.example/backdrop.jpg").ok(),
        monitored: true,
        quality_profile_id: 2,
        root_folder_id: 1,
        path: Some("/data/tv/Show".to_owned()),
        added_at: at(1_000),
        last_search_at: None,
        aliases: Vec::new(),
    }
}

fn season(id: i64, series_id: i64, number: u16, monitored: bool) -> Season {
    Season {
        id,
        series_id,
        number,
        monitored,
    }
}

fn episode(id: i64, series_id: i64, season_id: i64, number: u16) -> Episode {
    Episode {
        id,
        series_id,
        season_id,
        number,
        absolute_number: Some(number),
        title: Some("Pilot".to_owned()),
        aired_at: Some(at(2_000)),
        monitored: true,
    }
}

fn episode_with_file(
    id: i64,
    series_id: i64,
    season_id: i64,
    number: u16,
    has_file: bool,
) -> EpisodeWithFile {
    EpisodeWithFile {
        episode: episode(id, series_id, season_id, number),
        has_file,
        size_bytes: None,
        quality: None,
    }
}

fn history_row(id: i64, episode_id: i64, at_secs: i64) -> EpisodeHistory {
    EpisodeHistory {
        id,
        episode_id,
        kind: EpisodeHistoryKind::Grabbed,
        release_title: Some("Show.S01E01.1080p.WEB-DL".to_owned()),
        quality: Some(QualityTier::WebDl1080p),
        error: None,
        created_at: at(at_secs),
    }
}

fn candidate(title: &str, tmdb: u32) -> SeriesCandidate {
    SeriesCandidate {
        title: title.to_owned(),
        original_title: None,
        year: Some(2008),
        overview: None,
        tmdb_id: Some(TmdbId::try_from(tmdb).expect("tmdb")),
        imdb_id: None,
        poster_url: None,
    }
}

fn release(id: &str, score: i32) -> ReleaseView {
    ReleaseView::from_parts(ReleaseViewParts {
        release_id: id.to_owned(),
        title: format!("Show.S01E01.{id}"),
        download_url: format!("magnet:?xt=urn:btih:{id}"),
        protocol: ReleaseProtocol::Torrent,
        size_bytes: 1_000,
        seeders: Some(10),
        leechers: Some(1),
        quality: QualityTier::WebDl1080p,
        published_at: 2_000,
        categories: vec![5040],
        served_by: "idx".to_owned(),
        indexers: vec!["idx".to_owned()],
        score: ScoreView {
            total: score,
            components: std::collections::BTreeMap::new(),
        },
        source_signals: None,
        expected_audio_count: None,
        blocklisted: false,
    })
}

fn detail(id: i64, title: &str) -> SeriesDetail {
    SeriesDetail {
        series: series(id, title),
        monitors_new_seasons: false,
        seasons: vec![
            SeasonWithCounts {
                season: season(10, id, 1, true),
                total_episodes: 10,
                downloaded_episodes: 4,
            },
            SeasonWithCounts {
                season: season(11, id, 2, false),
                total_episodes: 8,
                downloaded_episodes: 0,
            },
        ],
        recent_history: vec![history_row(1, 100, 3_000)],
    }
}

#[tokio::test]
async fn list_series_returns_seeded_rows_sorted_by_title() {
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Breaking Bad"))
            .seed_list_counts(1, 4, 10)
            .seed_series(series(2, "Better Call Saul")),
    );
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/series", None).await;
    assert_eq!(StatusCode::OK, status);
    let rows = body.as_array().expect("array");
    assert_eq!(2, rows.len());
    assert_eq!(
        "Better Call Saul",
        rows[0]["title"].as_str().expect("title")
    );
    assert_eq!("Breaking Bad", rows[1]["title"].as_str().expect("title"));
    // A view field projects the tvdb newtype to a scalar.
    assert_eq!(81_189, rows[0]["tvdb_id"].as_u64().expect("tvdb_id"));
    // Artwork is projected onto the wire as a string URL.
    assert_eq!(
        "https://image.example/poster.jpg",
        rows[1]["poster_url"].as_str().expect("poster_url"),
    );
    assert_eq!(
        4,
        rows[1]["downloaded_episodes"].as_u64().expect("downloaded")
    );
    assert_eq!(10, rows[1]["total_episodes"].as_u64().expect("total"));
    // An unseeded series defaults to 0/0.
    assert_eq!(0, rows[0]["total_episodes"].as_u64().expect("total"));
    h.close().await;
}

#[tokio::test]
async fn series_view_keeps_both_broadcast_status_and_library_state() {
    // `SeriesView.status` is the broadcast lifecycle (untouched, still drives the
    // `?status=` filter); `SeriesView.state` is the new unified library
    // state. Both must coexist on the wire — they are different axes.
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Breaking Bad"))
            .seed_list_counts(1, 4, 10),
    );
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/series", None).await;
    assert_eq!(StatusCode::OK, status);
    let row = &body.as_array().expect("array")[0];
    assert_eq!(
        "continuing",
        row["status"]
            .as_str()
            .expect("the broadcast status field is untouched"),
    );
    let state = row["state"]
        .as_str()
        .expect("the series view also carries a library state");
    assert!(
        ["downloading", "missing", "upcoming", "available"].contains(&state),
        "state is a library-state value distinct from the broadcast status: {state}",
    );
    h.close().await;
}

// POST /api/series/{id}/refresh → 200 with the SeriesRefreshView envelope
// — the refreshed series view plus the new-season / new-episode counts.
#[tokio::test]
async fn refresh_series_returns_200_with_series_view_and_new_counts() {
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Breaking Bad"))
            .seed_refresh_counts(2, 5),
    );
    let h = harness(library).await;
    let (status, body) = h.send("POST", "/api/series/1/refresh", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(2, body["new_seasons"].as_u64().expect("new_seasons"));
    assert_eq!(5, body["new_episodes"].as_u64().expect("new_episodes"));
    assert_eq!(
        "Breaking Bad",
        body["series"]["title"].as_str().expect("series title"),
    );
    h.close().await;
}

// Refreshing an unknown series id maps SeriesNotFound → 404 not_found.
#[tokio::test]
async fn refresh_unknown_series_is_404() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, body) = h.send("POST", "/api/series/999/refresh", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    assert_eq!("not_found", body["code"].as_str().expect("code"));
    h.close().await;
}

#[tokio::test]
async fn list_series_accepts_filters_including_q() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Breaking Bad")));
    let h = harness(library).await;
    // Every documented filter is accepted (the fake ignores them; this asserts
    // the query-param struct deserialises the whole set without a 400).
    let (status, body) = h
        .send(
            "GET",
            "/api/series?monitored=true&root_folder_id=1&quality_profile_id=2&status=continuing&q=break",
            None,
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(1, body.as_array().expect("array").len());
    h.close().await;
}

#[tokio::test]
async fn a_series_list_of_an_unknown_status_is_400() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, body) = h.send("GET", "/api/series?status=airing", None).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert_eq!("bad_request", body["code"]);
    h.close().await;
}

#[tokio::test]
async fn a_series_add_searches_the_series_without_waiting_for_the_search() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let (steps_tx, mut steps) = tokio::sync::mpsc::unbounded_channel();
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_add_result(series(7, "Breaking Bad"))
            .gate_searches(Arc::clone(&gate))
            .report_steps(steps_tx),
    );
    let h = harness(library).await;

    let (status, _body) = h
        .send(
            "POST",
            "/api/series",
            Some(json!({
                "tmdb_id": 1396, "root_folder_id": 1, "quality_profile_id": 2,
                "monitored": true, "season_monitor": "LatestOnly"
            })),
        )
        .await;
    let started = steps.recv().await.expect("a step");
    gate.add_permits(1);
    let finished = steps.recv().await.expect("a step");

    assert_eq!(
        (
            StatusCode::CREATED,
            "search 7".to_owned(),
            "done 7".to_owned()
        ),
        (status, started, finished),
        "the add answers while the series' search waits, then the search runs",
    );
    h.close().await;
}

#[tokio::test]
async fn a_failed_search_after_a_series_add_does_not_fail_the_add() {
    let (steps_tx, mut steps) = tokio::sync::mpsc::unbounded_channel();
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_add_result(series(7, "Breaking Bad"))
            .fail_searches()
            .report_steps(steps_tx),
    );
    let h = harness(library).await;

    let (status, body) = h
        .send(
            "POST",
            "/api/series",
            Some(json!({
                "tmdb_id": 1396, "root_folder_id": 1, "quality_profile_id": 2,
                "monitored": true, "season_monitor": "LatestOnly"
            })),
        )
        .await;
    let ran = vec![
        steps.recv().await.expect("a step"),
        steps.recv().await.expect("a step"),
    ];

    assert_eq!(
        (
            StatusCode::CREATED,
            Some(7),
            vec!["search 7".to_owned(), "done 7".to_owned()]
        ),
        (status, body["id"].as_i64(), ran),
        "the search failed after the add answered 201 with the series",
    );
    h.close().await;
}

#[tokio::test]
async fn add_series_by_tmdb_id_returns_201() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_add_result(series(7, "Breaking Bad")));
    let h = harness(library).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/series",
            Some(json!({
                "tmdb_id": 1396, "root_folder_id": 1, "quality_profile_id": 2,
                "monitored": true, "season_monitor": "LatestOnly"
            })),
        )
        .await;
    assert_eq!(StatusCode::CREATED, status);
    assert_eq!("Breaking Bad", body["title"].as_str().expect("title"));
    assert_eq!(7, body["id"].as_i64().expect("id"));
    h.close().await;
}

#[tokio::test]
async fn a_series_add_tells_open_lists_of_the_series() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_add_result(series(7, "Breaking Bad")));
    let h = harness(library).await;
    let mut frames = h.hub.subscribe();

    let (status, _body) = h
        .send(
            "POST",
            "/api/series",
            Some(json!({
                "tmdb_id": 1396, "root_folder_id": 1, "quality_profile_id": 2,
                "monitored": true, "season_monitor": "LatestOnly"
            })),
        )
        .await;

    let sent = [next_frame(&mut frames).await, next_frame(&mut frames).await];
    assert_eq!(
        (
            StatusCode::CREATED,
            ["added", "changed"].map(|action| tv_frame(action, 7)),
        ),
        (status, sent),
        "an added series is told once added and once its search ended",
    );
    h.close().await;
}

#[tokio::test]
async fn a_new_release_name_tells_open_pages_once_saved_and_once_its_search_ended() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(aliased(7, Vec::new())));
    let h = harness(library).await;
    let mut frames = h.hub.subscribe();

    let (status, _body) = h
        .send(
            "PUT",
            "/api/series/7/aliases",
            Some(json!({"aliases": [{"title": ILIAD, "year": 2019}]})),
        )
        .await;

    assert_eq!(
        (
            StatusCode::OK,
            [tv_frame("changed", 7), tv_frame("changed", 7)],
        ),
        (
            status,
            [next_frame(&mut frames).await, next_frame(&mut frames).await],
        ),
    );
    h.close().await;
}

#[tokio::test]
async fn an_edit_of_a_series_tells_open_pages_and_a_refused_one_no_page() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(7, "Show")));
    let h = harness(library).await;
    let mut frames = h.hub.subscribe();

    let edit = Some(json!({"monitored": false}));
    let (missing, _body) = h.send("PATCH", "/api/series/8", edit.clone()).await;
    let (status, _body) = h.send("PATCH", "/api/series/7", edit).await;

    assert_eq!(
        (
            StatusCode::NOT_FOUND,
            StatusCode::OK,
            tv_frame("changed", 7),
            true
        ),
        (
            missing,
            status,
            next_frame(&mut frames).await,
            frames.is_empty(),
        ),
    );
    h.close().await;
}

fn tv_frame(action: &str, series_id: i64) -> Value {
    json!({
        "type": "library.update",
        "payload": {"media_type": "tv", "action": action, "id": series_id},
    })
}

async fn next_frame(frames: &mut Receiver<ServerEvent>) -> Value {
    let event = tokio::time::timeout(Duration::from_secs(10), frames.recv())
        .await
        .expect("a frame is sent")
        .expect("the hub is open");
    serde_json::to_value(event).expect("frame json")
}

#[tokio::test]
async fn add_series_threads_each_season_monitor_mode_to_the_port() {
    for mode in ["LatestOnly", "All", "None"] {
        let library = Arc::new(FakeSeriesLibrary::default().seed_add_result(series(7, "Show")));
        let h = harness(library).await;
        let (status, _) = h
            .send(
                "POST",
                "/api/series",
                Some(json!({
                    "tmdb_id": 1396, "root_folder_id": 1, "quality_profile_id": 2,
                    "monitored": true, "season_monitor": mode
                })),
            )
            .await;
        assert_eq!(StatusCode::CREATED, status, "mode {mode}");
        let last = h.library.last_add().expect("an add ran");
        let expected = match mode {
            "All" => cider_api::series_routes::port::SeasonMonitor::All,
            "None" => cider_api::series_routes::port::SeasonMonitor::None,
            _ => cider_api::series_routes::port::SeasonMonitor::LatestOnly,
        };
        assert_eq!(expected, last.season_monitor, "mode {mode}");
        h.close().await;
    }
}

#[tokio::test]
async fn add_series_defaults_season_monitor_to_latest_only() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_add_result(series(7, "Show")));
    let h = harness(library).await;
    let (status, _) = h
        .send(
            "POST",
            "/api/series",
            Some(json!({
                "tmdb_id": 1396, "root_folder_id": 1, "quality_profile_id": 2,
                "monitored": true
            })),
        )
        .await;
    assert_eq!(StatusCode::CREATED, status);
    let last = h.library.last_add().expect("an add ran");
    assert_eq!(
        cider_api::series_routes::port::SeasonMonitor::LatestOnly,
        last.season_monitor,
    );
    h.close().await;
}

#[tokio::test]
async fn add_series_naming_only_tvdb_id_is_400_naming_tmdb_id() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_add_result(series(7, "Show")));
    let h = harness(library).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/series",
            Some(json!({
                "tvdb_id": 81189,
                "root_folder_id": 1, "quality_profile_id": 2, "monitored": true
            })),
        )
        .await;
    assert_eq!(
        (StatusCode::BAD_REQUEST, true),
        (
            status,
            body["message"]
                .as_str()
                .is_some_and(|message| message.contains("tmdb_id")),
        ),
        "a series is added by its TMDB id alone: {body}",
    );
    h.close().await;
}

#[tokio::test]
async fn get_series_returns_detail_with_seasons_counts_and_history() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_detail(detail(7, "Show")));
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/series/7", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!("Show", body["series"]["title"].as_str().expect("title"));
    // The detail carries artwork + the series-wide counts summed from the
    // per-season counts (4+0 downloaded of 10+8 total).
    assert_eq!(
        "https://image.example/poster.jpg",
        body["series"]["poster_url"].as_str().expect("poster_url"),
    );
    assert_eq!(
        4,
        body["series"]["downloaded_episodes"]
            .as_u64()
            .expect("detail downloaded"),
    );
    assert_eq!(
        18,
        body["series"]["total_episodes"]
            .as_u64()
            .expect("detail total"),
    );
    let seasons = body["seasons"].as_array().expect("seasons");
    assert_eq!(2, seasons.len());
    assert_eq!(1, seasons[0]["number"].as_u64().expect("number"));
    assert_eq!(10, seasons[0]["total_episodes"].as_u64().expect("total"));
    assert_eq!(
        4,
        seasons[0]["downloaded_episodes"]
            .as_u64()
            .expect("downloaded"),
    );
    assert_eq!(1, body["recent_history"].as_array().expect("history").len(),);
    h.close().await;
}

#[tokio::test]
async fn get_series_leaves_specials_out_of_the_series_totals() {
    let mut with_specials = detail(7, "Show");
    with_specials.seasons.insert(
        0,
        SeasonWithCounts {
            season: season(9, 7, 0, false),
            total_episodes: 89,
            downloaded_episodes: 1,
        },
    );
    let library = Arc::new(FakeSeriesLibrary::default().seed_detail(with_specials));
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/series/7", None).await;
    assert_eq!(StatusCode::OK, status);
    // The detail counts seasons 1 and 2 only (4 of 10+8), never the 89 specials.
    assert_eq!(
        2,
        body["series"]["season_count"]
            .as_u64()
            .expect("season_count")
    );
    assert_eq!(
        4,
        body["series"]["downloaded_episodes"]
            .as_u64()
            .expect("downloaded")
    );
    assert_eq!(
        18,
        body["series"]["total_episodes"].as_u64().expect("total")
    );
    // The Specials season keeps its own row and counts for the season selector.
    let seasons = body["seasons"].as_array().expect("seasons");
    assert_eq!(3, seasons.len());
    assert_eq!(Some(0), seasons[0]["number"].as_u64());
    assert_eq!(Some(89), seasons[0]["total_episodes"].as_u64());
    h.close().await;
}

#[tokio::test]
async fn get_missing_series_is_404() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, _) = h.send("GET", "/api/series/999", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

// The unified library state is served on the series detail and on
// every season row (a per-season rollup) — both distinct from the broadcast
// `status`. With no episodes in storage the rollups are `available`.
#[tokio::test]
async fn series_detail_and_seasons_carry_a_library_state() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_detail(detail(7, "Show")));
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/series/7", None).await;
    assert_eq!(StatusCode::OK, status);
    let valid = ["downloading", "missing", "upcoming", "available"];
    let series_state = body["series"]["state"]
        .as_str()
        .expect("the series detail view carries a library state");
    assert!(
        valid.contains(&series_state),
        "series state: {series_state}"
    );
    let seasons = body["seasons"].as_array().expect("seasons");
    assert!(!seasons.is_empty());
    for season in seasons {
        let state = season["state"]
            .as_str()
            .expect("each season detail view carries a library state");
        assert!(valid.contains(&state), "season state: {state}");
    }
    h.close().await;
}

#[tokio::test]
async fn list_episodes_returns_rows_with_has_file_in_season_episode_order() {
    // Two seasons, three episodes; season 1 ep 1 has a file, the rest do not.
    // Seeded in the season-then-number order the storage helper guarantees.
    let library = Arc::new(FakeSeriesLibrary::default().seed_episode_list(
        7,
        vec![
            episode_with_file(101, 7, 10, 1, true),
            episode_with_file(102, 7, 10, 2, false),
            episode_with_file(201, 7, 11, 1, false),
        ],
    ));
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/series/7/episodes", None).await;
    assert_eq!(StatusCode::OK, status);
    let rows = body.as_array().expect("array");
    assert_eq!(3, rows.len());
    // Order preserved: season 1 ep 1, season 1 ep 2, season 2 ep 1.
    assert_eq!(101, rows[0]["id"].as_i64().expect("id"));
    assert_eq!(102, rows[1]["id"].as_i64().expect("id"));
    assert_eq!(201, rows[2]["id"].as_i64().expect("id"));
    // The download marker is threaded onto the wire per episode.
    assert!(rows[0]["has_file"].as_bool().expect("has_file"));
    assert!(!rows[1]["has_file"].as_bool().expect("has_file"));
    assert!(!rows[2]["has_file"].as_bool().expect("has_file"));
    // The full per-episode shape the detail UI needs is present.
    assert_eq!(7, rows[0]["series_id"].as_i64().expect("series_id"));
    assert_eq!(10, rows[0]["season_id"].as_i64().expect("season_id"));
    assert_eq!(1, rows[0]["number"].as_u64().expect("number"));
    assert_eq!(1, rows[0]["absolute_number"].as_u64().expect("absolute"));
    assert_eq!("Pilot", rows[0]["title"].as_str().expect("title"));
    assert!(rows[0]["aired_at"].is_string(), "aired_at is RFC3339");
    assert!(rows[0]["monitored"].as_bool().expect("monitored"));
    // Every episode carries its own-row unified library state. The filed
    // episode reads available; the file-less aired ones read missing.
    let valid = ["downloading", "missing", "upcoming", "available"];
    for row in rows {
        let state = row["state"]
            .as_str()
            .expect("each episode view carries a library state");
        assert!(valid.contains(&state), "episode state: {state}");
    }
    assert_eq!(
        "available",
        rows[0]["state"].as_str().expect("filed episode")
    );
    h.close().await;
}

// A series on a profile listing 2160p first, its cutoff 2160p, with season 1.
async fn four_k_series(store: &Storage) -> (Series, Season) {
    let placement = Placement::seed(
        store,
        "/data/tv",
        test_util::quality_profile(
            "4K",
            MediaType::Tv,
            &[QualityTier::WebDl2160p, QualityTier::WebDl1080p],
            QualityTier::WebDl2160p,
        ),
    )
    .await;
    let series = store
        .series()
        .create(&test_util::new_series(81_189, "Show", placement))
        .await
        .expect("series");
    let season = store
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("season");
    (series, season)
}

// `episode`, holding one file of `tier`, as the episode list reads it.
async fn held_episode(store: &Storage, episode: &NewEpisode, tier: QualityTier) -> EpisodeWithFile {
    let episode = store.episodes().create(episode).await.expect("episode");
    let file = store
        .episode_files()
        .create(&test_util::episode_file(
            format!("/data/tv/Show/Season 01/Show - S01E0{}.mkv", episode.number),
            900_000_000,
            Some(tier),
            None,
            at(5_000),
        ))
        .await
        .expect("episode file");
    store
        .episode_files()
        .attach(file.id, &[episode.id])
        .await
        .expect("the file backs its episode");
    EpisodeWithFile {
        episode,
        has_file: true,
        size_bytes: Some(900_000_000),
        quality: Some(tier),
    }
}

#[tokio::test]
async fn a_monitored_episode_below_its_cutoff_says_cider_looks_for_a_better_copy() {
    let seeded = storage().await;
    let store = &seeded.storage;
    let (series, season) = four_k_series(store).await;
    let now = Timestamp::now();
    let mut rows = Vec::new();
    // E4 airs later (a picker grab brought its file), E5's better copy is
    // downloading, E6's last grab just failed.
    for (number, monitored, tier, aired_at) in [
        (1, true, QualityTier::WebDl1080p, at(1_000)),
        (2, true, QualityTier::WebDl2160p, at(1_000)),
        (3, false, QualityTier::WebDl1080p, at(1_000)),
        (
            4,
            true,
            QualityTier::WebDl1080p,
            now + SignedDuration::from_hours(48),
        ),
        (5, true, QualityTier::WebDl1080p, at(1_000)),
        (6, true, QualityTier::WebDl1080p, at(1_000)),
    ] {
        let episode = NewEpisode {
            series_id: series.id,
            season_id: season.id,
            number,
            absolute_number: None,
            title: None,
            aired_at: Some(aired_at),
            monitored,
        };
        rows.push(held_episode(store, &episode, tier).await);
    }
    let grab = store
        .grab_history()
        .insert(&NewGrab {
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series.id,
            }),
            ..test_util::new_grab("rid-better", "Show.S01E05.2160p.WEB-DL", now.as_second())
        })
        .await
        .expect("the better copy's open grab")
        .id;
    for (episode_id, kind, grab_id) in [
        (rows[4].episode.id, EpisodeHistoryKind::Grabbed, Some(grab)),
        (rows[5].episode.id, EpisodeHistoryKind::Failed, None),
    ] {
        store
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind,
                release_title: Some("Show.S01E05.2160p.WEB-DL".to_owned()),
                quality: None,
                error: None,
                grab_id,
                created_at: now,
            })
            .await
            .expect("the history row");
    }
    let library = Arc::new(FakeSeriesLibrary::default().seed_episode_list(series.id, rows));
    let h = harness_on(seeded, library).await;

    let (status, body) = h
        .send("GET", &format!("/api/series/{}/episodes", series.id), None)
        .await;

    let seeks: Vec<Option<bool>> = body
        .as_array()
        .expect("array")
        .iter()
        .map(|row| row["seeks_better_copy"].as_bool())
        .collect();
    assert_eq!(
        (
            StatusCode::OK,
            vec![
                Some(true),
                Some(false),
                Some(false),
                Some(false),
                Some(false),
                Some(false),
            ],
        ),
        (status, seeks),
        "only the monitored, aired episode below its 4K cutoff that nothing holds back is sought \
         for a better copy: not the one at its cutoff, the unmonitored one, the one still to \
         air, the one whose better copy downloads, nor the one its failure backs off",
    );
    h.close().await;
}

#[tokio::test]
async fn an_undated_episode_lists_as_upcoming_until_its_season_has_an_aired_episode() {
    let undated = |id, season_id, number| {
        let mut row = episode_with_file(id, 7, season_id, number, false);
        row.episode.aired_at = None;
        row
    };
    let library = Arc::new(FakeSeriesLibrary::default().seed_episode_list(
        7,
        vec![
            episode_with_file(101, 7, 10, 1, false),
            undated(102, 10, 2),
            undated(201, 11, 1),
        ],
    ));
    let h = harness(library).await;

    let (status, body) = h.send("GET", "/api/series/7/episodes", None).await;

    let states: Vec<&str> = body
        .as_array()
        .expect("array")
        .iter()
        .map(|row| row["state"].as_str().expect("state"))
        .collect();
    assert_eq!(
        (StatusCode::OK, vec!["missing", "missing", "upcoming"]),
        (status, states),
        "an undated episode is missing beside an aired one of its season, and upcoming \
         in a season with no aired episode",
    );
    h.close().await;
}

#[tokio::test]
async fn list_episodes_empty_for_series_with_no_episodes() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(7, "Show")));
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/series/7/episodes", None).await;
    assert_eq!(StatusCode::OK, status);
    assert!(body.as_array().expect("array").is_empty());
    h.close().await;
}

#[tokio::test]
async fn patch_series_toggles_monitored_only() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Show")));
    let h = harness(library).await;
    let (status, body) = h
        .send("PATCH", "/api/series/1", Some(json!({"monitored": false})))
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(!body["monitored"].as_bool().expect("monitored"));
    // Other placement fields are preserved.
    assert_eq!(2, body["quality_profile_id"].as_i64().expect("qp"));
    assert_eq!(1, body["root_folder_id"].as_i64().expect("rf"));
    h.close().await;
}

#[tokio::test]
async fn patch_series_updates_root_and_profile_together() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Show")));
    let h = harness(library).await;
    let (status, body) = h
        .send(
            "PATCH",
            "/api/series/1",
            Some(json!({"root_folder_id": 9, "quality_profile_id": 5})),
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(9, body["root_folder_id"].as_i64().expect("rf"));
    assert_eq!(5, body["quality_profile_id"].as_i64().expect("qp"));
    assert!(body["monitored"].as_bool().expect("monitored"));
    h.close().await;
}

#[tokio::test]
async fn patch_empty_body_is_a_noop_returning_the_series() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Show")));
    let h = harness(library).await;
    let (status, body) = h.send("PATCH", "/api/series/1", Some(json!({}))).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!("Show", body["title"].as_str().expect("title"));
    h.close().await;
}

#[tokio::test]
async fn patch_series_hands_the_new_seasons_switch_to_the_library() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Show")));
    let h = harness(Arc::clone(&library)).await;
    let mut handed = Vec::new();
    for body in [json!({"new_seasons": true}), json!({"monitored": true})] {
        let (status, _) = h.send("PATCH", "/api/series/1", Some(body)).await;
        assert_eq!(StatusCode::OK, status);
        handed.push(library.last_update());
    }

    assert_eq!(
        vec![
            Some((
                1,
                SeriesPatch {
                    new_seasons: Some(true),
                    ..SeriesPatch::default()
                }
            )),
            Some((
                1,
                SeriesPatch {
                    monitored: Some(true),
                    ..SeriesPatch::default()
                }
            )),
        ],
        handed,
    );
    h.close().await;
}

// Seasons 1 and 2 are stored with an aired episode each; season 3 lists none, so
// it is yet to start.
#[tokio::test]
async fn the_series_detail_serves_the_switch_and_an_ended_one_none() {
    let announced = SeasonWithCounts {
        season: season(3, 1, 3, true),
        total_episodes: 0,
        downloaded_episodes: 0,
    };
    let mut served = Vec::new();
    for (status, monitors_new_seasons) in [
        (SeriesStatus::Continuing, true),
        (SeriesStatus::Upcoming, false),
        (SeriesStatus::Ended, true),
    ] {
        let listed = |number: u16| SeasonWithCounts {
            season: season(i64::from(number), 1, number, true),
            total_episodes: 1,
            downloaded_episodes: 0,
        };
        let library = Arc::new(FakeSeriesLibrary::default().seed_detail(SeriesDetail {
            series: Series {
                status,
                ..series(1, "Breaking Bad")
            },
            monitors_new_seasons,
            seasons: vec![listed(1), listed(2), announced.clone()],
            recent_history: Vec::new(),
        }));
        let h = harness(library).await;
        store_series(&h.storage).await;
        let (_, body) = h.send("GET", "/api/series/1", None).await;
        served.push(body["new_seasons"].clone());
        h.close().await;
    }

    assert_eq!(
        vec![
            json!({"monitored": true, "season_number": 3}),
            json!({"monitored": false, "season_number": 4}),
            Value::Null,
        ],
        served,
        "on, it speaks of season 3, which follows it; off, of the one after, since season 3 is \
         on by itself",
    );
}

#[tokio::test]
async fn patch_unknown_series_is_404() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, _) = h
        .send("PATCH", "/api/series/999", Some(json!({"monitored": true})))
        .await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

#[tokio::test]
async fn delete_series_then_404() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Show")));
    let h = harness(library).await;
    let (status, _) = h.send("DELETE", "/api/series/1", None).await;
    assert_eq!(StatusCode::NO_CONTENT, status);
    let (status, _) = h.send("DELETE", "/api/series/1", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

#[tokio::test]
async fn a_series_delete_tells_open_lists_of_the_series() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(4, "Show")));
    let h = harness(library).await;
    let mut frames = h.hub.subscribe();

    let (status, _body) = h.send("DELETE", "/api/series/4", None).await;

    let sent: Vec<Value> = std::iter::from_fn(|| frames.try_recv().ok())
        .map(|event| serde_json::to_value(event).expect("frame json"))
        .collect();
    assert_eq!(
        (
            StatusCode::NO_CONTENT,
            vec![json!({
                "type": "library.update",
                "payload": {"media_type": "tv", "action": "removed", "id": 4},
            })],
        ),
        (status, sent),
        "a deleted series is named in one removed frame",
    );
    h.close().await;
}

#[tokio::test]
async fn a_series_delete_keeps_its_files_unless_asked() {
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Show"))
            .seed_series(series(2, "Other")),
    );
    let h = harness(library.clone()).await;

    h.send("DELETE", "/api/series/1", None).await;
    let omitted = library.last_delete();
    h.send("DELETE", "/api/series/2?delete_files=true", None)
        .await;
    let asked = library.last_delete();

    assert_eq!(
        (Some((1, false)), Some((2, true))),
        (omitted, asked),
        "without delete_files the files stay; delete_files=true removes them",
    );
    h.close().await;
}

#[tokio::test]
async fn a_series_delete_naming_the_camel_case_flag_is_a_400_that_deletes_nothing() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Show")));
    let h = harness(library.clone()).await;

    let (status, body) = h
        .send("DELETE", "/api/series/1?deleteFiles=true", None)
        .await;

    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            json!({"code": "bad_request", "message": "invalid query parameters"}),
            None,
        ),
        (status, body, library.last_delete()),
        "a key the delete does not take is refused in the error envelope before the port runs",
    );
    h.close().await;
}

#[tokio::test]
async fn delete_unknown_series_is_404() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, _) = h.send("DELETE", "/api/series/999", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

#[tokio::test]
async fn post_to_the_removed_bulk_route_is_405_and_deletes_nothing() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Show")));
    let h = harness(library).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/series/bulk",
            Some(json!({"ids": [1], "op": "delete"})),
        )
        .await;
    // `bulk` now matches `/api/series/{id}`, which takes no POST.
    assert_eq!(
        (StatusCode::METHOD_NOT_ALLOWED, json!("method_not_allowed")),
        (status, body["code"].clone()),
        "the bulk route is gone and no other handler answers it",
    );
    let (delete_status, _) = h.send("DELETE", "/api/series/1", None).await;
    assert_eq!(
        StatusCode::NO_CONTENT,
        delete_status,
        "the series was still there for its own delete"
    );
    h.close().await;
}

#[tokio::test]
async fn set_season_monitored_returns_updated_season() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_season(1, 2, season(11, 1, 2, true)));
    let h = harness(library).await;
    let (status, body) = h
        .send(
            "PATCH",
            "/api/series/1/seasons/2",
            Some(json!({"monitored": false})),
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(!body["monitored"].as_bool().expect("monitored"));
    assert_eq!(2, body["number"].as_u64().expect("number"));
    // The toggle reached the port with the right (series, season, flag).
    assert_eq!(Some((1, 2, false)), h.library.last_season_toggle());
    h.close().await;
}

#[tokio::test]
async fn set_season_monitored_unknown_is_404() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, _) = h
        .send(
            "PATCH",
            "/api/series/1/seasons/9",
            Some(json!({"monitored": true})),
        )
        .await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

#[tokio::test]
async fn set_episode_monitored_returns_updated_episode() {
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Show"))
            .seed_episode(1, 3, episode(3, 1, 10, 7)),
    );
    let h = harness(library).await;
    let (status, body) = h
        .send(
            "PATCH",
            "/api/series/1/episodes/3",
            Some(json!({"monitored": false})),
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(!body["monitored"].as_bool().expect("monitored"));
    assert_eq!(7, body["number"].as_u64().expect("number"));
    assert_eq!(Some((1, 3, false)), h.library.last_episode_toggle());
    h.close().await;
}

#[tokio::test]
async fn set_episode_monitored_unknown_is_404() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, _) = h
        .send(
            "PATCH",
            "/api/series/1/episodes/99",
            Some(json!({"monitored": true})),
        )
        .await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

#[tokio::test]
async fn series_search_returns_ranked_releases() {
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Show"))
            .seed_releases(vec![release("a", 100), release("b", 50)]),
    );
    let h = harness(library).await;
    let (status, body) = h.send("POST", "/api/series/1/search", None).await;
    assert_eq!(StatusCode::OK, status);
    let rows = body["releases"].as_array().expect("array");
    assert_eq!(2, rows.len());
    assert!(matches!(
        h.library.last_search_scope(),
        Some(SearchScope::Series),
    ));
    h.close().await;
}

#[tokio::test]
async fn series_search_names_the_indexers_that_failed_beside_the_releases() {
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Show"))
            .seed_releases(vec![release("a", 100)])
            .seed_failures(vec![IndexerFailureView {
                indexer: "slow-tracker".to_owned(),
                reason: "deadline has elapsed".to_owned(),
            }]),
    );
    let h = harness(library).await;
    let (status, body) = h.send("POST", "/api/series/1/search", None).await;
    assert_eq!(
        (
            StatusCode::OK,
            json!(["a"]),
            json!([{ "indexer": "slow-tracker", "reason": "deadline has elapsed" }]),
        ),
        (
            status,
            json!(
                body["releases"]
                    .as_array()
                    .expect("releases")
                    .iter()
                    .map(|release| release["release_id"].clone())
                    .collect::<Vec<_>>()
            ),
            body["failures"].clone(),
        ),
        "the other indexers' releases and the failed indexer both reach the caller",
    );
    h.close().await;
}

#[tokio::test]
async fn season_search_passes_season_scope() {
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Show"))
            .seed_releases(vec![release("a", 100)]),
    );
    let h = harness(library).await;
    let (status, _) = h.send("POST", "/api/series/1/seasons/3/search", None).await;
    assert_eq!(StatusCode::OK, status);
    assert!(matches!(
        h.library.last_search_scope(),
        Some(SearchScope::Season(3)),
    ));
    h.close().await;
}

#[tokio::test]
async fn episode_search_passes_episode_scope() {
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Show"))
            .seed_releases(vec![release("a", 100)]),
    );
    let h = harness(library).await;
    let (status, _) = h
        .send("POST", "/api/series/1/episodes/42/search", None)
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(matches!(
        h.library.last_search_scope(),
        Some(SearchScope::Episode(42)),
    ));
    h.close().await;
}

#[tokio::test]
async fn search_unknown_series_is_404() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, _) = h.send("POST", "/api/series/999/search", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

#[tokio::test]
async fn search_missing_returns_200_with_the_run_tally() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Show")));
    let h = harness(library).await;
    let (status, body) = h.send("POST", "/api/series/1/search-missing", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(1, body["considered"].as_u64().expect("considered"));
    assert_eq!(1, body["grabbed"].as_u64().expect("grabbed"));
    assert_eq!(0, body["rejected"].as_u64().expect("rejected"));
    assert_eq!(2, body["unreached"].as_u64().expect("unreached"));
    h.close().await;
}

#[tokio::test]
async fn search_missing_unknown_series_is_404() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, _) = h.send("POST", "/api/series/999/search-missing", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

fn grab_body() -> Value {
    json!({
        "release_id": "rid",
        "title": "Breaking.Bad.S01E01.1080p",
        "download_url": "magnet:?xt=urn:btih:rid"
    })
}

#[tokio::test]
async fn series_grab_pushes_release_and_returns_201_with_handle() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Breaking Bad")));
    let h = harness(Arc::clone(&library)).await;
    let (status, body) = h
        .send("POST", "/api/series/1/grab", Some(grab_body()))
        .await;
    assert_eq!(StatusCode::CREATED, status);
    assert_eq!(
        "handle-rid",
        body["external_id"].as_str().expect("external_id"),
    );
    let grabbed = library.grabbed();
    assert_eq!(1, grabbed.len(), "exactly one release grabbed");
    let (series_id, episode_id, release) = &grabbed[0];
    assert_eq!(
        (1, None, "rid"),
        (*series_id, *episode_id, release.release_id.as_str()),
        "the release is grabbed for the series, for no episode of its own",
    );
    h.close().await;
}

#[tokio::test]
async fn series_grab_rejects_unknown_field_with_400() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Breaking Bad")));
    let h = harness(Arc::clone(&library)).await;
    let mut body = grab_body();
    body["surprise"] = json!("unexpected");
    let (status, _body) = h.send("POST", "/api/series/1/grab", Some(body)).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert!(
        library.grabbed().is_empty(),
        "a rejected body grabs nothing"
    );
    h.close().await;
}

#[tokio::test]
async fn series_grab_rejects_non_torrent_download_url_with_400() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Breaking Bad")));
    let h = harness(Arc::clone(&library)).await;
    let body = json!({
        "release_id": "rid",
        "title": "Breaking.Bad.S01E01.1080p",
        "download_url": "ftp://evil.example/payload"
    });
    let (status, _body) = h.send("POST", "/api/series/1/grab", Some(body)).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert!(library.grabbed().is_empty(), "a rejected url grabs nothing");
    h.close().await;
}

#[tokio::test]
async fn season_grab_targets_the_series_and_returns_201() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Breaking Bad")));
    let h = harness(Arc::clone(&library)).await;
    let (status, body) = h
        .send("POST", "/api/series/1/seasons/2/grab", Some(grab_body()))
        .await;
    assert_eq!(StatusCode::CREATED, status);
    assert_eq!(
        "handle-rid",
        body["external_id"].as_str().expect("external_id"),
    );
    let grabbed = library.grabbed();
    assert_eq!(1, grabbed.len(), "exactly one release grabbed");
    assert_eq!(
        (1, None),
        (grabbed[0].0, grabbed[0].1),
        "a pick from a season's list is grabbed for the series and names no episode",
    );
    h.close().await;
}

#[tokio::test]
async fn episode_grab_names_its_episode_and_returns_201() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(series(1, "Breaking Bad")));
    let h = harness(Arc::clone(&library)).await;
    let (status, body) = h
        .send("POST", "/api/series/1/episodes/42/grab", Some(grab_body()))
        .await;
    assert_eq!(StatusCode::CREATED, status);
    assert_eq!(
        "handle-rid",
        body["external_id"].as_str().expect("external_id"),
    );
    let grabbed = library.grabbed();
    assert_eq!(1, grabbed.len(), "exactly one release grabbed");
    assert_eq!(
        (1, Some(42)),
        (grabbed[0].0, grabbed[0].1),
        "a pick from an episode's list is grabbed for the series and names the episode",
    );
    h.close().await;
}

// One status and one body for "no accepting client" on every grab route.
#[tokio::test]
async fn no_accepting_client_is_a_400_on_every_grab_route() {
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Breaking Bad"))
            .refuse_grabs(no_accepting_client_detail()),
    );
    let h = harness(library).await;
    for uri in [
        "/api/series/1/grab",
        "/api/series/1/seasons/1/grab",
        "/api/series/1/episodes/1/grab",
    ] {
        let (status, body) = h.send("POST", uri, Some(grab_body())).await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "a release no client accepts is a 400 on {uri}",
        );
        assert_eq!(
            no_accepting_client_detail(),
            body["message"].as_str().expect("message"),
            "the 400 on {uri} names the client the release needs",
        );
    }
    h.close().await;
}

#[tokio::test]
async fn a_copy_already_downloading_for_the_series_is_a_409_on_every_grab_route() {
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Breaking Bad"))
            .refuse_grabs_as_downloading(),
    );
    let h = harness(library).await;
    for uri in [
        "/api/series/1/grab",
        "/api/series/1/seasons/1/grab",
        "/api/series/1/episodes/1/grab",
    ] {
        let (status, body) = h.send("POST", uri, Some(grab_body())).await;
        assert_eq!(
            (
                StatusCode::CONFLICT,
                "this copy is already downloading for this title; search again once it has \
                 finished or failed"
            ),
            (status, body["message"].as_str().expect("message")),
            "a copy already downloading for the series answers 409 saying why on {uri}",
        );
    }
    h.close().await;
}

fn no_accepting_client_detail() -> String {
    cider_search::unserviceable_release_message(
        &cider_search::parse_release_url("magnet:?xt=urn:btih:rid").expect("a magnet"),
    )
}

#[tokio::test]
async fn grab_unknown_series_is_404() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, _) = h
        .send("POST", "/api/series/999/grab", Some(grab_body()))
        .await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

#[tokio::test]
async fn grab_when_tv_library_disabled_is_503() {
    let h = harness_disabled().await;
    let (status, _) = h
        .send("POST", "/api/series/1/grab", Some(grab_body()))
        .await;
    assert_eq!(StatusCode::SERVICE_UNAVAILABLE, status);
    h.close().await;
}

#[tokio::test]
async fn series_history_lists_rows() {
    let library =
        Arc::new(FakeSeriesLibrary::default().seed_history(1, vec![history_row(1, 100, 3_000)]));
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/series/1/history", None).await;
    assert_eq!(StatusCode::OK, status);
    let rows = body.as_array().expect("array");
    assert_eq!(1, rows.len());
    assert_eq!("grabbed", rows[0]["event"].as_str().expect("event"));
    h.close().await;
}

#[tokio::test]
async fn series_history_returns_every_row() {
    // More rows than the old 50-row page: the route serves the complete history,
    // like the movie and artist history routes, and the UI pages it client-side.
    let rows: Vec<EpisodeHistory> = (0..120).map(|i| history_row(i, 100, 1_000 + i)).collect();
    let library = Arc::new(FakeSeriesLibrary::default().seed_history(1, rows));
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/series/1/history", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(120, body.as_array().expect("array").len());
    h.close().await;
}

#[tokio::test]
async fn list_episodes_unknown_series_is_404() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, body) = h.send("GET", "/api/series/999/episodes", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    assert_eq!("not_found", body["code"].as_str().expect("code"));
    h.close().await;
}

// In a fresh database the series is id 1 and both lists are `[1, 2]`.
async fn store_series(storage: &Storage) -> ([i64; 2], [i64; 2]) {
    use cider_core::MediaType;
    use cider_storage::{NewEpisode, NewRootFolder, NewSeason, NewSeries};

    let root_folder_id = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/data/tv".to_owned(),
            media_type: MediaType::Tv,
            created_at: at(1),
        })
        .await
        .expect("root folder")
        .id;
    let quality_profile_id = storage
        .quality_profiles()
        .list()
        .await
        .expect("quality profiles")
        .into_iter()
        .find(|profile| profile.profile.media_type == MediaType::Tv)
        .expect("a seeded tv quality profile")
        .id;
    let series_id = storage
        .series()
        .create(&NewSeries {
            tvdb_id: TvdbId::try_from(81_189_u32).expect("tvdb"),
            tmdb_id: None,
            imdb_id: None,
            title: "Breaking Bad".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(2008),
            status: SeriesStatus::Ended,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            quality_profile_id,
            root_folder_id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("stored series")
        .id;
    let mut seasons = [0; 2];
    let mut episodes = [0; 2];
    for (index, number) in [1_u16, 2].into_iter().enumerate() {
        seasons[index] = storage
            .seasons()
            .create(&NewSeason {
                series_id,
                number,
                monitored: true,
            })
            .await
            .expect("stored season")
            .id;
        episodes[index] = storage
            .episodes()
            .create(&NewEpisode {
                series_id,
                season_id: seasons[index],
                number: 1,
                absolute_number: None,
                title: None,
                aired_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("stored episode")
            .id;
    }
    (seasons, episodes)
}

#[tokio::test]
async fn series_detail_and_episode_list_say_best_quality_only_of_what_cider_stopped_watching() {
    // Both episodes hold a copy at the cutoff. Season 1 and episode 1 are
    // unmonitored because their imports reached it. Season 2 has the same event
    // but is monitored now; episode 2 was unmonitored by hand.
    use cider_storage::{ActivitySubject, AutoUnmonitorReason};

    let mut stopped = episode_with_file(1, 1, 1, 1, true);
    stopped.episode.monitored = false;
    let mut by_hand = episode_with_file(2, 1, 2, 1, true);
    by_hand.episode.monitored = false;
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_detail(SeriesDetail {
                series: series(1, "Breaking Bad"),
                monitors_new_seasons: false,
                seasons: vec![
                    SeasonWithCounts {
                        season: season(1, 1, 1, false),
                        total_episodes: 1,
                        downloaded_episodes: 1,
                    },
                    SeasonWithCounts {
                        season: season(2, 1, 2, true),
                        total_episodes: 1,
                        downloaded_episodes: 1,
                    },
                ],
                recent_history: Vec::new(),
            })
            .seed_episode_list(1, vec![stopped, by_hand]),
    );
    let h = harness(library).await;
    let stored = store_series(&h.storage).await;
    assert_eq!(([1, 2], [1, 2]), stored, "the stored ids match the fake's");
    for episode_id in stored.1 {
        let file = h
            .storage
            .episode_files()
            .create(&test_util::episode_file(
                format!("/data/tv/{episode_id}.mkv"),
                1,
                Some(QualityTier::WebDl1080p),
                None,
                at(6_000),
            ))
            .await
            .expect("episode file");
        h.storage
            .episode_files()
            .attach(file.id, &[episode_id])
            .await
            .expect("attach");
    }
    for subject in [
        ActivitySubject::Season(1),
        ActivitySubject::Season(2),
        ActivitySubject::Episode(1),
    ] {
        h.storage
            .activity_events()
            .auto_unmonitor(subject, AutoUnmonitorReason::CutoffReached, at(7_000))
            .await
            .expect("auto-unmonitor");
    }
    h.storage
        .episodes()
        .set_monitored(2, false)
        .await
        .expect("unmonitor by hand");

    let (_, detail) = h.send("GET", "/api/series/1", None).await;
    let (_, episodes) = h.send("GET", "/api/series/1/episodes", None).await;
    let notes = |rows: &Value| -> Vec<Option<Value>> {
        rows.as_array()
            .expect("array")
            .iter()
            .map(|row| row.get("best_quality_reached").cloned())
            .collect()
    };

    let said = vec![Some(json!(true)), Some(json!(false))];
    assert_eq!(
        (said.clone(), said),
        (notes(&detail["seasons"]), notes(&episodes)),
        "neither the season watched again nor the episode unmonitored by hand says it",
    );
    h.close().await;
}

#[tokio::test]
async fn the_episode_list_serves_each_removal() {
    use cider_storage::{NewEpisodeHistory, REMOVED_AFTER_WATCHING};

    let mut watched = episode_with_file(1, 1, 1, 1, false);
    watched.episode.monitored = false;
    let deleted_by_hand = episode_with_file(2, 1, 2, 1, false);
    let library =
        Arc::new(FakeSeriesLibrary::default().seed_episode_list(1, vec![watched, deleted_by_hand]));
    let h = harness(library).await;
    assert_eq!(
        ([1, 2], [1, 2]),
        store_series(&h.storage).await,
        "the stored ids match the fake's"
    );
    for (episode_id, release_title) in [(1, Some(REMOVED_AFTER_WATCHING)), (2, None)] {
        h.storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: cider_core::EpisodeHistoryKind::Deleted,
                release_title: release_title.map(str::to_owned),
                quality: Some(QualityTier::WebDl1080p),
                error: None,
                grab_id: None,
                created_at: at(6_000),
            })
            .await
            .expect("history");
    }

    let (status, episodes) = h.send("GET", "/api/series/1/episodes", None).await;

    let removal = |after_watching: bool| {
        Some(json!({
            "at": rfc3339::print(at(6_000)),
            "quality": "WebDl1080p",
            "after_watching": after_watching,
        }))
    };
    assert_eq!(
        (StatusCode::OK, vec![removal(true), removal(false)]),
        (
            status,
            episodes
                .as_array()
                .expect("array")
                .iter()
                .map(|row| row.get("removal").cloned())
                .collect::<Vec<_>>(),
        ),
        "only the removal cleanup noted was after watching",
    );
    h.close().await;
}

#[tokio::test]
async fn series_history_unknown_series_is_404() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, _) = h.send("GET", "/api/series/999/history", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

#[tokio::test]
async fn lookup_returns_candidates() {
    let library = Arc::new(
        FakeSeriesLibrary::default().seed_candidates(vec![candidate("Breaking Bad", 1396)]),
    );
    let h = harness(library).await;
    let (status, body) = h
        .send("GET", "/api/series/lookup?query=breaking", None)
        .await;
    assert_eq!(StatusCode::OK, status);
    let rows = body.as_array().expect("array");
    assert_eq!(1, rows.len());
    assert_eq!("Breaking Bad", rows[0]["title"].as_str().expect("title"));
    assert_eq!(
        1396,
        rows[0]["tmdb_id"].as_u64().expect("tmdb_id"),
        "the candidate carries its TMDB id, the add key"
    );
    h.close().await;
}

#[tokio::test]
async fn a_lookup_names_the_series_the_library_has() {
    let no_tmdb_id = SeriesCandidate {
        tmdb_id: None,
        ..candidate("Breaking Bad: Original Minisodes", 1)
    };
    let library = Arc::new(FakeSeriesLibrary::default().seed_candidates(vec![
        candidate("Breaking Bad", 1396),
        candidate("Metástasis", 60_625),
        no_tmdb_id,
    ]));
    let h = harness(library).await;
    let placement =
        Placement::on_seeded_profile(&h.storage, MediaType::Tv, "/library/lookup").await;
    let series = h
        .storage
        .series()
        .create(&NewSeries {
            tmdb_id: Some(TmdbId::try_from(1396_u32).expect("tmdb")),
            ..test_util::new_series(81_189, "Breaking Bad", placement)
        })
        .await
        .expect("a series");

    let (_, body) = h
        .send("GET", "/api/series/lookup?query=breaking", None)
        .await;

    assert_eq!(
        vec![
            json!({ "id": series.id, "held": false }),
            Value::Null,
            Value::Null,
        ],
        body.as_array()
            .expect("candidates")
            .iter()
            .map(|candidate| candidate["library"].clone())
            .collect::<Vec<_>>(),
    );
    h.close().await;
}

#[tokio::test]
async fn a_lookup_candidate_has_no_tvdb_id_key() {
    let library = Arc::new(
        FakeSeriesLibrary::default().seed_candidates(vec![candidate("Breaking Bad", 1396)]),
    );
    let h = harness(library).await;
    let (_, body) = h
        .send("GET", "/api/series/lookup?query=breaking", None)
        .await;
    assert_eq!(
        None,
        body[0].get("tvdb_id"),
        "a lookup candidate carries no tvdb_id: {body}",
    );
    h.close().await;
}

#[tokio::test]
async fn lookup_missing_query_is_400() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, _) = h.send("GET", "/api/series/lookup", None).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    h.close().await;
}

#[tokio::test]
async fn calendar_returns_entries_and_threads_window_and_monitored_filter() {
    let entry = CalendarEntry {
        episode: episode(3, 1, 10, 7),
        series: series(1, "Show"),
        season_number: 2,
        has_file: true,
        size_bytes: Some(1_073_741_824),
        season_episode_count: 10,
        last_search_at: None,
    };
    let library = Arc::new(FakeSeriesLibrary::default().seed_calendar(vec![entry]));
    let h = harness(library).await;
    let (status, body) = h
        .send(
            "GET",
            "/api/calendar?start=2026-01-01T00:00:00Z&end=2026-01-08T00:00:00Z&monitored=false",
            None,
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    let rows = body.as_array().expect("array");
    assert_eq!(1, rows.len());
    assert_eq!("Show", rows[0]["series"]["title"].as_str().expect("title"));
    assert_eq!(7, rows[0]["episode"]["number"].as_u64().expect("number"));
    // The enriched calendar row carries the season number and real file presence.
    assert_eq!(2, rows[0]["season_number"].as_u64().expect("season_number"));
    assert!(
        rows[0]["episode"]["has_file"].as_bool().expect("has_file"),
        "real per-episode file presence reaches the calendar view",
    );
    assert_eq!(
        1_073_741_824,
        rows[0]["episode"]["size_bytes"]
            .as_u64()
            .expect("size_bytes"),
    );
    // The window + monitored flag reached the port verbatim.
    let last = h.library.last_calendar().expect("calendar ran");
    assert_eq!(at(1_767_225_600), last.0); // 2026-01-01T00:00:00Z
    assert!(!last.2, "monitored=false threaded through");
    h.close().await;
}

#[tokio::test]
async fn calendar_defaults_monitored_to_true() {
    let library = Arc::new(FakeSeriesLibrary::default());
    let h = harness(library).await;
    let (status, _) = h
        .send(
            "GET",
            "/api/calendar?start=2026-01-01T00:00:00Z&end=2026-01-08T00:00:00Z",
            None,
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    let last = h.library.last_calendar().expect("calendar ran");
    assert!(last.2, "monitored defaults to true");
    h.close().await;
}

#[tokio::test]
async fn calendar_malformed_start_is_400() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;
    let (status, _) = h
        .send(
            "GET",
            "/api/calendar?start=not-a-date&end=2026-01-08T00:00:00Z",
            None,
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    h.close().await;
}

#[tokio::test]
async fn series_routes_fail_closed_with_503_when_unwired() {
    const SERIES_DISABLED: &str =
        "tv library disabled: set a TMDB API key in Settings → Media servers";
    let h = harness_disabled().await;
    for (method, uri, request) in [
        ("GET", "/api/series", None),
        ("GET", "/api/series/1", None),
        ("GET", "/api/series/lookup?query=x", None),
        ("GET", "/api/series/1/episodes", None),
        ("GET", "/api/series/1/history", None),
        ("POST", "/api/series/1/search", None),
    ] {
        let (status, body) = h.send(method, uri, request).await;
        assert_eq!(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "code": "unavailable", "message": SERIES_DISABLED }),
            ),
            (status, body),
            "{method} {uri} answers 503 naming the setting that enables the series surface",
        );
    }
    h.close().await;
}

#[tokio::test]
async fn a_partly_filed_season_whose_missing_episodes_found_nothing_twice_falls_back_to_a_pack() {
    use cider_storage::NewEpisode;

    let library = Arc::new(FakeSeriesLibrary::default().seed_detail(SeriesDetail {
        series: series(1, "Breaking Bad"),
        monitors_new_seasons: false,
        seasons: vec![
            SeasonWithCounts {
                season: season(1, 1, 1, true),
                total_episodes: 2,
                downloaded_episodes: 1,
            },
            SeasonWithCounts {
                season: season(2, 1, 2, true),
                total_episodes: 1,
                downloaded_episodes: 0,
            },
        ],
        recent_history: Vec::new(),
    }));
    let h = harness(library).await;
    let ([first_season, second_season], [filed, _]) = store_series(&h.storage).await;
    h.storage
        .episodes()
        .create(&NewEpisode {
            series_id: 1,
            season_id: first_season,
            number: 2,
            absolute_number: None,
            title: None,
            aired_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("a missing episode beside the filed one");
    let file = h
        .storage
        .episode_files()
        .create(&cider_storage::test_util::episode_file(
            "/data/tv/Breaking Bad/Season 01/S01E01.mkv".to_owned(),
            1_000,
            Some(QualityTier::WebDl1080p),
            None,
            at(200),
        ))
        .await
        .expect("episode file");
    h.storage
        .episode_files()
        .attach(file.id, &[filed])
        .await
        .expect("attach");
    for _ in 0..2 {
        h.storage
            .seasons()
            .note_search_cycle(
                &[first_season, second_season],
                cider_storage::SearchCycle::Empty,
            )
            .await
            .expect("an empty cycle");
    }

    let (_, detail) = h.send("GET", "/api/series/1", None).await;

    assert_eq!(
        vec![json!(true), json!(false)],
        detail["seasons"]
            .as_array()
            .expect("seasons")
            .iter()
            .map(|season| season["pack_fallback"].clone())
            .collect::<Vec<_>>(),
        "the partly filed season falls back to a pack; a one-episode season never does",
    );
    h.close().await;
}

#[tokio::test]
async fn the_list_and_the_detail_count_the_aired_monitored_episodes_without_a_file() {
    use cider_storage::NewEpisode;

    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Breaking Bad"))
            .seed_list_counts(1, 1, 4)
            .seed_detail(stored_detail()),
    );
    let h = harness(library).await;
    let ([first_season, _], [filed, _]) = store_series(&h.storage).await;
    // Beside the two aired episodes: one aired but unmonitored, one not aired yet.
    for (number, aired_at, monitored) in [
        (2, at(100), false),
        (
            3,
            Timestamp::now() + SignedDuration::from_hours(24 * 30),
            true,
        ),
    ] {
        h.storage
            .episodes()
            .create(&NewEpisode {
                series_id: 1,
                season_id: first_season,
                number,
                absolute_number: None,
                title: None,
                aired_at: Some(aired_at),
                monitored,
            })
            .await
            .expect("episode");
    }
    let file = h
        .storage
        .episode_files()
        .create(&cider_storage::test_util::episode_file(
            "/data/tv/Breaking Bad/Season 01/S01E01.mkv".to_owned(),
            1_000,
            Some(QualityTier::WebDl1080p),
            None,
            at(200),
        ))
        .await
        .expect("episode file");
    h.storage
        .episode_files()
        .attach(file.id, &[filed])
        .await
        .expect("attach");

    let (_, list) = h.send("GET", "/api/series", None).await;
    let (_, detail) = h.send("GET", "/api/series/1", None).await;

    assert_eq!(
        (json!(1), json!(1)),
        (
            list[0]["missing_episodes"].clone(),
            detail["series"]["missing_episodes"].clone(),
        ),
        "only season 2's aired, monitored, file-less episode is missing",
    );
    assert_eq!(
        json!(["upcoming", "missing", "missing"]),
        states_of(&detail),
        "season 1 waits for its unaired episode, and the unmonitored one counts for nothing",
    );
    h.close().await;
}

// The detail of the series `store_series` stores, its seasons by the ids they have there.
fn stored_detail() -> SeriesDetail {
    SeriesDetail {
        series: series(1, "Breaking Bad"),
        monitors_new_seasons: false,
        seasons: [1, 2]
            .into_iter()
            .map(|id| SeasonWithCounts {
                season: season(id, 1, u16::try_from(id).expect("season number"), true),
                total_episodes: 1,
                downloaded_episodes: 0,
            })
            .collect(),
        recent_history: Vec::new(),
    }
}

// The state of season 1, of season 2 and of the series.
fn states_of(detail: &Value) -> Value {
    json!([
        detail["seasons"][0]["state"],
        detail["seasons"][1]["state"],
        detail["series"]["state"],
    ])
}

async fn list_and_detail_while_downloading(downloading: &[usize]) -> (Value, Value) {
    use cider_core::GrabTargetKind;
    use cider_storage::{GrabTarget, GrabbedBy, NewEpisodeHistory, NewGrab};

    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Breaking Bad"))
            .seed_detail(stored_detail()),
    );
    let h = harness(library).await;
    let (_, episodes) = store_series(&h.storage).await;
    let grab = h
        .storage
        .grab_history()
        .insert(&NewGrab {
            release_id: "rid-live".to_owned(),
            title: "Breaking.Bad.S01-S02".to_owned(),
            indexer: None,
            download_client: 1,
            external_id: Some("live".to_owned()),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: 1,
            }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 200,
        })
        .await
        .expect("grab");
    for &index in downloading {
        h.storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id: episodes[index],
                kind: EpisodeHistoryKind::Grabbed,
                release_title: None,
                quality: None,
                error: None,
                grab_id: Some(grab.id),
                created_at: at(200),
            })
            .await
            .expect("grabbed row");
    }
    if !downloading.is_empty() {
        h.hub.publish_client_queue(
            1,
            ClientQueue::answering(vec![QueueItemView {
                id: "live".to_owned(),
                client_id: 1,
                name: "Breaking.Bad.S01-S02".to_owned(),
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
                series_id: Some(1),
                poster_url: None,
                album_id: None,
                artist_id: None,
                title: None,
                artist: None,
            }]),
        );
    }

    let (_, list) = h.send("GET", "/api/series", None).await;
    let (_, detail) = h.send("GET", "/api/series/1", None).await;
    h.close().await;
    (list, detail)
}

async fn missing_counts_while_downloading(downloading: &[usize]) -> (Value, Value) {
    let (list, detail) = list_and_detail_while_downloading(downloading).await;
    (
        list[0]["missing_episodes"].clone(),
        detail["series"]["missing_episodes"].clone(),
    )
}

#[tokio::test]
async fn the_detail_rolls_each_season_and_the_series_up_from_their_episodes() {
    for (downloading, states) in [
        (&[][..], json!(["missing", "missing", "missing"])),
        (&[0][..], json!(["downloading", "missing", "downloading"])),
        (&[1][..], json!(["missing", "downloading", "downloading"])),
    ] {
        let (_, detail) = list_and_detail_while_downloading(downloading).await;

        assert_eq!(
            states,
            states_of(&detail),
            "while the episodes {downloading:?} download",
        );
    }
}

#[tokio::test]
async fn an_episode_downloading_now_is_missing_neither_on_the_list_nor_the_detail() {
    assert_eq!(
        [
            (json!(2), json!(2)),
            (json!(1), json!(1)),
            (json!(1), json!(1)),
            (json!(0), json!(0)),
        ],
        [
            missing_counts_while_downloading(&[]).await,
            missing_counts_while_downloading(&[0]).await,
            missing_counts_while_downloading(&[1]).await,
            missing_counts_while_downloading(&[0, 1]).await,
        ],
        "an aired, monitored, file-less episode is missing on both until a download of it is in flight",
    );
}

#[tokio::test]
async fn the_detail_serves_the_soonest_episode_still_to_air_and_the_season_with_no_date() {
    use cider_storage::{NewEpisode, NewSeason};

    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(series(1, "Breaking Bad"))
            .seed_detail(detail(1, "Breaking Bad")),
    );
    let h = harness(library).await;
    let ([first_season, second_season], _) = store_series(&h.storage).await;
    let announced_season = h
        .storage
        .seasons()
        .create(&NewSeason {
            series_id: 1,
            number: 3,
            monitored: false,
        })
        .await
        .expect("season")
        .id;
    let soon = at(Timestamp::now().as_second() + 7 * 86_400);
    for (season_id, number, aired_at) in [
        (
            first_season,
            2,
            Some(at(Timestamp::now().as_second() + 30 * 86_400)),
        ),
        (second_season, 2, Some(soon)),
        (announced_season, 1, None),
    ] {
        h.storage
            .episodes()
            .create(&NewEpisode {
                series_id: 1,
                season_id,
                number,
                absolute_number: None,
                title: None,
                aired_at,
                monitored: true,
            })
            .await
            .expect("episode");
    }

    let (_, detail) = h.send("GET", "/api/series/1", None).await;

    assert_eq!(
        (
            json!({ "at": rfc3339::print(soon), "season_number": 2, "episode_number": 2 }),
            json!(3),
        ),
        (
            detail["series"]["next_airing"].clone(),
            detail["series"]["announced_season"].clone(),
        ),
        "the detail names season 2's episode a week out, not season 1's a month out",
    );
    h.close().await;
}

#[tokio::test]
async fn the_episode_list_names_the_quality_of_each_filed_episode() {
    let mut filed = episode_with_file(1, 7, 10, 1, true);
    filed.quality = Some(QualityTier::WebDl1080p);
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_episode_list(7, vec![filed, episode_with_file(2, 7, 10, 2, false)]),
    );
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/series/7/episodes", None).await;
    assert_eq!(
        (StatusCode::OK, vec![json!("WebDl1080p"), Value::Null]),
        (
            status,
            body.as_array()
                .expect("array")
                .iter()
                .map(|row| row["quality"].clone())
                .collect::<Vec<_>>(),
        ),
        "the filed episode names its quality, the file-less one none",
    );
    h.close().await;
}

const ILIAD: &str = "Great Greek Myths The Iliad";
const ODYSSEY: &str = "Great Greek Myths The Odyssey";

fn alias(title: &str, year: Option<u16>) -> SeriesAlias {
    SeriesAlias::new(title, year).expect("a valid alias")
}

fn aliased(id: i64, aliases: Vec<SeriesAlias>) -> Series {
    Series {
        aliases,
        ..series(id, "Great Greek Myths")
    }
}

// The steps of the searches started up to and including series `id`'s; a
// current-thread test runtime runs spawned searches in the order they started.
async fn searches_through(
    steps: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    id: i64,
) -> Vec<String> {
    let last = format!("done {id}");
    let mut seen = Vec::new();
    while seen.last() != Some(&last) {
        seen.push(steps.recv().await.expect("a step"));
    }
    seen
}

// A series add always searches its series, so its search marks where the searches the requests before it started end.
async fn add_series_eight(h: &Harness) {
    let (status, _body) = h
        .send(
            "POST",
            "/api/series",
            Some(json!({
                "tmdb_id": 1396, "root_folder_id": 1, "quality_profile_id": 2,
                "monitored": true, "season_monitor": "LatestOnly"
            })),
        )
        .await;
    assert_eq!(StatusCode::CREATED, status, "the marker add answers 201");
}

#[tokio::test]
async fn put_aliases_replaces_the_list_and_answers_the_series_carrying_it() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(aliased(7, Vec::new())));
    let h = harness(Arc::clone(&library)).await;

    let (status, body) = h
        .send(
            "PUT",
            "/api/series/7/aliases",
            Some(json!({"aliases": [
                {"title": ILIAD, "year": 2019},
                {"title": format!("  {ODYSSEY}  ")},
            ]})),
        )
        .await;

    assert_eq!(
        (
            StatusCode::OK,
            json!([
                {"title": ILIAD, "year": 2019},
                {"title": ODYSSEY, "year": null},
            ]),
            vec![alias(ILIAD, Some(2019)), alias(ODYSSEY, None)],
        ),
        (status, body["aliases"].clone(), library.aliases(7)),
        "the list is stored in order, trimmed, and answered on the series",
    );
    h.close().await;
}

#[tokio::test]
async fn put_aliases_with_an_empty_list_clears_them() {
    let library = Arc::new(
        FakeSeriesLibrary::default().seed_series(aliased(7, vec![alias(ILIAD, Some(2019))])),
    );
    let h = harness(Arc::clone(&library)).await;

    let (status, body) = h
        .send("PUT", "/api/series/7/aliases", Some(json!({"aliases": []})))
        .await;

    assert_eq!(
        (StatusCode::OK, json!([]), Vec::<SeriesAlias>::new()),
        (status, body["aliases"].clone(), library.aliases(7)),
        "[] clears the series' release names",
    );
    h.close().await;
}

#[tokio::test]
async fn the_series_list_and_detail_serve_the_aliases() {
    let aliases = vec![alias(ILIAD, Some(2019)), alias(ODYSSEY, Some(2020))];
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(aliased(7, aliases.clone()))
            .seed_detail(SeriesDetail {
                series: aliased(7, aliases),
                ..detail(7, "Great Greek Myths")
            }),
    );
    let h = harness(library).await;

    let (_list_status, list) = h.send("GET", "/api/series", None).await;
    let (_detail_status, detail) = h.send("GET", "/api/series/7", None).await;

    let served = json!([
        {"title": ILIAD, "year": 2019},
        {"title": ODYSSEY, "year": 2020},
    ]);
    assert_eq!(
        (served.clone(), served),
        (
            list[0]["aliases"].clone(),
            detail["series"]["aliases"].clone()
        ),
        "both reads serve the series' release names",
    );
    h.close().await;
}

#[tokio::test]
async fn put_aliases_refuses_a_name_the_alias_rules_refuse_with_400_naming_it() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(aliased(7, Vec::new())));
    let h = harness(Arc::clone(&library)).await;
    let mut answers = Vec::new();
    for (name, refused) in [
        (
            json!({"title": "Great Greek Myths (2019)"}),
            "Great Greek Myths (2019)",
        ),
        (json!({"title": " ... "}), " ... "),
        (json!({"title": ILIAD, "year": 19}), ILIAD),
    ] {
        let (status, body) = h
            .send(
                "PUT",
                "/api/series/7/aliases",
                Some(json!({"aliases": [{"title": ODYSSEY}, name]})),
            )
            .await;
        answers.push((
            status,
            body["message"]
                .as_str()
                .is_some_and(|message| message.contains(refused)),
        ));
    }

    assert_eq!(
        (
            vec![(StatusCode::BAD_REQUEST, true); 3],
            Vec::<SeriesAlias>::new()
        ),
        (answers, library.aliases(7)),
        "a qualifier tail, a title of no word and a bad year are 400s naming the title, and nothing is stored",
    );
    h.close().await;
}

#[tokio::test]
async fn put_aliases_refuses_more_than_sixteen_names_with_400() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(aliased(7, Vec::new())));
    let h = harness(library).await;
    let names: Vec<Value> = (1..=17)
        .map(|part| json!({"title": format!("Great Greek Myths Part {part}")}))
        .collect();

    let (status, body) = h
        .send(
            "PUT",
            "/api/series/7/aliases",
            Some(json!({"aliases": names})),
        )
        .await;

    assert_eq!(
        (StatusCode::BAD_REQUEST, true),
        (
            status,
            body["message"]
                .as_str()
                .is_some_and(|message| message.contains("at most 16")),
        ),
        "seventeen names are refused naming the limit: {body}",
    );
    h.close().await;
}

#[tokio::test]
async fn put_aliases_answers_409_naming_the_series_that_holds_the_name() {
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(aliased(7, Vec::new()))
            .refuse_aliases(AliasRefusal::Taken {
                alias: alias(ILIAD, Some(2019)),
                series_id: 3,
                series_title: "The Iliad".to_owned(),
            }),
    );
    let h = harness(library).await;

    let (status, body) = h
        .send(
            "PUT",
            "/api/series/7/aliases",
            Some(json!({"aliases": [{"title": ILIAD, "year": 2019}]})),
        )
        .await;

    assert_eq!(
        (
            StatusCode::CONFLICT,
            json!("conflict"),
            json!(format!(
                "{ILIAD:?} names the same releases as series 3, \"The Iliad\""
            )),
        ),
        (status, body["code"].clone(), body["message"].clone()),
        "the 409 names the alias and the series holding it",
    );
    h.close().await;
}

#[tokio::test]
async fn put_aliases_answers_409_for_a_repeated_name_and_the_series_own_title() {
    let mut answers = Vec::new();
    for refusal in [
        AliasRefusal::DuplicateInList {
            alias: alias(ILIAD, None),
        },
        AliasRefusal::OwnTitle {
            alias: alias("Great Greek Myths", None),
        },
    ] {
        let library = Arc::new(
            FakeSeriesLibrary::default()
                .seed_series(aliased(7, Vec::new()))
                .refuse_aliases(refusal),
        );
        let h = harness(library).await;
        let (status, body) = h
            .send(
                "PUT",
                "/api/series/7/aliases",
                Some(json!({"aliases": [{"title": ILIAD}]})),
            )
            .await;
        answers.push((status, body["message"].clone()));
        h.close().await;
    }

    assert_eq!(
        vec![
            (
                StatusCode::CONFLICT,
                json!(format!("{ILIAD:?} is in the list twice"))
            ),
            (
                StatusCode::CONFLICT,
                json!("\"Great Greek Myths\" is the series' own title")
            ),
        ],
        answers,
        "each refusal is a 409 naming the clashing name",
    );
}

#[tokio::test]
async fn put_aliases_on_no_series_is_404() {
    let h = harness(Arc::new(FakeSeriesLibrary::default())).await;

    let (status, body) = h
        .send(
            "PUT",
            "/api/series/99/aliases",
            Some(json!({"aliases": [{"title": ILIAD}]})),
        )
        .await;

    assert_eq!(
        (StatusCode::NOT_FOUND, json!("not_found")),
        (status, body["code"].clone()),
    );
    h.close().await;
}

#[tokio::test]
async fn put_aliases_with_the_tv_library_disabled_is_503() {
    let h = harness_disabled().await;

    let (status, _body) = h
        .send("PUT", "/api/series/7/aliases", Some(json!({"aliases": []})))
        .await;

    assert_eq!(StatusCode::SERVICE_UNAVAILABLE, status);
    h.close().await;
}

#[tokio::test]
async fn put_aliases_refuses_an_unknown_field_with_400() {
    let library = Arc::new(FakeSeriesLibrary::default().seed_series(aliased(7, Vec::new())));
    let h = harness(library).await;

    let (status, _body) = h
        .send(
            "PUT",
            "/api/series/7/aliases",
            Some(json!({"aliases": [{"title": ILIAD, "country": "us"}]})),
        )
        .await;

    assert_eq!(StatusCode::BAD_REQUEST, status);
    h.close().await;
}

#[tokio::test]
async fn a_save_adding_a_name_searches_the_series_without_waiting_for_the_search() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let (steps_tx, mut steps) = tokio::sync::mpsc::unbounded_channel();
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(aliased(7, vec![alias(ODYSSEY, Some(2020))]))
            .gate_searches(Arc::clone(&gate))
            .report_steps(steps_tx),
    );
    let h = harness(library).await;

    let (status, _body) = h
        .send(
            "PUT",
            "/api/series/7/aliases",
            Some(json!({"aliases": [
                {"title": ODYSSEY, "year": 2020},
                {"title": ILIAD, "year": 2019},
            ]})),
        )
        .await;
    let started = steps.recv().await.expect("a step");
    gate.add_permits(1);
    let finished = steps.recv().await.expect("a step");

    assert_eq!(
        (StatusCode::OK, "search 7".to_owned(), "done 7".to_owned()),
        (status, started, finished),
        "the save answers while the series' search waits, then the search runs",
    );
    h.close().await;
}

#[tokio::test]
async fn a_save_adding_no_name_starts_no_search() {
    let (steps_tx, mut steps) = tokio::sync::mpsc::unbounded_channel();
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(aliased(
                7,
                vec![alias(ILIAD, Some(2019)), alias(ODYSSEY, Some(2020))],
            ))
            .seed_add_result(series(8, "Breaking Bad"))
            .report_steps(steps_tx),
    );
    let h = harness(library).await;
    let mut statuses = Vec::new();
    for aliases in [
        json!([{"title": ODYSSEY, "year": 2020}, {"title": ILIAD, "year": 2019}]),
        json!([{"title": ODYSSEY, "year": 2020}]),
        json!([]),
    ] {
        let (status, _body) = h
            .send(
                "PUT",
                "/api/series/7/aliases",
                Some(json!({"aliases": aliases})),
            )
            .await;
        statuses.push(status);
    }
    add_series_eight(&h).await;

    assert_eq!(
        (
            vec![StatusCode::OK; 3],
            vec!["search 8".to_owned(), "done 8".to_owned()]
        ),
        (statuses, searches_through(&mut steps, 8).await),
        "the same names reordered, a shorter list and [] widen nothing, so only the add searches",
    );
    h.close().await;
}

#[tokio::test]
async fn a_refused_save_starts_no_search() {
    let (steps_tx, mut steps) = tokio::sync::mpsc::unbounded_channel();
    let library = Arc::new(
        FakeSeriesLibrary::default()
            .seed_series(aliased(7, Vec::new()))
            .seed_add_result(series(8, "Breaking Bad"))
            .refuse_aliases(AliasRefusal::OwnTitle {
                alias: alias("Great Greek Myths", None),
            })
            .report_steps(steps_tx),
    );
    let h = harness(library).await;
    let mut statuses = Vec::new();
    for aliases in [
        json!([{"title": "Great Greek Myths"}]),
        json!([{"title": "Great Greek Myths (2019)"}]),
    ] {
        let (status, _body) = h
            .send(
                "PUT",
                "/api/series/7/aliases",
                Some(json!({"aliases": aliases})),
            )
            .await;
        statuses.push(status);
    }
    add_series_eight(&h).await;

    assert_eq!(
        (
            vec![StatusCode::CONFLICT, StatusCode::BAD_REQUEST],
            vec!["search 8".to_owned(), "done 8".to_owned()]
        ),
        (statuses, searches_through(&mut steps, 8).await),
        "a 409 and a 400 store nothing and search nothing",
    );
    h.close().await;
}
