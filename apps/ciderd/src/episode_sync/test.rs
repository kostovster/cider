#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::sync::Arc;

use jiff::SignedDuration;

use cider_common::base_url::BaseUrl;
use cider_core::{
    EpisodeDetail, MediaType, QualityTier, Series, SeriesDetail, SeriesStatus, TvdbId,
};
use cider_events::{BusConfig, EventBus};
use cider_metadata::Freshness;
use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{NewSeries, Storage};
use cider_test_support::FakeFailure;
use cider_test_support::fake_series_metadata::{FakeSeriesMetadataProvider, SeriesCall};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::tv::TvCollaborators;

use super::episode_sync_once;

const SERIES_TVDB: u32 = 81_189;
const HORIZON_SECS: i64 = 86_400;

fn horizon() -> SignedDuration {
    SignedDuration::from_secs(HORIZON_SECS)
}

async fn fixtures(storage: &Storage) -> (i64, i64) {
    let Placement {
        root_folder_id,
        quality_profile_id,
    } = Placement::seed(
        storage,
        "/tv",
        test_util::quality_profile(
            "HD",
            MediaType::Tv,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    (root_folder_id, quality_profile_id)
}

async fn seed_series(
    storage: &Storage,
    tvdb: u32,
    status: SeriesStatus,
    monitored: bool,
    root_folder_id: i64,
    quality_profile_id: i64,
) -> Series {
    let series = storage
        .series()
        .create(&NewSeries {
            year: Some(2008),
            status,
            network: Some("AMC".to_owned()),
            poster_url: url::Url::parse("https://image.example/p.jpg").ok(),
            added_at: at(2),
            ..test_util::new_series(
                tvdb,
                &format!("Series {tvdb}"),
                Placement {
                    root_folder_id,
                    quality_profile_id,
                },
            )
        })
        .await
        .expect("series");
    // Monitored is derived, here from a monitored season.
    storage
        .seasons()
        .create(&cider_storage::NewSeason {
            series_id: series.id,
            number: 1,
            monitored,
        })
        .await
        .expect("season");
    series
}

#[derive(Clone, Copy)]
enum StubOutcome {
    Children,
    NotFound,
    Transport,
}

fn series_fake(outcome: StubOutcome) -> FakeSeriesMetadataProvider {
    let id = TvdbId::try_from(SERIES_TVDB).expect("tvdb");
    let fake = FakeSeriesMetadataProvider::new();
    match outcome {
        StubOutcome::Children => fake
            .with_series(
                id,
                SeriesDetail {
                    title: "Breaking Bad".to_owned(),
                    original_title: None,
                    year: Some(2008),
                    status: SeriesStatus::Continuing,
                    overview: None,
                    imdb_id: None,
                    tmdb_id: None,
                    tvdb_id: Some(id),
                    genres: Vec::new(),
                    network: Some("AMC".to_owned()),
                    poster_url: url::Url::parse("https://image.example/p.jpg").ok(),
                    backdrop_url: None,
                    original_language: None,
                    trailer_key: None,
                    cast: Vec::new(),
                    certification: None,
                },
            )
            .with_episodes(
                id,
                vec![EpisodeDetail {
                    season_number: 1,
                    episode_number: 1,
                    absolute_number: Some(1),
                    title: Some("Pilot".to_owned()),
                    aired_at: None,
                    overview: None,
                }],
            ),
        StubOutcome::NotFound => fake,
        StubOutcome::Transport => fake.failing(SeriesCall::Series, FakeFailure::RateLimited),
    }
}

fn collaborators(storage: Storage, outcome: StubOutcome) -> TvCollaborators {
    let (bus, _handles) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    TvCollaborators::from_parts(
        storage,
        Arc::new(series_fake(outcome)),
        Arc::new(bus),
        cider_search::AdapterCache::default(),
    )
}

// A monitored continuing series that was never refreshed is synced —
// its provider episode list lands as season/episode rows and the stamp
// pushes it past the horizon so the next tick skips it.
#[tokio::test]
async fn sync_creates_children_and_leaves_the_candidate_set() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let series = seed_series(
        &storage,
        SERIES_TVDB,
        SeriesStatus::Continuing,
        true,
        root,
        profile,
    )
    .await;
    let collaborators = collaborators(storage.clone(), StubOutcome::Children);

    let metrics = episode_sync_once(&collaborators, horizon(), at(1_000_000)).await;

    assert_eq!(1, metrics.considered);
    assert_eq!(1, metrics.refreshed);
    assert_eq!(
        0, metrics.new_seasons,
        "the monitored marker season 1 already existed"
    );
    assert_eq!(1, metrics.new_episodes, "the pilot episode was created");
    assert_eq!(
        BTreeSet::from([series.id]),
        metrics.grown,
        "its open page is told of the new episode",
    );
    let episodes = storage
        .episodes()
        .by_series(series.id)
        .await
        .expect("episodes");
    assert_eq!(1, episodes.len(), "the provider episode landed as a row");
    let again = episode_sync_once(&collaborators, horizon(), at(1_000_100)).await;
    assert_eq!(
        0, again.considered,
        "a just-synced series is past the horizon and not re-synced",
    );
}

// An upcoming series that premieres becomes continuing at the provider; the
// sync must keep refreshing it so its stored status follows.
#[tokio::test]
async fn upcoming_series_is_synced_and_takes_the_provider_status() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let series = seed_series(
        &storage,
        SERIES_TVDB,
        SeriesStatus::Upcoming,
        true,
        root,
        profile,
    )
    .await;
    let collaborators = collaborators(storage.clone(), StubOutcome::Children);

    let metrics = episode_sync_once(&collaborators, horizon(), at(1_000_000)).await;

    assert_eq!(1, metrics.considered, "the upcoming series is a candidate");
    assert_eq!(1, metrics.refreshed, "the upcoming series was refreshed");
    let stored = storage
        .series()
        .by_id(series.id)
        .await
        .expect("read series")
        .expect("series exists");
    assert_eq!(
        SeriesStatus::Continuing,
        stored.status,
        "the refresh stored the status the provider reports",
    );
}

