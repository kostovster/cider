#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use cider_api::acquisition_routes::view::SearchResultView;
use cider_api::request_routes::{
    AvailableLine, DownloadingLine, EpisodesLine, EpisodesReadyView, OperatorEpisodesLine,
    PortalProgressView, RequestProgressView, SearchEndView, WaitingToAirLine,
};
use cider_api::test_util::seed_admin_key;
use cider_api::{ClientQueue, EventHub, RouterDeps, build_router};
use cider_common::auth::session::SessionStore as _;
use cider_common::rfc3339;
use cider_core::{
    EpisodeHistoryKind, GrabStatus, GrabTargetKind, MediaType, ProfileLanguage, QualityProfile,
    QualityTier, RequestStatus, RequestTarget, Role, SeasonPartial, SeriesStatus, TmdbId, TvdbId,
};
use cider_search::{QueueItemView, QueueStateView};
use cider_storage::test_util::{self, TestStorage, storage};
use cider_storage::{
    ActivitySubject, GrabTarget, GrabbedBy, NewEpisode, NewEpisodeHistory, NewGrab, NewMovie,
    NewQualityProfile, NewRequest, NewRootFolder, NewSeason, NewSeasonWithEpisodes, NewSeries,
    RequestDecision, SqliteSessionStore, Storage, TargetSearchOutcome,
};
use cider_test_support::fault;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt as _;

struct Harness {
    router: Router,
    storage: Storage,
    hub: EventHub,
    bearer: String,
    requester: i64,
    movie_placement: (i64, i64),
    tv_placement: (i64, i64),
    // Whole seconds, as storage keeps them, so served times compare exactly.
    now: Timestamp,
    _dir: TempDir,
}

fn whole_seconds(at: Timestamp) -> Timestamp {
    Timestamp::from_second(at.as_second()).expect("a valid timestamp")
}

async fn placement(storage: &Storage, media_type: MediaType, path: &str) -> (i64, i64) {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: path.to_owned(),
            media_type,
            created_at: Timestamp::now(),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: format!("HD {path}"),
                media_type,
                allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                preferred_order: vec![QualityTier::WebDl1080p],
                upgrade_allowed: false,
                cutoff: QualityTier::WebDl1080p,
                language: ProfileLanguage::Any,
            },
            created_at: Timestamp::now(),
        })
        .await
        .expect("profile");
    (root.id, profile.id)
}

async fn harness() -> Harness {
    let TestStorage { storage, dir } = storage().await;
    let hub = EventHub::new();
    let (router, _token) = build_router(RouterDeps {
        events: hub.clone(),
        ..RouterDeps::for_tests(storage.clone())
    });
    let now = whole_seconds(Timestamp::now());
    let key = seed_admin_key(&storage).await;
    let requester = storage
        .users()
        .create("sam", "!seed", Role::User, now.as_second())
        .await
        .expect("requester")
        .id;
    let movie_placement = placement(&storage, MediaType::Movies, "/data/movies").await;
    let tv_placement = placement(&storage, MediaType::Tv, "/data/tv").await;
    Harness {
        router,
        storage,
        hub,
        bearer: format!("Bearer {key}"),
        requester,
        movie_placement,
        tv_placement,
        now,
        _dir: dir,
    }
}

// A movie's release dates, as offsets in days from now.
#[derive(Clone, Copy)]
struct Dates {
    cinema: Option<i64>,
    digital: Option<i64>,
}

impl Harness {
    fn days(&self, days: i64) -> Timestamp {
        self.now + SignedDuration::from_hours(24 * days)
    }

    async fn movie(&self, tmdb: u32, dates: Dates) -> i64 {
        let (root_folder_id, quality_profile_id) = self.movie_placement;
        self.storage
            .movies()
            .create(&NewMovie {
                tmdb_id: TmdbId::try_from(tmdb).expect("tmdb"),
                imdb_id: None,
                title: format!("Movie {tmdb}"),
                original_title: None,
                original_language: None,
                year: Some(2026),
                runtime_minutes: None,
                overview: None,
                genres: Vec::new(),
                poster_url: None,
                backdrop_url: None,
                monitored: true,
                root_folder_id,
                quality_profile_id,
                in_cinemas_at: dates.cinema.map(|days| self.days(days)),
                digital_release_at: dates.digital.map(|days| self.days(days)),
                physical_release_at: None,
                added_at: self.now,
            })
            .await
            .expect("movie")
            .id
    }

