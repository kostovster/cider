#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of them, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
pub mod daemon;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{COOKIE, SET_COOKIE};
use serde_json::{Value, json};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use cider_common::auth::password::hash_password;
use cider_core::{
    DownloadClientKind, MediaType, RequestTarget, Role, SeasonPartial, TrackerKind, TvdbId,
};
use cider_storage::test_util::{new_download_client, new_indexer, seed_root_folder};
use cider_storage::{NewRequest, Storage, UserUpdate};
use cider_test_support::Harness;
use cider_test_support::mocks::{FIXTURE_TMDB_ID, QBIT_INFO_HASH, newznab_mock, tmdb_mock};

const PEPPER: &str = "e2e-request-portal-pepper";
const TORRENTS_DELETE_PATH: &str = "/api/v2/torrents/delete";
const WAIT: Duration = Duration::from_secs(20);
const PROBE: Duration = Duration::from_millis(100);
const PASSWORD: &str = "household-password";
const SERIES_TVDB_ID: u32 = 81_189;
const SERIES_TMDB_ID: u32 = 1396;
const REFUSAL: &str = "this title is not open to request (held, downloading or already requested)";

#[tokio::test]
async fn real_binary_refuses_an_ask_the_portal_would_not_offer_and_takes_one_it_would() {
    let tmdb = tmdb_mock().await;
    mount_series(&tmdb).await;

    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let db_path = builder.db_path().to_path_buf();
    {
        cider_storage::test_util::seed_at(&db_path);
        let storage = Storage::open(&db_path).await.expect("open seed db");
        boot_inputs::seed_boot_inputs(&storage, &db_path, PEPPER, &boot_inputs::tmdb_only()).await;
        seed_household(&storage).await;
        storage.close().await;
    }
    let mut harness = builder
        .config(&format!(
            "[metadata.tmdb]\nbase_url = \"{uri}/3/\"\nimage_base_url = \"{uri}/img/\"\n",
            uri = tmdb.uri(),
        ))
        .spawn()
        .await
        .expect("ciderd boots and serves health");
    let portal = Portal::sign_in(&harness, "sam").await;

    // Another member asked for season 1, so the series reads requested and the
    // portal offers it no Request button: an ask for season 2 is refused.
    let (status, body) = portal
        .post(
            "/api/request/series",
            &json!({ "tvdb_id": SERIES_TVDB_ID, "season_partial": [2] }),
        )
        .await;
    assert_eq!(
        (StatusCode::CONFLICT, json!(REFUSAL), json!([])),
        (status, body["message"].clone(), portal.my_requests().await),
        "the refused ask writes no row: {body}",
    );

    let (status, body) = portal
        .post(
            "/api/request/movies",
            &json!({ "tmdb_id": FIXTURE_TMDB_ID }),
        )
        .await;
    assert_eq!(
        StatusCode::CREATED,
        status,
        "a missing movie is open: {body}"
    );
    let mine = portal.my_requests().await;
    assert_eq!(
        (json!(FIXTURE_TMDB_ID), json!("pending")),
        (mine[0]["tmdb_id"].clone(), mine[0]["status"].clone()),
        "the admitted ask is the one row: {mine}",
    );
    assert_eq!(1, mine.as_array().map_or(0, Vec::len));

    harness.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn real_binary_takes_a_request_back_while_its_movie_downloads() {
    let tmdb = tmdb_mock().await;
    let indexer = newznab_mock(&format!("magnet:?xt=urn:btih:{QBIT_INFO_HASH}")).await;
    let qbit = downloading_qbittorrent().await;
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let db_path = builder.db_path().to_path_buf();
    let library_root = builder.dir().join("library");
    std::fs::create_dir_all(&library_root).expect("mkdir library root");
    {
        cider_storage::test_util::seed_at(&db_path);
        let storage = Storage::open(&db_path).await.expect("open seed db");
        boot_inputs::seed_boot_inputs(&storage, &db_path, PEPPER, &boot_inputs::tmdb_only()).await;
        boot_inputs::allow_private_egress(&storage, 1, |_row| {}).await;
        seed_acquisition(&storage, &library_root, &indexer.uri(), &qbit.uri()).await;
        seed_trusted_member(&storage).await;
        storage.close().await;
    }
    let mut harness = builder
        .config(&format!(
            "[metadata.tmdb]\nbase_url = \"{uri}/3/\"\nimage_base_url = \"{uri}/img/\"\n",
            uri = tmdb.uri(),
        ))
        .spawn()
        .await
        .expect("ciderd boots and serves health");
    let portal = Portal::sign_in(&harness, "sam").await;
    let ask = json!({ "tmdb_id": FIXTURE_TMDB_ID });

    let (status, body) = portal.post("/api/request/movies", &ask).await;
    assert_eq!(
        (StatusCode::CREATED, json!("approved"), json!("cancel")),
        (status, body["status"].clone(), body["action"].clone()),
        "a trusted member's ask is approved at once and can be taken back: {body}",
    );
    daemon::eventually(WAIT, PROBE, async || {
        let mine = portal.my_requests().await;
        if mine[0]["progress"]["kind"] == "downloading" {
            Ok(())
        } else {
            Err(format!("the movie does not download: {mine}"))
        }
    })
    .await;

    let id = body["id"].as_i64().expect("the request's id");
    assert_eq!(StatusCode::NO_CONTENT, portal.take_back(id).await);

    let (_status, card) = portal
        .get(&format!("/api/request/browse/movies/{FIXTURE_TMDB_ID}"))
        .await;
    assert_eq!(
        (json!([]), json!("missing"), json!(true)),
        (
            portal.my_requests().await,
            card["state"].clone(),
            card["requestable"].clone(),
        ),
        "the title the request added left the library with it: {card}",
    );
    daemon::eventually(WAIT, PROBE, async || {
        let deletes = torrent_deletes(&qbit).await;
        if deletes == [format!("hashes={QBIT_INFO_HASH}&deleteFiles=true")] {
            Ok(())
        } else {
            Err(format!("the download stays on its client: {deletes:?}"))
        }
    })
    .await;

    let (status, body) = portal.post("/api/request/movies", &ask).await;
    assert_eq!(
        (StatusCode::CREATED, json!("approved")),
        (status, body["status"].clone()),
        "the same ask is open again: {body}",
    );

    harness.shutdown().await.expect("shutdown");
}

// A qBittorrent that lists the torrent as downloading from its add to its delete.
async fn downloading_qbittorrent() -> MockServer {
    let server = MockServer::builder().start().await;
    let listed = Arc::new(AtomicBool::new(false));
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(ResponseTemplate::new(200).set_body_string("2.11.2"))
        .mount(&server)
        .await;
    let hashes = format!("hashes={QBIT_INFO_HASH}");
    for (route, fields, listed_after) in [
        (
            "/api/v2/torrents/add",
            ["name=\"urls\"", QBIT_INFO_HASH],
            true,
        ),
        (
            TORRENTS_DELETE_PATH,
            [hashes.as_str(), "deleteFiles=true"],
            false,
        ),
    ] {
        let listed = Arc::clone(&listed);
        Mock::given(method("POST"))
            .and(path(route))
            .and(body_string_contains(fields[0]))
            .and(body_string_contains(fields[1]))
            .respond_with(move |_request: &Request| {
                listed.store(listed_after, Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_string("Ok.")
            })
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(move |_request: &Request| {
            let torrents = if listed.load(Ordering::SeqCst) {
                json!([{
                    "hash": QBIT_INFO_HASH,
                    "name": "Fight.Club.1999.1080p.WEB-DL.x264-FLUX",
                    "category": "cider",
                    "progress": 0.4,
                    "state": "downloading",
                    "size": 1_500_000_000_u64,
                    "downloaded": 600_000_000_u64,
                    "dlspeed": 1_000_u64,
                    "eta": 900_i64,
                    "save_path": "/downloads",
                    "content_path": "/downloads/Fight.Club",
                }])
            } else {
                json!([])
            };
            ResponseTemplate::new(200).set_body_json(torrents)
        })
        .mount(&server)
        .await;
    server
}

async fn torrent_deletes(qbit: &MockServer) -> Vec<String> {
    qbit.received_requests()
        .await
        .expect("the mock records its requests")
        .iter()
        .filter(|request| request.url.path() == TORRENTS_DELETE_PATH)
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect()
}

async fn seed_acquisition(
    storage: &Storage,
    library_root: &Path,
    indexer_uri: &str,
    qbit_uri: &str,
) {
    seed_root_folder(storage, &library_root.to_string_lossy(), MediaType::Movies).await;
    storage
        .indexers()
        .create(&new_indexer(
            "primary",
            TrackerKind::Torznab,
            &format!("{indexer_uri}/api"),
            &[2040],
        ))
        .await
        .expect("create indexer");
    storage
        .download_clients()
        .create(&new_download_client(
            "qbit",
            DownloadClientKind::Qbittorrent,
            qbit_uri,
        ))
        .await
        .expect("create download client");
}

async fn seed_trusted_member(storage: &Storage) {
    let hash = hash_password(PASSWORD).expect("hash");
    let sam = storage
        .users()
        .create("sam", &hash, Role::User, 1)
        .await
        .expect("sam");
    storage
        .users()
        .update_guarded(
            sam.id,
            &UserUpdate {
                auto_approve: Some(true),
                ..UserUpdate::default()
            },
        )
        .await
        .expect("sam's requests need no approval");
}

struct Portal {
    client: reqwest::Client,
    base_url: String,
    cookies: String,
    csrf: String,
}

impl Portal {
    async fn sign_in(harness: &Harness, username: &str) -> Self {
        let client = reqwest::Client::new();
        let response = client
            .post(harness.url("/api/login"))
            .json(&json!({ "username": username, "password": PASSWORD }))
            .send()
            .await
            .expect("login request");
        assert!(
            response.status().is_success(),
            "login: {}",
            response.status()
        );
        let cookie = |name: &str| {
            response
                .headers()
                .get_all(SET_COOKIE)
                .iter()
                .filter_map(|value| value.to_str().ok())
                .filter_map(|value| value.split(';').next())
                .find_map(|pair| pair.strip_prefix(&format!("{name}=")).map(str::to_owned))
                .expect("login sets the cookie")
        };
        let session = cookie("cider_session");
        let csrf = cookie("cider_csrf");
        Self {
            client,
            base_url: harness.base_url(),
            cookies: format!("cider_session={session}; cider_csrf={csrf}"),
            csrf,
        }
    }

    async fn post(&self, route: &str, body: &Value) -> (StatusCode, Value) {
        let response = self
            .client
            .post(format!("{}{route}", self.base_url))
            .header(COOKIE, &self.cookies)
            .header("x-csrf-token", &self.csrf)
            .json(body)
            .send()
            .await
            .expect("portal request");
        let status = response.status();
        (status, response.json().await.expect("json body"))
    }

    async fn get(&self, route: &str) -> (StatusCode, Value) {
        let response = self
            .client
            .get(format!("{}{route}", self.base_url))
            .header(COOKIE, &self.cookies)
            .send()
            .await
            .expect("portal request");
        let status = response.status();
        (status, response.json().await.expect("json body"))
    }

    async fn take_back(&self, id: i64) -> StatusCode {
        self.client
            .delete(format!("{}/api/request/me/requests/{id}", self.base_url))
            .header(COOKIE, &self.cookies)
            .header("x-csrf-token", &self.csrf)
            .send()
            .await
            .expect("portal request")
            .status()
    }

    async fn my_requests(&self) -> Value {
        self.client
            .get(format!("{}/api/request/me/requests", self.base_url))
            .header(COOKIE, &self.cookies)
            .send()
            .await
            .expect("my requests")
            .json()
            .await
            .expect("my requests json")
    }
}

async fn seed_household(storage: &Storage) {
    let hash = hash_password(PASSWORD).expect("hash");
    let users = storage.users();
    users
        .create("sam", &hash, Role::User, 1)
        .await
        .expect("sam");
    let kim = users
        .create("kim", &hash, Role::User, 1)
        .await
        .expect("kim");
    storage
        .requests()
        .create(&NewRequest {
            requester_id: kim.id,
            target: RequestTarget::Series {
                tvdb_id: TvdbId::try_from(SERIES_TVDB_ID).expect("tvdb id"),
                tmdb_id: None,
            },
            target_title: "Breaking Bad".to_owned(),
            target_year: Some(2008),
            target_poster_url: None,
            partial: Some(SeasonPartial {
                season_numbers: BTreeSet::from([1]),
            }),
            created_at: 1,
        })
        .await
        .expect("kim's season 1 request");
}

async fn mount_series(tmdb: &MockServer) {
    let routes = [
        (
            format!("/3/find/{SERIES_TVDB_ID}"),
            json!({
                "movie_results": [],
                "tv_results": [{
                    "id": SERIES_TMDB_ID,
                    "name": "Breaking Bad",
                    "first_air_date": "2008-01-20",
                    "overview": "A chemistry teacher...",
                    "poster_path": "/poster.jpg"
                }]
            }),
        ),
        (
            format!("/3/tv/{SERIES_TMDB_ID}"),
            json!({
                "id": SERIES_TMDB_ID,
                "name": "Breaking Bad",
                "original_name": "Breaking Bad",
                "original_language": "en",
                "first_air_date": "2008-01-20",
                "overview": "A chemistry teacher...",
                "status": "Ended",
                "genres": [{ "id": 18, "name": "Drama" }],
                "networks": [{ "id": 174, "name": "AMC" }],
                "poster_path": "/poster.jpg",
                "backdrop_path": "/backdrop.jpg",
                "seasons": [{ "season_number": 1 }, { "season_number": 2 }],
                "external_ids": { "imdb_id": "tt0903747", "tvdb_id": SERIES_TVDB_ID }
            }),
        ),
        (
            format!("/3/tv/{SERIES_TMDB_ID}/season/1"),
            json!({
                "season_number": 1,
                "episodes": [{ "season_number": 1, "episode_number": 1, "name": "Pilot",
                               "air_date": "2008-01-20" }]
            }),
        ),
        (
            format!("/3/tv/{SERIES_TMDB_ID}/season/2"),
            json!({
                "season_number": 2,
                "episodes": [{ "season_number": 2, "episode_number": 1, "name": "Seven Thirty-Seven",
                               "air_date": "2009-03-08" }]
            }),
        ),
    ];
    for (route, body) in routes {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(tmdb)
            .await;
    }
}
