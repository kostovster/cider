// The movie routes run behind a seedable `FakeMovieLibrary` so the status-code mappings and wire shapes are asserted without a real `MovieService`.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use cider_api::movie_routes::test_fake::{BAD_REFERENCE_ID, FakeMovieLibrary};
use cider_api::test_util::{bearer, seed_admin_key};
use cider_api::{
    ClientQueue, EventHub, HardlinkCheck, HardlinkVerdict, Hardlinks, MovieLibrary, RouterDeps,
    ServerEvent, build_router,
};
use cider_core::{
    GrabTargetKind, ImdbId, MediaType, Movie, MovieCandidate, MovieDetail, MovieHistory,
    MovieHistoryKind, QualityTier, TmdbId, TrackerKind,
};
use cider_events::{BearerToken, BusConfig, EventBus, SafeWebhookUrl, Subscriber};
use cider_search::{IndexerFailureView, QueueItemView, QueueStateView, ReleaseSearchView};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{
    ActivitySubject, GrabTarget, IndexerSearchOutcome, NewGrab, NewMovie, NewMovieFile, SearchDial,
    SearchOutcomeKind, SourceCause, Storage, TargetSearchOutcome,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use std::collections::HashMap;
use tempfile::TempDir;
use tokio::sync::broadcast::Receiver;
use wiremock::matchers::{method as wm_method, path as wm_path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use axum::http::StatusCode;
use cider_common::rfc3339;
use cider_common::settings_validation::EgressPolicy;

struct Harness {
    router: axum::Router,
    key: String,
    storage: Storage,
    hub: EventHub,
    hardlinks: Hardlinks,
    _dir: TempDir,
    _dispatcher: tokio::task::JoinHandle<()>,
}

async fn harness(library: Arc<dyn MovieLibrary>, subscribers: Vec<Subscriber>) -> Harness {
    harness_with_browse_roots(library, subscribers, Vec::new()).await
}

// For the `/test` probe tests that legitimately dial a wiremock server bound to `127.0.0.1`.
async fn harness_allowing_private_egress(library: Arc<dyn MovieLibrary>) -> Harness {
    build_harness(Some(library), Vec::new(), Vec::new(), true).await
}

async fn harness_with_browse_roots(
    library: Arc<dyn MovieLibrary>,
    subscribers: Vec<Subscriber>,
    browse_roots: Vec<std::path::PathBuf>,
) -> Harness {
    build_harness(Some(library), subscribers, browse_roots, false).await
}

async fn build_harness(
    library: Option<Arc<dyn MovieLibrary>>,
    subscribers: Vec<Subscriber>,
    browse_roots: Vec<std::path::PathBuf>,
    allow_private: bool,
) -> Harness {
    let TestStorage { storage, dir } = storage().await;
    storage
        .browse_settings()
        .put(
            &cider_storage::BrowseSettingsUpdate {
                roots: browse_roots
                    .iter()
                    .map(|root| root.to_string_lossy().into_owned())
                    .collect(),
            },
            1,
        )
        .await
        .expect("the browse roots are saved");
    let key = seed_admin_key(&storage).await;
    let (event_bus, dispatcher) = EventBus::start(
        BusConfig {
            retry_schedule: Vec::new(),
            ..BusConfig::default()
        },
        subscribers,
    )
    .expect("event bus");
    let hub = EventHub::new();
    let hardlinks = Hardlinks::default();
    let (router, _token) = build_router(RouterDeps {
        event_bus: Arc::new(event_bus),
        events: hub.clone(),
        hardlinks: hardlinks.clone(),
        movies: library,
        egress: EgressPolicy::new(allow_private),
        ..RouterDeps::for_tests(storage.clone())
    });
    Harness {
        router,
        key,
        storage,
        hub,
        hardlinks,
        _dir: dir,
        _dispatcher: dispatcher,
    }
}

impl Harness {
    async fn send(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        cider_api::test_util::send(&self.router, method, uri, &[bearer(&self.key)], body).await
    }
}

fn detail() -> MovieDetail {
    MovieDetail {
        title: "Fight Club".to_owned(),
        original_title: Some("Fight Club".to_owned()),
        year: Some(1999),
        runtime_minutes: Some(139),
        imdb_id: Some(ImdbId::try_from("tt0137523").expect("imdb")),
        overview: Some("…".to_owned()),
        genres: vec!["Drama".to_owned()],
        in_cinemas_at: None,
        digital_release_at: Some(at(1_000)),
        physical_release_at: None,
        poster_url: Some(url::Url::parse("https://img.example/p.jpg").expect("url")),
        backdrop_url: None,
        language: Some("en".to_owned()),
        trailer_key: None,
        cast: Vec::new(),
        certification: None,
    }
}

fn movie(id: i64) -> Movie {
    Movie {
        id,
        tmdb_id: TmdbId::try_from(550_u32).expect("tmdb"),
        imdb_id: Some(ImdbId::try_from("tt0137523").expect("imdb")),
        title: "Fight Club".to_owned(),
        original_title: None,
        original_language: None,
        year: Some(1999),
        runtime_minutes: Some(139),
        overview: None,
        genres: vec!["Drama".to_owned()],
        poster_url: None,
        backdrop_url: None,
        monitored: true,
        root_folder_id: 1,
        quality_profile_id: 1,
        in_cinemas_at: None,
        digital_release_at: Some(at(1_000)),
        physical_release_at: None,
        added_at: at(2_000),
        last_search_at: None,
    }
}

#[tokio::test]
async fn add_then_get_movie_round_trips() {
    let library = Arc::new(FakeMovieLibrary::default().seed_detail(detail()));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/movies",
            Some(json!({
                "tmdb_id": 550,
                "root_folder_id": 1,
                "quality_profile_id": 1,
                "monitored": true
            })),
        )
        .await;
    assert_eq!(StatusCode::CREATED, status);
    assert_eq!(550, body["tmdb_id"].as_u64().expect("tmdb_id"));
    assert_eq!("Fight Club", body["title"].as_str().expect("title"));
    assert_eq!(
        None,
        body.get("availability_min"),
        "the add answers no availability: {body}"
    );

    let (status, body) = h.send("GET", "/api/movies/1", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(1, body["id"].as_i64().expect("id"));
    assert_eq!(
        None,
        body.get("availability_min"),
        "the movie serves no availability: {body}"
    );
}

#[tokio::test]
async fn a_movie_add_searches_the_movie_without_waiting_for_the_search() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let (steps_tx, mut steps) = tokio::sync::mpsc::unbounded_channel();
    let library = Arc::new(
        FakeMovieLibrary::default()
            .seed_detail(detail())
            .gate_searches(Arc::clone(&gate))
            .report_steps(steps_tx),
    );
    let h = harness(library, Vec::new()).await;

    let (status, body) = h
        .send(
            "POST",
            "/api/movies",
            Some(json!({
                "tmdb_id": 550,
                "root_folder_id": 1,
                "quality_profile_id": 1,
                "monitored": true
            })),
        )
        .await;
    let started = steps.recv().await.expect("a step");
    gate.add_permits(1);
    let finished = steps.recv().await.expect("a step");

    assert_eq!(
        (
            StatusCode::CREATED,
            Some(1),
            "search 1".to_owned(),
            "done 1".to_owned()
        ),
        (status, body["id"].as_i64(), started, finished),
        "the add answers while the movie's search waits, then the search runs",
    );
}

#[tokio::test]
async fn a_failed_search_after_a_movie_add_does_not_fail_the_add() {
    let (steps_tx, mut steps) = tokio::sync::mpsc::unbounded_channel();
    let library = Arc::new(
        FakeMovieLibrary::default()
            .seed_detail(detail())
            .fail_searches()
            .report_steps(steps_tx),
    );
    let h = harness(library, Vec::new()).await;

    let (status, _body) = h
        .send(
            "POST",
            "/api/movies",
            Some(json!({
                "tmdb_id": 550,
                "root_folder_id": 1,
                "quality_profile_id": 1,
                "monitored": true
            })),
        )
        .await;
    let ran = vec![
        steps.recv().await.expect("a step"),
        steps.recv().await.expect("a step"),
    ];
    let (listed, list) = h.send("GET", "/api/movies", None).await;

    assert_eq!(
        (
            StatusCode::CREATED,
            vec!["search 1".to_owned(), "done 1".to_owned()],
            StatusCode::OK,
            Some(1),
        ),
        (status, ran, listed, list.as_array().map(Vec::len)),
        "the movie stays added after its search failed",
    );
}

async fn next_frame(frames: &mut Receiver<ServerEvent>) -> Value {
    let event = tokio::time::timeout(Duration::from_secs(10), frames.recv())
        .await
        .expect("a frame is sent")
        .expect("the hub is open");
    serde_json::to_value(event).expect("frame json")
}

#[tokio::test]
async fn a_movie_add_tells_open_lists_of_the_movie() {
    let library = Arc::new(FakeMovieLibrary::default().seed_detail(detail()));
    let h = harness(library, Vec::new()).await;
    let mut frames = h.hub.subscribe();

    let (status, _body) = h
        .send(
            "POST",
            "/api/movies",
            Some(json!({
                "tmdb_id": 550,
                "root_folder_id": 1,
                "quality_profile_id": 1,
                "monitored": true
            })),
        )
        .await;

    let sent = [next_frame(&mut frames).await, next_frame(&mut frames).await];
    assert_eq!(
        (
            StatusCode::CREATED,
            ["added", "changed"].map(|action| {
                json!({
                    "type": "library.update",
                    "payload": {"media_type": "movies", "action": action, "id": 1},
                })
            }),
        ),
        (status, sent),
        "an added movie is told once added and once its search ended",
    );
}

#[tokio::test]
async fn get_and_list_surface_last_imported_at() {
    // A movie with a seeded last-import time reports it on both the detail and
    // list reads; a movie with none reports `null`.
    let with_files = movie(1);
    let mut without_files = movie(2);
    without_files.tmdb_id = TmdbId::try_from(603_u32).expect("tmdb");
    let library = Arc::new(
        FakeMovieLibrary::default()
            .seed_movie(with_files)
            .seed_movie(without_files)
            .seed_last_imported(1, at(5_000)),
    );
    let h = harness(library, Vec::new()).await;

    let (status, body) = h.send("GET", "/api/movies/1", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        rfc3339::print(at(5_000)),
        body["last_imported_at"].as_str().expect("last_imported_at"),
    );

    let (status, body) = h.send("GET", "/api/movies/2", None).await;
    assert_eq!(StatusCode::OK, status);
    assert!(
        body["last_imported_at"].is_null(),
        "a movie with no files reports null last_imported_at",
    );

    let (status, body) = h.send("GET", "/api/movies", None).await;
    assert_eq!(StatusCode::OK, status);
    let rows = body.as_array().expect("array");
    let by_id: HashMap<i64, &Value> = rows
        .iter()
        .map(|m| (m["id"].as_i64().expect("id"), &m["last_imported_at"]))
        .collect();
    assert_eq!(
        rfc3339::print(at(5_000)),
        by_id[&1].as_str().expect("last_imported_at"),
    );
    assert!(by_id[&2].is_null());
}

#[tokio::test]
async fn movie_list_items_each_carry_a_library_state() {
    // The unified library state is served on every list item: an imported
    // movie reads `available`, a released file-less monitored one `missing`. The
    // cold EventHub means neither is downloading.
    let with_file = movie(1);
    let mut without_file = movie(2);
    without_file.tmdb_id = TmdbId::try_from(603_u32).expect("tmdb");
    let library = Arc::new(
        FakeMovieLibrary::default()
            .seed_movie(with_file)
            .seed_movie(without_file)
            .seed_last_imported(1, at(3_000)),
    );
    let h = harness(library, Vec::new()).await;

    let (status, body) = h.send("GET", "/api/movies", None).await;

    assert_eq!(StatusCode::OK, status);
    let by_id: HashMap<i64, String> = body
        .as_array()
        .expect("array")
        .iter()
        .map(|m| {
            (
                m["id"].as_i64().expect("id"),
                m["state"]
                    .as_str()
                    .expect("every movie list item carries a state")
                    .to_owned(),
            )
        })
        .collect();
    assert_eq!("available", by_id[&1], "an imported movie reads available");
    assert_eq!(
        "missing", by_id[&2],
        "a released, file-less movie reads missing",
    );
}

#[tokio::test]
async fn movie_detail_carries_a_library_state() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;

    let (status, body) = h.send("GET", "/api/movies/1", None).await;

    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        "missing",
        body["state"]
            .as_str()
            .expect("the movie detail view carries a state"),
    );
}

