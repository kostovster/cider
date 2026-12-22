#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;

use axum::http::StatusCode;
use cider_api::test_util::{seed_admin_key, send};
use cider_api::{RouterDeps, build_router};
use cider_core::{
    EpisodeHistoryKind, GrabStatus, GrabTargetKind, MediaType, ProfileLanguage, QualityProfile,
    QualityTier, ReleaseType, SeriesStatus, TvdbId,
};
use cider_storage::test_util::{self, Placement, TestStorage, storage};
use cider_storage::{
    GrabTarget, GrabbedBy, NewAlbum, NewEpisode, NewEpisodeFile, NewEpisodeHistory,
    NewEpisodeImport, NewGrab, NewMovie, NewMovieFile, NewMovieImport, NewQualityProfile,
    NewRootFolder, NewSeason, NewSeries, NewTrack, NewTrackFile, Storage,
};
use jiff::Timestamp;
use serde_json::{Value, json};
use tempfile::TempDir;

struct Harness {
    router: axum::Router,
    storage: Storage,
    _dir: TempDir,
}

async fn harness() -> Harness {
    let TestStorage { storage, dir } = storage().await;
    let (router, _token) = build_router(RouterDeps::for_tests(storage.clone()));
    Harness {
        router,
        storage,
        _dir: dir,
    }
}

impl Harness {
    async fn admin_bearer(&self) -> String {
        format!("Bearer {}", seed_admin_key(&self.storage).await)
    }

    async fn grab(&self, release: &str, at: i64) {
        self.storage
            .grab_history()
            .insert(&NewGrab {
                release_id: format!("rid-{release}"),
                title: release.to_owned(),
                indexer: None,
                download_client: 1,
                external_id: None,
                target: None,
                media_target: None,
                by: GrabbedBy::Cider,
                status: GrabStatus::Grabbed,
                grabbed_at: at,
            })
            .await
            .expect("grab");
    }

    async fn season_four(&self, episodes: &[(u16, Option<&str>)]) -> Vec<i64> {
        let at = |secs: i64| Timestamp::from_second(secs).expect("time");
        let root = self
            .storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/library/tv".to_owned(),
                media_type: MediaType::Tv,
                created_at: at(1),
            })
            .await
            .expect("root folder");
        let profile = self
            .storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: "Tv".to_owned(),
                    media_type: MediaType::Tv,
                    allowed: BTreeSet::from([QualityTier::WebDl1080p, QualityTier::WebDl720p]),
                    preferred_order: vec![QualityTier::WebDl1080p, QualityTier::WebDl720p],
                    upgrade_allowed: true,
                    cutoff: QualityTier::WebDl1080p,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("quality profile");
        let series = self
            .storage
            .series()
            .create(&NewSeries {
                tvdb_id: TvdbId::try_from(1_u32).expect("tvdb id"),
                tmdb_id: None,
                imdb_id: None,
                title: "Tulsa King".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(2022),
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
        let season = self
            .storage
            .seasons()
            .create(&NewSeason {
                series_id: series.id,
                number: 4,
                monitored: true,
            })
            .await
            .expect("season");
        let mut ids = Vec::new();
        for (number, title) in episodes {
            let episode = self
                .storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series.id,
                    season_id: season.id,
                    number: *number,
                    absolute_number: None,
                    title: title.map(str::to_owned),
                    aired_at: Some(at(100)),
                    monitored: true,
                })
                .await
                .expect("episode");
            ids.push(episode.id);
        }
        ids
    }

    async fn episode_imported(&self, episode_id: i64, at: i64) {
        self.storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Imported,
                release_title: None,
                quality: None,
                error: None,
                grab_id: None,
                created_at: Timestamp::from_second(at).expect("time"),
            })
            .await
            .expect("episode history");
    }

    async fn get(&self, uri: &str, bearer: Option<&str>) -> (StatusCode, Value) {
        let headers: Vec<_> = bearer
            .map(|bearer| ("authorization", bearer.to_owned()))
            .into_iter()
            .collect();
        send(&self.router, "GET", uri, &headers, None).await
    }
}

fn titles(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["title"].as_str().expect("title").to_owned())
        .collect()
}

