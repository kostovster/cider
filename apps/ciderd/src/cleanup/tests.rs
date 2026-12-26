use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use cider_api::{CleanupAccount, CleanupReport};
use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_core::{MediaType, QualityTier, WatchQuorumRule};
use cider_events::{BusConfig, EventBus, LibraryPublisher};
use cider_http::test_util as http_test_util;
use cider_mediaserver::{PlexClient, PlexConfig, PlexSections};
use cider_storage::test_util::{self, Placement, at};
use cider_storage::{
    CleanupSettings, NewEpisode, NewMovie, NewSeason, NewSeries, Storage, WatchAccount,
};
use jiff::Timestamp;
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::acquire::test_support::dialling_cache;

use super::CleanupPolicy;

mod deletions;
mod earlier_views;
mod eligibility;
mod runs;
mod schedule;

fn settings_row() -> CleanupSettings {
    CleanupSettings {
        enabled: true,
        report_only: true,
        cadence: "daily".to_owned(),
        schedule_time: "05:00".to_owned(),
        weekday: None,
        margin_hours: 48,
        watch_accounts: watch_accounts(&[(OWNER, "owner"), (FRIEND, "friend"), (OTHER, "other")]),
        watch_quorum_rule: WatchQuorumRule::AtLeastHalf,
        updated_at: None,
    }
}

fn watch_accounts(accounts: &[(i64, &str)]) -> Vec<WatchAccount> {
    accounts
        .iter()
        .map(|&(id, name)| WatchAccount {
            id,
            name: name.to_owned(),
        })
        .collect()
}

const OWNER: i64 = 1;
const FRIEND: i64 = 2;
const OTHER: i64 = 3;
const MOVIE_KEY: &str = "101";
const EPISODE_KEY: &str = "201";
const SIBLING_EPISODE_KEY: &str = "202";
const SHOW_KEY: &str = "900";
const MOVIE_TMDB: u32 = 603;
const SHOW_TVDB: u32 = 81_189;
const LONG_AGO: i64 = 1_000_000;
const DAY: i64 = 86_400;

fn plex_for(server: &MockServer) -> PlexClient {
    plex_asked(server, 2)
}

fn plex_asked(server: &MockServer, attempts: u32) -> PlexClient {
    PlexClient::create(
        PlexConfig::new(
            BaseUrl::parse(&server.uri()).expect("uri"),
            SecretString::new("token"),
            PlexSections::default(),
            http_test_util::open_egress(),
        ),
        http_test_util::roomy_bucket(),
        http_test_util::fast_retry(attempts),
    )
    .expect("plex client")
}

fn event_bus() -> Arc<EventBus> {
    let (bus, _dispatcher) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    Arc::new(bus)
}

async fn mount_plex(server: &MockServer, history_rows: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path("/accounts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 3, "Account": [
                { "id": OWNER, "name": "owner" },
                { "id": FRIEND, "name": "friend" },
                { "id": OTHER, "name": "other" }
            ]}
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/status/sessions/history/all"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 6, "totalSize": 6, "Metadata": history_rows }
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/library/metadata/{MOVIE_KEY}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 1, "Metadata": [{
                "type": "movie", "title": "The Matrix",
                "Guid": [{ "id": format!("tmdb://{MOVIE_TMDB}") }]
            }]}
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/library/metadata/{EPISODE_KEY}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 1, "Metadata": [{
                "type": "episode", "title": "Pilot",
                "grandparentRatingKey": SHOW_KEY,
                "parentIndex": 1, "index": 1,
                "Guid": [{ "id": "tvdb://5555" }]
            }]}
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/library/metadata/{SHOW_KEY}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 1, "Metadata": [{
                "type": "show", "title": "The Show",
                "Guid": [{ "id": format!("tvdb://{SHOW_TVDB}") }]
            }]}
        })))
        .mount(server)
        .await;
}

async fn mount_sibling_episode(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path(format!("/library/metadata/{SIBLING_EPISODE_KEY}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 1, "Metadata": [{
                "type": "episode", "title": "Second",
                "grandparentRatingKey": SHOW_KEY,
                "parentIndex": 1, "index": 2,
                "Guid": [{ "id": "tvdb://5556" }]
            }]}
        })))
        .mount(server)
        .await;
}

