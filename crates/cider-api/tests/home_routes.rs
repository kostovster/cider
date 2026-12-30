#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cider_api::test_util::{now, seed_admin_key, send};
use cider_api::{Hardlinks, RouterDeps, ScanLive, SubtitlesLive, build_router};
use cider_core::{
    DownloadClientKind, GrabStatus, GrabTargetKind, IndexerAuth, MediaType, QualityTier,
    SubtitleLanguage, TrackerKind,
};
use cider_storage::test_util::{self, Placement, TestStorage, seed_title, storage};
use cider_storage::{
    GrabTarget, IndexerSearchOutcome, Judge, NewDownloadClient, NewEpisode, NewEpisodeFile,
    NewEpisodeImport, NewGrab, NewIndexer, NewMovieFile, NewMovieImport, NewScanReviewItem,
    NewSeason, NewTrackFile, ProbeReport, ProbeVerdict, Prober, ReviewMedia, ReviewStatus, ScanEnd,
    SearchDial, SearchOutcomeKind, SourceCause, Storage, SubtitleChoices,
};
use jiff::Timestamp;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt as _;

struct Harness {
    router: axum::Router,
    storage: Storage,
    hardlinks: Hardlinks,
    scan_live: ScanLive,
    subtitles_live: SubtitlesLive,
    _dir: TempDir,
}

async fn harness() -> Harness {
    let TestStorage { storage, dir } = storage().await;
    let hardlinks = Hardlinks::default();
    let scan_live = ScanLive::default();
    let subtitles_live = SubtitlesLive::default();
    let (router, _token) = build_router(RouterDeps {
        hardlinks: hardlinks.clone(),
        scan_live: scan_live.clone(),
        subtitles_live: subtitles_live.clone(),
        ..RouterDeps::for_tests(storage.clone())
    });
    Harness {
        router,
        storage,
        hardlinks,
        scan_live,
        subtitles_live,
        _dir: dir,
    }
}

impl Harness {
    async fn admin_bearer(&self) -> String {
        format!("Bearer {}", seed_admin_key(&self.storage).await)
    }

    async fn get(&self, uri: &str, bearer: Option<&str>) -> (StatusCode, Value) {
        let headers: Vec<_> = bearer
            .map(|bearer| ("authorization", bearer.to_owned()))
            .into_iter()
            .collect();
        send(&self.router, "GET", uri, &headers, None).await
    }
}

const DAY: i64 = 86_400;

impl Harness {
    async fn download_client(&self, name: &str) -> i64 {
        self.storage
            .download_clients()
            .create(&NewDownloadClient {
                created_at: now(),
                ..test_util::new_download_client(
                    name,
                    DownloadClientKind::Qbittorrent,
                    "http://127.0.0.1:1",
                )
            })
            .await
            .expect("create download client")
            .id
    }

    async fn open_grab(
        &self,
        client: i64,
        target: Option<GrabTarget>,
        (release, handle): (&str, &str),
        grabbed_at: i64,
    ) -> i64 {
        if let Some(target) = target {
            seed_title(&self.storage, target).await;
        }
        self.storage
            .grab_history()
            .insert(&NewGrab {
                download_client: client,
                external_id: Some(handle.to_owned()),
                media_target: target,
                ..test_util::new_grab(&format!("rid-{release}"), release, grabbed_at)
            })
            .await
            .expect("grab")
            .id
    }

    async fn pending_review(&self, media_type: ReviewMedia, path: &str, guess: Option<Value>) {
        self.storage
            .scan_review_items()
            .upsert(&NewScanReviewItem {
                media_type,
                path: path.to_owned(),
                parsed_guess: guess
                    .map(|guess| serde_json::from_value(guess).expect("a parse guess")),
                candidates: "[]".to_owned(),
                created_at: now(),
            })
            .await
            .expect("review row");
    }
}

// One grab with no progress for four days, one grabbed as long ago whose bytes
// moved an hour ago, and one with no progress that was retired: only the first
// is stuck. Returns the stuck grab's id and its grab time.
async fn seed_one_stuck_grab(h: &Harness) -> (i64, i64) {
    let client = h.download_client("slskd").await;
    let stuck_at = now() - 4 * DAY;
    let stuck = h
        .open_grab(
            client,
            Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: 9,
            }),
            ("Matthew Dear - Asa Breed", "stuck"),
            stuck_at,
        )
        .await;
    h.open_grab(
        client,
        None,
        ("Sun Ra - Lanquidity", "moving"),
        now() - 4 * DAY,
    )
    .await;
    h.storage
        .grab_history()
        .touch_progress(client, "moving", now() - 3_600)
        .await
        .expect("progress");
    let retired = h
        .open_grab(client, None, ("Blu - Afrika", "retired"), now() - 5 * DAY)
        .await;
    h.storage
        .grab_history()
        .fail_by_id(
            retired,
            "stalled: no download progress within the stall TTL",
            now() - DAY,
        )
        .await
        .expect("retire");
    (stuck, stuck_at)
}

