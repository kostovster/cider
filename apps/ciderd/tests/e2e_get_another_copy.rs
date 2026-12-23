// A copy the operator rejects, through the real binary: its delete asks for another one,
// and the search the delete starts grabs the next best release, never the rejected one.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{Value, json};

use cider_common::cadence;
use cider_core::{
    ApiKeyCredential, DownloadClientAuthKind, DownloadClientKind, GrabStatus, GrabTargetKind,
    IndexerAuth, MediaType, QualityTier, TrackerKind,
};
use cider_storage::test_util::{self, Placement, at};
use cider_storage::{
    GrabTarget, GrabbedBy, NewDownloadClient, NewGrab, NewIndexer, NewMovie, NewMovieFile, Storage,
};
use cider_test_support::mocks::{
    FIXTURE_TITLE, FIXTURE_TMDB_ID, FIXTURE_YEAR, FeedItem, feed, mount_search, newznab_mock,
    qbittorrent_mock, tmdb_mock, torznab_item,
};
use cider_test_support::{ApiClient, Harness};

const HMAC_KEY: &str = "e2e-get-another-copy-hmac-key";
const SEED_UNIX: i64 = 978_307_200;
const CATEGORY: &str = "cider";
const REJECTED: &str = "Fight.Club.1999.1080p.WEB-DL.x264-BADCOPY";
const REJECTED_MAGNET: &str = "magnet:?xt=urn:btih:badcopydeadbeef";
// What a search names the release behind `REJECTED_MAGNET`: the link's SHA-256.
const REJECTED_ID: &str = "345338834b60e98abc4834fa25651d43ed71f16f0603a812a32f823837a369f0";
const NEXT: &str = "Fight.Club.1999.1080p.WEB-DL.x264-FLUX";
const NEXT_MAGNET: &str = "magnet:?xt=urn:btih:fightclubdeadbeef";
const LIBRARY_FILE: &str = "Fight Club (1999)/Fight Club (1999) WEBDL-1080p.mkv";
const REJECTED_BYTES: &[u8] = b"broken";
// The import refuses a file too small for the runtime a 1080p movie has.
const NEXT_BYTES: u64 = 700 * 1024 * 1024;

