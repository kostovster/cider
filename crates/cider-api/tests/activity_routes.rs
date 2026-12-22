#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;

use axum::http::StatusCode;
use cider_api::test_util::{seed_admin_key, send};
use cider_api::{RouterDeps, build_router};
use cider_core::{
    EpisodeHistoryKind, GrabStatus, MediaType, ProfileLanguage, QualityProfile, QualityTier,
    SeriesStatus, TvdbId,
};
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{
    GrabbedBy, NewEpisode, NewEpisodeHistory, NewGrab, NewQualityProfile, NewRootFolder, NewSeason,
    NewSeries, Storage,
};
use jiff::Timestamp;
use serde_json::Value;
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
                    allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                    preferred_order: vec![QualityTier::WebDl1080p],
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