#[tokio::test]
async fn a_fresh_installation_needs_only_what_is_not_set_up() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!({
                "attention": {
                    "clients_not_answering": [],
                    "root_folders_unusable": [],
                    "setup_gaps": ["root_folder", "tmdb_api_key", "download_client", "indexer"],
                    "source_sitting_out": [],
                    "subtitles_not_answering": null,
                    "review_pending": null,
                    "scan_waiting": null,
                    "grabs_stuck": null,
                    "titles_got_nothing": null,
                    "hardlinks_unavailable": [],
                    "movies_missing": null,
                    "albums_missing": null,
                },
                "arrived": { "movies": [], "series": [], "albums": 0 },
                "library": {
                    "movies": 0,
                    "series": 0,
                    "artists": 0,
                    "albums": 0,
                    "has_titles": false,
                    "free_bytes": 0,
                },
                "settings_health": { "failing_sources": 0, "failing_clients": 0 },
            }),
        ),
        (status, body),
        "nothing holds but what is not set up, nothing arrived and every total is zero",
    );
}

#[tokio::test]
async fn silent_models_show_after_five_minutes_and_only_while_the_switch_is_on() {
    const FIVE_MINUTES: i64 = 5 * 60;

    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let choices = |make_subtitles| SubtitleChoices {
        make_subtitles,
        languages: BTreeSet::from([SubtitleLanguage::Spanish]),
        url: Some("https://models.example.com/v1".to_owned()),
        api_key: None,
        translating_model: Some("translategemma-27b".to_owned()),
        listening_model: None,
    };
    let long_ago = now() - FIVE_MINUTES;
    // A margin that a slow run does not use up.
    let lately = long_ago + 60;
    let silent = || Err("The models did not answer in time.".to_owned());

    let mut shown = Vec::new();
    for (make_subtitles, answer, at) in [
        (true, silent(), long_ago),
        (false, silent(), long_ago),
        (true, silent(), lately),
        (true, Ok(()), long_ago),
    ] {
        h.storage
            .subtitle_settings()
            .put(&choices(make_subtitles), at)
            .await
            .expect("save the settings");
        h.subtitles_live.forget_models();
        h.subtitles_live
            .note_models(answer, Timestamp::from_second(at).expect("time"));
        let (_status, body) = h.get("/api/home", Some(&bearer)).await;
        shown.push(body["attention"]["subtitles_not_answering"].clone());
    }

    assert_eq!(
        vec![
            json!({ "since": long_ago }),
            Value::Null,
            Value::Null,
            Value::Null,
        ],
        shown,
        "silent and on, silent and off, silent for four minutes, answering",
    );
}

impl Harness {
    // A series "Seeded series <id>" holding episodes 1 to `episodes` of its season 4, each
    // downloaded at `at`; answers the last episode's id.
    async fn arrived_series(&self, id: i64, episodes: u16, grab: i64, at: i64) -> i64 {
        seed_title(
            &self.storage,
            GrabTarget {
                kind: GrabTargetKind::Series,
                id,
            },
        )
        .await;
        let season = self
            .storage
            .seasons()
            .create(&NewSeason {
                series_id: id,
                number: 4,
                monitored: true,
            })
            .await
            .expect("season");
        let mut last = 0;
        for number in 1..=episodes {
            last = self
                .storage
                .episodes()
                .create(&NewEpisode {
                    series_id: id,
                    season_id: season.id,
                    number,
                    absolute_number: None,
                    title: None,
                    aired_at: None,
                    monitored: true,
                })
                .await
                .expect("episode")
                .id;
            self.storage
                .episode_files()
                .record_import(&NewEpisodeImport {
                    file: NewEpisodeFile {
                        path: format!("/data/tv/{id}/{number}.mkv"),
                        size_bytes: 1,
                        quality: None,
                        parsed: None,
                        imported_at: Timestamp::from_second(at).expect("time"),
                        grab_id: Some(grab),
                    },
                    episode_ids: &[last],
                    upgraded_episode_ids: &BTreeSet::new(),
                    superseded: &[],
                    unlinked: &[],
                    monitors_landed: false,
                    settled: &[],
                })
                .await
                .expect("the episode lands");
        }
        last
    }
}

#[tokio::test]
async fn home_lists_what_arrived_in_the_last_seven_days() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let at = now() - 6 * DAY;
    let movie = GrabTarget {
        kind: GrabTargetKind::Movie,
        id: 7,
    };
    let grab = h
        .ended_grab(Some(movie), "movie", GrabStatus::Imported, at)
        .await;
    h.storage
        .movie_files()
        .record_import(NewMovieImport {
            file: NewMovieFile {
                movie_id: movie.id,
                path: "/movies/Dune.mkv".to_owned(),
                size_bytes: 1,
                quality: QualityTier::WebDl1080p,
                added_at: Timestamp::from_second(at).expect("time"),
                grab_id: Some(grab),
            },
            replaced: &[],
            is_upgrade: false,
            detail: None,
            monitors_movie: false,
            settled: &[],
        })
        .await
        .expect("the movie lands");
    let lone = h.arrived_series(1, 1, grab, at).await;
    h.arrived_series(2, 2, grab, at + 1).await;
    h.arrived_series(3, 1, grab, now() - 8 * DAY).await;
    let [album, ..] = seed_music_library(&h).await;
    let tracks = h.storage.tracks().by_album(album).await.expect("tracks");
    let landed: Vec<_> = tracks
        .iter()
        .map(|track| NewTrackFile {
            track_id: track.id,
            path: format!("/data/music/{}.flac", track.id),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: Timestamp::from_second(at).expect("time"),
            grab_id: Some(grab),
        })
        .collect();
    h.storage
        .track_files()
        .record_landed(&landed, None)
        .await
        .expect("the album lands");

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!({
                "movies": [{
                    "id": 7,
                    "title": "Seeded movie 7",
                    "poster_url": null,
                    "arrived_at": at,
                }],
                "series": [
                    {
                        "id": 2,
                        "title": "Seeded series 2",
                        "poster_url": null,
                        "episodes": { "kind": "several", "count": 2 },
                    },
                    {
                        "id": 1,
                        "title": "Seeded series 1",
                        "poster_url": null,
                        "episodes": {
                            "kind": "one", "id": lone, "season_number": 4, "number": 1,
                        },
                    },
                ],
                "albums": 1,
            }),
        ),
        (status, body["arrived"].clone()),
        "an album's two tracks are one album, and what came eight days ago is not listed",
    );
}

