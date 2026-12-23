use std::collections::{BTreeSet, HashSet};
use std::time::Duration;

use cider_core::{MediaType, QualityProfile, QualityTier, SoulseekMatch};
use cider_indexers::IndexerCategory;
use cider_storage::test_util::{self, TestStorage, storage};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::album_match::{ExpectedAlbum, WantedTrack};
use crate::fixtures::{
    SLSKD_BATCHES, SLSKD_WINDOW_SEARCHES, credited, dialling_cache, folder_match,
    initiated_searches, profile, recorded_outcomes, seed_soulseek_indexer_with, settled_slskd_mock,
    slskd_finding, some_album, someone, with_soulseek,
};
use crate::orchestrator::SearchTarget;
use crate::service::{GrabRelease, SearchService, TrackRequest, release_view};

use super::folder_display_name;

// slskd 0.26.2 as the two-disc grab meets it: a search finding a copy kept
// in two disc folders that share a file name, an album folder listing that
// flattens both discs, and a batch route refusing a request naming one file
// twice.
async fn two_disc_slskd() -> MockServer {
    let server = MockServer::start().await;
    let found = serde_json::json!({"id": "search", "isComplete": true, "responses": [{
        "username": "peer", "hasFreeUploadSlot": true, "uploadSpeed": 1000, "queueLength": 0,
        "files": [
            {"filename": r"Music\Album\CD1\01 One.flac", "size": 100},
            {"filename": r"Music\Album\CD1\02 Two.flac", "size": 100},
            {"filename": r"Music\Album\CD2\01 One.flac", "size": 100},
            {"filename": r"Music\Album\CD2\02 Three.flac", "size": 100},
            {"filename": r"Music\Album\CD2\03 Four.flac", "size": 100}
        ]
    }]});
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v0/searches/.+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(found))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(r"^/api/v0/searches/.+$"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let flat = |names: &[&str]| -> serde_json::Value {
        names
            .iter()
            .map(|name| serde_json::json!({"filename": name, "size": 100}))
            .collect()
    };
    for (directory, files) in [
        (
            r"Music\Album",
            flat(&[
                "01 One.flac",
                "02 Two.flac",
                "01 One.flac",
                "02 Three.flac",
                "03 Four.flac",
            ]),
        ),
        (r"Music\Album\CD1", flat(&["01 One.flac", "02 Two.flac"])),
        (
            r"Music\Album\CD2",
            flat(&["01 One.flac", "02 Three.flac", "03 Four.flac"]),
        ),
    ] {
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .and(wiremock::matchers::body_json(
                serde_json::json!({"directory": directory}),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([{"name": directory, "files": files}])),
            )
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path(SLSKD_BATCHES))
        .and(|request: &Request| slskd_batch_files(request).is_some())
        .respond_with(|request: &Request| {
            let files = slskd_batch_files(request).unwrap_or_default();
            let distinct: BTreeSet<&String> = files.iter().collect();
            if distinct.len() < files.len() {
                ResponseTemplate::new(400)
                    .set_body_string("Two or more files in the request are repeated")
            } else {
                ResponseTemplate::new(201).set_body_json(serde_json::json!({
                    "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
                    "failures": []
                }))
            }
        })
        .mount(&server)
        .await;
    server
}

// The fields slskd's batch route reads: the peer, each file's name and size,
// and the destination.
fn slskd_batch_files(request: &Request) -> Option<Vec<String>> {
    let body: serde_json::Value = serde_json::from_slice(&request.body).ok()?;
    body["username"].as_str()?;
    body["options"]["destination"].as_str()?;
    body["files"]
        .as_array()?
        .iter()
        .map(|file| {
            file["size"].as_u64()?;
            file["filename"].as_str().map(str::to_owned)
        })
        .collect()
}

