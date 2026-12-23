#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines
)]
use axum::body::Body;
use axum::http::{Request, StatusCode};
use cider_common::error::CiderError;
use cider_common::rfc3339;
use cider_core::{
    GrabStatus, GrabTargetKind, MediaType, MovieDetail, ProfileLanguage, QualityProfile,
    QualityTier, RequestTarget, Role, SeasonPartial, SeriesStatus, TmdbId, TvdbId,
};
use cider_search::{QueueItemView, QueueStateView};
use cider_storage::test_util::{TestStorage, at, seed_title, storage};
use cider_storage::{
    GrabTarget, GrabbedBy, NewEpisode, NewGrab, NewMovie, NewQualityProfile, NewRequest,
    NewRootFolder, NewSeason, NewSeries, Storage,
};
use jiff::{SignedDuration, Timestamp};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tempfile::TempDir;
use tower::ServiceExt;

use crate::acquisition_routes::view::AwaitedReleaseView;
use crate::client_queues::ClientQueue;
use crate::request_routes::test_harness::{
    PORTAL_SENTENCE, SESSION_COOKIE, cookie, router_with_portal, seed_library_movie, seed_session,
    seed_user, seed_user_session,
};
use crate::router::test_harness::deps;
use crate::router::{RouterDeps, build_router};
use crate::ws::EventHub;

use super::{
    EpisodesReadyView, LibraryFlags, MediaState, SeasonRequestState, movie_detail_view,
    read_eligibility, season_states, series_target,
};

const USER: i64 = 1;

fn no_downloads() -> HashMap<(GrabTargetKind, i64), f32> {
    HashMap::new()
}

async fn movie_flags(
    storage: &Storage,
    request_user_id: i64,
    tmdb_id: TmdbId,
    downloading: &HashMap<(GrabTargetKind, i64), f32>,
) -> Result<LibraryFlags, CiderError> {
    let eligibility =
        read_eligibility(storage, RequestTarget::Movie { tmdb_id }, downloading).await?;
    Ok(LibraryFlags::of(&eligibility, request_user_id))
}

async fn series_flags(
    storage: &Storage,
    request_user_id: i64,
    tvdb_id: TvdbId,
    downloading: &HashMap<(GrabTargetKind, i64), f32>,
) -> Result<LibraryFlags, CiderError> {
    let eligibility = read_eligibility(storage, series_target(tvdb_id), downloading).await?;
    Ok(LibraryFlags::of(&eligibility, request_user_id))
}

async fn series_season_states(
    storage: &Storage,
    tvdb_id: TvdbId,
    seasons: &BTreeMap<u16, usize>,
) -> Result<Vec<SeasonRequestState>, CiderError> {
    let eligibility = read_eligibility(storage, series_target(tvdb_id), &no_downloads()).await?;
    Ok(season_states(&eligibility, seasons))
}

async fn open_grab(storage: &Storage, handle: &str, movie_id: i64) {
    let target = GrabTarget {
        kind: GrabTargetKind::Movie,
        id: movie_id,
    };
    seed_title(storage, target).await;
    storage
        .grab_history()
        .insert(&NewGrab {
            release_id: format!("release-{handle}"),
            title: format!("Release.{handle}.1080p"),
            indexer: None,
            download_client: 1,
            external_id: Some(handle.to_owned()),
            target: None,
            media_target: Some(target),
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 2,
        })
        .await
        .expect("grab");
}

fn queue_item(id: &str, state: QueueStateView, movie_id: i64) -> QueueItemView {
    QueueItemView {
        id: id.to_owned(),
        client_id: 1,
        name: id.to_owned(),
        client: "qbittorrent".to_owned(),
        category: "movies".to_owned(),
        progress: 0.4,
        state,
        size_bytes: 1000,
        downloaded_bytes: 400,
        speed_bytes_per_sec: 0,
        eta_secs: None,
        save_path: "/dl".to_owned(),
        movie_id: Some(movie_id),
        series_id: None,
        poster_url: None,
        album_id: None,
        artist_id: None,
        title: None,
        artist: None,
    }
}

async fn user(storage: &Storage, name: &str) -> i64 {
    storage
        .users()
        .create(name, "!seed", Role::User, 1)
        .await
        .expect("create user")
        .id
}