#[tokio::test]
async fn pending_review_rows_are_counted_and_the_first_five_named() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    h.pending_review(
        ReviewMedia::Music,
        "/music/Mark Farina/Mushroom Jazz (1992)",
        Some(track_guess("Mark Farina", "Mushroom Jazz")),
    )
    .await;
    h.pending_review(
        ReviewMedia::Movie,
        "/movies/Wildwood (2025)/Wildwood.mkv",
        Some(json!({ "type": "movie", "title": "Wildwood", "year": 2025 })),
    )
    .await;
    h.pending_review(
        ReviewMedia::Series,
        "/tv/MobLand (2025)",
        Some(json!({
            "type": "episode",
            "series_title": "MobLand",
            "season": 1,
            "episode": 1,
            "episode_title": null,
        })),
    )
    .await;
    h.pending_review(
        ReviewMedia::Music,
        "/music/Gregory Porter/Liquid Spirit",
        None,
    )
    .await;
    h.pending_review(
        ReviewMedia::Music,
        "/music/Electro Deluxe/Home",
        Some(track_guess("Electro Deluxe", "Home")),
    )
    .await;
    h.pending_review(
        ReviewMedia::Music,
        "/music/Unknown/Older",
        Some(track_guess("Unknown", "Older")),
    )
    .await;

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!({
                "count": 6,
                "labels": ["Mushroom Jazz", "Wildwood", "MobLand", "Liquid Spirit", "Home"],
                "this_scan": 0,
                "decided_since_scan": 0,
            }),
        ),
        (status, body["attention"]["review_pending"].clone()),
        "every pending row counts, and the first five in queue order are named by \
         the title their parse found, else by their folder",
    );
}

#[tokio::test]
async fn review_rows_decided_since_the_last_scan_started_are_counted() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let started = now() - 600;
    h.storage
        .scan_run()
        .try_start(started)
        .await
        .expect("start the scan");
    h.storage
        .scan_run()
        .finish(ScanEnd::Completed, started + 300, None)
        .await
        .expect("finish the scan");
    for (path, decision) in [
        (
            "/music/A/Before",
            Some((ReviewStatus::Skipped, started - 1)),
        ),
        ("/music/A/Adopted", Some((ReviewStatus::Adopted, started))),
        (
            "/music/A/Skipped",
            Some((ReviewStatus::Skipped, started + 400)),
        ),
        ("/music/A/Waiting", None),
    ] {
        h.pending_review(ReviewMedia::Music, path, None).await;
        if let Some((state, at)) = decision {
            let row = h
                .storage
                .scan_review_items()
                .by_path(path)
                .await
                .expect("by_path")
                .expect("the row");
            h.storage
                .scan_review_items()
                .resolve(row.id, state, at)
                .await
                .expect("resolve");
        }
    }

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!({
                "count": 1,
                "labels": ["Waiting"],
                "this_scan": 0,
                "decided_since_scan": 2,
            }),
        ),
        (status, body["attention"]["review_pending"].clone()),
        "the rows adopted or skipped since the scan started count, the one decided before \
         it does not",
    );
}

fn track_guess(artist: &str, album: &str) -> Value {
    json!({
        "type": "track",
        "artist": artist,
        "album": album,
        "album_year": null,
        "track_number": null,
    })
}

struct SeededMovie {
    id: i64,
    root: i64,
}

async fn seed_missing_movie(h: &Harness, path: &str) -> SeededMovie {
    use cider_storage::NewMovie;

    let placement = Placement::on_seeded_profile(&h.storage, MediaType::Movies, path).await;
    let movie = h
        .storage
        .movies()
        .create(&NewMovie {
            year: Some(1995),
            in_cinemas_at: Some(Timestamp::from_second(1).expect("time")),
            ..test_util::new_movie(949, "Heat", placement)
        })
        .await
        .expect("movie");
    SeededMovie {
        id: movie.id,
        root: placement.root_folder_id,
    }
}

#[tokio::test]
async fn home_counts_the_wanted_movies_in_cinemas_apart_from_those_not_out_yet() {
    use cider_storage::NewMovie;

    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let placement = Placement::on_seeded_profile(&h.storage, MediaType::Movies, "/movies").await;
    let day = |days: i64| Timestamp::from_second(now() + days * 86_400).expect("time");
    for (tmdb, monitored, cinema, digital) in [
        (1, true, Some(day(-4)), None),
        (2, true, Some(day(-30)), Some(day(20))),
        (3, true, Some(day(30)), None),
        (4, true, Some(day(-200)), Some(day(-100))),
        (5, false, Some(day(-4)), None),
    ] {
        h.storage
            .movies()
            .create(&NewMovie {
                monitored,
                in_cinemas_at: cinema,
                digital_release_at: digital,
                ..test_util::new_movie(tmdb, "Movie", placement)
            })
            .await
            .expect("movie");
    }

    let (_, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        json!({ "count": 4, "in_cinemas": 2, "waiting_for_release": 1 }),
        body["attention"]["movies_missing"],
        "the fourth is out at home and the fifth not monitored",
    );
}