#[tokio::test]
async fn activity_lists_entries_newest_first_with_every_key_present() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    h.grab("Older.Release", 1_000).await;
    h.grab("Newer.Release", 2_000).await;

    let (status, body) = h.get("/api/activity", Some(&bearer)).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(vec!["Newer.Release", "Older.Release"], titles(&body));
    assert_eq!(Value::Null, body["nextCursor"]);
    let entry = &body["items"][0];
    assert_eq!("grabbed", entry["kind"]);
    assert_eq!("1970-01-01T00:33:20+00:00", entry["at"]);
    assert_eq!("Newer.Release", entry["release"]);
    assert_eq!(1, entry["count"]);
    assert!(entry["key"].is_string());
    for key in [
        "mediaType",
        "titleId",
        "episodeId",
        "artist",
        "seasonNumber",
        "episodeNumber",
        "episodeTitle",
        "reason",
    ] {
        assert_eq!(
            Some(&Value::Null),
            entry.get(key),
            "{key} is present and null on an untargeted grab"
        );
    }
}

#[tokio::test]
async fn a_single_episode_entry_names_its_episode() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    let episodes = h
        .season_four(&[
            (1, Some("Pilot")),
            (2, Some("Second")),
            (4, Some("Square One")),
            (7, Some("")),
            (8, None),
        ])
        .await;
    h.episode_imported(episodes[0], 100).await;
    h.episode_imported(episodes[1], 100).await;
    h.episode_imported(episodes[2], 400).await;
    h.episode_imported(episodes[3], 300).await;
    h.episode_imported(episodes[4], 200).await;

    let (status, body) = h.get("/api/activity", Some(&bearer)).await;
    assert_eq!(StatusCode::OK, status, "the unfiltered page is served");
    let entries: Vec<(Value, Value, Value)> = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|entry| {
            (
                entry["episodeNumber"].clone(),
                entry["count"].clone(),
                entry["episodeTitle"].clone(),
            )
        })
        .collect();
    assert_eq!(
        vec![
            (Value::from(4), Value::from(1), Value::from("Square One")),
            (Value::from(7), Value::from(1), Value::Null),
            (Value::from(8), Value::from(1), Value::Null),
            (Value::Null, Value::from(2), Value::Null),
        ],
        entries,
        "one episode carries its title; an empty or missing title and a group carry none"
    );
}

#[tokio::test]
async fn a_cursor_pages_to_the_end() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    for at in 1..=5 {
        h.grab(&format!("Release.{at}"), 100).await;
    }

    let mut seen = Vec::new();
    let mut uri = "/api/activity?limit=2".to_owned();
    loop {
        let (status, body) = h.get(&uri, Some(&bearer)).await;
        assert_eq!(StatusCode::OK, status);
        seen.extend(titles(&body));
        match body["nextCursor"].as_str() {
            Some(cursor) => uri = format!("/api/activity?limit=2&cursor={cursor}"),
            None => break,
        }
    }
    assert_eq!(
        vec![
            "Release.5",
            "Release.4",
            "Release.3",
            "Release.2",
            "Release.1"
        ],
        seen
    );
}

#[tokio::test]
async fn the_page_size_is_clamped() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    for at in 1..=55 {
        h.grab(&format!("Release.{at}"), at).await;
    }

    let (status, body) = h.get("/api/activity?limit=0", Some(&bearer)).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(1, titles(&body).len());

    let (status, body) = h.get("/api/activity?limit=500", Some(&bearer)).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(50, titles(&body).len());
    assert!(body["nextCursor"].is_string());

    let (status, body) = h.get("/api/activity", Some(&bearer)).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(25, titles(&body).len(), "the default page is 25");
}

#[tokio::test]
async fn a_malformed_cursor_is_400() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    for cursor in ["abc", "1.2", "1.2.3.4", "1.9.3", "1.x.3", ""] {
        let (status, body) = h
            .get(&format!("/api/activity?cursor={cursor}"), Some(&bearer))
            .await;
        assert_eq!(StatusCode::BAD_REQUEST, status, "cursor {cursor:?}");
        assert_eq!("bad_request", body["code"], "cursor {cursor:?}");
    }
    let (status, body) = h.get("/api/activity?cursor=echo-me", Some(&bearer)).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert!(
        !body.to_string().contains("echo-me"),
        "the 400 does not echo the cursor: {body}"
    );
}