async fn movie_root_and_profile(storage: &Storage) -> (i64, i64) {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/data/movies".to_owned(),
            media_type: MediaType::Movies,
            created_at: at(1),
        })
        .await
        .expect("movie root");
    let profile = storage
        .quality_profiles()
        .list()
        .await
        .expect("profiles")
        .into_iter()
        .find(|p| p.profile.media_type == MediaType::Movies)
        .expect("seeded movie profile");
    (root.id, profile.id)
}

async fn seed_movie(storage: &Storage, tmdb: TmdbId, with_file: bool) -> i64 {
    let (root_folder_id, quality_profile_id) = movie_root_and_profile(storage).await;
    let movie = storage
        .movies()
        .create(&NewMovie {
            tmdb_id: tmdb,
            imdb_id: None,
            title: "Fixture".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(2024),
            runtime_minutes: None,
            overview: None,
            genres: Vec::new(),
            poster_url: None,
            backdrop_url: None,
            monitored: true,
            root_folder_id,
            quality_profile_id,
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            added_at: at(1),
        })
        .await
        .expect("movie");
    if with_file {
        storage
            .movie_files()
            .insert(&cider_storage::test_util::movie_file(
                movie.id,
                "/data/movies/fixture.mkv".to_owned(),
                8_000_000_000,
                QualityTier::BluRay1080p,
                at(2),
            ))
            .await
            .expect("movie file");
    }
    movie.id
}

async fn seed_series(storage: &Storage, tvdb: TvdbId, episode_files: &[bool]) -> i64 {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/data/tv".to_owned(),
            media_type: MediaType::Tv,
            created_at: at(1),
        })
        .await
        .expect("tv root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: "TV".to_owned(),
                media_type: MediaType::Tv,
                allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                preferred_order: vec![QualityTier::WebDl1080p],
                upgrade_allowed: true,
                cutoff: QualityTier::WebDl1080p,
                language: ProfileLanguage::Any,
            },
            created_at: at(1),
        })
        .await
        .expect("tv profile");
    let series = storage
        .series()
        .create(&NewSeries {
            tvdb_id: tvdb,
            tmdb_id: None,
            imdb_id: None,
            title: "Fixture".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(2024),
            status: SeriesStatus::Continuing,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            quality_profile_id: profile.id,
            root_folder_id: root.id,
            path: None,
            added_at: at(1),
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
    for (index, has_file) in episode_files.iter().enumerate() {
        let number = u16::try_from(index + 1).expect("episode number");
        let episode = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number,
                absolute_number: Some(number),
                title: None,
                aired_at: Some(at(100 + i64::from(number))),
                monitored: true,
            })
            .await
            .expect("episode");
        if *has_file {
            let file = storage
                .episode_files()
                .create(&cider_storage::test_util::episode_file(
                    format!("/data/tv/s01e{number:02}.mkv"),
                    8_000_000_000,
                    Some(QualityTier::WebDl1080p),
                    None,
                    at(200),
                ))
                .await
                .expect("episode file");
            storage
                .episode_files()
                .attach(file.id, &[episode.id])
                .await
                .expect("attach");
        }
    }
    series.id
}

async fn request_movie(storage: &Storage, requester_id: i64, tmdb: TmdbId) {
    storage
        .requests()
        .create(&NewRequest {
            requester_id,
            target: RequestTarget::Movie { tmdb_id: tmdb },
            target_title: "Fixture".to_owned(),
            target_year: None,
            target_poster_url: None,
            partial: None,
            created_at: 100,
        })
        .await
        .expect("movie request");
}

async fn request_series(
    storage: &Storage,
    requester_id: i64,
    tvdb: TvdbId,
    partial: Option<SeasonPartial>,
) {
    storage
        .requests()
        .create(&NewRequest {
            requester_id,
            target: RequestTarget::Series {
                tvdb_id: tvdb,
                tmdb_id: None,
            },
            target_title: "Fixture".to_owned(),
            target_year: None,
            target_poster_url: None,
            partial,
            created_at: 100,
        })
        .await
        .expect("series request");
}

#[tokio::test]
async fn movie_with_an_imported_file_is_have() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tmdb = TmdbId::try_from(550_u32).expect("tmdb");
    seed_movie(&storage, tmdb, true).await;
    let flags = movie_flags(&storage, USER, tmdb, &no_downloads())
        .await
        .expect("flags");
    assert_eq!(MediaState::Have, flags.state, "an imported file means Have");
    assert!(!flags.requestable);
}