#[tokio::test]
async fn each_attention_condition_shows_when_it_holds() {
    use cider_api::{HardlinkCheck, HardlinkVerdict};
    use cider_storage::ClientVerdict;

    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let library = TempDir::new().expect("library dir");
    let path = library.path().to_string_lossy().into_owned();
    let root = seed_missing_movie(&h, &path).await.root;
    h.hardlinks.record(vec![
        HardlinkCheck {
            client: "qBittorrent".to_owned(),
            root_folder_id: root,
            root: path.clone(),
            downloads: Some("/downloads".to_owned()),
            verdict: HardlinkVerdict::Copies,
        },
        HardlinkCheck {
            client: "slskd".to_owned(),
            root_folder_id: root,
            root: path.clone(),
            downloads: Some("/downloads".to_owned()),
            verdict: HardlinkVerdict::Linked,
        },
    ]);
    let client = h.download_client("qBittorrent").await;
    h.storage
        .download_clients()
        .update_health(
            client,
            &ClientVerdict::Faulty {
                reason: "downloads folder not readable".to_owned(),
            },
            now(),
        )
        .await
        .expect("health");
    h.storage
        .scan_run()
        .try_start(now() - 60)
        .await
        .expect("start the scan");
    h.pending_review(
        ReviewMedia::Movie,
        "/movies/Wildwood.mkv",
        Some(json!({ "type": "movie", "title": "Wildwood", "year": 2025 })),
    )
    .await;

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    // Left out: the other attention rows, the library totals and the free-byte
    // figure itself, which is the host disk's.
    assert_eq!(
        (
            StatusCode::OK,
            json!({ "count": 1, "in_cinemas": 0, "waiting_for_release": 0 }),
            json!([{ "root_folder_id": root, "path": path, "clients": ["qBittorrent"] }]),
            json!(1),
            json!({ "failing_sources": 0, "failing_clients": 1 }),
            true,
        ),
        (
            status,
            body["attention"]["movies_missing"].clone(),
            body["attention"]["hardlinks_unavailable"].clone(),
            body["attention"]["review_pending"]["this_scan"].clone(),
            body["settings_health"].clone(),
            body["library"]["free_bytes"]
                .as_u64()
                .is_some_and(|free| free > 0),
        ),
        "a monitored movie with no file, a root one client copies into, a review row of the \
         running scan, an unhealthy client and a readable root each show",
    );
}

#[tokio::test]
async fn home_lists_each_enabled_client_that_does_not_answer() {
    use cider_storage::{ClientVerdict, DownloadClientUpdate};

    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let clients = h.storage.download_clients();
    let unread = |reason: &str| ClientVerdict::Unread {
        reason: reason.to_owned(),
    };
    let mut ids = Vec::new();
    for (name, verdict) in [
        ("qBittorrent", unread("connection refused")),
        ("SABnzbd", ClientVerdict::Healthy),
        ("switched off", unread("connection refused")),
        (
            "slskd",
            ClientVerdict::Faulty {
                reason: "off the network".to_owned(),
            },
        ),
        ("NZBGet", unread("timed out")),
    ] {
        let id = h.download_client(name).await;
        clients
            .update_health(id, &verdict, 100)
            .await
            .expect("the verdict is stored");
        ids.push(id);
    }
    h.download_client("not read yet").await;
    let off = DownloadClientUpdate {
        enabled: Some(false),
        ..DownloadClientUpdate::default()
    };
    clients
        .update(ids[2], &off, 200)
        .await
        .expect("the operator switches it off");

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!([
                { "client_id": ids[0], "name": "qBittorrent", "since": 100 },
                { "client_id": ids[4], "name": "NZBGet", "since": 100 },
            ]),
            json!(3),
        ),
        (
            status,
            body["attention"]["clients_not_answering"].clone(),
            body["settings_health"]["failing_clients"].clone(),
        ),
        "a fault a Test found is counted as failing, but only a silent client is listed",
    );
}

#[tokio::test]
async fn an_open_grab_with_no_progress_for_three_days_is_listed_stuck() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let (stuck, stuck_at) = seed_one_stuck_grab(&h).await;

    let (status, body) = h.get("/api/downloads", Some(&bearer)).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!([{
                "grab_id": stuck,
                "title": "Matthew Dear - Asa Breed",
                "target": { "kind": "album", "id": 9 },
                "client": "slskd",
                "queue_id": "stuck",
                "grabbed_at": stuck_at,
                "last_progress_at": null,
            }]),
        ),
        (status, body["stuck"].clone()),
        "only the open grab whose bytes have not moved for over three days is stuck",
    );
}

#[tokio::test]
async fn a_stuck_grab_raises_home_s_stuck_row_naming_its_client() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    seed_one_stuck_grab(&h).await;

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!({
                "count": 1,
                "clients": ["slskd"],
                "kinds": ["album"],
                "never_moved": true,
            }),
        ),
        (status, body["attention"]["grabs_stuck"].clone()),
        "the stuck row counts the stuck grab, names the client holding it and the library it \
         was grabbed for, and says no byte moved since its grab",
    );
}