#[tokio::test]
async fn a_rejected_movie_file_is_replaced_by_the_next_release_and_never_by_its_own() {
    let tmdb = tmdb_mock().await;
    let indexer = newznab_mock(NEXT_MAGNET).await;
    let offered = feed(&[
        FeedItem {
            seeders: Some(500),
            ..torznab_item(REJECTED, REJECTED_MAGNET, 2040)
        },
        torznab_item(NEXT, NEXT_MAGNET, 2040),
    ]);
    mount_search(&indexer, None, &offered, Some(1)).await;

    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let save_dir = builder.dir().join("downloads").join(NEXT);
    std::fs::create_dir_all(&save_dir).expect("mkdir save dir");
    std::fs::File::create(save_dir.join(format!("{NEXT}.mkv")))
        .and_then(|file| file.set_len(NEXT_BYTES))
        .expect("stage the next copy's download");
    let library = builder.dir().join("library");
    let held = library.join(LIBRARY_FILE);
    std::fs::create_dir_all(held.parent().expect("a movie folder")).expect("mkdir movie folder");
    std::fs::write(&held, REJECTED_BYTES).expect("write the rejected copy");
    let qbit = qbittorrent_mock(CATEGORY, NEXT, &save_dir.to_string_lossy()).await;

    let db_path = builder.db_path().to_path_buf();
    let (api_key, movie_id) = {
        test_util::seed_at(&db_path);
        let storage = Storage::open(&db_path).await.expect("open seed db");
        let api_key = boot_inputs::seed_api_key(&storage, HMAC_KEY).await;
        boot_inputs::seed_boot_inputs(&storage, &db_path, HMAC_KEY, &boot_inputs::tmdb_only())
            .await;
        boot_inputs::allow_private_egress(&storage, SEED_UNIX, |row| {
            row.import_poll_secs = cadence::IMPORT_POLL.floor();
        })
        .await;
        seed_sources(&storage, &indexer.uri(), &qbit.uri()).await;
        let movie_id = seed_held_movie(&storage, &library, &held).await;
        storage.close().await;
        (api_key, movie_id)
    };

    let harness = builder
        .config(&format!(
            "[metadata.tmdb]\nbase_url = \"{0}/3/\"\nimage_base_url = \"{0}/img/\"\n",
            tmdb.uri()
        ))
        .spawn()
        .await
        .expect("ciderd boots and serves health");
    let client = ApiClient::new(harness.addr(), api_key.clone());

    let ranked = client
        .post_json(
            &format!("/api/movies/{movie_id}/search"),
            &json!({}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(
        json!([REJECTED_ID, REJECTED]),
        json!([
            ranked["releases"][0]["release_id"],
            ranked["releases"][0]["title"]
        ]),
        "without the delete the held copy's own release is the first choice",
    );

    let outcome = get_another_copy(&client, harness.addr(), &api_key, movie_id).await;
    assert_eq!(
        json!({ "blocklisted": true, "barred_for_track": false, "blocklist_unresolved": false }),
        outcome,
    );
    let history_path = format!("/api/movies/{movie_id}/history");
    daemon::await_event(&client, &history_path, "imported").await;

    let history = client.get_json(&history_path, StatusCode::OK).await;
    let grabbed: Vec<&Value> = history
        .as_array()
        .expect("history array")
        .iter()
        .filter(|row| row["event"] == "grabbed")
        .map(|row| &row["detail"])
        .collect();
    assert_eq!(
        (1, true),
        (
            grabbed.len(),
            grabbed[0]
                .as_str()
                .is_some_and(|detail| detail.contains(NEXT))
        ),
        "the search the delete started grabbed the next release alone: {history}",
    );
    assert_eq!(
        NEXT_BYTES,
        landed_size(&held).await,
        "the next copy took the rejected one's name",
    );
    let blocklist = client.get_json("/api/blocklist", StatusCode::OK).await;
    assert!(
        blocklist.to_string().contains(REJECTED_ID) && !blocklist.to_string().contains(NEXT),
        "only the rejected release is blocked: {blocklist}",
    );
}

async fn landed_size(path: &Path) -> u64 {
    daemon::eventually(
        Duration::from_secs(20),
        Duration::from_millis(200),
        async || {
            std::fs::metadata(path)
                .map(|file| file.len())
                .map_err(|err| format!("no file at {}: {err}", path.display()))
        },
    )
    .await
}

// The delete as the movie page sends it: the listed file echoed back.
async fn get_another_copy(client: &ApiClient, addr: SocketAddr, key: &str, movie_id: i64) -> Value {
    let files = client
        .get_json(&format!("/api/movies/{movie_id}/files"), StatusCode::OK)
        .await;
    let file = &files[0];
    let mut url = reqwest::Url::parse(&format!(
        "http://{addr}/api/movies/{movie_id}/files/{}",
        file["id"]
    ))
    .expect("the delete's url");
    url.query_pairs_mut()
        .append_pair("path", file["path"].as_str().expect("path"))
        .append_pair("size_bytes", &file["size_bytes"].to_string())
        .append_pair("get_another_copy", "true");
    let answer = reqwest::Client::new()
        .delete(url)
        .bearer_auth(key)
        .send()
        .await
        .expect("delete request")
        .text()
        .await
        .expect("delete answer");
    serde_json::from_str(&answer).expect("json body")
}

async fn seed_sources(storage: &Storage, indexer_uri: &str, qbit_uri: &str) {
    storage
        .indexers()
        .create(&NewIndexer {
            name: "primary".to_owned(),
            kind: TrackerKind::Torznab,
            url: format!("{indexer_uri}/api"),
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new("test-key".to_owned())),
            categories: test_util::categories(&[2040]),
            enabled: true,
            priority: 0,
            timeout_secs: None,
            created_at: SEED_UNIX,
        })
        .await
        .expect("create indexer");
    storage
        .download_clients()
        .create(&NewDownloadClient {
            downloads_dir: None,
            name: "qbit".to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: qbit_uri.to_owned(),
            auth_kind: DownloadClientAuthKind::Subnet,
            username: None,
            password: None,
            path_mappings: Vec::new(),
            enabled: true,
            created_at: SEED_UNIX,
        })
        .await
        .expect("create download client");
}

// The movie as the import leaves one at its cutoff: unmonitored, its file linked to its grab.
async fn seed_held_movie(storage: &Storage, library: &Path, held: &Path) -> i64 {
    let placement = Placement::seed(
        storage,
        &library.to_string_lossy(),
        test_util::quality_profile(
            "HD",
            MediaType::Movies,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    let movie_id = storage
        .movies()
        .create(&NewMovie {
            year: Some(FIXTURE_YEAR),
            monitored: false,
            in_cinemas_at: Some(at(939_945_600)),
            digital_release_at: Some(at(956_000_000)),
            ..test_util::new_movie(FIXTURE_TMDB_ID, FIXTURE_TITLE, placement)
        })
        .await
        .expect("movie")
        .id;
    let grab_id = storage
        .grab_history()
        .insert(&NewGrab {
            release_id: REJECTED_ID.to_owned(),
            title: REJECTED.to_owned(),
            indexer: Some("primary".to_owned()),
            download_client: 1,
            external_id: Some("0123456789abcdef0123456789abcdef01234567".to_owned()),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Imported,
            grabbed_at: SEED_UNIX,
        })
        .await
        .expect("the grab that landed the rejected copy")
        .id;
    storage
        .movie_files()
        .insert(&NewMovieFile {
            grab_id: Some(grab_id),
            ..test_util::movie_file(
                movie_id,
                held.to_string_lossy().into_owned(),
                u64::try_from(REJECTED_BYTES.len()).expect("a small file"),
                QualityTier::WebDl1080p,
                at(SEED_UNIX),
            )
        })
        .await
        .expect("the rejected copy's row");
    movie_id
}