#[tokio::test]
async fn a_missing_movie_says_since_when_it_is_only_in_cinemas_and_a_held_or_downloading_one_does_not()
 {
    let since =
        Timestamp::from_second(Timestamp::now().as_second() - 4 * 86_400).expect("timestamp");
    let in_cinemas = |id: i64, tmdb: u32| Movie {
        tmdb_id: TmdbId::try_from(tmdb).expect("tmdb"),
        in_cinemas_at: Some(since),
        digital_release_at: None,
        ..movie(id)
    };
    let movies = [
        in_cinemas(1, 550),
        in_cinemas(2, 551),
        in_cinemas(3, 552),
        Movie {
            tmdb_id: TmdbId::try_from(553_u32).expect("tmdb"),
            ..movie(4)
        },
    ];
    let library = Arc::new(
        movies
            .iter()
            .cloned()
            .fold(FakeMovieLibrary::default(), FakeMovieLibrary::seed_movie)
            .seed_last_imported(2, at(3_000)),
    );
    let h = harness(library, Vec::new()).await;
    store_movies_like(&h.storage, &movies).await;
    h.storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("abc".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 3,
            }),
            ..test_util::new_grab("rid", "Fight.Club.1080p", 1_000)
        })
        .await
        .expect("grab");
    h.hub.publish_client_queue(
        1,
        ClientQueue::answering(vec![QueueItemView {
            id: "abc".to_owned(),
            client_id: 1,
            name: "Fight.Club.1080p".to_owned(),
            client: "qbittorrent".to_owned(),
            category: String::new(),
            progress: 0.5,
            state: QueueStateView::Downloading,
            size_bytes: 1_000,
            downloaded_bytes: 500,
            speed_bytes_per_sec: 250,
            eta_secs: None,
            save_path: "/dl".to_owned(),
            movie_id: None,
            series_id: None,
            poster_url: None,
            album_id: None,
            artist_id: None,
            title: None,
            artist: None,
        }]),
    );

    let (_, list) = h.send("GET", "/api/movies", None).await;
    let (_, detail) = h.send("GET", "/api/movies/1", None).await;

    let fact = |view: &Value| json!([view["state"], view["only_in_cinemas_since"]]);
    let since = rfc3339::print(since);
    assert_eq!(
        (
            vec![
                json!(["missing", since]),
                json!(["available", null]),
                json!(["downloading", null]),
                json!(["missing", null]),
            ],
            json!(["missing", since]),
        ),
        (
            list.as_array()
                .expect("a movie list")
                .iter()
                .map(fact)
                .collect(),
            fact(&detail),
        ),
        "the last movie is out at home: {list}",
    );
}

// In order, so their ids are `1..`; the fake library serves its own rows under the same ids.
async fn store_movies(storage: &Storage, tmdb_ids: &[u32]) -> Vec<i64> {
    let movies: Vec<Movie> = tmdb_ids
        .iter()
        .map(|tmdb_id| {
            let mut stored = movie(0);
            stored.tmdb_id = TmdbId::try_from(*tmdb_id).expect("tmdb");
            stored.imdb_id = None;
            stored.runtime_minutes = None;
            stored.genres = Vec::new();
            stored.digital_release_at = None;
            stored.added_at = at(1);
            stored
        })
        .collect();
    store_movies_like(storage, &movies).await
}

async fn store_movies_like(storage: &Storage, movies: &[Movie]) -> Vec<i64> {
    let Placement {
        root_folder_id,
        quality_profile_id,
    } = Placement::on_seeded_profile(storage, MediaType::Movies, "/data/movies").await;
    let mut ids = Vec::new();
    for stored in movies {
        let id = storage
            .movies()
            .create(&NewMovie {
                tmdb_id: stored.tmdb_id,
                imdb_id: stored.imdb_id.clone(),
                title: stored.title.clone(),
                original_title: None,
                original_language: None,
                year: stored.year,
                runtime_minutes: stored.runtime_minutes,
                overview: None,
                genres: stored.genres.clone(),
                poster_url: None,
                backdrop_url: None,
                monitored: stored.monitored,
                root_folder_id,
                quality_profile_id,
                in_cinemas_at: stored.in_cinemas_at,
                digital_release_at: stored.digital_release_at,
                physical_release_at: stored.physical_release_at,
                added_at: stored.added_at,
            })
            .await
            .expect("stored movie")
            .id;
        if let Some(searched) = stored.last_search_at {
            storage
                .movies()
                .mark_searched(id, searched)
                .await
                .expect("stamp");
        }
        ids.push(id);
    }
    ids
}

#[tokio::test]
async fn a_missing_movie_carries_the_acquisition_reads_next_search() {
    let searched = Timestamp::from_second(Timestamp::now().as_second() - 3_600).expect("ts");
    let mut missing = movie(1);
    missing.last_search_at = Some(searched);
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(missing.clone()));
    let h = harness(library, Vec::new()).await;
    assert_eq!(
        vec![1],
        store_movies_like(&h.storage, &[missing]).await,
        "the stored id matches the fake's"
    );

    let (_, list) = h.send("GET", "/api/movies", None).await;
    let (_, detail) = h.send("GET", "/api/movies/1", None).await;
    let (_, acquisition) = h.send("GET", "/api/movies/1/acquisition", None).await;

    let daily = rfc3339::print(searched + SignedDuration::from_hours(24));
    let expected = (json!(daily), json!("daily"));
    assert_eq!(
        (expected.clone(), expected.clone(), expected,),
        (
            (
                list[0]["next_search_at"].clone(),
                list[0]["search_tier"].clone()
            ),
            (
                detail["next_search_at"].clone(),
                detail["search_tier"].clone()
            ),
            (
                acquisition["next_search_at"].clone(),
                acquisition["search_tier"].clone(),
            ),
        ),
        "a movie missing for years is searched daily, a day after its last search",
    );
}

#[tokio::test]
async fn get_and_list_carry_how_the_last_search_ended_and_the_release_awaited() {
    let searched = Timestamp::from_second(Timestamp::now().as_second() - 3_600).expect("ts");
    let release = Timestamp::from_second(Timestamp::now().as_second() + 86_400).expect("ts");
    let missing = movie(1);
    let mut upcoming = movie(2);
    upcoming.tmdb_id = TmdbId::try_from(603_u32).expect("tmdb");
    upcoming.digital_release_at = Some(release);
    let library = Arc::new(
        FakeMovieLibrary::default()
            .seed_movie(missing.clone())
            .seed_movie(upcoming.clone()),
    );
    let h = harness(library, Vec::new()).await;
    store_movies_like(&h.storage, &[missing, upcoming]).await;
    h.storage
        .activity_events()
        .record_search_outcome(
            ActivitySubject::Movie(1),
            &TargetSearchOutcome::NoResults.into(),
            searched,
        )
        .await
        .expect("recorded");

    let (_, list) = h.send("GET", "/api/movies", None).await;
    let (_, detail) = h.send("GET", "/api/movies/1", None).await;

    let outcome = json!({
        "since": rfc3339::print(searched),
        "season_pack": false,
        "result": { "reason": "no_results" },
    });
    let gate = json!({
        "release": "digital",
        "opens_at": rfc3339::print(release),
    });
    assert_eq!(
        (
            (outcome.clone(), Value::Null),
            outcome,
            (Value::Null, gate),
            Value::Null,
        ),
        (
            (
                list[0]["last_outcome"].clone(),
                list[0]["release_gate"].clone()
            ),
            detail["last_outcome"].clone(),
            (
                list[1]["last_outcome"].clone(),
                list[1]["release_gate"].clone()
            ),
            detail["release_gate"].clone(),
        ),
        "the searched movie names how its search ended, the upcoming one the release it waits \
         for: {list}",
    );
}

#[tokio::test]
async fn a_patch_response_carries_the_movies_last_outcome() {
    let searched = Timestamp::from_second(Timestamp::now().as_second() - 3_600).expect("ts");
    let missing = movie(1);
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(missing.clone()));
    let h = harness(library, Vec::new()).await;
    store_movies_like(&h.storage, &[missing]).await;
    h.storage
        .activity_events()
        .record_search_outcome(
            ActivitySubject::Movie(1),
            &TargetSearchOutcome::NoResults.into(),
            searched,
        )
        .await
        .expect("recorded");

    let (status, patched) = h
        .send("PATCH", "/api/movies/1", Some(json!({"monitored": false})))
        .await;

    assert_eq!(StatusCode::OK, status);
    // Only the outcome: patch_toggles_monitored and the other PATCH tests read the rest.
    assert_eq!(
        json!("no_results"),
        patched["last_outcome"]["result"]["reason"],
        "a PATCH response reads the movie's last outcome, as MovieView.last_outcome says: \
         {patched}",
    );
}