#[tokio::test]
async fn a_stuck_grab_whose_bytes_once_moved_is_not_never_moved() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let client = h.download_client("qBittorrent").await;
    h.open_grab(
        client,
        None,
        ("Jeff Mills - Waveform Transmission", "moved-once"),
        now() - 6 * DAY,
    )
    .await;
    h.storage
        .grab_history()
        .touch_progress(client, "moved-once", now() - 4 * DAY)
        .await
        .expect("progress");

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!({
                "count": 1,
                "clients": ["qBittorrent"],
                "kinds": [],
                "never_moved": false,
            }),
        ),
        (status, body["attention"]["grabs_stuck"].clone()),
        "a grab whose bytes moved once, four days ago, is stuck but not never moved, and \
         an untargeted grab names no library",
    );
}

async fn seed_music_artist(h: &Harness) -> i64 {
    let storage = &h.storage;
    let placement = Placement::on_seeded_profile(storage, MediaType::Music, "/data/music").await;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    let artist = storage
        .artists()
        .create(&test_util::new_artist("Pink Floyd", placement, metadata))
        .await
        .expect("artist");
    artist.id
}

// A music library: one artist with three monitored, released albums. "Animals"
// has two tracks and no file, and its last search found nothing; "Meddle" has
// two tracks and one file; "Wish You Were Here" has its one track filed.
// Returns the album ids in that order.
async fn seed_music_library(h: &Harness) -> [i64; 3] {
    use cider_core::ReleaseType;
    use cider_storage::{ActivitySubject, NewAlbum, NewTrack, TargetSearchOutcome};
    let storage = &h.storage;
    let artist = seed_music_artist(h).await;
    let mut ids = [0; 3];
    for (slot, (title, tracks, filed)) in [
        ("Animals", 2, 0),
        ("Meddle", 2, 1),
        ("Wish You Were Here", 1, 1),
    ]
    .into_iter()
    .enumerate()
    {
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: Timestamp::from_second(1).ok(),
                monitored: true,
            })
            .await
            .expect("album");
        for number in 1..=tracks {
            let track = storage
                .tracks()
                .create(&NewTrack {
                    album_id: album.id,
                    mb_id: None,
                    disc_number: 1,
                    track_number: number,
                    title: format!("{title} {number}"),
                    duration_ms: None,
                })
                .await
                .expect("track");
            if number <= filed {
                storage
                    .track_files()
                    .insert(&NewTrackFile {
                        track_id: track.id,
                        path: format!("/data/music/Pink Floyd/{title}/{number:02}.flac"),
                        size_bytes: 1,
                        quality: None,
                        parsed: None,
                        imported_at: Timestamp::from_second(1).expect("time"),
                        grab_id: None,
                    })
                    .await
                    .expect("track file");
            }
        }
        ids[slot] = album.id;
    }
    let outcomes = [
        (ids[0], TargetSearchOutcome::NoResults),
        (
            ids[1],
            TargetSearchOutcome::Grabbed {
                candidates: 1,
                release_title: "Pink Floyd - Meddle".to_owned(),
            },
        ),
    ];
    for (album, outcome) in outcomes {
        storage
            .activity_events()
            .record_search_outcome(
                ActivitySubject::Album(album),
                &outcome.into(),
                Timestamp::now(),
            )
            .await
            .expect("search outcome");
    }
    ids
}

impl Harness {
    async fn ended_grab(
        &self,
        target: Option<GrabTarget>,
        handle: &str,
        status: GrabStatus,
        ended_at: i64,
    ) -> i64 {
        if let Some(target) = target {
            seed_title(&self.storage, target).await;
        }
        let id = self
            .storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(handle.to_owned()),
                media_target: target,
                ..test_util::new_grab(
                    &format!("rid-{handle}"),
                    &format!("Release.{handle}"),
                    ended_at - DAY,
                )
            })
            .await
            .expect("grab")
            .id;
        self.storage
            .grab_history()
            .mark_status(id, status, ended_at)
            .await
            .expect("end the grab");
        id
    }
}

#[tokio::test]
async fn the_music_library_raises_its_missing_and_got_nothing_rows() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let [animals, meddle, _complete] = seed_music_library(&h).await;
    let album = |id| {
        Some(GrabTarget {
            kind: GrabTargetKind::Album,
            id,
        })
    };
    h.ended_grab(
        album(animals),
        "failed-recent",
        GrabStatus::Failed,
        now() - DAY,
    )
    .await;
    h.ended_grab(
        album(meddle),
        "imported-recent",
        GrabStatus::Imported,
        now() - 2 * DAY,
    )
    .await;
    h.ended_grab(
        album(animals),
        "failed-old",
        GrabStatus::Failed,
        now() - 40 * DAY,
    )
    .await;
    h.ended_grab(
        album(animals),
        "failed-days-ago",
        GrabStatus::Failed,
        now() - 3 * DAY,
    )
    .await;

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (StatusCode::OK, json!({ "count": 2 }), json!({ "count": 1 }),),
        (
            status,
            body["attention"]["albums_missing"].clone(),
            body["attention"]["titles_got_nothing"].clone(),
        ),
        "two albums miss a track, and one album's two failed grabs brought it nothing",
    );
}