#[tokio::test]
async fn a_media_or_kind_the_timeline_does_not_serve_is_400() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    for query in [
        "media=episode",
        "media=",
        "kind=remonitored",
        "kind=search_outcome",
        "kind=requested",
        "kind=imported,requested",
        "kind=",
    ] {
        let (status, body) = h
            .get(&format!("/api/activity?{query}"), Some(&bearer))
            .await;
        assert_eq!(StatusCode::BAD_REQUEST, status, "{query}");
        assert_eq!("bad_request", body["code"], "{query}");
    }
    for query in ["media=echo-me", "kind=echo-me"] {
        let (status, body) = h
            .get(&format!("/api/activity?{query}"), Some(&bearer))
            .await;
        assert_eq!(StatusCode::BAD_REQUEST, status, "{query}");
        assert!(
            !body.to_string().contains("echo-me"),
            "the 400 does not echo the filter: {body}"
        );
    }
}

#[tokio::test]
async fn media_and_kind_filters_narrow_the_page() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    h.grab("Untargeted.Release", 10).await;

    let (status, body) = h.get("/api/activity?kind=grabbed", Some(&bearer)).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(vec!["Untargeted.Release"], titles(&body));

    let (status, body) = h.get("/api/activity?kind=imported", Some(&bearer)).await;
    assert_eq!(StatusCode::OK, status);
    assert!(titles(&body).is_empty());

    let (status, body) = h.get("/api/activity?media=album", Some(&bearer)).await;
    assert_eq!(StatusCode::OK, status);
    assert!(titles(&body).is_empty(), "an untargeted grab has no media");

    let (status, body) = h
        .get("/api/activity?kind=imported,grabbed", Some(&bearer))
        .await;
    assert_eq!(
        StatusCode::OK,
        status,
        "a comma-separated kind list is accepted"
    );
    assert_eq!(
        vec!["Untargeted.Release"],
        titles(&body),
        "a comma-separated kind list keeps entries of any listed kind"
    );
}

const DAY: i64 = 86_400;
// 2026-11-10 12:00 UTC, the same day in every zone from 12 hours west to 11 east.
const NOON: i64 = 1_794_312_000;

const fn target(kind: GrabTargetKind, id: i64) -> GrabTarget {
    GrabTarget { kind, id }
}

impl Harness {
    async fn failed(&self, target: GrabTarget, release: &str, reason: &str, at: i64) {
        let id = self
            .storage
            .grab_history()
            .insert(&NewGrab {
                media_target: Some(target),
                ..test_util::new_grab(&format!("rid-{release}"), release, 1)
            })
            .await
            .expect("grab")
            .id;
        self.storage
            .grab_history()
            .fail_by_id(id, reason, at)
            .await
            .expect("the grab fails");
    }

    // A monitored movie out at home since second 1, under a profile that upgrades to 4K.
    async fn monitored_movie(&self, title: &str) -> i64 {
        let placement = Placement::seed(
            &self.storage,
            &format!("/library/movies/{title}"),
            test_util::quality_profile(
                title,
                MediaType::Movies,
                &[QualityTier::WebDl2160p, QualityTier::WebDl1080p],
                QualityTier::WebDl2160p,
            ),
        )
        .await;
        let tmdb = u32::try_from(placement.root_folder_id).expect("id");
        self.storage
            .movies()
            .create(&NewMovie {
                digital_release_at: Some(at(1)),
                ..test_util::new_movie(tmdb, title, placement)
            })
            .await
            .expect("movie")
            .id
    }