#[tokio::test]
async fn an_unmonitored_or_upcoming_movie_has_no_next_search() {
    let mut unmonitored = movie(1);
    unmonitored.monitored = false;
    let mut upcoming = movie(2);
    upcoming.tmdb_id = TmdbId::try_from(603_u32).expect("tmdb");
    upcoming.digital_release_at = None;
    let library = Arc::new(
        FakeMovieLibrary::default()
            .seed_movie(unmonitored.clone())
            .seed_movie(upcoming.clone()),
    );
    let h = harness(library, Vec::new()).await;
    store_movies_like(&h.storage, &[unmonitored, upcoming]).await;

    let (_, list) = h.send("GET", "/api/movies", None).await;

    let schedule = |item: &Value| (item["next_search_at"].clone(), item["search_tier"].clone());
    assert_eq!(
        vec![(Value::Null, Value::Null), (Value::Null, Value::Null)],
        list.as_array()
            .expect("list")
            .iter()
            .map(schedule)
            .collect::<Vec<_>>(),
        "neither movie is searched: {list}",
    );
    assert!(
        list.as_array()
            .expect("list")
            .iter()
            .all(|item| item.get("next_search_at").is_some()),
        "the fields are present and null: {list}",
    );
}

#[tokio::test]
async fn get_and_list_say_best_quality_only_of_a_movie_cider_stopped_watching() {
    // Each holds a copy at its cutoff. Movie 1 is unmonitored because an import
    // reached it; movie 2 was unmonitored by hand; movie 3 has the same event but
    // is monitored now.
    use cider_storage::{ActivitySubject, AutoUnmonitorReason};

    let mut by_cider = movie(1);
    by_cider.monitored = false;
    let mut by_hand = movie(2);
    by_hand.tmdb_id = TmdbId::try_from(603_u32).expect("tmdb");
    by_hand.monitored = false;
    let mut watched = movie(3);
    watched.tmdb_id = TmdbId::try_from(604_u32).expect("tmdb");
    let library = Arc::new(
        FakeMovieLibrary::default()
            .seed_movie(by_cider)
            .seed_movie(by_hand)
            .seed_movie(watched),
    );
    let h = harness(library, Vec::new()).await;
    let stored = store_movies(&h.storage, &[550, 603, 604]).await;
    assert_eq!(vec![1, 2, 3], stored, "the stored ids match the fake's");
    for id in &stored {
        h.storage
            .movie_files()
            .insert(&test_util::movie_file(
                *id,
                format!("/data/movies/{id}.mkv"),
                1,
                QualityTier::WebDl1080p,
                at(6_000),
            ))
            .await
            .expect("movie file");
    }
    for id in [1, 3] {
        h.storage
            .activity_events()
            .auto_unmonitor(
                ActivitySubject::Movie(id),
                AutoUnmonitorReason::CutoffReached,
                at(7_000),
            )
            .await
            .expect("auto-unmonitor");
    }
    h.storage
        .movies()
        .set_monitored(2, false)
        .await
        .expect("unmonitor by hand");

    let (detail_status, detail) = h.send("GET", "/api/movies/1", None).await;
    let (list_status, list) = h.send("GET", "/api/movies", None).await;

    let notes: HashMap<i64, Option<Value>> = list
        .as_array()
        .expect("array")
        .iter()
        .map(|m| {
            (
                m["id"].as_i64().expect("id"),
                m.get("best_quality_reached").cloned(),
            )
        })
        .collect();
    assert_eq!(
        (
            (StatusCode::OK, json!(true)),
            StatusCode::OK,
            HashMap::from([
                (1, Some(json!(true))),
                (2, Some(json!(false))),
                (3, Some(json!(false))),
            ]),
        ),
        (
            (detail_status, detail["best_quality_reached"].clone()),
            list_status,
            notes,
        ),
        "neither a movie unmonitored by hand nor one watched again says it",
    );
}

#[tokio::test]
async fn movie_list_survives_a_cold_queue_source_without_a_500() {
    // The harness wires a cold EventHub + an AdapterCache with no download client,
    // so the live-queue source yields nothing (the same degraded read an
    // unreachable qBittorrent produces). The list must still answer 200 with a
    // non-downloading state on every item — a library list never 500s because the
    // queue source is unavailable.
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;

    let (status, body) = h.send("GET", "/api/movies", None).await;

    assert_eq!(
        StatusCode::OK,
        status,
        "the list never 500s on a dead queue"
    );
    assert_eq!(
        "missing",
        body[0]["state"]
            .as_str()
            .expect("state is served even when the queue source is unavailable"),
        "with no in-flight queue, a file-less movie reads missing, not downloading",
    );
}

#[tokio::test]
async fn an_add_still_sending_availability_min_is_a_400() {
    let library = Arc::new(FakeMovieLibrary::default().seed_detail(detail()));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/movies",
            Some(json!({
                "tmdb_id": 550,
                "root_folder_id": 1,
                "quality_profile_id": 1,
                "availability_min": "released",
                "monitored": true
            })),
        )
        .await;
    assert_eq!(
        (StatusCode::BAD_REQUEST, Some("bad_request")),
        (status, body["code"].as_str()),
        "an unknown field refuses the add: {body}",
    );
    let (_, list) = h.send("GET", "/api/movies", None).await;
    assert_eq!(Some(0), list.as_array().map(Vec::len), "nothing was added");
}

#[tokio::test]
async fn get_missing_movie_is_404() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let (status, _) = h.send("GET", "/api/movies/999", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
}

#[tokio::test]
async fn refresh_movie_returns_200_with_the_refreshed_view() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h.send("POST", "/api/movies/1/refresh", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(1, body["id"].as_i64().expect("id"));
    assert_eq!("Fight Club", body["title"].as_str().expect("title"));
}

// Refreshing an unknown movie id maps MovieNotFound → 404 not_found. The
// `code` assertion pins it to the CiderError envelope, not a bare router 404.
#[tokio::test]
async fn refresh_unknown_movie_is_404() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let (status, body) = h.send("POST", "/api/movies/999/refresh", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    assert_eq!("not_found", body["code"].as_str().expect("code"));
}

#[tokio::test]
async fn search_missing_returns_200_with_the_run_tally() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h.send("POST", "/api/movies/1/search-missing", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(1, body["considered"].as_u64().expect("considered"));
    assert_eq!(1, body["grabbed"].as_u64().expect("grabbed"));
    assert_eq!(0, body["rejected"].as_u64().expect("rejected"));
    assert_eq!(0, body["unreached"].as_u64().expect("unreached"));
}

#[tokio::test]
async fn search_missing_unknown_movie_is_404() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let (status, body) = h.send("POST", "/api/movies/999/search-missing", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    assert_eq!("not_found", body["code"].as_str().expect("code"));
}

#[tokio::test]
async fn patch_toggles_monitored() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h
        .send("PATCH", "/api/movies/1", Some(json!({"monitored": false})))
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(!body["monitored"].as_bool().expect("monitored"));
}

#[tokio::test]
async fn patch_updates_root_folder_only_and_preserves_other_fields() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h
        .send("PATCH", "/api/movies/1", Some(json!({"root_folder_id": 7})))
        .await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(7, body["root_folder_id"].as_i64().expect("root_folder_id"));
    // A single-field PATCH leaves every other field identical to movie(1).
    assert!(body["monitored"].as_bool().expect("monitored"));
    assert_eq!(
        1,
        body["quality_profile_id"]
            .as_i64()
            .expect("quality_profile_id")
    );
    assert_eq!(550, body["tmdb_id"].as_u64().expect("tmdb_id"));
}

#[tokio::test]
async fn patch_updates_quality_profile_only() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h
        .send(
            "PATCH",
            "/api/movies/1",
            Some(json!({"quality_profile_id": 9})),
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        9,
        body["quality_profile_id"]
            .as_i64()
            .expect("quality_profile_id")
    );
    assert_eq!(1, body["root_folder_id"].as_i64().expect("root_folder_id"));
}

#[tokio::test]
async fn a_patch_still_sending_availability_min_is_a_400() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h
        .send(
            "PATCH",
            "/api/movies/1",
            Some(json!({"availability_min": "announced"})),
        )
        .await;
    assert_eq!(
        (StatusCode::BAD_REQUEST, Some("bad_request")),
        (status, body["code"].as_str()),
        "an unknown field refuses the patch: {body}",
    );
}

#[tokio::test]
async fn patch_updates_all_fields_together() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h
        .send(
            "PATCH",
            "/api/movies/1",
            Some(json!({
                "monitored": false,
                "root_folder_id": 3,
                "quality_profile_id": 4
            })),
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(!body["monitored"].as_bool().expect("monitored"));
    assert_eq!(3, body["root_folder_id"].as_i64().expect("root_folder_id"));
    assert_eq!(
        4,
        body["quality_profile_id"]
            .as_i64()
            .expect("quality_profile_id")
    );
}

#[tokio::test]
async fn patch_empty_body_is_a_noop_returning_the_movie() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h.send("PATCH", "/api/movies/1", Some(json!({}))).await;
    assert_eq!(StatusCode::OK, status);
    // Every field matches the unchanged seeded movie.
    assert_eq!(1, body["id"].as_i64().expect("id"));
    assert!(body["monitored"].as_bool().expect("monitored"));
    assert_eq!(1, body["root_folder_id"].as_i64().expect("root_folder_id"));
    assert_eq!(
        1,
        body["quality_profile_id"]
            .as_i64()
            .expect("quality_profile_id")
    );
}

#[tokio::test]
async fn patch_invalid_reference_is_400() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h
        .send(
            "PATCH",
            "/api/movies/1",
            Some(json!({"root_folder_id": BAD_REFERENCE_ID})),
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert_eq!("bad_request", body["code"].as_str().expect("code"));
}

#[tokio::test]
async fn patch_unknown_movie_is_404() {
    let library = Arc::new(FakeMovieLibrary::default());
    let h = harness(library, Vec::new()).await;
    let (status, _) = h
        .send(
            "PATCH",
            "/api/movies/999",
            Some(json!({"monitored": false})),
        )
        .await;
    assert_eq!(StatusCode::NOT_FOUND, status);
}

#[tokio::test]
async fn delete_movie_then_404() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, _) = h.send("DELETE", "/api/movies/1", None).await;
    assert_eq!(StatusCode::NO_CONTENT, status);
    let (status, _) = h.send("DELETE", "/api/movies/1", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
}

#[tokio::test]
async fn a_movie_delete_tells_open_lists_of_the_movie() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(5)));
    let h = harness(library, Vec::new()).await;
    let mut frames = h.hub.subscribe();

    let (status, _body) = h.send("DELETE", "/api/movies/5", None).await;

    let sent: Vec<Value> = std::iter::from_fn(|| frames.try_recv().ok())
        .map(|event| serde_json::to_value(event).expect("frame json"))
        .collect();
    assert_eq!(
        (
            StatusCode::NO_CONTENT,
            vec![json!({
                "type": "library.update",
                "payload": {"media_type": "movies", "action": "removed", "id": 5},
            })],
        ),
        (status, sent),
        "a deleted movie is named in one removed frame",
    );
}