    // Stores the series with `seasons` as `(number, [(aired in days, has file)])`.
    async fn series(&self, tvdb: u32, seasons: &[(u16, &[(i64, bool)])]) -> i64 {
        let (root_folder_id, quality_profile_id) = self.tv_placement;
        let groups: Vec<NewSeasonWithEpisodes> = seasons
            .iter()
            .map(|&(number, episodes)| NewSeasonWithEpisodes {
                season: NewSeason {
                    series_id: 0,
                    number,
                    monitored: true,
                },
                episodes: episodes
                    .iter()
                    .zip(1_u16..)
                    .map(|(&(aired, _has_file), episode)| NewEpisode {
                        series_id: 0,
                        season_id: 0,
                        number: episode,
                        absolute_number: None,
                        title: None,
                        aired_at: Some(self.days(aired)),
                        monitored: true,
                    })
                    .collect(),
            })
            .collect();
        let series = self
            .storage
            .series()
            .create_with_children(
                &NewSeries {
                    tvdb_id: TvdbId::try_from(tvdb).expect("tvdb"),
                    tmdb_id: None,
                    imdb_id: None,
                    title: format!("Series {tvdb}"),
                    original_title: None,
                    original_language: None,
                    year: Some(2026),
                    status: SeriesStatus::Continuing,
                    overview: None,
                    network: None,
                    poster_url: None,
                    backdrop_url: None,
                    quality_profile_id,
                    root_folder_id,
                    path: None,
                    added_at: self.now,
                },
                &groups,
            )
            .await
            .expect("series");
        self.file_episodes(series.id, seasons).await;
        series.id
    }

    async fn file_episodes(&self, series_id: i64, seasons: &[(u16, &[(i64, bool)])]) {
        let numbers: Vec<(i64, u16)> = self
            .storage
            .seasons()
            .by_series(series_id)
            .await
            .expect("seasons")
            .into_iter()
            .map(|season| (season.id, season.number))
            .collect();
        for episode in self
            .storage
            .episodes()
            .by_series(series_id)
            .await
            .expect("episodes")
        {
            let number = numbers
                .iter()
                .find(|(id, _number)| *id == episode.season_id)
                .map(|(_id, number)| *number)
                .expect("the episode's season");
            let filed = seasons
                .iter()
                .find(|(season, _episodes)| *season == number)
                .and_then(|(_season, episodes)| {
                    episodes.get(usize::from(episode.number.saturating_sub(1)))
                })
                .is_some_and(|(_aired, has_file)| *has_file);
            if filed {
                let file = self
                    .storage
                    .episode_files()
                    .create(&test_util::episode_file(
                        format!("/data/tv/{}.mkv", episode.id),
                        1_000,
                        Some(QualityTier::WebDl1080p),
                        None,
                        self.now,
                    ))
                    .await
                    .expect("file");
                self.storage
                    .episode_files()
                    .attach(file.id, &[episode.id])
                    .await
                    .expect("attach");
            }
        }
    }

    async fn file_movie(&self, movie_id: i64) {
        self.storage
            .movie_files()
            .insert(&test_util::movie_file(
                movie_id,
                format!("/data/movies/{movie_id}.mkv"),
                1_000,
                QualityTier::WebDl1080p,
                self.now,
            ))
            .await
            .expect("movie file");
    }

    async fn unmonitor_aired(&self, series_id: i64) {
        for episode in self
            .storage
            .episodes()
            .by_series(series_id)
            .await
            .expect("episodes")
        {
            if episode.aired_at.is_some_and(|aired| aired <= self.now) {
                self.storage
                    .episodes()
                    .set_monitored(episode.id, false)
                    .await
                    .expect("unmonitor the episode");
            }
        }
    }

    // A request for `target` decided to `status` at `decided_at` (Unix
    // seconds); a pending one is left undecided.
    async fn request(
        &self,
        target: RequestTarget,
        partial: Option<&[u16]>,
        status: RequestStatus,
        decided_at: i64,
    ) -> i64 {
        let request = self
            .storage
            .requests()
            .create(&NewRequest {
                requester_id: self.requester,
                target,
                target_title: "title".to_owned(),
                target_year: None,
                target_poster_url: None,
                partial: partial.map(|seasons| SeasonPartial {
                    season_numbers: seasons.iter().copied().collect(),
                }),
                created_at: 1,
            })
            .await
            .expect("request");
        let steps: &[RequestStatus] = match status {
            RequestStatus::Pending => &[],
            RequestStatus::Approved => &[RequestStatus::Approved],
            RequestStatus::Declined => &[RequestStatus::Declined],
            RequestStatus::Completed => &[RequestStatus::Approved, RequestStatus::Completed],
        };
        let mut from = RequestStatus::Pending;
        for &to in steps {
            self.storage
                .requests()
                .decide(
                    request.id,
                    &RequestDecision {
                        from,
                        status: to,
                        decided_at,
                        decided_by: None,
                        decline_reason: None,
                    },
                )
                .await
                .expect("decide");
            from = to;
        }
        request.id
    }