    // A movie's file of `quality`, landed at `landed_at` with its history row.
    async fn movie_lands(&self, movie_id: i64, quality: QualityTier, landed_at: i64) {
        self.storage
            .movie_files()
            .record_import(NewMovieImport {
                file: NewMovieFile {
                    movie_id,
                    path: format!("/library/movies/{movie_id}-{landed_at}.mkv"),
                    size_bytes: 1,
                    quality,
                    added_at: at(landed_at),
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
    }

    // A monitored, released album "Animals" by Pink Floyd with two tracks and no file.
    async fn monitored_album(&self) -> (i64, Vec<i64>) {
        let placement =
            Placement::on_seeded_profile(&self.storage, MediaType::Music, "/library/music").await;
        let metadata = self
            .storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")[0]
            .id;
        let artist = self
            .storage
            .artists()
            .create(&test_util::new_artist("Pink Floyd", placement, metadata))
            .await
            .expect("artist");
        let album = self
            .storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: None,
                title: "Animals".to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(1)),
                monitored: true,
            })
            .await
            .expect("album");
        let mut tracks = Vec::new();
        for number in 1..=2 {
            tracks.push(
                self.storage
                    .tracks()
                    .create(&NewTrack {
                        album_id: album.id,
                        mb_id: None,
                        disc_number: 1,
                        track_number: number,
                        title: format!("Track {number}"),
                        duration_ms: None,
                    })
                    .await
                    .expect("track")
                    .id,
            );
        }
        (album.id, tracks)
    }

    async fn days(&self, query: &str, bearer: &str) -> Value {
        let (status, body) = self
            .get(&format!("/api/activity/days{query}"), Some(bearer))
            .await;
        assert_eq!(StatusCode::OK, status, "{body}");
        body
    }
}

fn at(secs: i64) -> Timestamp {
    Timestamp::from_second(secs).expect("time")
}

