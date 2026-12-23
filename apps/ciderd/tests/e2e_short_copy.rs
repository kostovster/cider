// A better copy that is far too short, through the real binary: the loop grabs it for a
// held film, the import refuses it by the length its header states, the held file stays,
// and the next search takes the next release.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{Value, json};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use cider_common::cadence;
use cider_core::{DownloadClientKind, MediaType, QualityTier, TrackerKind};
use cider_storage::test_util::{self, Placement, at};
use cider_storage::{NewMovie, Storage};
use cider_test_support::media_files::{FILM_MKV, SHORT_MKV};
use cider_test_support::mocks::{
    FIXTURE_TITLE, FIXTURE_TMDB_ID, FIXTURE_YEAR, FeedItem, feed, mount_search, newznab_mock,
    tmdb_mock, torznab_item,
};
use cider_test_support::{ApiClient, Harness};

const HMAC_KEY: &str = "e2e-short-copy-hmac-key";
const SEED_UNIX: i64 = 978_307_200;
const HELD_FILE: &str = "Fight Club (1999)/Fight Club (1999) WEBDL-720p.mkv";
const BETTER_FILE: &str = "Fight Club (1999)/Fight Club (1999) WEBDL-1080p.mkv";
// Enough bytes for the runtime at 1080p, so only the length tells the short copy.
const COPY_BYTES: u64 = 700 * 1024 * 1024;
const SHORT: Offer = Offer {
    release: "Fight.Club.1999.1080p.WEB-DL.x264-SHORT",
    hash: "5b0127c0de5b0127c0de5b0127c0de5b0127c0de",
};
const WHOLE: Offer = Offer {
    release: "Fight.Club.1999.1080p.WEB-DL.x264-WHOLE",
    hash: "a11c0de5a11c0de5a11c0de5a11c0de5a11c0de5",
};

#[derive(Debug, Clone, Copy)]
struct Offer {
    release: &'static str,
    hash: &'static str,
}

impl Offer {
    fn magnet(self) -> String {
        format!("magnet:?xt=urn:btih:{}", self.hash)
    }

    fn stage(self, downloads: &Path, video: &[u8]) {
        let folder = downloads.join(self.release);
        std::fs::create_dir_all(&folder).expect("mkdir download");
        let file = folder.join(format!("{}.mkv", self.release));
        std::fs::write(&file, video).expect("write the download");
        std::fs::OpenOptions::new()
            .write(true)
            .open(file)
            .and_then(|file| file.set_len(COPY_BYTES))
            .expect("size the download");
    }
}

#[tokio::test]
async fn a_better_copy_far_shorter_than_its_film_is_refused_and_the_next_release_taken() {
    let tmdb = tmdb_mock().await;
    let (short_link, whole_link) = (SHORT.magnet(), WHOLE.magnet());
    let indexer = newznab_mock(&whole_link).await;
    let offered = feed(&[
        FeedItem {
            seeders: Some(500),
            ..torznab_item(SHORT.release, &short_link, 2040)
        },
        torznab_item(WHOLE.release, &whole_link, 2040),
    ]);
    mount_search(&indexer, None, &offered, Some(1)).await;

    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let downloads = builder.dir().join("downloads");
    SHORT.stage(&downloads, SHORT_MKV);
    WHOLE.stage(&downloads, FILM_MKV);
    let library = builder.dir().join("library");
    let (held, better) = (library.join(HELD_FILE), library.join(BETTER_FILE));
    std::fs::create_dir_all(held.parent().expect("a movie folder")).expect("mkdir movie folder");
    std::fs::write(&held, FILM_MKV).expect("write the held film");
    let qbit = qbittorrent(&downloads).await;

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
    let client = ApiClient::new(harness.addr(), api_key);

    // The search loop's first tick takes the short copy, its best offer, by itself.
    let refused = blocked_release(&client).await;
    assert_eq!(
        json!([
            SHORT.release,
            "permanent",
            "completed download's video is only 6 of 139 minutes long"
        ]),
        json!([refused["title"], refused["kind"], refused["reason"]]),
    );
    assert_eq!(
        (FILM_MKV.to_vec(), false),
        (
            std::fs::read(&held).expect("the held film is still there"),
            better.exists()
        ),
        "nothing of the refused copy reached the library",
    );

    client
        .post_json(
            &format!("/api/movies/{movie_id}/search-missing"),
            &json!({}),
            StatusCode::OK,
        )
        .await;
    daemon::await_event(
        &client,
        &format!("/api/movies/{movie_id}/history"),
        "upgraded",
    )
    .await;

    let mut landed = std::fs::read(&better).expect("the whole copy landed");
    landed.truncate(FILM_MKV.len());
    assert_eq!(
        FILM_MKV, landed,
        "the next release's film is in the library"
    );
    // The replaced file goes right after its row.
    daemon::eventually(
        Duration::from_secs(5),
        Duration::from_millis(100),
        async || {
            if held.exists() {
                Err("the replaced film is still on disk".to_owned())
            } else {
                Ok(())
            }
        },
    )
    .await;
}