#[tokio::test]
async fn home_counts_the_titles_on_disk_and_says_when_it_knows_others() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    seed_missing_movie(&h, "/movies").await;
    seed_title(
        &h.storage,
        GrabTarget {
            kind: GrabTargetKind::Series,
            id: 1,
        },
    )
    .await;
    let library = async || h.get("/api/home", Some(&bearer)).await.1["library"].clone();
    let nothing_on_disk = library().await;

    h.storage
        .movie_files()
        .insert(&NewMovieFile {
            movie_id: 1,
            path: "/movies/Heat (1995)/Heat.mkv".to_owned(),
            size_bytes: 1,
            quality: QualityTier::WebDl1080p,
            added_at: Timestamp::from_second(1).expect("time"),
            grab_id: None,
        })
        .await
        .expect("movie file");
    seed_music_library(&h).await;

    assert_eq!(
        (
            json!({
                "movies": 0, "series": 0, "artists": 0, "albums": 0,
                "has_titles": true, "free_bytes": 0,
            }),
            json!({
                "movies": 1, "series": 0, "artists": 1, "albums": 2,
                "has_titles": true, "free_bytes": 0,
            }),
        ),
        (nothing_on_disk, library().await),
        "a title with no file counts in no total; of three albums the two with a file count",
    );
}

impl Harness {
    async fn indexer(&self, name: &str, enabled: bool, health: &str) {
        let indexer = self
            .storage
            .indexers()
            .create(&NewIndexer {
                auth: IndexerAuth::None,
                enabled,
                priority: 10,
                created_at: now(),
                ..test_util::new_indexer(
                    name,
                    TrackerKind::Torznab,
                    "https://indexer.example/api",
                    &[3010],
                )
            })
            .await
            .expect("indexer");
        let verdict = if health == "unhealthy" {
            ProbeVerdict::Failed {
                cause: SourceCause::Failed,
                reason: "the probe failed".to_owned(),
            }
        } else {
            ProbeVerdict::Passed { cache: None }
        };
        self.storage
            .sit_outs()
            .note_probe(&ProbeReport {
                indexer_id: indexer.id,
                probed_at: now(),
                by: Prober::Loop,
                judge: Judge::Probe,
                duration: Duration::from_secs(1),
                verdict,
            })
            .await
            .expect("health");
    }

    async fn searched(&self, at: i64, outcomes: &[IndexerSearchOutcome]) {
        let dials = outcomes
            .iter()
            .map(|outcome| SearchDial {
                outcome: *outcome,
                reason: format!("indexer said {}", outcome.kind.as_str()),
                retry_after: None,
            })
            .collect::<Vec<_>>();
        self.storage
            .sit_outs()
            .note_search(at, &dials)
            .await
            .expect("outcomes");
    }
}

#[tokio::test]
async fn an_indexer_whose_last_three_searches_failed_is_a_failing_source() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    for (name, enabled, health) in [
        ("MixtapeTorrent", true, "healthy"),
        ("The Pirate Bay", true, "healthy"),
        ("RuTracker", true, "unhealthy"),
        ("Disabled", false, "unhealthy"),
    ] {
        h.indexer(name, enabled, health).await;
    }
    let outcome = |indexer_id, kind| IndexerSearchOutcome {
        indexer_id,
        kind,
        cache: None,
        duration: Duration::from_secs(15),
    };
    let base = now() - 3 * DAY;
    let searches = [
        (
            base,
            outcome(1, SearchOutcomeKind::Answered),
            outcome(2, SearchOutcomeKind::Answered),
        ),
        (
            base + 10,
            outcome(1, SearchOutcomeKind::TimedOut),
            outcome(2, SearchOutcomeKind::Failed),
        ),
        (
            base + 20,
            outcome(1, SearchOutcomeKind::Failed),
            outcome(2, SearchOutcomeKind::TimedOut),
        ),
        (
            base + 30,
            outcome(1, SearchOutcomeKind::Unreachable),
            outcome(2, SearchOutcomeKind::Answered),
        ),
    ];
    for (at, first, second) in searches {
        h.searched(at, &[first, second]).await;
    }

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!([{
                "indexer_id": 1,
                "name": "MixtapeTorrent",
                "cause": "unreachable",
                "since": base + 30,
                "until": base + 30 + 900,
                "timeouts_in_a_row": 0,
            }]),
            json!({ "failing_sources": 2, "failing_clients": 0 }),
        ),
        (
            status,
            body["attention"]["source_sitting_out"].clone(),
            body["settings_health"].clone(),
        ),
        "an enabled indexer whose third search in a row failed, or whose probe failed, sits \
         out and counts as failing at once; Home lists it once its run is six hours old; one \
         that answered since, or is disabled, is neither",
    );
}

#[tokio::test]
async fn an_indexer_benched_for_timing_out_says_so_with_its_run() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    h.indexer("RuTracker", true, "healthy").await;
    let last = now() - 60;
    let base = last - 7 * 3_600;
    for at in [base - 20, base - 10, base, last] {
        h.searched(
            at,
            &[IndexerSearchOutcome {
                indexer_id: 1,
                kind: SearchOutcomeKind::TimedOut,
                cache: None,
                duration: Duration::from_secs(28),
            }],
        )
        .await;
    }

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!([{
                "indexer_id": 1,
                "name": "RuTracker",
                "cause": "timed_out",
                "since": base,
                "until": last + 240,
                "timeouts_in_a_row": 4,
            }]),
            json!(1),
        ),
        (
            status,
            body["attention"]["source_sitting_out"].clone(),
            body["settings_health"]["failing_sources"].clone(),
        ),
        "a source benched for timing out for six hours serves its cause and its run of \
         timeouts, and counts as failing",
    );
}