#[tokio::test]
async fn a_two_disc_soulseek_folder_the_search_found_is_grabbed_disc_by_disc() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = two_disc_slskd().await;
    seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;
    with_soulseek(&storage, &server).await;
    let music = QualityProfile {
        upgrade_allowed: false,
        ..test_util::quality_profile(
            "music",
            MediaType::Music,
            &[QualityTier::Flac],
            QualityTier::Flac,
        )
    };
    let service = SearchService::new(&storage, dialling_cache());
    let found = service
        .search_soulseek_albums(
            &some_album(),
            &ExpectedAlbum {
                track_titles: ["One", "Two", "Three", "Four"].map(str::to_owned).to_vec(),
            },
            &someone(),
            &music,
            &SearchTarget::for_library(["Album".to_owned()]),
            None,
        )
        .await
        .expect("the album leg");
    let [copy] = found.kept.as_slice() else {
        panic!("the two-disc folder is the one candidate: {:?}", found.kept);
    };
    let recorded = storage
        .soulseek_expectations()
        .get(&release_view::release_id_of_url(&copy.download_url))
        .await
        .expect("the expectation reads");

    let ack = service
        .grab(
            &GrabRelease {
                release_id: copy.release_id.clone(),
                title: copy.title.clone(),
                download_url: copy.download_url.clone(),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect("each disc is grabbed from its own folder");

    assert_eq!(
        (
            SoulseekMatch::of_folders(
                5,
                BTreeSet::from([r"Music\Album\CD1".to_owned(), r"Music\Album\CD2".to_owned()]),
            ),
            "grabbed",
            vec![
                serde_json::json!({
                    "username": "peer",
                    "files": [
                        {"filename": r"Music\Album\CD1\01 One.flac", "size": 100},
                        {"filename": r"Music\Album\CD1\02 Two.flac", "size": 100}
                    ],
                    "options": {"destination": "Album/Disc 1"}
                }),
                serde_json::json!({
                    "username": "peer",
                    "files": [
                        {"filename": r"Music\Album\CD2\01 One.flac", "size": 100},
                        {"filename": r"Music\Album\CD2\02 Three.flac", "size": 100},
                        {"filename": r"Music\Album\CD2\03 Four.flac", "size": 100}
                    ],
                    "options": {"destination": "Album/Disc 2"}
                }),
            ],
        ),
        (
            recorded,
            ack.status.as_str(),
            slskd_batch_bodies(&server).await
        ),
        "the search records both disc folders, and the grab queues each disc from its own \
             folder into its own disc folder",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_search_records_every_folder_it_matched() {
    const PEERS: [&str; 3] = ["anna", "boris", "clara"];
    let TestStorage { storage, dir: _dir } = storage().await;
    let answers = PEERS.map(|peer| {
        serde_json::json!({
            "username": peer, "hasFreeUploadSlot": true, "uploadSpeed": 1000, "queueLength": 0,
            "files": [
                {"filename": format!(r"{peer}\Some\Album\01 One.flac"), "size": 100},
                {"filename": format!(r"{peer}\Some\Album\02 Two.flac"), "size": 100}
            ]
        })
    });
    let server = slskd_finding(serde_json::json!(answers)).await;
    seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;

    let found = SearchService::new(&storage, dialling_cache())
        .search_soulseek_albums(
            &some_album(),
            &ExpectedAlbum {
                track_titles: ["One", "Two"].map(str::to_owned).to_vec(),
            },
            &someone(),
            &test_util::quality_profile(
                "music",
                MediaType::Music,
                &[QualityTier::Flac],
                QualityTier::Flac,
            ),
            &SearchTarget::for_library(["Album".to_owned()]),
            None,
        )
        .await
        .expect("the album leg");

    let mut links: Vec<String> = found
        .kept
        .into_iter()
        .map(|copy| copy.download_url)
        .collect();
    links.sort();
    let mut recorded = Vec::new();
    for link in &links {
        recorded.push(
            storage
                .soulseek_expectations()
                .get(&release_view::release_id_of_url(link))
                .await
                .expect("the expectation reads"),
        );
    }
    assert_eq!(
        PEERS
            .map(|peer| Some(folder_match(2, &format!(r"{peer}\Some\Album"))))
            .to_vec(),
        recorded,
        "each offered folder is recorded under its own link: {links:?}",
    );
    storage.close().await;
}

async fn slskd_batch_bodies(server: &MockServer) -> Vec<serde_json::Value> {
    server
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .filter(|request| request.url.path() == SLSKD_BATCHES)
        .map(|request| serde_json::from_slice(&request.body).expect("batch body is json"))
        .collect()
}

// The sequential soulseek leg must honor the aggregate
// deadline so a stall-farming peer can't inflate one album's leg without
// bound. With a tiny budget and a first indexer whose search never settles in
// time, the leg must break before starting the second — `expect(0)` on the
// second server's search endpoint proves it is never queried.
#[tokio::test]
async fn soulseek_leg_honors_the_deadline_and_skips_later_indexers() {
    use std::time::Duration;
    let TestStorage { storage, dir: _dir } = storage().await;

    // First indexer: its search response is delayed far past the budget, so
    // the clamped per-search timeout consumes the whole budget.
    let slow = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201).set_delay(Duration::from_secs(30)))
        .mount(&slow)
        .await;
    seed_soulseek_indexer_with(&storage, &slow, Vec::new()).await;

    // Second indexer: must never be queried once the budget is spent.
    let never = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&never)
        .await;
    seed_soulseek_indexer_with(&storage, &never, Vec::new()).await;

    let service = SearchService::new(&storage, dialling_cache());
    let expected = ExpectedAlbum {
        track_titles: vec!["Track 1".to_owned(), "Track 2".to_owned()],
    };

    let result = service
        .search_soulseek_albums(
            &some_album(),
            &expected,
            &someone(),
            &profile(),
            &SearchTarget::for_library(["Some Album".to_owned()]),
            Some(Duration::from_millis(100)),
        )
        .await
        .expect("soulseek leg");
    assert!(
        result.kept.is_empty(),
        "the slow indexer settled nothing in time"
    );
    // `never`'s expect(0) verifies on drop: the second indexer was skipped
    // once the budget elapsed on the first.
    storage.close().await;
}