#[tokio::test]
async fn delete_movie_defaults_delete_files_to_false() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library.clone(), Vec::new()).await;
    let (status, _) = h.send("DELETE", "/api/movies/1", None).await;
    assert_eq!(StatusCode::NO_CONTENT, status);
    assert_eq!(
        Some(false),
        library.delete_from_disk_flag(),
        "no query param defaults delete_files to false",
    );
}

#[tokio::test]
async fn delete_movie_passes_delete_files_true() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library.clone(), Vec::new()).await;
    let (status, _) = h
        .send("DELETE", "/api/movies/1?delete_files=true", None)
        .await;
    assert_eq!(
        (StatusCode::NO_CONTENT, Some(true)),
        (status, library.delete_from_disk_flag()),
        "delete_files=true reaches the port",
    );
}

#[tokio::test]
async fn a_movie_delete_naming_the_old_flag_is_a_400_that_deletes_nothing() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library.clone(), Vec::new()).await;
    let (status, body) = h
        .send("DELETE", "/api/movies/1?delete_from_disk=true", None)
        .await;
    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            json!({"code": "bad_request", "message": "invalid query parameters"}),
            None,
        ),
        (status, body, library.delete_from_disk_flag()),
        "a key the delete does not take is refused in the error envelope before the port runs",
    );
}

#[tokio::test]
async fn post_to_the_removed_bulk_route_is_405_and_deletes_nothing() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library.clone(), Vec::new()).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/movies/bulk",
            Some(json!({"ids": [1], "op": "delete"})),
        )
        .await;
    // `bulk` now matches `/api/movies/{id}`, which takes no POST.
    assert_eq!(
        (StatusCode::METHOD_NOT_ALLOWED, json!("method_not_allowed")),
        (status, body["code"].clone()),
        "the bulk route is gone and no other handler answers it",
    );
    assert_eq!(
        None,
        library.delete_from_disk_flag(),
        "no delete reached the port"
    );
}

#[tokio::test]
async fn lookup_returns_candidates() {
    let candidate = MovieCandidate {
        tmdb_id: TmdbId::try_from(550_u32).expect("tmdb"),
        title: "Fight Club".to_owned(),
        year: Some(1999),
        overview: None,
        poster_url: None,
    };
    let library = Arc::new(FakeMovieLibrary::default().seed_candidates(vec![candidate]));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h.send("GET", "/api/movies/lookup?query=fight", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(550, body[0]["tmdb_id"].as_u64().expect("tmdb_id"));
}

#[tokio::test]
async fn a_lookup_names_the_movie_the_library_has() {
    let candidates = [(550_u32, "Fight Club"), (551, "Fight Club 2")]
        .map(|(id, title)| MovieCandidate {
            tmdb_id: TmdbId::try_from(id).expect("tmdb"),
            title: title.to_owned(),
            year: None,
            overview: None,
            poster_url: None,
        })
        .to_vec();
    let library = Arc::new(FakeMovieLibrary::default().seed_candidates(candidates));
    let h = harness(library, Vec::new()).await;
    let movie_id = seed_movie(&h.storage).await;
    let lookup = async || {
        let (_, body) = h.send("GET", "/api/movies/lookup?query=fight", None).await;
        [body[0]["library"].clone(), body[1]["library"].clone()]
    };

    let without_a_file = lookup().await;
    seed_file(&h.storage, movie_id, "/data/movies/Fight Club/a.mkv").await;

    assert_eq!(
        (
            [json!({ "id": movie_id, "held": false }), Value::Null],
            [json!({ "id": movie_id, "held": true }), Value::Null],
        ),
        (without_a_file, lookup().await),
    );
}

#[tokio::test]
async fn lookup_detail_by_tmdb_id() {
    let library = Arc::new(FakeMovieLibrary::default().seed_detail(detail()));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h.send("GET", "/api/movies/lookup/550", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!("Fight Club", body["title"].as_str().expect("title"));
    assert_eq!("tt0137523", body["imdb_id"].as_str().expect("imdb"));
}

#[tokio::test]
async fn lookup_detail_rejects_invalid_tmdb_id() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let (status, _) = h.send("GET", "/api/movies/lookup/0", None).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
}

#[tokio::test]
async fn movie_history_lists_rows() {
    let rows = vec![MovieHistory {
        id: 1,
        movie_id: 1,
        event: MovieHistoryKind::Imported,
        detail: Some("Fight Club".to_owned()),
        created_at: at(3_000),
    }];
    let library = Arc::new(FakeMovieLibrary::default().seed_history(rows));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h.send("GET", "/api/movies/1/history", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!("imported", body[0]["event"].as_str().expect("event"));
}

#[tokio::test]
async fn movie_history_unknown_movie_is_404() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let (status, body) = h.send("GET", "/api/movies/999/history", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    assert_eq!("not_found", body["code"].as_str().expect("code"));
}

#[tokio::test]
async fn search_answers_the_releases_and_the_failed_indexers() {
    let library = Arc::new(FakeMovieLibrary::default().seed_search(ReleaseSearchView {
        releases: Vec::new(),
        failures: vec![IndexerFailureView {
            indexer: "broken".to_owned(),
            reason: "timed out".to_owned(),
        }],
        skipped: vec![cider_search::SkippedSourceView {
            indexer: "The Pirate Bay".to_owned(),
            cause: cider_search::SourceCauseView::RateLimited,
            until: 1_700_000_000,
        }],
    }));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h.send("POST", "/api/movies/1/search", None).await;
    assert_eq!(
        (
            StatusCode::OK,
            json!({
                "releases": [],
                "failures": [{"indexer": "broken", "reason": "timed out"}],
                "skipped": [{"indexer": "The Pirate Bay", "cause": "rate_limited", "until": 1_700_000_000}],
            }),
        ),
        (status, body),
        "the movie search answers its releases, the indexers that failed and the ones that sat out",
    );
}

#[tokio::test]
async fn search_of_an_unknown_movie_is_404() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let (status, _body) = h.send("POST", "/api/movies/999/search", None).await;
    assert_eq!(
        StatusCode::NOT_FOUND,
        status,
        "an unknown movie's search is a 404"
    );
}

#[tokio::test]
async fn grab_returns_handle_id() {
    let library = Arc::new(
        FakeMovieLibrary::default()
            .seed_movie(movie(1))
            .seed_grab(Some("h-1".to_owned())),
    );
    let h = harness(library, Vec::new()).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/movies/1/grab",
            Some(json!({
                "release_id": "r1",
                "title": "Fight.Club.1999.1080p",
                "download_url": "magnet:?xt=x"
            })),
        )
        .await;
    assert_eq!(StatusCode::CREATED, status);
    assert_eq!("h-1", body["external_id"].as_str().expect("external_id"));
}

// One status and one body for "no accepting client" on every grab route.
#[tokio::test]
async fn no_accepting_client_is_a_400_on_every_grab_route() {
    let library = Arc::new(
        FakeMovieLibrary::default()
            .seed_movie(movie(1))
            .refuse_grabs(no_accepting_client_detail()),
    );
    let h = harness(library, Vec::new()).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/movies/1/grab",
            Some(json!({
                "release_id": "r1",
                "title": "Fight.Club.1999.1080p",
                "download_url": "magnet:?xt=urn:btih:rid"
            })),
        )
        .await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "a release no client accepts is a 400",
    );
    assert_eq!(
        no_accepting_client_detail(),
        body["message"].as_str().expect("message"),
        "the 400 names the client the release needs",
    );
}

#[tokio::test]
async fn a_copy_already_downloading_for_the_movie_is_a_409_naming_why() {
    let library = Arc::new(
        FakeMovieLibrary::default()
            .seed_movie(movie(1))
            .refuse_grabs_as_downloading(),
    );
    let h = harness(library, Vec::new()).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/movies/1/grab",
            Some(json!({
                "release_id": "r1",
                "title": "Fight.Club.1999.1080p",
                "download_url": "magnet:?xt=urn:btih:rid"
            })),
        )
        .await;
    assert_eq!(
        (
            StatusCode::CONFLICT,
            "this copy is already downloading for this title; search again once it has finished \
             or failed"
        ),
        (status, body["message"].as_str().expect("message")),
        "a copy already downloading for the movie answers 409 saying why",
    );
}

fn no_accepting_client_detail() -> String {
    cider_search::unserviceable_release_message(
        &cider_search::parse_release_url("magnet:?xt=urn:btih:rid").expect("a magnet"),
    )
}

#[tokio::test]
async fn grab_rejects_unknown_field_with_400() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/movies/1/grab",
            Some(json!({
                "release_id": "r1",
                "title": "Fight.Club.1999.1080p",
                "download_url": "magnet:?xt=x",
                "surprise": "unexpected"
            })),
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
}

#[tokio::test]
async fn grab_refuses_a_download_client_category_with_400() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/movies/1/grab",
            Some(json!({
                "release_id": "r1",
                "title": "Fight.Club.1999.1080p",
                "download_url": "magnet:?xt=urn:btih:rid",
                "category": "movies"
            })),
        )
        .await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "every grab files under cider's category, so a body naming one is refused: {body:?}",
    );
}

#[tokio::test]
async fn grab_rejects_non_torrent_download_url_with_400() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/movies/1/grab",
            Some(json!({
                "release_id": "r1",
                "title": "Fight.Club.1999.1080p",
                "download_url": "ftp://evil.example/payload"
            })),
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
}

#[tokio::test]
async fn the_removed_path_import_route_is_not_served() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/movies/1/import",
            Some(json!({"path": "/etc/passwd"})),
        )
        .await;
    assert!(
        matches!(
            status,
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
        ),
        "POST /api/movies/{{id}}/import took an unconfined server path and is gone, got {status}",
    );
}

#[tokio::test]
async fn root_folder_crud_round_trips() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let library = TempDir::new().expect("library dir");
    let path = library.path().to_string_lossy();
    let (status, body) = h
        .send(
            "POST",
            "/api/root-folders",
            Some(json!({"path": path, "media_type": "movies"})),
        )
        .await;
    assert_eq!(StatusCode::CREATED, status);
    let id = body["id"].as_i64().expect("id");
    assert_eq!(path, body["path"].as_str().expect("path"));

    let (status, body) = h.send("GET", "/api/root-folders", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(1, body.as_array().expect("array").len());

    let (status, _) = h
        .send("DELETE", &format!("/api/root-folders/{id}"), None)
        .await;
    assert_eq!(StatusCode::NO_CONTENT, status);
}