#[tokio::test]
async fn every_typed_failure_counts_toward_a_failing_source_and_a_cut_never_does() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    h.indexer("RuTracker", true, "healthy").await;
    h.indexer("slskd", true, "healthy").await;
    let base = now() - DAY;
    let searches = [
        (SearchOutcomeKind::Challenged, SearchOutcomeKind::Malformed),
        (SearchOutcomeKind::Cut, SearchOutcomeKind::Cut),
        (SearchOutcomeKind::AuthRefused, SearchOutcomeKind::Cut),
        (SearchOutcomeKind::Unreachable, SearchOutcomeKind::Cut),
    ];
    for (at, (first, second)) in (base..).step_by(10).zip(searches) {
        let outcome = |indexer_id, kind| IndexerSearchOutcome {
            indexer_id,
            kind,
            cache: None,
            duration: Duration::from_secs(2),
        };
        h.searched(at, &[outcome(1, first), outcome(2, second)])
            .await;
    }

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!([{
                "indexer_id": 1,
                "name": "RuTracker",
                "cause": "unreachable",
                "since": base + 30,
                "until": base + 30 + 900,
                "timeouts_in_a_row": 0,
            }]),
            json!(1),
        ),
        (
            status,
            body["attention"]["source_sitting_out"].clone(),
            body["settings_health"]["failing_sources"].clone(),
        ),
        "a challenge, a refused login and an unreachable host make three failed searches in a \
         row, and the run takes the newest cause; a cut search never counts as a failure",
    );
}

#[tokio::test]
async fn rate_limited_searches_never_make_a_failing_source() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    h.indexer("The Pirate Bay", true, "healthy").await;
    let base = now() - DAY;
    for at in [base, base + 10, base + 20, base + 30] {
        h.searched(
            at,
            &[IndexerSearchOutcome {
                indexer_id: 1,
                kind: SearchOutcomeKind::RateLimited,
                cache: None,
                duration: Duration::from_secs(3),
            }],
        )
        .await;
    }

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (StatusCode::OK, json!(0)),
        (status, body["settings_health"]["failing_sources"].clone()),
        "a tracker that keeps slowing cider down is waited out, not broken",
    );
}

#[tokio::test]
async fn a_source_slowed_down_is_never_listed_however_long_its_wait_holds() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let now = now();
    for (id, name, since, until) in [
        (1, "The Pirate Bay", now - 6 * 3_600, now + 600),
        (2, "RuTracker", now - 6 * 3_600 + 60, now + 600),
        (3, "Waited out", now - 7 * 3_600, now - 1),
    ] {
        h.indexer(name, true, "healthy").await;
        h.storage
            .sit_outs()
            .note_search(
                since,
                &[SearchDial {
                    outcome: IndexerSearchOutcome {
                        indexer_id: id,
                        kind: SearchOutcomeKind::RateLimited,
                        cache: None,
                        duration: Duration::from_secs(3),
                    },
                    reason: "indexer rate limited".to_owned(),
                    retry_after: Some(Duration::from_secs(
                        u64::try_from(until - since).expect("a wait"),
                    )),
                }],
            )
            .await
            .expect("throttle");
    }

    let (status, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (StatusCode::OK, json!([]), json!(0)),
        (
            status,
            body["attention"]["source_sitting_out"].clone(),
            body["settings_health"]["failing_sources"].clone(),
        ),
        "a source its site slows down is cider waiting it out, so Home lists none of \
         them, six hours old or not, and counts none as failing",
    );
}

#[tokio::test]
async fn home_and_downloads_count_the_titles_that_got_nothing() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let target = |kind, id| Some(GrabTarget { kind, id });
    for (title, handle, days) in [
        (target(GrabTargetKind::Series, 8), "series", 1),
        (target(GrabTargetKind::Album, 9), "album", 2),
        (target(GrabTargetKind::Album, 9), "album again", 3),
        (target(GrabTargetKind::Album, 10), "too long ago", 31),
        (target(GrabTargetKind::Movie, 7), "arrived since", 6),
        (None, "for no title", 1),
    ] {
        h.ended_grab(title, handle, GrabStatus::Failed, now() - days * DAY)
            .await;
    }
    h.storage
        .movie_files()
        .record_import(NewMovieImport {
            file: NewMovieFile {
                movie_id: 7,
                path: "/movies/7.mkv".to_owned(),
                size_bytes: 1,
                quality: QualityTier::WebDl1080p,
                added_at: Timestamp::from_second(now() - 4 * DAY).expect("time"),
                grab_id: None,
            },
            replaced: &[],
            is_upgrade: false,
            detail: None,
            monitors_movie: false,
            settled: &[],
        })
        .await
        .expect("the movie lands");

    let (_, home) = h.get("/api/home", Some(&bearer)).await;
    let (_, downloads) = h.get("/api/downloads", Some(&bearer)).await;

    assert_eq!(
        (json!({ "count": 2 }), json!(2)),
        (
            home["attention"]["titles_got_nothing"].clone(),
            downloads["titles_got_nothing"].clone(),
        ),
        "a title counts once whatever it tried, and not once something of it arrived",
    );
}