#[tokio::test]
async fn movie_requested_by_the_caller_is_requested_by_me() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let user_a = user(&storage, "a").await;
    let tmdb = TmdbId::try_from(550_u32).expect("tmdb");
    request_movie(&storage, user_a, tmdb).await;
    let flags = movie_flags(&storage, user_a, tmdb, &no_downloads())
        .await
        .expect("flags");
    assert_eq!(MediaState::Requested, flags.state);
    assert!(flags.requested_by_me);
}

#[tokio::test]
async fn have_takes_precedence_over_a_live_download() {
    // An imported movie that also has a live queue item reads Have — the top
    // of the precedence order (have > … > downloading).
    let TestStorage { storage, dir: _dir } = storage().await;
    let tmdb = TmdbId::try_from(550_u32).expect("tmdb");
    let movie_id = seed_movie(&storage, tmdb, true).await;
    let downloading = HashMap::from([((GrabTargetKind::Movie, movie_id), 0.5_f32)]);
    let flags = movie_flags(&storage, USER, tmdb, &downloading)
        .await
        .expect("flags");
    assert_eq!(MediaState::Have, flags.state);
    assert_eq!(
        Some(0.5_f32),
        flags.download_progress,
        "the live download fraction rides alongside even when Have wins",
    );
}

#[tokio::test]
async fn movie_with_a_live_queue_item_reads_downloading() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tmdb = TmdbId::try_from(550_u32).expect("tmdb");
    let movie_id = seed_movie(&storage, tmdb, false).await;
    let downloading = HashMap::from([((GrabTargetKind::Movie, movie_id), 0.25_f32)]);
    let flags = movie_flags(&storage, USER, tmdb, &downloading)
        .await
        .expect("flags");
    assert_eq!(MediaState::Downloading, flags.state);
    assert!(!flags.requestable);
    assert_eq!(
        Some(0.25_f32),
        flags.download_progress,
        "a downloading movie carries its completion fraction",
    );
}

#[tokio::test]
async fn series_absent_from_library_is_missing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let flags = series_flags(
        &storage,
        USER,
        TvdbId::try_from(1_u32).expect("tvdb"),
        &no_downloads(),
    )
    .await
    .expect("flags");
    assert_eq!(MediaState::Missing, flags.state);
    assert!(flags.requestable);
}

#[tokio::test]
async fn series_with_every_episode_imported_is_have() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
    seed_series(&storage, tvdb, &[true, true, true]).await;
    let flags = series_flags(&storage, USER, tvdb, &no_downloads())
        .await
        .expect("flags");
    assert_eq!(
        MediaState::Have,
        flags.state,
        "all episodes imported → Have"
    );
    assert!(!flags.requestable);
}

#[tokio::test]
async fn a_series_holding_every_aired_regular_episode_reads_have() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
    let series_id = seed_series(&storage, tvdb, &[true, true]).await;
    let season_one = storage
        .seasons()
        .by_series(series_id)
        .await
        .expect("seasons")[0]
        .id;
    storage
        .episodes()
        .create(&NewEpisode {
            series_id,
            season_id: season_one,
            number: 3,
            absolute_number: Some(3),
            title: None,
            aired_at: Some(Timestamp::now() + SignedDuration::from_hours(24 * 7)),
            monitored: true,
        })
        .await
        .expect("unaired episode");
    let specials = storage
        .seasons()
        .create(&NewSeason {
            series_id,
            number: 0,
            monitored: false,
        })
        .await
        .expect("specials");
    storage
        .episodes()
        .create(&NewEpisode {
            series_id,
            season_id: specials.id,
            number: 1,
            absolute_number: None,
            title: None,
            aired_at: Some(at(50)),
            monitored: false,
        })
        .await
        .expect("special");

    let flags = series_flags(&storage, USER, tvdb, &no_downloads())
        .await
        .expect("flags");

    assert_eq!(
        (MediaState::Have, false),
        (flags.state, flags.requestable),
        "an airing show holding every aired regular episode is in the library, Specials and next week's episode aside",
    );
}

#[tokio::test]
async fn series_with_some_episodes_imported_is_partial_and_requestable() {
    // A series with some but not all episodes reads
    // Partial, not Have, and stays requestable for the missing content.
    let TestStorage { storage, dir: _dir } = storage().await;
    let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
    seed_series(&storage, tvdb, &[true, false, false]).await;
    let flags = series_flags(&storage, USER, tvdb, &no_downloads())
        .await
        .expect("flags");
    assert_eq!(MediaState::Partial, flags.state);
    assert!(
        flags.requestable,
        "a partial series stays requestable for its missing seasons",
    );
}