    // A download of every episode of `seasons`, recorded as a grab records them.
    async fn open_season_grab(&self, series_id: i64, seasons: &[u16], handle: &str) {
        let grab_id = self
            .open_grab(GrabTargetKind::Series, series_id, handle)
            .await;
        let covered: Vec<i64> = self
            .storage
            .seasons()
            .by_series(series_id)
            .await
            .expect("seasons")
            .into_iter()
            .filter(|season| seasons.contains(&season.number))
            .map(|season| season.id)
            .collect();
        for episode in self
            .storage
            .episodes()
            .by_series(series_id)
            .await
            .expect("episodes")
            .into_iter()
            .filter(|episode| covered.contains(&episode.season_id))
        {
            self.storage
                .episode_history()
                .record(&NewEpisodeHistory {
                    episode_id: episode.id,
                    kind: EpisodeHistoryKind::Grabbed,
                    release_title: Some(format!("Release.{handle}")),
                    quality: None,
                    error: None,
                    grab_id: Some(grab_id),
                    created_at: self.now,
                })
                .await
                .expect("coverage");
        }
    }

    async fn open_grab(&self, kind: GrabTargetKind, id: i64, handle: &str) -> i64 {
        self.storage
            .grab_history()
            .insert(&NewGrab {
                release_id: format!("rid-{handle}"),
                title: format!("Release.{handle}"),
                indexer: None,
                download_client: 1,
                external_id: Some(handle.to_owned()),
                target: None,
                media_target: Some(GrabTarget { kind, id }),
                by: GrabbedBy::Cider,
                status: GrabStatus::Grabbed,
                grabbed_at: self.now.as_second(),
            })
            .await
            .expect("grab")
            .id
    }

    fn client_down(&self) {
        self.hub.publish_client_queue(2, ClientQueue::Unread);
    }

    fn queue(&self, downloads: &[(&str, f32)]) {
        self.hub
            .publish_client_queue(1, ClientQueue::answering(queue_items(downloads)));
    }

    async fn get(&self, uri: &str, header: (&str, String)) -> (String, Value) {
        let resp = self
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .header(header.0, header.1)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(StatusCode::OK, resp.status(), "{uri}");
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let text = String::from_utf8(bytes.to_vec()).expect("utf-8 body");
        let value = serde_json::from_str(&text).expect("json body");
        (text, value)
    }

    async fn admin_progress(&self) -> Vec<(i64, Value)> {
        let (_text, body) = self
            .get(
                "/api/admin/requests",
                ("authorization", self.bearer.clone()),
            )
            .await;
        progress_by_id(&body)
    }

    async fn portal(&self) -> (String, Value) {
        let session = SqliteSessionStore::new(self.storage.pool().clone())
            .create_session(self.requester, 86_400, self.now.as_second(), None, None)
            .await
            .expect("session");
        self.get(
            "/api/request/me/requests",
            ("cookie", format!("cider_session={}", session.id)),
        )
        .await
    }
}

fn queue_items(downloads: &[(&str, f32)]) -> Vec<QueueItemView> {
    downloads
        .iter()
        .map(|&(handle, progress)| QueueItemView {
            id: handle.to_owned(),
            client_id: 1,
            name: handle.to_owned(),
            client: "qbittorrent".to_owned(),
            category: "cider".to_owned(),
            progress,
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
        })
        .collect()
}

fn progress_by_id(body: &Value) -> Vec<(i64, Value)> {
    let mut rows: Vec<(i64, Value)> = body
        .as_array()
        .expect("a request list")
        .iter()
        .map(|row| (row["id"].as_i64().expect("an id"), row["progress"].clone()))
        .collect();
    rows.sort_by_key(|(id, _progress)| *id);
    rows
}

fn wire<T>(progress: T) -> Value
where
    T: serde::Serialize,
{
    serde_json::to_value(progress).expect("a status line serializes")
}

fn ready_line(episodes: EpisodesReadyView, complete_seasons: u32) -> Value {
    wire(RequestProgressView::Episodes(OperatorEpisodesLine {
        line: EpisodesLine {
            episodes,
            download_progress: None,
        },
        complete_seasons,
    }))
}

fn movie_target(tmdb: u32) -> RequestTarget {
    RequestTarget::Movie {
        tmdb_id: TmdbId::try_from(tmdb).expect("tmdb"),
    }
}

fn series_target(tvdb: u32) -> RequestTarget {
    RequestTarget::Series {
        tvdb_id: TvdbId::try_from(tvdb).expect("tvdb"),
        tmdb_id: None,
    }
}