#[tokio::test]
async fn home_leaves_out_a_root_folder_whose_copies_were_accepted() {
    use cider_api::{HardlinkCheck, HardlinkVerdict};

    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let library = TempDir::new().expect("library dir");
    let path = library.path().to_string_lossy().into_owned();
    let root = seed_missing_movie(&h, &path).await.root;
    h.hardlinks.record(vec![HardlinkCheck {
        client: "qBittorrent".to_owned(),
        root_folder_id: root,
        root: path.clone(),
        downloads: Some("/downloads".to_owned()),
        verdict: HardlinkVerdict::Copies,
    }]);
    let (_, before) = h.get("/api/home", Some(&bearer)).await;

    let accept = h
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/root-folders/{root}/accept-copies"))
                .header("authorization", bearer.as_str())
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response")
        .status();
    let (_, after) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (
            json!([{ "root_folder_id": root, "path": path, "clients": ["qBittorrent"] }]),
            StatusCode::OK,
            json!([]),
        ),
        (
            before["attention"]["hardlinks_unavailable"].clone(),
            accept,
            after["attention"]["hardlinks_unavailable"].clone(),
        ),
        "a root folder some client copies into shows on Home until its copies are accepted",
    );
}

#[tokio::test]
async fn a_root_folder_that_disappeared_is_listed_and_a_ready_one_is_not() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let library = TempDir::new().expect("library dir");
    let gone = library.path().join("gone");
    let gone = gone.to_string_lossy();
    test_util::seed_root_folder(
        &h.storage,
        &library.path().to_string_lossy(),
        MediaType::Movies,
    )
    .await;
    let root = test_util::seed_root_folder(&h.storage, &gone, MediaType::Tv).await;

    let (_, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        json!([{
            "root_folder_id": root,
            "path": gone,
            "media_type": "tv",
            "state": "missing",
        }]),
        body["attention"]["root_folders_unusable"],
    );
}

#[tokio::test]
async fn a_scan_that_just_started_shows_no_progress_of_the_last_one() {
    use cider_api::{LibraryMediaView, MissingSetting, RootWalk, ScanRootProgress, ScanRootView};

    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let started = now();
    test_util::seed_root_folder(&h.storage, "/movies", MediaType::Movies).await;
    let folder = h.storage.root_folders().list().await.expect("list")[0].clone();
    h.storage
        .scan_run()
        .try_start(started - 60)
        .await
        .expect("start a scan");
    h.scan_live.set_roots(
        Some(started - 60),
        vec![ScanRootProgress {
            folder: folder.key(),
            view: ScanRootView {
                path: folder.path.clone(),
                media_type: LibraryMediaView::Movies,
                walk: RootWalk::Waiting {
                    waiting_for: Some(MissingSetting::for_media(MediaType::Movies)),
                },
                done: 0,
                total: Some(3),
            },
        }],
    );
    let shown = async || {
        let (_, scan) = h.get("/api/library/scan", Some(&bearer)).await;
        let (_, home) = h.get("/api/home", Some(&bearer)).await;
        (
            scan["state"].clone(),
            scan["roots"].as_array().map(Vec::len),
            home["attention"]["scan_waiting"].is_null(),
            home["attention"]["setup_gaps"].clone(),
        )
    };

    let first = shown().await;
    h.storage
        .scan_run()
        .finish(ScanEnd::Completed, started - 30, None)
        .await
        .expect("end it");
    h.storage
        .scan_run()
        .try_start(started)
        .await
        .expect("start the next");

    assert_eq!(
        [
            (
                json!("running"),
                Some(1),
                false,
                json!(["download_client", "indexer"]),
            ),
            (
                json!("running"),
                Some(0),
                true,
                json!(["tmdb_api_key", "download_client", "indexer"]),
            ),
        ],
        [first, shown().await],
        "the key the scan waits for has the scan's row alone",
    );
}

#[tokio::test]
async fn an_unmounted_root_folder_has_one_row_and_adds_no_free_space() {
    use cider_api::{HardlinkCheck, HardlinkVerdict};

    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let mount_point = TempDir::new().expect("library dir");
    let path = mount_point.path().to_string_lossy().into_owned();
    let movie = seed_missing_movie(&h, &path).await;
    h.storage
        .movie_files()
        .insert(&test_util::movie_file(
            movie.id,
            format!("{path}/Heat (1995)/Heat.mkv"),
            8_000_000_000,
            QualityTier::WebDl1080p,
            Timestamp::from_second(2).expect("time"),
        ))
        .await
        .expect("movie file");
    h.hardlinks.record(vec![HardlinkCheck {
        client: "qBittorrent".to_owned(),
        root_folder_id: movie.root,
        root: path.clone(),
        downloads: Some("/downloads".to_owned()),
        verdict: HardlinkVerdict::Copies,
    }]);

    let (_, body) = h.get("/api/home", Some(&bearer)).await;

    assert_eq!(
        (
            json!([{
                "root_folder_id": movie.root,
                "path": path,
                "media_type": "movies",
                "state": "missing",
            }]),
            json!([]),
            json!(0),
        ),
        (
            body["attention"]["root_folders_unusable"].clone(),
            body["attention"]["hardlinks_unavailable"].clone(),
            body["library"]["free_bytes"].clone(),
        ),
        "the row says what is wrong with the folder now, and the disk under its empty mount \
         point is not the library's",
    );
}