fn watched_by_quorum() -> serde_json::Value {
    serde_json::json!([
        { "ratingKey": MOVIE_KEY, "type": "movie", "accountID": OWNER, "viewedAt": LONG_AGO },
        { "ratingKey": MOVIE_KEY, "type": "movie", "accountID": FRIEND, "viewedAt": LONG_AGO },
        { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": OWNER, "viewedAt": LONG_AGO },
        { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": FRIEND, "viewedAt": LONG_AGO }
    ])
}

fn mounted_accounts() -> Vec<CleanupAccount> {
    [(OWNER, "owner"), (FRIEND, "friend"), (OTHER, "other")]
        .into_iter()
        .map(|(id, name)| CleanupAccount {
            id,
            name: name.to_owned(),
        })
        .collect()
}

async fn seed_movie(storage: &Storage, dir: &TempDir) -> (i64, PathBuf) {
    seed_movie_with_file_in(storage, dir, dir).await
}

async fn seed_movie_with_file_in(
    storage: &Storage,
    root: &TempDir,
    file_dir: &TempDir,
) -> (i64, PathBuf) {
    seed_movie_with_file_at(storage, root, file_dir.path().join("matrix.mkv")).await
}

async fn seed_movie_with_file_at(
    storage: &Storage,
    root: &TempDir,
    file_path: PathBuf,
) -> (i64, PathBuf) {
    let movie_id = seed_movie_row(storage, root, 1).await;
    std::fs::create_dir_all(file_path.parent().expect("movie folder")).expect("movie folder");
    std::fs::write(&file_path, b"movie").expect("write movie file");
    storage
        .movie_files()
        .insert(&cider_storage::test_util::movie_file(
            movie_id,
            file_path.to_string_lossy().into_owned(),
            5,
            QualityTier::WebDl1080p,
            at(2),
        ))
        .await
        .expect("movie file");
    (movie_id, file_path)
}

async fn seed_movie_row(storage: &Storage, dir: &TempDir, added_at: i64) -> i64 {
    let placement = Placement::seed(
        storage,
        &dir.path().to_string_lossy(),
        test_util::quality_profile(
            "Movies",
            MediaType::Movies,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    let movie = storage
        .movies()
        .create(&NewMovie {
            year: Some(1999),
            added_at: at(added_at),
            ..test_util::new_movie(MOVIE_TMDB, "The Matrix", placement)
        })
        .await
        .expect("movie");
    movie.id
}

async fn seed_series(storage: &Storage, dir: &TempDir) -> (i64, i64, i64, PathBuf) {
    seed_series_with_file_in(storage, dir, dir).await
}

async fn seed_series_with_file_in(
    storage: &Storage,
    dir: &TempDir,
    file_dir: &TempDir,
) -> (i64, i64, i64, PathBuf) {
    seed_series_with_file_at(storage, dir, file_dir.path().join("s01e01.mkv")).await
}

async fn seed_series_with_file_at(
    storage: &Storage,
    dir: &TempDir,
    file_path: PathBuf,
) -> (i64, i64, i64, PathBuf) {
    // The movie fixture's root is `dir` too; root paths are unique, so this
    // one spells the same folder another way.
    let placement = Placement::seed(
        storage,
        &dir.path().join(".").to_string_lossy(),
        test_util::quality_profile(
            "TV",
            MediaType::Tv,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    let series = storage
        .series()
        .create(&NewSeries {
            year: Some(2020),
            ..test_util::new_series(SHOW_TVDB, "The Show", placement)
        })
        .await
        .expect("series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("season");
    let mut ids = Vec::new();
    for number in [1_u16, 2] {
        let episode = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number,
                absolute_number: None,
                title: None,
                aired_at: None,
                monitored: true,
            })
            .await
            .expect("episode");
        ids.push(episode.id);
    }
    std::fs::create_dir_all(file_path.parent().expect("episode folder")).expect("episode folder");
    std::fs::write(&file_path, b"episode").expect("write episode file");
    let file = storage
        .episode_files()
        .create(&cider_storage::test_util::episode_file(
            file_path.to_string_lossy().into_owned(),
            7,
            Some(QualityTier::WebDl1080p),
            None,
            at(2),
        ))
        .await
        .expect("episode file");
    storage
        .episode_files()
        .attach(file.id, &ids[..1])
        .await
        .expect("attach");
    (series.id, ids[0], ids[1], file_path)
}

fn policy(report_only: bool) -> CleanupPolicy {
    CleanupPolicy {
        report_only,
        required_watchers: 2,
        included: BTreeSet::from([OWNER, FRIEND, OTHER]),
        margin_hours: 48,
    }
}

// Runs once and returns the report the run recorded.
async fn run_once(
    storage: &Storage,
    event_bus: &EventBus,
    library: &dyn LibraryPublisher,
    plex: &PlexClient,
    policy: &CleanupPolicy,
) -> CleanupReport {
    super::run_once(storage, &dialling_cache(), event_bus, library, plex, policy)
        .await
        .expect("the report is saved");
    let recorded = storage.cleanup_runs().recent(1).await.expect("runs");
    serde_json::from_str(&recorded[0].report).expect("a recorded report reads back")
}

fn days_ago(days: i64) -> i64 {
    Timestamp::now().as_second() - days * DAY
}