#[tokio::test]
async fn series_in_library_without_a_file_is_not_have() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
    seed_series(&storage, tvdb, &[false]).await;
    let flags = series_flags(&storage, USER, tvdb, &no_downloads())
        .await
        .expect("flags");
    assert_ne!(MediaState::Have, flags.state);
    assert_ne!(MediaState::Partial, flags.state, "no files → not partial");
    assert!(flags.monitored, "the row is monitored");
}

#[tokio::test]
async fn partial_takes_precedence_over_downloading() {
    // A series with some files AND a live queue item reads Partial — partial
    // sits above downloading in the precedence order.
    let TestStorage { storage, dir: _dir } = storage().await;
    let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
    let series_id = seed_series(&storage, tvdb, &[true, false]).await;
    let downloading = HashMap::from([((GrabTargetKind::Series, series_id), 0.5_f32)]);
    let flags = series_flags(&storage, USER, tvdb, &downloading)
        .await
        .expect("flags");
    assert_eq!(MediaState::Partial, flags.state);
    assert_eq!(
        Some(0.5_f32),
        flags.download_progress,
        "a live download fraction rides alongside even when Partial wins",
    );
}

#[tokio::test]
async fn season_states_say_what_is_ready_and_what_is_requested() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
    let user_a = user(&storage, "a").await;
    // Season 1 fully downloaded (single episode with a file).
    seed_series(&storage, tvdb, &[true]).await;
    // Another user has an active request for season 2.
    request_series(
        &storage,
        user_a,
        tvdb,
        Some(SeasonPartial {
            season_numbers: BTreeSet::from([2]),
        }),
    )
    .await;

    let states = series_season_states(&storage, tvdb, &BTreeMap::from([(1, 1), (2, 1), (3, 1)]))
        .await
        .expect("season states");
    assert_eq!(
        vec![(1, Some((1, 1)), false), (2, None, true), (3, None, false),],
        states
            .iter()
            .map(|season| (
                season.number,
                season
                    .episodes
                    .as_ref()
                    .map(|episodes| (episodes.ready, episodes.aired)),
                season.requested,
            ))
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn a_partly_held_series_says_how_many_aired_episodes_are_ready() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
    let series_id = seed_series(&storage, tvdb, &[true, false]).await;
    let season_id = storage
        .seasons()
        .by_series(series_id)
        .await
        .expect("seasons")[0]
        .id;
    let airs = at(Timestamp::now().as_second() + 3 * 86_400);
    storage
        .episodes()
        .create(&NewEpisode {
            series_id,
            season_id,
            number: 3,
            absolute_number: None,
            title: None,
            aired_at: Some(airs),
            monitored: true,
        })
        .await
        .expect("episode");

    let flags = series_flags(&storage, USER, tvdb, &no_downloads())
        .await
        .expect("flags");
    let states = series_season_states(&storage, tvdb, &BTreeMap::from([(1, 3)]))
        .await
        .expect("season states");
    let expected = Some(EpisodesReadyView {
        ready: 1,
        aired: 2,
        next_airs_at: Some(rfc3339::print(airs)),
    });
    assert_eq!(
        (MediaState::Partial, expected.clone(), expected),
        (flags.state, flags.episodes, states[0].episodes.clone()),
        "the series and its one season",
    );
}

#[tokio::test]
async fn a_whole_series_request_marks_every_season_requested() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
    let user_a = user(&storage, "a").await;
    request_series(&storage, user_a, tvdb, None).await;
    let states = series_season_states(&storage, tvdb, &BTreeMap::from([(1, 1), (2, 1)]))
        .await
        .expect("season states");
    assert!(
        states.iter().all(|s| s.requested),
        "a whole-series active request covers every season",
    );
}

#[tokio::test]
async fn monitored_fileless_movie_is_in_library_and_not_requestable() {
    // A monitored-but-fileless movie with no active request reads
    // `in_library`, so the browse card hides the Request affordance — a
    // tracked/wanted title cannot be re-requested.
    let TestStorage { storage, dir: _dir } = storage().await;
    let tmdb = TmdbId::try_from(550_u32).expect("tmdb");
    seed_movie(&storage, tmdb, false).await;
    let flags = movie_flags(&storage, USER, tmdb, &no_downloads())
        .await
        .expect("flags");
    assert_eq!(MediaState::InLibrary, flags.state);
    assert!(
        !flags.requestable,
        "a monitored, tracked title is not requestable",
    );
    assert!(flags.monitored);
}