#[tokio::test]
async fn a_root_folder_that_is_no_folder_is_refused_and_not_stored() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let library = TempDir::new().expect("library dir");
    let missing = library.path().join("movies");
    let file = library.path().join("Heat.mkv");
    std::fs::write(&file, b"bytes").expect("write a file");

    let mut refused = Vec::new();
    for path in [&missing, &file] {
        let typed = format!("{}/", path.display());
        refused.push(
            h.send(
                "POST",
                "/api/root-folders",
                Some(json!({"path": typed, "media_type": "movies"})),
            )
            .await,
        );
    }
    let (_, listed) = h.send("GET", "/api/root-folders", None).await;

    let sentence = |path: &Path| {
        (
            StatusCode::BAD_REQUEST,
            json!({
                "code": "bad_request",
                "message": format!("cider can't find the folder {}.", path.display()),
            }),
        )
    };
    assert_eq!(
        (vec![sentence(&missing), sentence(&file)], json!([])),
        (refused, listed),
        "a path where no folder is, or a file's, is refused naming the path, storing nothing",
    );
}

#[tokio::test]
async fn a_root_folder_already_stored_is_refused_naming_its_library() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let library = TempDir::new().expect("library dir");
    let path = library.path().to_string_lossy();
    test_util::seed_root_folder(&h.storage, &path, MediaType::Tv).await;

    let (status, body) = h
        .send(
            "POST",
            "/api/root-folders",
            Some(json!({"path": format!("{path}/"), "media_type": "movies"})),
        )
        .await;
    let (_, listed) = h.send("GET", "/api/root-folders", None).await;

    assert_eq!(
        (
            StatusCode::CONFLICT,
            json!({
                "code": "conflict",
                "message": format!("{path} is already added for Series."),
            }),
            Some(1),
        ),
        (status, body, listed.as_array().map(Vec::len)),
        "a folder another library already has is refused naming that library",
    );
}

#[tokio::test]
async fn a_root_folder_of_an_unknown_media_type_is_refused_as_the_body() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;

    let (status, body) = h
        .send(
            "POST",
            "/api/root-folders",
            Some(json!({"path": "/data/books", "media_type": "books"})),
        )
        .await;
    let (_, listed) = h.send("GET", "/api/root-folders", None).await;

    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            json!({"code": "bad_request", "message": "invalid request body"}),
            json!([]),
        ),
        (status, body, listed),
        "a media type outside movies, tv and music fails the body's decoding and stores nothing",
    );
}

#[tokio::test]
async fn each_root_folder_counts_its_titles_their_files_and_its_free_space() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let library = TempDir::new().expect("library dir");
    let path = library.path().to_string_lossy().into_owned();
    let movies = test_util::seed_root_folder(&h.storage, &path, MediaType::Movies).await;
    let missing = "/nonexistent/cider-root-folder-test";
    test_util::seed_root_folder(&h.storage, missing, MediaType::Tv).await;
    movie_with_files(&h.storage, movies, 949, &[1_000, 500]).await;
    movie_with_files(&h.storage, movies, 680, &[]).await;
    std::fs::create_dir(library.path().join("Heat (1995)")).expect("a title's folder");

    let (status, body) = h.send("GET", "/api/root-folders", None).await;
    let (one, single) = h
        .send("GET", &format!("/api/root-folders/{movies}"), None)
        .await;

    assert_eq!(
        (
            StatusCode::OK,
            vec![
                (json!(path), json!(2), json!(1_500), true, json!("ready")),
                (json!(missing), json!(0), json!(0), false, json!("missing")),
            ],
            StatusCode::OK,
            (json!(2), json!(1_500)),
            Value::Null,
        ),
        (
            status,
            root_folder_counts(&body),
            one,
            (single["title_count"].clone(), single["size_bytes"].clone()),
            body[1]["free_bytes"].clone(),
        ),
        "a root folder counts the titles stored in it and the bytes of their files, says \
         whether it is there, and how much space is free where it can read it",
    );
}

#[tokio::test]
async fn an_empty_root_folder_the_library_records_files_in_reads_missing() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let (unmounted, fresh) = (
        TempDir::new().expect("a mount point"),
        TempDir::new().expect("a new library"),
    );
    let held = test_util::seed_root_folder(
        &h.storage,
        &unmounted.path().to_string_lossy(),
        MediaType::Movies,
    )
    .await;
    movie_with_files(&h.storage, held, 949, &[1_000]).await;
    test_util::seed_root_folder(
        &h.storage,
        &fresh.path().to_string_lossy(),
        MediaType::Movies,
    )
    .await;

    let (_, body) = h.send("GET", "/api/root-folders", None).await;
    let (_, one) = h
        .send("GET", &format!("/api/root-folders/{held}"), None)
        .await;

    assert_eq!(
        (
            json!("missing"),
            Value::Null,
            json!("missing"),
            json!("ready")
        ),
        (
            body[0]["state"].clone(),
            body[0]["free_bytes"].clone(),
            one["state"].clone(),
            body[1]["state"].clone(),
        ),
        "an unmounted disk leaves its empty mount point behind; a new library is empty too",
    );
}

#[tokio::test]
async fn accepting_copies_stamps_the_root_folder_and_an_unknown_one_is_404() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let root = test_util::seed_root_folder(&h.storage, "/music", MediaType::Music).await;

    let (status, accepted) = h
        .send(
            "POST",
            &format!("/api/root-folders/{root}/accept-copies"),
            None,
        )
        .await;
    let (_, listed) = h.send("GET", "/api/root-folders", None).await;
    let (unknown, _) = h
        .send("POST", "/api/root-folders/99/accept-copies", None)
        .await;

    let stamp = accepted["copies_accepted_at"].clone();
    let now = Timestamp::now().as_second();
    assert_eq!(
        (StatusCode::OK, true, stamp.clone(), StatusCode::NOT_FOUND),
        (
            status,
            stamp
                .as_i64()
                .is_some_and(|at| (now - 60..=now).contains(&at)),
            listed[0]["copies_accepted_at"].clone(),
            unknown,
        ),
        "accepting copies stamps the root folder now, the list shows the stamp, and an \
         unknown root folder answers 404",
    );
}

#[tokio::test]
async fn a_root_folders_hardlink_checks_say_how_each_client_imports_into_it() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let movies = test_util::seed_root_folder(&h.storage, "/movies", MediaType::Movies).await;
    let music = test_util::seed_root_folder(&h.storage, "/music", MediaType::Music).await;
    h.hardlinks.record(vec![
        hardlink_check(
            "qBittorrent",
            movies,
            "/library/downloads",
            HardlinkVerdict::Linked,
        ),
        hardlink_check(
            "qBittorrent",
            music,
            "/library/downloads",
            HardlinkVerdict::Copies,
        ),
        hardlink_check(
            "slskd",
            music,
            "/library/soulseek",
            HardlinkVerdict::Untested {
                reason: "permission denied".to_owned(),
            },
        ),
    ]);
    let (_, before) = h.send("GET", "/api/root-folders", None).await;
    h.storage
        .root_folders()
        .accept_copies(music, Timestamp::now())
        .await
        .expect("copies accepted");
    let (_, after) = h.send("GET", "/api/root-folders", None).await;

    let line = |client: &str, state: &str, downloads: &str, reason: Value| json!({ "client": client, "state": state, "downloads": downloads, "reason": reason });
    assert_eq!(
        (
            json!([line(
                "qBittorrent",
                "linked",
                "/library/downloads",
                Value::Null
            )]),
            json!([
                line("qBittorrent", "copies", "/library/downloads", Value::Null),
                line(
                    "slskd",
                    "untested",
                    "/library/soulseek",
                    json!("permission denied")
                ),
            ]),
            json!([
                line(
                    "qBittorrent",
                    "copies_accepted",
                    "/library/downloads",
                    Value::Null
                ),
                line(
                    "slskd",
                    "untested",
                    "/library/soulseek",
                    json!("permission denied")
                ),
            ]),
        ),
        (
            before[0]["hardlink"].clone(),
            before[1]["hardlink"].clone(),
            after[1]["hardlink"].clone(),
        ),
        "each root folder lists every client's check with its downloads folder, a copy the \
         operator accepted reads accepted, and an untested pair says why",
    );
}

#[tokio::test]
async fn a_root_folder_says_when_the_hardlink_checks_last_ran() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let root = test_util::seed_root_folder(&h.storage, "/music", MediaType::Music).await;

    let (_, before) = h.send("GET", "/api/root-folders", None).await;
    let start = Timestamp::now().as_second();
    h.hardlinks.record(Vec::new());
    let (_, after) = h.send("GET", "/api/root-folders", None).await;
    let (_, one) = h
        .send("GET", &format!("/api/root-folders/{root}"), None)
        .await;

    let at = after[0]["hardlink_checked_at"].clone();
    let now = Timestamp::now().as_second();
    assert_eq!(
        (Value::Null, true, at.clone()),
        (
            before[0]["hardlink_checked_at"].clone(),
            at.as_i64().is_some_and(|at| (start..=now).contains(&at)),
            one["hardlink_checked_at"].clone(),
        ),
        "a root folder carries no check time before the first round of hard-link checks, \
         then the time that round ran, in the list and the single read",
    );
}

#[tokio::test]
async fn one_root_folders_answers_carry_its_free_space_and_hardlink_checks() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let library = TempDir::new().expect("library dir");
    let path = library.path().to_string_lossy().into_owned();
    let (created_status, created) = h
        .send(
            "POST",
            "/api/root-folders",
            Some(json!({"path": path, "media_type": "movies"})),
        )
        .await;
    let root = created["id"].as_i64().expect("id");
    let missing =
        test_util::seed_root_folder(&h.storage, "/nonexistent/cider-one-root", MediaType::Tv).await;
    h.hardlinks.record(vec![hardlink_check(
        "qBittorrent",
        root,
        "/library/downloads",
        HardlinkVerdict::Copies,
    )]);

    let (_, one) = h
        .send("GET", &format!("/api/root-folders/{root}"), None)
        .await;
    let (_, accepted) = h
        .send(
            "POST",
            &format!("/api/root-folders/{root}/accept-copies"),
            None,
        )
        .await;
    let (_, unreadable) = h
        .send("GET", &format!("/api/root-folders/{missing}"), None)
        .await;

    let free = |view: &Value| view["free_bytes"].as_u64().is_some_and(|bytes| 0 < bytes);
    assert_eq!(
        (
            StatusCode::CREATED,
            (true, json!([])),
            (true, json!("copies")),
            (true, json!("copies_accepted")),
            Value::Null,
        ),
        (
            created_status,
            (free(&created), created["hardlink"].clone()),
            (free(&one), one["hardlink"][0]["state"].clone()),
            (free(&accepted), accepted["hardlink"][0]["state"].clone()),
            unreadable["free_bytes"].clone(),
        ),
        "the create answer, the single read and the accept answer each read the root's free \
         space and carry the hard-link checks kept for it; a root that cannot be read has no \
         free space",
    );
}