#[tokio::test]
async fn a_series_says_when_it_airs_until_a_requested_season_has_aired() {
    let h = harness().await;
    h.series(1, &[(1, &[(6, false), (13, false)])]).await;
    h.series(2, &[(1, &[(-30, true), (-23, true)]), (2, &[(-2, false)])])
        .await;
    let waiting = h
        .request(series_target(1), None, RequestStatus::Approved, 2)
        .await;
    let aired = h
        .request(series_target(2), None, RequestStatus::Approved, 2)
        .await;

    assert_eq!(
        vec![
            (
                waiting,
                wire(RequestProgressView::WaitingToAir(WaitingToAirLine {
                    on: Some(rfc3339::print(h.days(6))),
                })),
            ),
            (
                aired,
                ready_line(
                    EpisodesReadyView {
                        ready: 2,
                        aired: 3,
                        next_airs_at: None,
                    },
                    1,
                ),
            ),
        ],
        h.admin_progress().await,
        "nothing aired names the next air date; an aired request counts its episodes",
    );
}

#[tokio::test]
async fn a_part_delivered_series_serves_its_ready_and_aired_episodes() {
    let h = harness().await;
    let series = h
        .series(
            2,
            &[
                (0, &[(-40, true)]),
                (1, &[(-30, true), (-23, false)]),
                (2, &[(-9, true), (-2, true), (3, false)]),
            ],
        )
        .await;
    h.open_season_grab(series, &[1, 2], "pack").await;
    h.queue(&[("pack", 0.5)]);
    let whole = h
        .request(series_target(2), None, RequestStatus::Approved, 2)
        .await;
    let first_season = h
        .request(series_target(2), Some(&[1]), RequestStatus::Completed, 2)
        .await;

    let (_text, portal) = h.portal().await;
    let next = rfc3339::print(h.days(3));
    assert_eq!(
        (
            vec![
                (
                    whole,
                    json!({
                        "kind": "episodes", "ready": 3, "aired": 4, "next_airs_at": next,
                        "download_progress": 0.5, "complete_seasons": 1,
                    }),
                ),
                (
                    first_season,
                    json!({
                        "kind": "episodes", "ready": 1, "aired": 2, "next_airs_at": null,
                        "download_progress": 0.5, "complete_seasons": 0,
                    }),
                ),
            ],
            vec![
                (
                    whole,
                    json!({
                        "kind": "episodes", "ready": 3, "aired": 4, "next_airs_at": next,
                        "download_progress": 0.5,
                    }),
                ),
                (
                    first_season,
                    json!({
                        "kind": "episodes", "ready": 1, "aired": 2, "next_airs_at": null,
                        "download_progress": 0.5,
                    }),
                ),
            ],
        ),
        (h.admin_progress().await, progress_by_id(&portal)),
        "each request counts its own seasons, the specials left out, a download beside them; the \
         operator reads the complete seasons too",
    );
}

#[tokio::test]
async fn a_download_of_another_season_is_on_no_requests_line() {
    let h = harness().await;
    let held = h
        .series(8, &[(1, &[(-30, true)]), (2, &[(-2, false)])])
        .await;
    let removed = h
        .series(9, &[(1, &[(-30, false)]), (2, &[(-2, false)])])
        .await;
    h.unmonitor_aired(removed).await;
    let special = h
        .series(10, &[(0, &[(-3, false)]), (1, &[(-30, false)])])
        .await;
    h.open_season_grab(held, &[2], "a").await;
    h.open_season_grab(removed, &[2], "b").await;
    h.open_season_grab(special, &[0], "c").await;
    h.queue(&[("a", 0.5), ("b", 0.5), ("c", 0.5)]);
    let mut requests = Vec::new();
    for (tvdb, partial, status) in [
        (8, Some([1].as_slice()), RequestStatus::Completed),
        (8, Some([2].as_slice()), RequestStatus::Approved),
        (9, Some([1].as_slice()), RequestStatus::Completed),
        (10, None, RequestStatus::Approved),
    ] {
        requests.push(h.request(series_target(tvdb), partial, status, 2).await);
    }

    let (_text, portal) = h.portal().await;
    let episodes = |ready: u32| {
        json!({
            "kind": "episodes", "ready": ready, "aired": 1, "next_airs_at": null,
            "download_progress": null,
        })
    };
    assert_eq!(
        requests
            .into_iter()
            .zip([
                episodes(1),
                json!({"kind": "downloading", "progress": 0.5}),
                json!({"kind": "gone"}),
                episodes(0),
            ])
            .collect::<Vec<_>>(),
        progress_by_id(&portal),
        "season 1 on disk, season 2 downloading, season 1 removed while season 2 downloads, and \
         a whole series of which only a special downloads",
    );
}