#[tokio::test]
async fn a_season_wanting_an_episode_is_not_selectable() {
    // Season 1's one episode is monitored with no file.
    let TestStorage { storage, dir: _dir } = storage().await;
    let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
    seed_series(&storage, tvdb, &[false]).await;

    let states = series_season_states(&storage, tvdb, &BTreeMap::from([(1, 1), (2, 1)]))
        .await
        .expect("season states");
    assert_eq!(
        vec![(1, true, false, false), (2, false, false, true)],
        takes(&states),
        "season 1 is wanted and so taken; season 2, with no stored row, stays open",
    );
}

// Each season's number, `wanted`, `requested` and `requestable`.
fn takes(states: &[SeasonRequestState]) -> Vec<(u16, bool, bool, bool)> {
    states
        .iter()
        .map(|season| {
            (
                season.number,
                season.wanted,
                season.requested,
                season.requestable,
            )
        })
        .collect()
}

#[tokio::test]
async fn a_monitored_season_with_nothing_wanted_is_selectable() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tvdb = TvdbId::try_from(1_u32).expect("tvdb");
    let series_id = seed_series(&storage, tvdb, &[false, false]).await;
    for episode in storage
        .episodes()
        .by_series(series_id)
        .await
        .expect("episodes")
    {
        storage
            .episodes()
            .set_monitored(episode.id, false)
            .await
            .expect("unmonitor episode");
    }

    let states = series_season_states(&storage, tvdb, &BTreeMap::from([(1, 2)]))
        .await
        .expect("season states");

    assert_eq!(
        vec![(1, false, false, true)],
        takes(&states),
        "a season flagged on whose every episode is unmonitored wants nothing, so it stays open",
    );
}

async fn browse_get(app: &axum::Router, session_id: &str, uri: &str) -> (StatusCode, String) {
    let (cname, cvalue) = cookie(SESSION_COOKIE, session_id);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header(cname, cvalue)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("browse response");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8(bytes.to_vec()).expect("utf-8"))
}

#[tokio::test]
async fn browse_movies_requires_a_session_cookie() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/request/browse/movies")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("response");
    assert_eq!(
        StatusCode::UNAUTHORIZED,
        resp.status(),
        "browse without a session is 401",
    );
    storage.close().await;
}

#[tokio::test]
async fn browse_movies_empty_query_hits_discovery() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    // No `q` → trending discovery; the fake returns the canned card.
    let (status, body) = browse_get(&app, &session, "/api/request/browse/movies").await;
    assert_eq!(StatusCode::OK, status, "{body}");
    assert!(body.contains("\"tmdb_id\":550"), "{body}");
    assert!(body.contains("\"title\":\"Fight Club\""), "{body}");
    storage.close().await;
}

#[tokio::test]
async fn browse_movies_search_query_returns_cards() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    let (status, body) = browse_get(&app, &session, "/api/request/browse/movies?q=fight").await;
    assert_eq!(StatusCode::OK, status, "{body}");
    assert!(body.contains("\"tmdb_id\":550"), "{body}");
    storage.close().await;
}

#[tokio::test]
async fn browse_movies_over_long_query_is_400() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    // A 300-char query exceeds the 256 cap → 400, never reaching upstream.
    let long = "a".repeat(300);
    let (status, _body) = browse_get(
        &app,
        &session,
        &format!("/api/request/browse/movies?q={long}"),
    )
    .await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "an over-long search query is rejected",
    );
    storage.close().await;
}

#[tokio::test]
async fn browse_movie_card_flags_are_all_false_for_an_unknown_title() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    let (status, body) = browse_get(&app, &session, "/api/request/browse/movies").await;
    assert_eq!(StatusCode::OK, status, "{body}");
    assert!(body.contains("\"state\":\"missing\""), "{body}");
    assert!(body.contains("\"monitored\":false"), "{body}");
    assert!(body.contains("\"requested_by_me\":false"), "{body}");
    assert!(body.contains("\"requestable\":true"), "{body}");
    storage.close().await;
}