async fn movie_with_files(storage: &Storage, root: i64, tmdb: u32, sizes: &[u64]) {
    let profile = storage
        .quality_profiles()
        .list()
        .await
        .expect("profiles")
        .into_iter()
        .find(|profile| profile.profile.media_type == MediaType::Movies)
        .expect("seeded movie quality profile")
        .id;
    let placement = Placement {
        root_folder_id: root,
        quality_profile_id: profile,
    };
    let movie = storage
        .movies()
        .create(&NewMovie {
            year: Some(1995),
            ..test_util::new_movie(tmdb, &format!("Movie {tmdb}"), placement)
        })
        .await
        .expect("movie")
        .id;
    for (index, size) in sizes.iter().enumerate() {
        storage
            .movie_files()
            .insert(&NewMovieFile {
                movie_id: movie,
                path: format!("/movies/{tmdb}/{index}.mkv"),
                size_bytes: *size,
                quality: QualityTier::WebDl1080p,
                added_at: at(2),
                grab_id: None,
            })
            .await
            .expect("movie file");
    }
}

fn root_folder_counts(body: &Value) -> Vec<(Value, Value, Value, bool, Value)> {
    body.as_array()
        .expect("root folders")
        .iter()
        .map(|root| {
            (
                root["path"].clone(),
                root["title_count"].clone(),
                root["size_bytes"].clone(),
                root["free_bytes"].as_u64().is_some_and(|free| 0 < free),
                root["state"].clone(),
            )
        })
        .collect()
}

fn hardlink_check(
    client: &str,
    root: i64,
    downloads: &str,
    verdict: HardlinkVerdict,
) -> HardlinkCheck {
    HardlinkCheck {
        client: client.to_owned(),
        root_folder_id: root,
        root: format!("/root-{root}"),
        downloads: Some(downloads.to_owned()),
        verdict,
    }
}

#[tokio::test]
async fn quality_profile_seeded_defaults_are_listed() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let (status, body) = h.send("GET", "/api/quality-profiles", None).await;
    assert_eq!(StatusCode::OK, status);
    let listed = body.as_array().expect("array");
    assert_eq!(
        3,
        listed.len(),
        "fresh DB carries the seeded movie, TV, and music profiles"
    );
    for media_type in ["movies", "tv"] {
        let seed = listed
            .iter()
            .find(|p| p["media_type"].as_str() == Some(media_type))
            .unwrap_or_else(|| panic!("a {media_type} profile must be seeded"));
        assert_eq!("HD English", seed["name"].as_str().expect("name"));
    }
    let music = listed
        .iter()
        .find(|p| p["media_type"].as_str() == Some("music"))
        .expect("a music profile must be seeded");
    assert_eq!("High Quality", music["name"].as_str().expect("name"));
    for profile in listed {
        assert_eq!(
            Some(true),
            profile["seeded"].as_bool(),
            "every seeded default carries seeded = true"
        );
    }
}

#[tokio::test]
async fn quality_profile_create_and_update() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let payload = json!({
        "name": "Custom",
        "media_type": "movies",
        "allowed": ["WebDl1080p", "WebDl720p"],
        "preferred_order": ["WebDl1080p", "WebDl720p"],
        "upgrade_allowed": true,
        "cutoff": "WebDl1080p",
        "language": "en"
    });
    let (status, body) = h.send("POST", "/api/quality-profiles", Some(payload)).await;
    assert_eq!(StatusCode::CREATED, status);
    let id = body["id"].as_i64().expect("id");
    assert_eq!("Custom", body["name"].as_str().expect("name"));

    let update = json!({
        "name": "Custom2",
        "media_type": "movies",
        "allowed": ["WebDl720p"],
        "preferred_order": ["WebDl720p"],
        "upgrade_allowed": false,
        "cutoff": "WebDl720p",
        "language": "any"
    });
    let (status, body) = h
        .send("PUT", &format!("/api/quality-profiles/{id}"), Some(update))
        .await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!("Custom2", body["name"].as_str().expect("name"));
    assert!(!body["upgrade_allowed"].as_bool().expect("upgrade"));
}

#[tokio::test]
async fn webhook_create_redacts_bearer_and_validates_url() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    // SSRF target is rejected at the boundary.
    let (status, body) = h
        .send(
            "POST",
            "/api/webhooks",
            Some(json!({
                "name": "evil",
                "url": "http://169.254.169.254/latest/meta-data/",
                "event_filter": "cider.media.*",
                "enabled": true
            })),
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert_eq!("bad_request", body["code"].as_str().expect("code"));

    // A valid public https subscriber with a bearer: created, bearer never echoed.
    let (status, body) = h
        .send(
            "POST",
            "/api/webhooks",
            Some(json!({
                "name": "hook",
                "url": "https://hooks.example.com/cider",
                "event_filter": "cider.media.*",
                "bearer": "super-secret-bearer",
                "enabled": true
            })),
        )
        .await;
    assert_eq!(StatusCode::CREATED, status);
    assert!(body["has_bearer"].as_bool().expect("has_bearer"));
    let raw = body.to_string();
    assert!(!raw.contains("super-secret-bearer"), "bearer leaked: {raw}");

    // List also never echoes the bearer.
    let (status, body) = h.send("GET", "/api/webhooks", None).await;
    assert_eq!(StatusCode::OK, status);
    assert!(!body.to_string().contains("super-secret-bearer"));
}

#[tokio::test]
async fn webhook_test_against_unreachable_public_url_reports_an_outcome() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    // A stored subscriber with a public (non-loopback) URL the test route can
    // re-parse through SafeWebhookUrl; the host does not resolve / accept, so
    // delivery fails — the route still returns 200 with a terminal outcome
    // string rather than erroring. (The happy 2xx delivery path is covered by
    // cider-events' own delivery suite, which can target a loopback wiremock via
    // the test-only trusted constructor.)
    let created = h
        .storage
        .subscribers()
        .create(&cider_storage::NewSubscriber {
            name: "hook".to_owned(),
            url: "https://webhook.invalid/hook".to_owned(),
            event_filter: "cider.media.*".to_owned(),
            bearer: None,
            enabled: true,
            created_at: at(1),
        })
        .await
        .expect("create subscriber");
    let (status, body) = h
        .send("POST", &format!("/api/webhooks/{}/test", created.id), None)
        .await;
    assert_eq!(StatusCode::OK, status);
    let outcome = body["outcome"].as_str().expect("outcome");
    assert!(
        matches!(outcome, "delivered" | "rejected" | "exhausted"),
        "unexpected outcome string: {outcome}",
    );
}

#[tokio::test]
async fn webhook_test_missing_subscriber_is_404() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let (status, _) = h.send("POST", "/api/webhooks/999/test", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
}