#[tokio::test]
async fn ready_episodes_are_served_while_the_queue_cannot_be_read() {
    let h = harness().await;
    h.series(2, &[(1, &[(-30, true), (-23, false)])]).await;
    h.series(3, &[(1, &[(-30, false)])]).await;
    let ready = h
        .request(series_target(2), None, RequestStatus::Approved, 2)
        .await;
    let nothing_ready = h
        .request(series_target(3), None, RequestStatus::Approved, 2)
        .await;
    h.client_down();

    assert_eq!(
        vec![
            (
                ready,
                json!({
                    "kind": "episodes", "ready": 1, "aired": 2, "next_airs_at": null,
                    "download_progress": null, "complete_seasons": 0,
                }),
            ),
            (nothing_ready, Value::Null),
        ],
        h.admin_progress().await,
        "the files count whatever the client answers; with none, the row may be downloading",
    );
}

#[tokio::test]
async fn a_completed_request_whose_title_is_gone_says_so() {
    let h = harness().await;
    let out_at_home = Dates {
        cinema: Some(-200),
        digital: Some(-100),
    };
    let unwatched = h.movie(561, out_at_home).await;
    h.storage
        .movies()
        .set_monitored(unwatched, false)
        .await
        .expect("unmonitor");
    h.movie(562, out_at_home).await;
    let emptied = h.series(6, &[(1, &[(-30, false)])]).await;
    h.unmonitor_aired(emptied).await;
    let mut requests = Vec::new();
    for target in [
        movie_target(560),
        movie_target(561),
        movie_target(562),
        series_target(5),
        series_target(6),
    ] {
        requests.push(h.request(target, None, RequestStatus::Completed, 2).await);
    }

    let (_text, portal) = h.portal().await;
    let gone = || json!({"kind": "gone"});
    let searched = json!({"kind": "searching", "last_search_at": null, "outcome": null});
    assert_eq!(
        requests
            .into_iter()
            .zip([gone(), gone(), searched, gone(), gone()])
            .collect::<Vec<_>>(),
        progress_by_id(&portal),
        "a movie not in the library, one with no file cider does not look for, one it looks for, \
         a series not in the library and one with no file cider does not look for",
    );
}

fn actions(portal: &Value) -> Vec<(i64, Value)> {
    let mut rows: Vec<(i64, Value)> = portal
        .as_array()
        .expect("a request list")
        .iter()
        .map(|row| (row["id"].as_i64().expect("an id"), row["action"].clone()))
        .collect();
    rows.sort_by_key(|(id, _action)| *id);
    rows
}

#[tokio::test]
async fn a_gone_title_offers_ask_again_only_while_it_is_open_to_a_request() {
    let h = harness().await;
    let unwatched = h
        .movie(
            561,
            Dates {
                cinema: Some(-200),
                digital: Some(-100),
            },
        )
        .await;
    h.storage
        .movies()
        .set_monitored(unwatched, false)
        .await
        .expect("unmonitor");
    let kim = h
        .storage
        .users()
        .create("kim", "!seed", Role::User, h.now.as_second())
        .await
        .expect("user")
        .id;
    h.storage
        .requests()
        .create(&NewRequest {
            requester_id: kim,
            target: movie_target(562),
            target_title: "title".to_owned(),
            target_year: None,
            target_poster_url: None,
            partial: None,
            created_at: 1,
        })
        .await
        .expect("kim's request");
    let mut requests = Vec::new();
    for (target, status) in [
        (movie_target(560), RequestStatus::Completed),
        (movie_target(561), RequestStatus::Completed),
        (movie_target(562), RequestStatus::Completed),
        (series_target(5), RequestStatus::Completed),
        (movie_target(563), RequestStatus::Pending),
        (movie_target(564), RequestStatus::Approved),
        (movie_target(565), RequestStatus::Declined),
    ] {
        requests.push(h.request(target, None, status, 2).await);
    }

    let (_text, portal) = h.portal().await;
    let again = || json!("ask_again");
    assert_eq!(
        requests
            .into_iter()
            .zip([
                again(),
                again(),
                Value::Null,
                again(),
                json!("cancel"),
                json!("cancel"),
                Value::Null,
            ])
            .collect::<Vec<_>>(),
        actions(&portal),
        "the third movie has another user's request; the last three are pending, approved and \
         declined",
    );
}