#[tokio::test]
async fn browse_movie_card_flags_reflect_library_and_request_state() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    // Library row with an imported file → Have + monitored true.
    seed_library_movie(&storage, 550, true, true).await;
    // A pending request by THIS user → requested_by_me true.
    storage
        .requests()
        .create(&cider_storage::NewRequest {
            requester_id: uid,
            target: cider_core::RequestTarget::Movie {
                tmdb_id: cider_core::TmdbId::try_from(550u32).expect("tmdb"),
            },
            target_title: "Fight Club".to_owned(),
            target_year: Some(1999),
            target_poster_url: None,
            partial: None,
            created_at: 1,
        })
        .await
        .expect("request");

    let (status, body) = browse_get(&app, &session, "/api/request/browse/movies").await;
    assert_eq!(StatusCode::OK, status, "{body}");
    assert!(body.contains("\"state\":\"have\""), "state: {body}");
    assert!(body.contains("\"monitored\":true"), "monitored: {body}");
    assert!(
        body.contains("\"requested_by_me\":true"),
        "requested_by_me: {body}"
    );
    storage.close().await;
}

#[tokio::test]
async fn browse_movie_requested_but_not_imported_is_not_available() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    // Library row present (added on approve) but NO imported file yet, plus
    // an active request by this user: the card must read requested, not
    // available.
    seed_library_movie(&storage, 550, true, false).await;
    storage
        .requests()
        .create(&cider_storage::NewRequest {
            requester_id: uid,
            target: cider_core::RequestTarget::Movie {
                tmdb_id: cider_core::TmdbId::try_from(550u32).expect("tmdb"),
            },
            target_title: "Fight Club".to_owned(),
            target_year: Some(1999),
            target_poster_url: None,
            partial: None,
            created_at: 1,
        })
        .await
        .expect("request");

    let (status, body) = browse_get(&app, &session, "/api/request/browse/movies").await;
    assert_eq!(StatusCode::OK, status, "{body}");
    assert!(body.contains("\"state\":\"requested\""), "state: {body}");
    assert!(body.contains("\"monitored\":true"), "monitored: {body}");
    assert!(
        body.contains("\"requested_by_me\":true"),
        "requested_by_me: {body}"
    );
    storage.close().await;
}

#[tokio::test]
async fn browse_movie_requested_state_is_global_but_requested_by_me_is_scoped() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    // A DIFFERENT user's pending request makes the title read `requested`
    // for the caller too (global visibility), but `requested_by_me`
    // stays false — the caller is not the requester.
    let (_other_session, _other_csrf, other_id) = seed_user_session(&storage, 7).await;
    storage
        .requests()
        .create(&cider_storage::NewRequest {
            requester_id: other_id,
            target: cider_core::RequestTarget::Movie {
                tmdb_id: cider_core::TmdbId::try_from(550u32).expect("tmdb"),
            },
            target_title: "Fight Club".to_owned(),
            target_year: Some(1999),
            target_poster_url: None,
            partial: None,
            created_at: 1,
        })
        .await
        .expect("other request");

    let (status, body) = browse_get(&app, &session, "/api/request/browse/movies").await;
    assert_eq!(StatusCode::OK, status, "{body}");
    assert!(
        body.contains("\"state\":\"requested\""),
        "another user's request makes the title read requested globally: {body}",
    );
    assert!(
        body.contains("\"requested_by_me\":false"),
        "another user's request must not set the caller's own flag: {body}",
    );
    assert!(
        body.contains("\"requestable\":false"),
        "a globally-requested title is not requestable: {body}",
    );
    storage.close().await;
}

#[tokio::test]
async fn browse_movie_detail_returns_the_record() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    let (status, body) = browse_get(&app, &session, "/api/request/browse/movies/550").await;
    assert_eq!(StatusCode::OK, status, "{body}");
    assert!(body.contains("\"tmdb_id\":550"), "{body}");
    assert!(body.contains("\"runtime_minutes\":139"), "{body}");
    assert!(body.contains("\"trailer_key\":\"dQw4w9WgXcQ\""), "{body}");
    assert!(body.contains("\"state\":\"missing\""), "{body}");
    storage.close().await;
}