#[tokio::test]
async fn ended_and_unmonitored_series_are_not_synced() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    seed_series(&storage, 1, SeriesStatus::Ended, true, root, profile).await;
    seed_series(&storage, 2, SeriesStatus::Continuing, false, root, profile).await;
    let collaborators = collaborators(storage.clone(), StubOutcome::Children);

    let metrics = episode_sync_once(&collaborators, horizon(), at(1_000_000)).await;

    assert_eq!(0, metrics.considered, "no candidate qualifies");
    assert_eq!(0, metrics.refreshed);
}

#[tokio::test]
async fn not_found_is_stamped_and_not_retried_within_the_horizon() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    seed_series(
        &storage,
        SERIES_TVDB,
        SeriesStatus::Continuing,
        true,
        root,
        profile,
    )
    .await;
    let collaborators = collaborators(storage.clone(), StubOutcome::NotFound);

    let metrics = episode_sync_once(&collaborators, horizon(), at(1_000_000)).await;

    assert_eq!(1, metrics.stamped_not_found, "a not-found is stamped");
    assert_eq!(0, metrics.errored);
    let again = episode_sync_once(&collaborators, horizon(), at(1_000_100)).await;
    assert_eq!(
        0, again.considered,
        "a stamped series is past the horizon and not retried this window",
    );
}

// A transport error stamps nothing — the series stays due and leads
// the next tick.
#[tokio::test]
async fn transport_error_leaves_the_series_due() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    seed_series(
        &storage,
        SERIES_TVDB,
        SeriesStatus::Continuing,
        true,
        root,
        profile,
    )
    .await;
    let collaborators = collaborators(storage.clone(), StubOutcome::Transport);

    let metrics = episode_sync_once(&collaborators, horizon(), at(1_000_000)).await;

    assert_eq!(1, metrics.errored, "the transport error is counted");
    let again = episode_sync_once(&collaborators, horizon(), at(1_000_100)).await;
    assert_eq!(
        1, again.considered,
        "an errored series stays due for the next tick",
    );
}

#[tokio::test]
async fn a_sync_reads_the_series_through_the_tmdb_cache() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{SERIES_TVDB}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tv_results": [{ "id": 1396 }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/tv/1396"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "name": "Breaking Bad",
            "status": "Returning Series",
            "seasons": [{ "season_number": 1 }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/tv/1396/season/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "episodes": [{ "season_number": 1, "episode_number": 1, "name": "Pilot" }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let tmdb = TmdbProvider::create(
        TmdbConfig::new("test-key".to_owned())
            .expect("config")
            .with_base_urls(
                BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url"),
                url::Url::parse("https://image.example/").expect("image url"),
            ),
    )
    .expect("provider");
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    seed_series(
        &storage,
        SERIES_TVDB,
        SeriesStatus::Continuing,
        true,
        root,
        profile,
    )
    .await;
    let (bus, _handles) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    let collaborators = TvCollaborators::from_parts(
        storage,
        Arc::new(tmdb),
        Arc::new(bus),
        cider_search::AdapterCache::default(),
    );
    collaborators
        .series()
        .get_series_full(
            TvdbId::try_from(SERIES_TVDB).expect("tvdb"),
            Freshness::Cached,
        )
        .await
        .expect("the first read caches the series");

    let metrics = episode_sync_once(&collaborators, horizon(), at(1_000_000)).await;

    assert_eq!(
        1, metrics.refreshed,
        "the sync refreshed the series from the cached record",
    );
}