#[tokio::test]
async fn an_approved_request_can_be_cancelled_until_something_it_asks_for_arrives() {
    let h = harness().await;
    let out = Dates {
        cinema: Some(-200),
        digital: Some(-100),
    };
    let sought = h.movie(560, out).await;
    let held = h.movie(561, out).await;
    h.file_movie(held).await;
    let decided = h.days(-3).as_second();
    // Season 1 held an episode before the request; season 2 is nobody's.
    let series = h
        .series(5, &[(1, &[(-9, true), (-2, false)]), (2, &[(-2, false)])])
        .await;
    let mut requests = Vec::new();
    for (target, seasons) in [
        (movie_target(560), None),
        (movie_target(561), None),
        (series_target(5), Some([1_u16].as_slice())),
        (series_target(5), Some([2_u16].as_slice())),
    ] {
        requests.push(
            h.request(target, seasons, RequestStatus::Approved, decided)
                .await,
        );
    }
    h.open_grab(GrabTargetKind::Movie, sought, "hash").await;
    h.queue(&[("hash", 0.5)]);
    let before = h.portal().await.1;
    let season_2 = h
        .storage
        .episodes()
        .by_series(series)
        .await
        .expect("episodes")
        .pop()
        .expect("season 2's episode");
    h.storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id: season_2.id,
            kind: EpisodeHistoryKind::Imported,
            release_title: None,
            quality: None,
            error: None,
            grab_id: None,
            created_at: h.now,
        })
        .await
        .expect("an import");
    let after = h.portal().await.1;

    let cancel = || json!("cancel");
    let expect = |answers: [Value; 4]| requests.iter().copied().zip(answers).collect::<Vec<_>>();
    assert_eq!(
        (
            expect([cancel(), Value::Null, cancel(), cancel()]),
            expect([cancel(), Value::Null, cancel(), Value::Null]),
        ),
        (actions(&before), actions(&after)),
        "a download still running is no arrival, nor is an episode held before the request",
    );
}

#[tokio::test]
async fn only_the_newest_request_for_a_title_is_listed() {
    let h = harness().await;
    let with_tmdb = |tvdb| match series_target(tvdb) {
        RequestTarget::Series { tvdb_id, .. } => RequestTarget::Series {
            tvdb_id,
            tmdb_id: Some(TmdbId::try_from(9_u32).expect("tmdb")),
        },
        movie @ RequestTarget::Movie { .. } => movie,
    };
    h.request(movie_target(560), None, RequestStatus::Completed, 2)
        .await;
    h.request(series_target(5), Some(&[1]), RequestStatus::Completed, 2)
        .await;
    let other_seasons = h
        .request(series_target(5), Some(&[2]), RequestStatus::Completed, 2)
        .await;
    let movie_again = h
        .request(movie_target(560), None, RequestStatus::Pending, 0)
        .await;
    let series_again = h
        .request(with_tmdb(5), Some(&[1]), RequestStatus::Pending, 0)
        .await;

    let (_text, portal) = h.portal().await;
    assert_eq!(
        (vec![other_seasons, movie_again, series_again], 5),
        (
            actions(&portal).into_iter().map(|(id, _)| id).collect(),
            h.admin_progress().await.len(),
        ),
        "the requester reads each title once per set of seasons; the operator reads every request",
    );
}

#[tokio::test]
async fn a_completed_series_with_its_next_episode_still_wanted_is_not_gone() {
    let h = harness().await;
    let series = h.series(7, &[(1, &[(-30, false), (2, false)])]).await;
    h.unmonitor_aired(series).await;
    h.request(series_target(7), None, RequestStatus::Completed, 2)
        .await;

    assert_eq!(
        json!({
            "kind": "episodes", "ready": 0, "aired": 1, "next_airs_at": rfc3339::print(h.days(2)),
            "download_progress": null, "complete_seasons": 0,
        }),
        h.admin_progress().await[0].1,
        "its aired episode was watched and removed, the next one is still to come",
    );
}

#[tokio::test]
async fn a_completed_request_says_since_when_a_movie_is_there_and_what_of_a_series_is() {
    let h = harness().await;
    let held = h
        .movie(
            551,
            Dates {
                cinema: Some(-200),
                digital: Some(-100),
            },
        )
        .await;
    h.file_movie(held).await;
    h.series(3, &[(1, &[(-30, true)]), (2, &[(-20, true)])])
        .await;
    let completed_at = h.days(-1).as_second();
    let movie = h
        .request(
            movie_target(551),
            None,
            RequestStatus::Completed,
            completed_at,
        )
        .await;
    let series = h
        .request(
            series_target(3),
            None,
            RequestStatus::Completed,
            completed_at,
        )
        .await;

    assert_eq!(
        vec![
            (
                movie,
                wire(RequestProgressView::Available(AvailableLine {
                    since: rfc3339::print(h.days(-1)),
                })),
            ),
            (
                series,
                ready_line(
                    EpisodesReadyView {
                        ready: 2,
                        aired: 2,
                        next_airs_at: None,
                    },
                    2,
                ),
            ),
        ],
        h.admin_progress().await,
    );
}