fn outcomes(body: &Value) -> Vec<(String, String)> {
    let text = |value: &Value| value.as_str().expect("text").to_owned();
    body["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| (text(&item["title"]), text(&item["outcome"])))
        .collect()
}

#[tokio::test]
async fn days_serve_every_outcome_with_every_key() {
    let h = harness().await;
    let (album, tracks) = h.monitored_album().await;
    let animals = target(GrabTargetKind::Album, album);
    h.failed(animals, "a", "stalled: no progress", NOON - 60)
        .await;
    h.storage
        .track_files()
        .record_landed(
            &[NewTrackFile {
                track_id: tracks[0],
                path: "/library/music/1.flac".to_owned(),
                size_bytes: 1,
                quality: None,
                parsed: None,
                imported_at: at(NOON),
                grab_id: None,
            }],
            None,
        )
        .await
        .expect("the track lands");
    h.failed(animals, "b", "no file transferred", NOON - DAY)
        .await;
    h.failed(animals, "c", "stalled: no progress", NOON - DAY - 1)
        .await;

    let bearer = h.admin_bearer().await;
    let body = h.days("", &bearer).await;

    let row = |key: &str, day: &str, rest: Value| {
        let mut row = json!({
            "key": key,
            "day": day,
            "mediaType": "album",
            "titleId": album,
            "title": "Animals",
            "artist": "Pink Floyd",
            "episodeId": null,
            "seasonNumber": null,
            "episodeNumber": null,
            "episodeTitle": null,
        });
        row.as_object_mut()
            .expect("an object")
            .extend(rest.as_object().expect("an object").clone());
        row
    };
    assert_eq!(
        json!({
            "items": [
                row(
                    &format!("{NOON}.3.{album}"),
                    "2026-11-10",
                    json!({ "outcome": "imported", "count": 1, "copies": 1, "reasons": [] }),
                ),
                row(
                    &format!("{}.3.{album}", NOON - DAY),
                    "2026-11-09",
                    json!({
                        "outcome": "arrived_later",
                        "count": 0,
                        "copies": 2,
                        "reasons": [
                            { "reason": "no file transferred", "copies": 1 },
                            { "reason": "stalled: no progress", "copies": 1 },
                        ],
                    }),
                ),
            ],
            "nextCursor": null,
        }),
        body,
    );
}

#[tokio::test]
async fn a_wanted_title_is_looking_and_an_unmonitored_one_got_nothing() {
    let h = harness().await;
    let movie = h.monitored_movie("Furiosa").await;
    h.season_four(&[(1, None)]).await;
    let (album, _) = h.monitored_album().await;
    for (minutes, wanted) in (0..).zip([
        target(GrabTargetKind::Movie, movie),
        target(GrabTargetKind::Series, 1),
        target(GrabTargetKind::Album, album),
    ]) {
        h.failed(
            wanted,
            &format!("wanted {minutes}"),
            "stalled",
            NOON - 60 * minutes,
        )
        .await;
        let unwanted = target(wanted.kind, 900);
        test_util::seed_title(&h.storage, unwanted).await;
        h.failed(
            unwanted,
            &format!("unwanted {minutes}"),
            "stalled",
            NOON - 600 - 60 * minutes,
        )
        .await;
    }

    let row = |title: &str, outcome: &str| (title.to_owned(), outcome.to_owned());
    let every = vec![
        row("Furiosa", "looking"),
        row("Tulsa King", "looking"),
        row("Animals", "looking"),
        row("Seeded movie 900", "got_nothing"),
        row("Seeded series 900", "got_nothing"),
        row("Seeded album 900", "got_nothing"),
    ];
    let bearer = h.admin_bearer().await;
    assert_eq!(every, outcomes(&h.days("", &bearer).await));
    assert_eq!(every, outcomes(&h.days("?show=failed", &bearer).await));
    assert_eq!(
        Vec::<(String, String)>::new(),
        outcomes(&h.days("?show=imported", &bearer).await),
    );
}

#[tokio::test]
async fn a_held_movie_seeking_a_better_copy_is_looking() {
    let h = harness().await;
    let below = h.monitored_movie("Below").await;
    let reached = h.monitored_movie("Reached").await;
    for (movie, quality, minutes) in [
        (below, QualityTier::WebDl1080p, 0),
        (reached, QualityTier::WebDl2160p, 1),
    ] {
        h.movie_lands(movie, quality, NOON - 5 * DAY).await;
        h.failed(
            target(GrabTargetKind::Movie, movie),
            &format!("copy {movie}"),
            "stalled",
            NOON - 60 * minutes,
        )
        .await;
    }

    assert_eq!(
        vec![
            ("Below".to_owned(), "looking".to_owned()),
            ("Reached".to_owned(), "got_nothing".to_owned()),
        ],
        outcomes(&h.days("?show=failed", &h.admin_bearer().await).await),
    );
}

#[tokio::test]
async fn a_series_whose_failures_hold_its_better_copy_back_is_looking() {
    let h = harness().await;
    let episode = h.season_four(&[(1, None)]).await[0];
    h.storage
        .episode_files()
        .record_import(&NewEpisodeImport {
            file: NewEpisodeFile {
                path: "/library/tv/1.mkv".to_owned(),
                size_bytes: 1,
                quality: Some(QualityTier::WebDl720p),
                parsed: None,
                imported_at: at(NOON - 5 * DAY),
                grab_id: None,
            },
            episode_ids: &[episode],
            upgraded_episode_ids: &BTreeSet::new(),
            superseded: &[],
            unlinked: &[],
            monitors_landed: false,
            settled: &[],
        })
        .await
        .expect("the episode lands");
    let failed_at = Timestamp::now().as_second();
    h.failed(
        target(GrabTargetKind::Series, 1),
        "better",
        "stalled",
        failed_at,
    )
    .await;
    h.storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id: episode,
            kind: EpisodeHistoryKind::Failed,
            release_title: None,
            quality: None,
            error: Some("stalled".to_owned()),
            grab_id: None,
            created_at: at(failed_at),
        })
        .await
        .expect("the failure is recorded");

    assert_eq!(
        vec![("Tulsa King".to_owned(), "looking".to_owned())],
        outcomes(&h.days("?show=failed", &h.admin_bearer().await).await),
    );
}

#[tokio::test]
async fn an_unknown_show_or_cursor_is_400() {
    let h = harness().await;
    let bearer = h.admin_bearer().await;
    for query in ["show=echo-me", "show=", "cursor=echo-me", "cursor=1.9.3"] {
        let (status, body) = h
            .get(&format!("/api/activity/days?{query}"), Some(&bearer))
            .await;
        assert_eq!(StatusCode::BAD_REQUEST, status, "{query}");
        assert!(!body.to_string().contains("echo-me"), "{body}");
    }
}