#[derive(Debug, Clone, Copy)]
enum SoulseekLeg {
    Album,
    Track,
}

async fn soulseek_leg_records(
    leg: SoulseekLeg,
    start: ResponseTemplate,
    timeout_secs: Option<u32>,
    deadline: Option<Duration>,
) -> Vec<(String, String, Option<String>)> {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(start)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v0/searches/.+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "search",
            "isComplete": true,
            "responses": []
        })))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(r"^/api/v0/searches/.+$"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let id = seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;
    sqlx::query("UPDATE indexers SET timeout_secs = ?1 WHERE id = ?2")
        .bind(timeout_secs)
        .bind(id)
        .execute(storage.pool().write())
        .await
        .expect("the slskd row takes its request timeout");
    let service = SearchService::new(&storage, dialling_cache());
    let target = SearchTarget::for_library(["Some Album".to_owned()]);
    match leg {
        SoulseekLeg::Album => {
            service
                .search_soulseek_albums(
                    &some_album(),
                    &ExpectedAlbum {
                        track_titles: vec!["Track 1".to_owned()],
                    },
                    &someone(),
                    &profile(),
                    &target,
                    deadline,
                )
                .await
                .expect("the album leg");
        }
        SoulseekLeg::Track => {
            service
                .search_track(&TrackRequest {
                    query: "artist track 1",
                    categories: &BTreeSet::from([IndexerCategory::MusicLossless]),
                    wanted: &WantedTrack {
                        title: "Track 1".to_owned(),
                        album: "Some Album".to_owned(),
                        artist: "Artist".to_owned(),
                        credit: credited("Artist"),
                        length: None,
                    },
                    profile: &profile(),
                    target: &target,
                    judged: &HashSet::new(),
                    deadline,
                })
                .await
                .expect("the track search");
        }
    }
    let recorded = recorded_outcomes(&storage).await;
    storage.close().await;
    recorded
}