#[tokio::test]
async fn a_completed_request_prints_its_completion_as_rfc3339_with_a_utc_offset() {
    let h = harness().await;
    let held = h
        .movie(
            551,
            Dates {
                cinema: None,
                digital: Some(-100),
            },
        )
        .await;
    h.file_movie(held).await;
    let completed = h
        .request(
            movie_target(551),
            None,
            RequestStatus::Completed,
            1_700_000_000,
        )
        .await;

    assert_eq!(
        vec![(
            completed,
            wire(RequestProgressView::Available(AvailableLine {
                since: "2023-11-14T22:13:20+00:00".to_owned(),
            })),
        )],
        h.admin_progress().await,
    );
}

#[tokio::test]
async fn a_downloading_title_serves_its_furthest_download() {
    let h = harness().await;
    let movie = h
        .movie(
            552,
            Dates {
                cinema: Some(-200),
                digital: Some(-100),
            },
        )
        .await;
    let series = h.series(5, &[(1, &[(-30, false)])]).await;
    h.open_grab(GrabTargetKind::Movie, movie, "low").await;
    h.open_grab(GrabTargetKind::Movie, movie, "high").await;
    h.open_season_grab(series, &[1], "pack").await;
    h.queue(&[("low", 0.25), ("high", 0.75), ("pack", 0.5)]);
    let movie_request = h
        .request(movie_target(552), None, RequestStatus::Approved, 2)
        .await;
    let series_request = h
        .request(series_target(5), Some(&[1]), RequestStatus::Approved, 2)
        .await;

    assert_eq!(
        vec![
            (
                movie_request,
                wire(RequestProgressView::Downloading(DownloadingLine {
                    progress: 0.75,
                })),
            ),
            (
                series_request,
                wire(RequestProgressView::Downloading(DownloadingLine {
                    progress: 0.5,
                })),
            ),
        ],
        h.admin_progress().await,
        "a title with two downloads in flight serves the further one",
    );
}

#[tokio::test]
async fn a_searched_movie_serves_its_last_search_and_the_requester_no_release_name() {
    let h = harness().await;
    let movie = h
        .movie(
            553,
            Dates {
                cinema: Some(-200),
                digital: Some(-100),
            },
        )
        .await;
    h.storage
        .activity_events()
        .record_search_outcome(
            ActivitySubject::Movie(movie),
            &TargetSearchOutcome::Grabbed {
                candidates: 3,
                release_title: "Movie.553.2026.1080p.WEB-DL".to_owned(),
            }
            .into(),
            h.days(-1),
        )
        .await
        .expect("record the outcome");
    let id = h
        .request(movie_target(553), None, RequestStatus::Approved, 2)
        .await;

    let (text, portal) = h.portal().await;
    assert_eq!(
        (
            vec![(
                id,
                wire(RequestProgressView::Searching {
                    last_search_at: None,
                    outcome: Some(SearchResultView::Grabbed {
                        candidates: 3,
                        release_title: "Movie.553.2026.1080p.WEB-DL".to_owned(),
                    }),
                }),
            )],
            vec![(
                id,
                json!({"kind": "searching", "last_search_at": null, "outcome": "grabbed"}),
            )],
            false,
        ),
        (
            h.admin_progress().await,
            progress_by_id(&portal),
            text.contains("Movie.553"),
        ),
        "the operator reads the grabbed release; the requester reads only that it was grabbed",
    );
    assert_eq!(
        wire(PortalProgressView::Searching {
            last_search_at: None,
            outcome: Some(SearchEndView::Grabbed),
        }),
        progress_by_id(&portal)[0].1,
    );
}

#[tokio::test]
async fn an_approved_movie_only_in_cinemas_says_so_whatever_its_last_search_found() {
    let h = harness().await;
    let movie = h
        .movie(
            558,
            Dates {
                cinema: Some(-4),
                digital: Some(40),
            },
        )
        .await;
    h.storage
        .activity_events()
        .record_search_outcome(
            ActivitySubject::Movie(movie),
            &TargetSearchOutcome::NoResults.into(),
            h.days(-1),
        )
        .await
        .expect("record the outcome");
    let id = h
        .request(movie_target(558), None, RequestStatus::Approved, 2)
        .await;

    let (_text, portal) = h.portal().await;
    let served = vec![(
        id,
        json!({"kind": "in_cinemas", "since": rfc3339::print(h.days(-4))}),
    )];
    assert_eq!(
        (served.clone(), served),
        (h.admin_progress().await, progress_by_id(&portal)),
        "the operator and the requester read the same",
    );
}