#[tokio::test]
async fn browse_movie_detail_says_since_when_a_movie_is_only_in_cinemas_and_what_comes_next() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let time = |text: &str| text.parse::<Timestamp>().expect("a fixed time");
    let now = time("2026-12-22T12:00:00Z");
    let day = |text: &str| Some(time(text));
    let released = |cinema, digital| MovieDetail {
        title: "Dune: Part Three".to_owned(),
        original_title: None,
        year: Some(2026),
        runtime_minutes: None,
        imdb_id: None,
        overview: None,
        genres: Vec::new(),
        in_cinemas_at: cinema,
        digital_release_at: digital,
        physical_release_at: None,
        poster_url: None,
        backdrop_url: None,
        language: None,
        trailer_key: None,
        cast: Vec::new(),
        certification: None,
    };
    let read = async |tmdb: u32, detail: MovieDetail| {
        let tmdb = TmdbId::try_from(tmdb).expect("tmdb id");
        let flags = movie_flags(&storage, USER, tmdb, &no_downloads())
            .await
            .expect("flags");
        let view = movie_detail_view(tmdb, detail, flags, now);
        (
            view.only_in_cinemas_since,
            view.next_release.map(|next| (next.release, next.on)),
        )
    };
    seed_movie(&storage, TmdbId::try_from(551_u32).expect("tmdb id"), true).await;
    let cinema = day("2026-12-18T00:00:00Z");
    let digital = day("2027-01-19T00:00:00Z");

    let answers = [
        read(550, released(cinema, digital)).await,
        read(550, released(day("2027-06-30T00:00:00Z"), None)).await,
        read(550, released(cinema, None)).await,
        read(550, released(None, None)).await,
        read(551, released(cinema, digital)).await,
    ];

    let served = |text: &str| Some(rfc3339::print(time(text)));
    let since = served("2026-12-18T00:00:00Z");
    assert_eq!(
        [
            (
                since.clone(),
                Some((
                    Some(AwaitedReleaseView::Digital),
                    served("2027-01-19T00:00:00Z"),
                )),
            ),
            (
                None,
                Some((
                    Some(AwaitedReleaseView::Cinema),
                    served("2027-06-30T00:00:00Z"),
                )),
            ),
            (since, None),
            (None, Some((None, None))),
            (None, None),
        ],
        answers,
        "a held movie says neither, and a movie with no date at all says that none is known",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_queue_item_whose_grab_closed_is_not_downloading_on_browse() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let hub = EventHub::new();
    let (app, _token) = build_router(RouterDeps {
        events: hub.clone(),
        ..deps(storage.clone())
    });
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    let movie_id = seed_movie(&storage, TmdbId::try_from(550_u32).expect("tmdb"), false).await;
    open_grab(&storage, "h", movie_id).await;
    storage
        .grab_history()
        .mark_imported_by_client_handle(1, "h", None, 3)
        .await
        .expect("close the grab");
    hub.publish_client_queue(
        1,
        ClientQueue::answering(vec![queue_item("h", QueueStateView::Relocating, movie_id)]),
    );

    let (status, text) = browse_get(&app, &session, "/api/request/browse/movies/550").await;
    let body: serde_json::Value = serde_json::from_str(&text).expect("json body");

    // Only the library flags are compared; the provider's detail fields
    // (title, year, runtime, genres, cast and the rest) are not under test.
    let flags =
        ["state", "monitored", "requested_by_me", "requestable"].map(|key| body[key].clone());
    assert_eq!(
        (
            StatusCode::OK,
            [
                serde_json::json!("in_library"),
                serde_json::json!(true),
                serde_json::json!(false),
                serde_json::json!(false),
            ],
            None,
        ),
        (status, flags, body.get("download_progress")),
        "a queue item whose grab closed is not a download of the title: {text}",
    );
    storage.close().await;
}

#[tokio::test]
async fn browse_series_empty_query_hits_discovery() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    let (status, body) = browse_get(&app, &session, "/api/request/browse/series").await;
    assert_eq!(StatusCode::OK, status, "{body}");
    assert!(body.contains("\"tvdb_id\":81189"), "{body}");
    assert!(body.contains("\"title\":\"Breaking Bad\""), "{body}");
    storage.close().await;
}