#[tokio::test]
async fn each_soulseek_leg_records_how_slskd_answered_under_its_row() {
    let mut recorded = Vec::new();
    for leg in [SoulseekLeg::Album, SoulseekLeg::Track] {
        for (start, timeout_secs, deadline) in [
            (ResponseTemplate::new(201), None, None),
            (
                ResponseTemplate::new(201).set_delay(Duration::from_secs(3)),
                Some(1),
                None,
            ),
            (
                ResponseTemplate::new(201).set_delay(Duration::from_secs(30)),
                None,
                Some(Duration::from_millis(200)),
            ),
            (ResponseTemplate::new(401), None, None),
        ] {
            recorded.push((
                format!("{leg:?}"),
                soulseek_leg_records(leg, start, timeout_secs, deadline).await,
            ));
        }
    }

    let slskd = |outcome: &str| vec![("slskd".to_owned(), outcome.to_owned(), None)];
    let expected = ["Album", "Track"]
        .into_iter()
        .flat_map(|leg| {
            ["answered", "timed_out", "cut", "auth_refused"]
                .map(|outcome| (leg.to_owned(), slskd(outcome)))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        expected, recorded,
        "the album leg and the track search's Soulseek leg each record one outcome under \
             slskd's row: an answer, its own request timing out, the caller's deadline cutting \
             it, and a refused key",
    );
}

#[tokio::test]
async fn the_other_peers_copies_are_offered_beside_a_peer_with_a_control_character_in_its_path() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let peer = |username: &str, folder: &str| {
        serde_json::json!({
            "username": username, "hasFreeUploadSlot": true, "uploadSpeed": 1000,
            "queueLength": 0,
            "files": [
                {"filename": format!(r"{folder}\01 One.flac"), "size": 100},
                {"filename": format!(r"{folder}\02 Two.flac"), "size": 100}
            ]
        })
    };
    let server = slskd_finding(serde_json::json!([
        peer("odd", "\0\\Some\\Album"),
        peer("plain", r"Some\Album"),
    ]))
    .await;
    seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;

    let found = SearchService::new(&storage, dialling_cache())
        .search_soulseek_albums(
            &some_album(),
            &ExpectedAlbum {
                track_titles: ["One", "Two"].map(str::to_owned).to_vec(),
            },
            &someone(),
            &test_util::quality_profile(
                "music",
                MediaType::Music,
                &[QualityTier::Flac],
                QualityTier::Flac,
            ),
            &SearchTarget::for_library(["Album".to_owned()]),
            None,
        )
        .await
        .map(|found| {
            found
                .kept
                .iter()
                .map(|copy| copy.download_url.clone())
                .collect::<Vec<_>>()
        });

    assert!(
        found
            .as_ref()
            .is_ok_and(|links| *links == ["slsk://plain/Some%5CAlbum"]),
        "the plain peer's folder is the one copy offered: {found:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_folder_offered_beside_an_extra_file_with_a_control_character_can_be_grabbed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let names = ["01 One.flac", "02 Two.flac", "03 Bonus\n.flac"];
    let files = |folder: &str| {
        names
            .map(|name| serde_json::json!({"filename": format!("{folder}{name}"), "size": 100}))
            .to_vec()
    };
    let server = slskd_finding(serde_json::json!([{
        "username": "peer", "hasFreeUploadSlot": true, "uploadSpeed": 1000,
        "queueLength": 0, "files": files(r"Some\Album\")
    }]))
    .await;
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"name": r"Some\Album", "files": files("")}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(SLSKD_BATCHES))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
            "failures": []
        })))
        .mount(&server)
        .await;
    seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;
    with_soulseek(&storage, &server).await;
    let service = SearchService::new(&storage, dialling_cache());

    let offered = service
        .search_soulseek_albums(
            &some_album(),
            &ExpectedAlbum {
                track_titles: ["One", "Two"].map(str::to_owned).to_vec(),
            },
            &someone(),
            &test_util::quality_profile(
                "music",
                MediaType::Music,
                &[QualityTier::Flac],
                QualityTier::Flac,
            ),
            &SearchTarget::for_library(["Album".to_owned()]),
            None,
        )
        .await
        .expect("the search succeeds")
        .kept
        .into_iter()
        .next()
        .expect("the folder is offered on its two other files");
    let grabbed = service
        .grab(
            &GrabRelease {
                release_id: offered.release_id,
                title: offered.title,
                download_url: offered.download_url,
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await;

    assert!(
        grabbed.is_ok(),
        "the offered folder can be grabbed: {grabbed:?}",
    );
    storage.close().await;
}

// slskd search-rate budget (30 searches per 220 s window)
// must hold across albums, not per call: once a window's searches are spent,
// the next album's search waits for the window instead of starting afresh.
#[tokio::test]
async fn soulseek_leg_shares_one_search_rate_window_across_albums() {
    use std::time::Duration;
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = settled_slskd_mock().await;
    seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;
    let cache = dialling_cache();
    let expected = ExpectedAlbum {
        track_titles: vec!["Track 1".to_owned()],
    };
    let target = SearchTarget::for_library(["Some Album".to_owned()]);

    for _ in 0..SLSKD_WINDOW_SEARCHES {
        SearchService::new(&storage, cache.clone())
            .search_soulseek_albums(
                &some_album(),
                &expected,
                &someone(),
                &profile(),
                &target,
                None,
            )
            .await
            .expect("soulseek leg");
    }
    assert_eq!(
        SLSKD_WINDOW_SEARCHES,
        initiated_searches(&server).await,
        "every search inside the window starts",
    );

    SearchService::new(&storage, cache.clone())
        .search_soulseek_albums(
            &some_album(),
            &expected,
            &someone(),
            &profile(),
            &target,
            Some(Duration::from_millis(500)),
        )
        .await
        .expect("soulseek leg");
    assert_eq!(
        SLSKD_WINDOW_SEARCHES,
        initiated_searches(&server).await,
        "a search past the window's budget waits for the window instead of starting",
    );
    storage.close().await;
}

#[test]
fn folder_display_name_is_the_basename_across_separators() {
    assert_eq!("Album", folder_display_name(r"Music\Artist\Album"));
    assert_eq!("Album", folder_display_name("Music/Artist/Album/"));
    assert_eq!("Album", folder_display_name("Album"));
    assert_eq!("Album", folder_display_name(r"Mixed/Sep\Album\"));
}