#[tokio::test]
async fn a_movie_only_in_cinemas_still_reads_searching_once_its_last_search_grabbed_a_release() {
    let h = harness().await;
    let movie = h
        .movie(
            559,
            Dates {
                cinema: Some(-4),
                digital: None,
            },
        )
        .await;
    h.storage
        .activity_events()
        .record_search_outcome(
            ActivitySubject::Movie(movie),
            &TargetSearchOutcome::Grabbed {
                candidates: 1,
                release_title: "Movie.559.2026.1080p.WEB-DL".to_owned(),
            }
            .into(),
            h.days(-1),
        )
        .await
        .expect("record the outcome");
    h.request(movie_target(559), None, RequestStatus::Approved, 2)
        .await;

    let (_text, portal) = h.portal().await;
    assert_eq!(
        ("searching", "searching"),
        (
            h.admin_progress().await[0].1["kind"]
                .as_str()
                .expect("a kind"),
            progress_by_id(&portal)[0].1["kind"]
                .as_str()
                .expect("a kind"),
        ),
    );
}

#[tokio::test]
async fn pending_declined_and_absent_titles_serve_no_status_line() {
    let h = harness().await;
    let out_at_home = Dates {
        cinema: Some(-200),
        digital: Some(-100),
    };
    h.movie(554, out_at_home).await;
    h.movie(566, out_at_home).await;
    h.request(movie_target(554), None, RequestStatus::Pending, 0)
        .await;
    h.request(movie_target(566), None, RequestStatus::Declined, 2)
        .await;
    h.request(series_target(6), None, RequestStatus::Approved, 2)
        .await;

    let (_text, portal) = h.portal().await;
    let kinds = |rows: &Value| -> Vec<Value> {
        rows.as_array()
            .expect("a request list")
            .iter()
            .map(|row| row["progress"]["kind"].clone())
            .collect()
    };
    let (_text, admin) = h
        .get("/api/admin/requests", ("authorization", h.bearer.clone()))
        .await;
    assert_eq!(
        (vec![Value::Null; 3], vec![Value::Null; 3]),
        (kinds(&admin), kinds(&portal)),
        "a pending, a declined and an approved request whose title is not in the library serve \
         no status line",
    );
}

#[tokio::test]
async fn a_failed_downloading_read_serves_no_status_line_for_an_approved_row() {
    let h = harness().await;
    let movie = h
        .movie(
            555,
            Dates {
                cinema: Some(-200),
                digital: Some(-100),
            },
        )
        .await;
    h.open_grab(GrabTargetKind::Movie, movie, "live").await;
    h.queue(&[("live", 0.5)]);
    let approved = h
        .request(movie_target(555), None, RequestStatus::Approved, 2)
        .await;
    fault::rename_column(&h.storage, "grab_history", "movie_id", "movie_gone").await;

    assert_eq!(
        vec![(approved, Value::Null)],
        h.admin_progress().await,
        "an open-grab read that fails leaves the line out instead of reading the movie as not \
         downloading",
    );
}

#[tokio::test]
async fn a_download_client_that_is_down_leaves_an_approved_row_without_a_status_line() {
    let h = harness().await;
    let out_at_home = Dates {
        cinema: Some(-200),
        digital: Some(-100),
    };
    h.movie(556, out_at_home).await;
    let held = h.movie(563, out_at_home).await;
    h.file_movie(held).await;
    let approved = h
        .request(movie_target(556), None, RequestStatus::Approved, 2)
        .await;
    let completed = h
        .request(movie_target(563), None, RequestStatus::Completed, 3)
        .await;
    h.client_down();

    assert_eq!(
        vec![
            (approved, Value::Null),
            (
                completed,
                wire(RequestProgressView::Available(AvailableLine {
                    since: rfc3339::print(Timestamp::from_second(3).expect("a valid timestamp")),
                })),
            ),
        ],
        h.admin_progress().await,
        "a download client nothing answers leaves the approved row's line null; the completed \
         row still serves available",
    );
}

#[tokio::test]
async fn an_approved_row_has_no_status_line_while_the_poll_leaves_a_client_out() {
    let h = harness().await;
    let movie = h
        .movie(
            557,
            Dates {
                cinema: Some(-200),
                digital: Some(-100),
            },
        )
        .await;
    h.open_grab(GrabTargetKind::Movie, movie, "left-out").await;
    let approved = h
        .request(movie_target(557), None, RequestStatus::Approved, 2)
        .await;
    h.queue(&[]);
    h.client_down();

    assert_eq!(
        vec![(approved, Value::Null)],
        h.admin_progress().await,
        "a client that does not answer beside one that does leaves the approved row's line \
         null, never not downloading",
    );
}