#[tokio::test]
async fn browse_series_detail_returns_seasons() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    let (status, body) = browse_get(&app, &session, "/api/request/browse/series/81189").await;
    assert_eq!(StatusCode::OK, status, "{body}");
    // The fake's episode list spans seasons 0, 1, 2 → distinct ascending
    // per-season states with their episode counts; none held, requested or
    // wanted in this fixture (the series is not in the library), so every
    // one is requestable.
    assert!(
        body.contains(
            "\"season_states\":[{\"number\":0,\"episode_count\":1,\"episodes\":null,\"requested\":false,\"wanted\":false,\"requestable\":true},{\"number\":1,\"episode_count\":2,\"episodes\":null,\"requested\":false,\"wanted\":false,\"requestable\":true},{\"number\":2,\"episode_count\":1,\"episodes\":null,\"requested\":false,\"wanted\":false,\"requestable\":true}]"
        ),
        "season_states: {body}",
    );
    // The header counts leave the specials season out: seasons 1 and 2,
    // three episodes; the Specials row stays requestable above.
    assert!(body.contains("\"season_count\":2"), "season_count: {body}");
    assert!(body.contains("\"tvdb_id\":81189"), "{body}");
    assert!(body.contains("\"network\":\"AMC\""), "{body}");
    assert!(body.contains("\"trailer_key\":\"bbTrailerKey\""), "{body}");
    assert!(body.contains("\"episode_count\":3"), "{body}");
    storage.close().await;
}

#[tokio::test]
async fn a_series_offers_itself_whole_only_while_the_write_would_take_it() {
    let (app, _key, storage, _dir) = router_with_portal().await;
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    let tvdb = TvdbId::try_from(81189_u32).expect("tvdb");
    let series_id = seed_series(&storage, tvdb, &[true, false]).await;
    storage
        .series()
        .set_series_monitored(series_id, false)
        .await
        .expect("unmonitor");
    let offers = async || {
        let (_status, text) = browse_get(&app, &session, "/api/request/browse/series/81189").await;
        let body: serde_json::Value = serde_json::from_str(&text).expect("a body");
        (
            body["whole_series_requestable"].clone(),
            body["season_states"][1]["requestable"].clone(),
        )
    };

    let before = offers().await;
    // A season the provider lists no more, or never did.
    request_series(
        &storage,
        uid,
        tvdb,
        Some(SeasonPartial {
            season_numbers: BTreeSet::from([9]),
        }),
    )
    .await;

    assert_eq!(
        (
            (serde_json::json!(true), serde_json::json!(true)),
            (serde_json::json!(false), serde_json::json!(true)),
        ),
        (before, offers().await),
    );
    storage.close().await;
}

// Build a router whose browse port reports `tmdb`/`tvdb` absent, so a
// detail fetch for them maps the port's `NotFound` to a `404`.
async fn router_with_absent_browse() -> (axum::Router, Storage, TempDir) {
    let TestStorage { storage, dir } = storage().await;
    let browse = std::sync::Arc::new(crate::request_routes::test_fake::FakeBrowseProvider::new());
    browse.mark_movie_absent(770);
    browse.mark_series_absent(999);
    let (router, _token) = build_router(RouterDeps {
        browse: Some(browse),
        ..deps(storage.clone())
    });
    (router, storage, dir)
}

#[tokio::test]
async fn browse_movie_detail_unknown_id_is_404() {
    let (app, storage, _dir) = router_with_absent_browse().await;
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    let (status, _body) = browse_get(&app, &session, "/api/request/browse/movies/770").await;
    assert_eq!(
        StatusCode::NOT_FOUND,
        status,
        "an absent movie maps the port's NotFound to 404",
    );
    storage.close().await;
}

#[tokio::test]
async fn browse_series_detail_unknown_id_is_404() {
    let (app, storage, _dir) = router_with_absent_browse().await;
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    let (status, _body) = browse_get(&app, &session, "/api/request/browse/series/999").await;
    assert_eq!(
        StatusCode::NOT_FOUND,
        status,
        "an absent series maps the port's NotFound to 404",
    );
    storage.close().await;
}

#[tokio::test]
async fn browse_disabled_is_503() {
    // No browse provider wired → fail closed with a 503, mirroring the
    // request / movie / series surfaces' unconfigured posture.
    let TestStorage { storage, dir: _dir } = storage().await;
    let (router, _token) = build_router(RouterDeps {
        browse: None,
        ..deps(storage.clone())
    });
    let uid = seed_user(&storage, "seed").await;
    let (session, _csrf) = seed_session(&storage, uid).await;
    let (status, text) = browse_get(&router, &session, "/api/request/browse/movies").await;
    let body: serde_json::Value = serde_json::from_str(&text).expect("json body");
    assert_eq!(
        (
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "code": "unavailable", "message": PORTAL_SENTENCE }),
        ),
        (status, body),
        "browse with no provider configured is 503 naming the setting",
    );
    storage.close().await;
}