async fn blocked_release(client: &ApiClient) -> Value {
    daemon::eventually(
        Duration::from_secs(30),
        Duration::from_millis(200),
        async || {
            let listed = client.get_json("/api/blocklist", StatusCode::OK).await;
            match listed.as_array().map(Vec::as_slice) {
                Some([entry]) => Ok(entry.clone()),
                _ => Err(format!("no release is blocked yet: {listed}")),
            }
        },
    )
    .await
}

// A qBittorrent that completes each of the two copies as it is added and answers a
// push's own tag with the torrent added last.
async fn qbittorrent(downloads: &Path) -> MockServer {
    let server = MockServer::start().await;
    let added: Arc<Mutex<Vec<Offer>>> = Arc::default();
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(ResponseTemplate::new(200).set_body_string("2.11.2"))
        .mount(&server)
        .await;
    let adding = Arc::clone(&added);
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains("name=\"urls\""))
        .respond_with(move |request: &Request| {
            let body = String::from_utf8_lossy(&request.body);
            let offer = [SHORT, WHOLE]
                .into_iter()
                .find(|offer| body.contains(offer.hash))
                .expect("a push names one of the two copies");
            adding.lock().expect("the added torrents").push(offer);
            ResponseTemplate::new(200).set_body_string("Ok.")
        })
        .mount(&server)
        .await;
    let downloads = downloads.to_path_buf();
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(move |request: &Request| {
            let added = added.lock().expect("the added torrents").clone();
            let is_tagged = request.url.query_pairs().any(|(name, _)| name == "tag");
            let skipped = if is_tagged {
                added.len().saturating_sub(1)
            } else {
                0
            };
            let listed: Vec<Value> = added[skipped..]
                .iter()
                .map(|offer| {
                    let folder = downloads.join(offer.release);
                    json!({
                        "hash": offer.hash,
                        "name": offer.release,
                        "category": "cider",
                        "progress": 1.0,
                        "state": "uploading",
                        "size": COPY_BYTES,
                        "downloaded": COPY_BYTES,
                        "dlspeed": 0,
                        "eta": -1,
                        "save_path": folder,
                        "content_path": folder,
                    })
                })
                .collect();
            ResponseTemplate::new(200).set_body_json(listed)
        })
        .mount(&server)
        .await;
    server
}

async fn seed_sources(storage: &Storage, indexer_uri: &str, qbit_uri: &str) {
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "primary",
            TrackerKind::Torznab,
            &format!("{indexer_uri}/api"),
            &[2040],
        ))
        .await
        .expect("create indexer");
    storage
        .download_clients()
        .create(&test_util::new_download_client(
            "qbit",
            DownloadClientKind::Qbittorrent,
            qbit_uri,
        ))
        .await
        .expect("create download client");
}

async fn seed_held_movie(storage: &Storage, library: &Path, held: &Path) -> i64 {
    let placement = Placement::seed(
        storage,
        &library.to_string_lossy(),
        test_util::quality_profile(
            "HD",
            MediaType::Movies,
            &[QualityTier::WebDl1080p, QualityTier::WebDl720p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    let movie_id = storage
        .movies()
        .create(&NewMovie {
            year: Some(FIXTURE_YEAR),
            // The runtime the TMDB mock answers too, should a refresh run meanwhile.
            runtime_minutes: Some(139),
            in_cinemas_at: Some(at(939_945_600)),
            digital_release_at: Some(at(956_000_000)),
            ..test_util::new_movie(FIXTURE_TMDB_ID, FIXTURE_TITLE, placement)
        })
        .await
        .expect("movie")
        .id;
    storage
        .movie_files()
        .insert(&test_util::movie_file(
            movie_id,
            held.to_string_lossy().into_owned(),
            u64::try_from(FILM_MKV.len()).expect("a small file"),
            QualityTier::WebDl720p,
            at(SEED_UNIX),
        ))
        .await
        .expect("the held film's row");
    movie_id
}