#[tokio::test]
async fn webhook_recent_reports_health_for_registered_subscriber() {
    // A subscriber registered on the bus (loopback wiremock via the trusted
    // constructor) plus a matching stored row, so /recent finds the health
    // handle by name.
    let server = MockServer::start().await;
    Mock::given(wm_method("POST"))
        .and(wm_path("/hook"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let url = url::Url::parse(&format!("{}/hook", server.uri())).expect("url");
    let subscriber = Subscriber::new(
        "hook",
        SafeWebhookUrl::from_url_trusted(url),
        Some(BearerToken::new("secret")),
        vec!["cider.media.*".to_owned()],
    );
    let h = harness(Arc::new(FakeMovieLibrary::default()), vec![subscriber]).await;
    // Store the matching subscriber row so /recent can look it up by id → name.
    let created = h
        .storage
        .subscribers()
        .create(&cider_storage::NewSubscriber {
            name: "hook".to_owned(),
            url: format!("{}/hook", server.uri()),
            event_filter: "cider.media.*".to_owned(),
            bearer: Some("secret".to_owned()),
            enabled: true,
            created_at: at(1),
        })
        .await
        .expect("create subscriber");
    let (status, body) = h
        .send("GET", &format!("/api/webhooks/{}/recent", created.id), None)
        .await;
    assert_eq!(StatusCode::OK, status);
    // A freshly-started bus has recorded no deliveries yet.
    assert!(body["recent"].as_array().expect("recent").is_empty());
}

// Seeded through the real storage facade, since
// the file list/delete handlers drive `Storage` directly, not the fake port.

async fn seed_movie(storage: &Storage) -> i64 {
    let placement = Placement::seed(
        storage,
        "/data/movies",
        test_util::quality_profile(
            "Seed",
            MediaType::Movies,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    storage
        .movies()
        .create(&cider_storage::NewMovie {
            year: Some(1999),
            ..test_util::new_movie(550, "Fight Club", placement)
        })
        .await
        .expect("movie")
        .id
}

async fn seed_file(storage: &Storage, movie_id: i64, path: &str) -> i64 {
    use cider_core::QualityTier;

    storage
        .movie_files()
        .insert(&cider_storage::test_util::movie_file(
            movie_id,
            path.to_owned(),
            SEEDED_FILE_SIZE,
            QualityTier::WebDl1080p,
            at(100),
        ))
        .await
        .expect("movie file")
        .id
}

#[tokio::test]
async fn list_movie_files_returns_seeded_files() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let movie_id = seed_movie(&h.storage).await;
    seed_file(&h.storage, movie_id, "/data/movies/Fight Club/a.mkv").await;
    seed_file(&h.storage, movie_id, "/data/movies/Fight Club/b.mkv").await;

    let (status, body) = h
        .send("GET", &format!("/api/movies/{movie_id}/files"), None)
        .await;
    assert_eq!(StatusCode::OK, status);
    let files = body.as_array().expect("array");
    assert_eq!(2, files.len(), "both seeded files are listed");
    assert_eq!(
        "/data/movies/Fight Club/a.mkv",
        files[0]["path"].as_str().expect("path"),
    );
    assert_eq!(movie_id, files[0]["movie_id"].as_i64().expect("movie_id"));
    assert!(files[0]["quality"].as_str().is_some(), "quality projected");
}

#[tokio::test]
async fn list_movie_files_is_empty_when_none() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let movie_id = seed_movie(&h.storage).await;

    let (status, body) = h
        .send("GET", &format!("/api/movies/{movie_id}/files"), None)
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(
        body.as_array().expect("array").is_empty(),
        "a movie with no files lists an empty array",
    );
}

#[tokio::test]
async fn list_movie_files_unknown_movie_is_404() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let (status, _) = h.send("GET", "/api/movies/9999/files", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
}

#[tokio::test]
async fn delete_movie_file_removes_only_the_row_by_default() {
    let dir = TempDir::new().expect("file tempdir");
    let on_disk = dir.path().join("movie.mkv");
    std::fs::write(&on_disk, b"bytes").expect("write file");
    let path = on_disk.to_string_lossy().into_owned();

    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let movie_id = seed_movie(&h.storage).await;
    let file_id = seed_file(&h.storage, movie_id, &path).await;

    let (status, _) = h
        .send(
            "DELETE",
            &format!(
                "/api/movies/{movie_id}/files/{file_id}?{}",
                file_echo(&path)
            ),
            None,
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(on_disk.exists(), "default delete leaves the on-disk file");
    assert_eq!(
        None,
        h.storage.movie_files().by_id(file_id).await.expect("by_id"),
        "the row is gone",
    );
}

#[tokio::test]
async fn delete_movie_file_with_delete_from_disk_removes_the_file() {
    let dir = TempDir::new().expect("file tempdir");
    let on_disk = dir.path().join("movie.mkv");
    std::fs::write(&on_disk, b"bytes").expect("write file");
    let path = on_disk.to_string_lossy().into_owned();

    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let movie_id = seed_movie(&h.storage).await;
    test_util::seed_root_folder(&h.storage, &dir.path().to_string_lossy(), MediaType::Movies).await;
    let file_id = seed_file(&h.storage, movie_id, &path).await;

    let (status, _) = h
        .send(
            "DELETE",
            &format!(
                "/api/movies/{movie_id}/files/{file_id}?delete_from_disk=true&{}",
                file_echo(&path)
            ),
            None,
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(
        !on_disk.exists(),
        "delete_from_disk removes the on-disk file"
    );
    assert_eq!(
        None,
        h.storage.movie_files().by_id(file_id).await.expect("by_id"),
    );
}

#[tokio::test]
async fn delete_movie_file_is_idempotent_when_file_already_gone_on_disk() {
    let dir = TempDir::new().expect("file tempdir");
    // Path points at a file that never existed on disk, in a movies root;
    // delete_from_disk must still remove the row and answer 200.
    let path = dir
        .path()
        .join("already-gone.mkv")
        .to_string_lossy()
        .into_owned();

    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let movie_id = seed_movie(&h.storage).await;
    test_util::seed_root_folder(&h.storage, &dir.path().to_string_lossy(), MediaType::Movies).await;
    let file_id = seed_file(&h.storage, movie_id, &path).await;

    let (status, _) = h
        .send(
            "DELETE",
            &format!(
                "/api/movies/{movie_id}/files/{file_id}?delete_from_disk=true&{}",
                file_echo(&path)
            ),
            None,
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        None,
        h.storage.movie_files().by_id(file_id).await.expect("by_id"),
        "the row is removed even though the on-disk file was already gone",
    );
}

#[tokio::test]
async fn delete_unknown_movie_file_is_404() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let movie_id = seed_movie(&h.storage).await;
    let (status, _) = h
        .send(
            "DELETE",
            &format!(
                "/api/movies/{movie_id}/files/9999?{}",
                file_echo(NEVER_LISTED)
            ),
            None,
        )
        .await;
    assert_eq!(StatusCode::NOT_FOUND, status);
}

#[tokio::test]
async fn delete_file_belonging_to_a_different_movie_is_404() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let movie_a = seed_movie(&h.storage).await;
    let file_of_a = seed_file(&h.storage, movie_a, "/data/movies/a.mkv").await;
    // Address the file under a non-owning movie id — must be a 404, and the row
    // must survive (the operation targeted the wrong owner).
    let wrong_owner = movie_a + 1;
    let (status, _) = h
        .send(
            "DELETE",
            &format!(
                "/api/movies/{wrong_owner}/files/{file_of_a}?{}",
                file_echo("/data/movies/a.mkv")
            ),
            None,
        )
        .await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    assert!(
        h.storage
            .movie_files()
            .by_id(file_of_a)
            .await
            .expect("by_id")
            .is_some(),
        "a mismatched-owner delete leaves the row intact",
    );
}

#[tokio::test]
async fn delete_movie_file_without_the_listed_files_echo_is_400() {
    // File ids are reused, so the listed file's path and size are a required part
    // of the delete; a request that omits them is refused before any row is read.
    let dir = TempDir::new().expect("file tempdir");
    let on_disk = dir.path().join("movie.mkv");
    std::fs::write(&on_disk, b"bytes").expect("write file");
    let path = on_disk.to_string_lossy().into_owned();

    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let movie_id = seed_movie(&h.storage).await;
    let file_id = seed_file(&h.storage, movie_id, &path).await;

    let (status, body) = h
        .send(
            "DELETE",
            &format!("/api/movies/{movie_id}/files/{file_id}?delete_from_disk=true"),
            None,
        )
        .await;

    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            json!({
                "code": "bad_request",
                "message": "invalid query parameters"
            }),
            true,
            true,
        ),
        (
            status,
            body,
            on_disk.exists(),
            h.storage
                .movie_files()
                .by_id(file_id)
                .await
                .expect("by_id")
                .is_some(),
        ),
        "a delete that echoes no listed file is a 400 in the standard error \
         envelope that leaves the file and its row",
    );
}

#[tokio::test]
async fn delete_movie_file_under_unknown_movie_is_404() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let (status, _) = h
        .send(
            "DELETE",
            &format!("/api/movies/9999/files/1?{}", file_echo(NEVER_LISTED)),
            None,
        )
        .await;
    assert_eq!(StatusCode::NOT_FOUND, status);
}

const NEVER_LISTED: &str = "/data/movies/never-listed.mkv";

const SEEDED_FILE_SIZE: u64 = 8_000_000_000;

fn file_echo(path: &str) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("path", path)
        .append_pair("size_bytes", &SEEDED_FILE_SIZE.to_string())
        .finish()
}

#[tokio::test]
async fn browse_with_no_path_returns_configured_roots() {
    let dir = TempDir::new().expect("browse tempdir");
    let root_a = dir.path().join("media-a");
    let root_b = dir.path().join("media-b");
    std::fs::create_dir_all(&root_a).expect("mkdir a");
    std::fs::create_dir_all(&root_b).expect("mkdir b");
    let h = harness_with_browse_roots(
        Arc::new(FakeMovieLibrary::default()),
        Vec::new(),
        vec![root_a.clone(), root_b.clone()],
    )
    .await;

    let (status, body) = h.send("GET", "/api/fs/browse", None).await;
    assert_eq!(StatusCode::OK, status);
    let entries = body.as_array().expect("array");
    assert_eq!(2, entries.len(), "both roots are returned as entries");
    let paths: Vec<&str> = entries
        .iter()
        .map(|e| e["path"].as_str().expect("path"))
        .collect();
    assert!(paths.contains(&root_a.to_string_lossy().as_ref()));
    assert!(paths.contains(&root_b.to_string_lossy().as_ref()));
}

#[tokio::test]
async fn browse_reads_the_roots_saved_in_settings_without_a_restart() {
    let dir = TempDir::new().expect("browse tempdir");
    let root = dir.path().join("media");
    std::fs::create_dir_all(&root).expect("mkdir media");
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let (before, _) = h.send("GET", "/api/fs/browse", None).await;

    let path = root.to_string_lossy().into_owned();
    let (saved, _) = h
        .send(
            "PUT",
            "/api/browse-settings",
            Some(json!({ "roots": [path.clone()] })),
        )
        .await;
    let (status, body) = h.send("GET", "/api/fs/browse", None).await;

    assert_eq!(
        (
            StatusCode::OK,
            StatusCode::OK,
            StatusCode::OK,
            json!([{ "name": "media", "path": path }]),
        ),
        (before, saved, status, body),
        "a root saved in Settings is the one the picker lists on the next request",
    );
}

#[tokio::test]
async fn browse_valid_subdir_lists_child_directories_only() {
    let dir = TempDir::new().expect("browse tempdir");
    let root = dir.path().join("media");
    std::fs::create_dir_all(root.join("Movies")).expect("mkdir Movies");
    std::fs::create_dir_all(root.join("Series")).expect("mkdir Series");
    std::fs::create_dir_all(root.join(".hidden")).expect("mkdir hidden");
    std::fs::write(root.join("a-file.txt"), b"x").expect("write file");
    let h = harness_with_browse_roots(
        Arc::new(FakeMovieLibrary::default()),
        Vec::new(),
        vec![root.clone()],
    )
    .await;

    let path = root.to_string_lossy();
    let (status, body) = h
        .send("GET", &format!("/api/fs/browse?path={path}"), None)
        .await;
    assert_eq!(StatusCode::OK, status);
    let names: Vec<&str> = body
        .as_array()
        .expect("array")
        .iter()
        .map(|e| e["name"].as_str().expect("name"))
        .collect();
    assert_eq!(
        vec!["Movies", "Series"],
        names,
        "only non-hidden child directories, sorted; files and dotfiles excluded",
    );
}

#[tokio::test]
async fn browse_etc_passwd_is_403() {
    let dir = TempDir::new().expect("browse tempdir");
    let root = dir.path().join("media");
    std::fs::create_dir_all(&root).expect("mkdir");
    let h = harness_with_browse_roots(
        Arc::new(FakeMovieLibrary::default()),
        Vec::new(),
        vec![root],
    )
    .await;

    let (status, _) = h.send("GET", "/api/fs/browse?path=/etc/passwd", None).await;
    assert_eq!(
        StatusCode::FORBIDDEN,
        status,
        "the acceptance gate: /etc/passwd outside the roots is 403",
    );
}

#[tokio::test]
async fn browse_parent_traversal_escape_is_403() {
    let dir = TempDir::new().expect("browse tempdir");
    let root = dir.path().join("media");
    std::fs::create_dir_all(&root).expect("mkdir");
    // A sibling directory the traversal would reach.
    std::fs::create_dir_all(dir.path().join("secret")).expect("mkdir secret");
    let h = harness_with_browse_roots(
        Arc::new(FakeMovieLibrary::default()),
        Vec::new(),
        vec![root.clone()],
    )
    .await;

    let escape = format!("{}/../secret", root.to_string_lossy());
    let (status, _) = h
        .send("GET", &format!("/api/fs/browse?path={escape}"), None)
        .await;
    assert_eq!(StatusCode::FORBIDDEN, status, "`..` escape is 403");
}

#[tokio::test]
async fn browse_symlink_pointing_outside_root_is_403() {
    let dir = TempDir::new().expect("browse tempdir");
    let root = dir.path().join("media");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&root).expect("mkdir root");
    std::fs::create_dir_all(&outside).expect("mkdir outside");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, root.join("escape")).expect("symlink");
    let h = harness_with_browse_roots(
        Arc::new(FakeMovieLibrary::default()),
        Vec::new(),
        vec![root.clone()],
    )
    .await;

    let via_link = format!("{}/escape", root.to_string_lossy());
    let (status, _) = h
        .send("GET", &format!("/api/fs/browse?path={via_link}"), None)
        .await;
    assert_eq!(
        StatusCode::FORBIDDEN,
        status,
        "a symlink resolving outside every root is 403",
    );
}

#[tokio::test]
async fn browse_nonexistent_path_inside_root_is_404() {
    let dir = TempDir::new().expect("browse tempdir");
    let root = dir.path().join("media");
    std::fs::create_dir_all(&root).expect("mkdir");
    let h = harness_with_browse_roots(
        Arc::new(FakeMovieLibrary::default()),
        Vec::new(),
        vec![root.clone()],
    )
    .await;

    let missing = format!("{}/does-not-exist", root.to_string_lossy());
    let (status, _) = h
        .send("GET", &format!("/api/fs/browse?path={missing}"), None)
        .await;
    assert_eq!(StatusCode::NOT_FOUND, status);
}

#[tokio::test]
async fn browse_a_file_path_is_400() {
    let dir = TempDir::new().expect("browse tempdir");
    let root = dir.path().join("media");
    std::fs::create_dir_all(&root).expect("mkdir");
    let file = root.join("movie.mkv");
    std::fs::write(&file, b"bytes").expect("write file");
    let h = harness_with_browse_roots(
        Arc::new(FakeMovieLibrary::default()),
        Vec::new(),
        vec![root],
    )
    .await;

    let (status, _) = h
        .send(
            "GET",
            &format!("/api/fs/browse?path={}", file.to_string_lossy()),
            None,
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status, "a file is not browsable");
}

#[tokio::test]
async fn browse_deeply_nested_valid_path_is_200() {
    let dir = TempDir::new().expect("browse tempdir");
    let root = dir.path().join("media");
    let deep = root.join("a/b/c/d");
    std::fs::create_dir_all(deep.join("leaf")).expect("mkdir deep leaf");
    let h = harness_with_browse_roots(
        Arc::new(FakeMovieLibrary::default()),
        Vec::new(),
        vec![root],
    )
    .await;

    let (status, body) = h
        .send(
            "GET",
            &format!("/api/fs/browse?path={}", deep.to_string_lossy()),
            None,
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    let names: Vec<&str> = body
        .as_array()
        .expect("array")
        .iter()
        .map(|e| e["name"].as_str().expect("name"))
        .collect();
    assert_eq!(vec!["leaf"], names, "a deep valid path lists its children");
}

#[tokio::test]
async fn indexer_test_persists_healthy_probe_outcome() {
    let server = MockServer::start().await;
    Mock::given(wm_method("GET"))
        .and(wm_path("/api"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string("<?xml version=\"1.0\"?><caps></caps>"),
        )
        .mount(&server)
        .await;

    let h = harness_allowing_private_egress(Arc::new(FakeMovieLibrary::default())).await;
    let created = h
        .storage
        .indexers()
        .create(&test_util::new_indexer(
            "probe",
            TrackerKind::Newznab,
            &format!("{}/api", server.uri()),
            &[2040],
        ))
        .await
        .expect("create indexer");

    let (status, body) = h
        .send("POST", &format!("/api/indexers/{}/test", created.id), None)
        .await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!("healthy", body["status"].as_str().expect("status"));

    let stored = h
        .storage
        .indexers()
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("some");
    assert!(
        stored.last_health_check_at.is_some(),
        "a /test probe must stamp last_health_check_at, got {:?}",
        stored.last_health_check_at,
    );
    assert_eq!(None, stored.sit_out);
}

#[tokio::test]
async fn indexer_test_readmits_an_indexer_benched_for_timeouts() {
    let server = MockServer::start().await;
    Mock::given(wm_method("GET"))
        .and(wm_path("/api"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("<?xml version=\"1.0\"?><rss><channel></channel></rss>"),
        )
        .mount(&server)
        .await;
    let h = harness_allowing_private_egress(Arc::new(FakeMovieLibrary::default())).await;
    let created = h
        .storage
        .indexers()
        .create(&test_util::new_indexer(
            "slow",
            TrackerKind::Newznab,
            &format!("{}/api", server.uri()),
            &[2040],
        ))
        .await
        .expect("create indexer");
    let now = Timestamp::now().as_second();
    for searched_at in [now - 30, now - 20, now - 10] {
        h.storage
            .sit_outs()
            .note_search(
                searched_at,
                &[SearchDial {
                    outcome: IndexerSearchOutcome {
                        indexer_id: created.id,
                        kind: SearchOutcomeKind::TimedOut,
                        cache: None,
                        duration: Duration::from_secs(28),
                    },
                    reason: "indexer timed out".to_owned(),
                    retry_after: None,
                }],
            )
            .await
            .expect("record a timed-out search");
    }

    let (status, body) = h
        .send("POST", &format!("/api/indexers/{}/test", created.id), None)
        .await;

    let stored = h
        .storage
        .indexers()
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("some");
    let streaks = h
        .storage
        .indexer_search_outcomes()
        .streaks()
        .await
        .expect("streaks");
    assert_eq!(
        (StatusCode::OK, Some("healthy"), None, vec![None]),
        (
            status,
            body["status"].as_str(),
            stored.sit_out,
            streaks
                .iter()
                .map(|streak| streak.streak)
                .collect::<Vec<_>>()
        ),
        "a passing test search readmits the indexer and starts its count of failures anew",
    );
}

#[tokio::test]
async fn indexer_test_persists_unhealthy_probe_outcome() {
    let h = harness_allowing_private_egress(Arc::new(FakeMovieLibrary::default())).await;
    let created = h
        .storage
        .indexers()
        .create(&test_util::new_indexer(
            "down",
            TrackerKind::Newznab,
            // 127.0.0.1:1 is reliably refused.
            "http://127.0.0.1:1/api",
            &[2040],
        ))
        .await
        .expect("create indexer");

    let (status, body) = h
        .send("POST", &format!("/api/indexers/{}/test", created.id), None)
        .await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!("unhealthy", body["status"].as_str().expect("status"));

    let stored = h
        .storage
        .indexers()
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("some");
    assert!(stored.last_health_check_at.is_some());
    assert_eq!(
        Some(SourceCause::Unreachable),
        stored.sit_out.map(|run| run.cause()),
        "an unhealthy probe starts a run under its cause",
    );
}

#[tokio::test]
async fn patch_rejects_unknown_field_with_400() {
    let library = Arc::new(FakeMovieLibrary::default().seed_movie(movie(1)));
    let h = harness(library, Vec::new()).await;
    let (status, body) = h
        .send("PATCH", "/api/movies/1", Some(json!({"not_a_field": true})))
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert_eq!("bad_request", body["code"].as_str().expect("code"));
}

#[tokio::test]
async fn deleting_a_root_folder_titles_use_answers_409_naming_the_count() {
    let h = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    let root_id = test_util::seed_root_folder(&h.storage, "/data/movies", MediaType::Movies).await;
    let profile_id = h
        .storage
        .quality_profiles()
        .list()
        .await
        .expect("profiles")
        .into_iter()
        .find(|p| p.profile.media_type == cider_core::MediaType::Movies)
        .expect("seeded movies profile")
        .id;
    for (tmdb, title) in [(550_u32, "Fight Club"), (551_u32, "The Game")] {
        h.storage
            .movies()
            .create(&cider_storage::NewMovie {
                year: Some(1999),
                added_at: Timestamp::now(),
                ..test_util::new_movie(
                    tmdb,
                    title,
                    Placement {
                        root_folder_id: root_id,
                        quality_profile_id: profile_id,
                    },
                )
            })
            .await
            .expect("movie");
    }

    let (status, body) = h
        .send("DELETE", &format!("/api/root-folders/{root_id}"), None)
        .await;

    assert_eq!(
        (StatusCode::CONFLICT, "conflict", true),
        (
            status,
            body["code"].as_str().unwrap_or_default(),
            body["message"]
                .as_str()
                .unwrap_or_default()
                .contains("2 movies"),
        ),
        "a root folder titles still use is refused with a sentence naming the count: {body}",
    );
}

const MOVIES_DISABLED: &str =
    "movie library disabled: set a TMDB API key in Settings → Media servers";

async fn harness_unwired() -> Harness {
    build_harness(None, Vec::new(), Vec::new(), false).await
}

#[tokio::test]
async fn movie_routes_fail_closed_with_503_when_unwired() {
    let h = harness_unwired().await;
    let grab = json!({
        "release_id": "r1",
        "title": "Fight.Club.1999.1080p",
        "download_url": "magnet:?xt=urn:btih:rid"
    });
    let add = json!({
        "tmdb_id": 550,
        "root_folder_id": 1,
        "quality_profile_id": 1,
        "monitored": true
    });
    for (method, uri, request) in [
        ("GET", "/api/movies", None),
        ("GET", "/api/movies/lookup?query=x", None),
        ("GET", "/api/movies/lookup/550", None),
        ("GET", "/api/movies/lookup/imdb/tt0137523", None),
        ("GET", "/api/movies/1", None),
        ("POST", "/api/movies", Some(add)),
        ("PATCH", "/api/movies/1", Some(json!({}))),
        ("DELETE", "/api/movies/1", None),
        ("GET", "/api/movies/1/history", None),
        ("POST", "/api/movies/1/refresh", None),
        ("POST", "/api/movies/1/search-missing", None),
        ("POST", "/api/movies/1/search", None),
        ("POST", "/api/movies/1/grab", Some(grab)),
    ] {
        let (status, body) = h.send(method, uri, request).await;
        assert_eq!(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "code": "unavailable", "message": MOVIES_DISABLED }),
            ),
            (status, body),
            "{method} {uri} answers 503 naming the setting that enables the movie surface",
        );
    }
}

// The checks a handler makes before it reaches the library answer the same with or without one.
#[tokio::test]
async fn movie_routes_check_their_input_before_failing_closed() {
    let unwired = harness_unwired().await;
    let wired = harness(Arc::new(FakeMovieLibrary::default()), Vec::new()).await;
    for (method, uri, request) in [
        ("GET", "/api/movies/lookup/0", None),
        ("GET", "/api/movies/lookup/imdb/nope", None),
        (
            "POST",
            "/api/movies",
            Some(json!({
                "tmdb_id": 0,
                "root_folder_id": 1,
                "quality_profile_id": 1,
                "monitored": true
            })),
        ),
        (
            "POST",
            "/api/movies/1/grab",
            Some(json!({
                "release_id": "r1",
                "title": "Fight.Club.1999.1080p",
                "download_url": "not a release link"
            })),
        ),
    ] {
        let (status, body) = unwired.send(method, uri, request.clone()).await;
        assert_eq!(
            (StatusCode::BAD_REQUEST, Some("bad_request")),
            (status, body["code"].as_str()),
            "{method} {uri} refuses its input before the missing library: {body}",
        );
        assert_eq!(
            wired.send(method, uri, request).await,
            (status, body),
            "{method} {uri} answers as a wired library's route does",
        );
    }
}
