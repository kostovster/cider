// The production `subscriber_from_record` re-validates each stored subscriber URL through the SSRF guard, which rejects **loopback** literals always — so a plain `wiremock::MockServer` (bound to `127.0.0.1`) is not a reachable subscriber for the real binary.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use jiff::Timestamp;
use std::path::Path;
use std::time::Duration;

use futures_util::StreamExt as _;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use wiremock::MockServer;

use cider_common::cadence;
use cider_core::ApiKeyCredential;
use cider_core::{
    DownloadClientAuthKind, DownloadClientKind, IndexerAuth, MediaType, MovieHistoryKind,
    ProfileLanguage, QualityProfile, QualityTier, TrackerKind,
};
use cider_storage::{NewDownloadClient, NewIndexer, NewQualityProfile, NewRootFolder, Storage};
use cider_test_support::file_grab_link::{FileTable, file_grab_links};
use cider_test_support::mocks::{
    FIXTURE_TITLE, FIXTURE_TMDB_ID, FIXTURE_YEAR, newznab_mock, qbittorrent_mock, tmdb_mock,
    webhook_mock_on_private_ip,
};
use cider_test_support::{ApiClient, Harness};

use crate::daemon::WsSocket;

const RELEASE_MAGNET: &str = "magnet:?xt=urn:btih:fightclubdeadbeef";
const HMAC_KEY: &str = "e2e-movie-import-hmac-key";
// The qBittorrent category the stored download client files cider's grabs under.
const CATEGORY: &str = "cider";
const RELEASE_NAME: &str = "Fight.Club.1999.1080p.WEB-DL.x264-FLUX";
const EXPECTED_FILE: &str = "Fight Club (1999)/Fight Club (1999) WEBDL-1080p.mkv";
// Fixed creation clock for the seeded rows (after the fixture's 2000 release).
const SEED_UNIX: i64 = 978_307_200; // 2001-01-01T00:00:00Z
const HOOK_PATH: &str = "/hook";
const SUBSCRIBER_NAME: &str = "e2e-import-hook";
const SUBSCRIBER_FILTER: &str = "cider.media.*";
const IMPORTED_EVENT_TYPE: &str = "cider.media.imported.v1";
const GRABBED_EVENT_TYPE: &str = "cider.media.grabbed.v1";
// The import pipeline gates a candidate on whether it could hold the movie's known runtime at a plausible bitrate for the 1080p the release advertises.
const FIXTURE_MEDIA_BYTES: u64 = 700 * 1024 * 1024;

fn stage_feature_sized_media(path: &std::path::Path) {
    let file = std::fs::File::create(path).expect("create media");
    file.set_len(FIXTURE_MEDIA_BYTES).expect("size media");
}

#[tokio::test]
async fn real_binary_add_search_grab_imports_and_delivers_webhook() {
    // External boundaries first — the wiremock servers the binary's config and
    // seeded rows point at.
    let tmdb = tmdb_mock().await;
    let indexer = newznab_mock(RELEASE_MAGNET).await;
    // The webhook subscriber, bound to the host's routable LAN IP so the binary's
    // SSRF-revalidating bus can deliver to it under `allow_private`.
    let (webhook, webhook_url) = webhook_mock_on_private_ip(HOOK_PATH).await;

    // The harness allocates its tempdir up front so the DB can be seeded before
    // the binary opens it and the download + library dirs live on the same
    // filesystem (the import hardlinks across them).
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");

    // Stage the completed download on disk: a real .mkv under a save directory,
    // and an (empty) library root the import hardlinks into.
    let save_dir = builder.dir().join("downloads").join(RELEASE_NAME);
    std::fs::create_dir_all(&save_dir).expect("mkdir save dir");
    let source = save_dir.join(format!("{RELEASE_NAME}.mkv"));
    stage_feature_sized_media(&source);
    let library_root = builder.dir().join("library");
    std::fs::create_dir_all(&library_root).expect("mkdir library root");

    // The wiremock qBittorrent reports this completed download once the grab adds
    // it, with its save path pointing at the staged directory above.
    let qbit = qbittorrent_mock(CATEGORY, RELEASE_NAME, &save_dir.to_string_lossy()).await;

    // Seed the rows the binary reads at startup — including the webhook
    // subscriber the bus is built from — then close the pool so the binary can
    // open the file.
    let db_path = builder.db_path().to_path_buf();
    let api_key = {
        cider_storage::test_util::seed_at(builder.db_path());
        let storage = Storage::open(builder.db_path())
            .await
            .expect("open seed db");
        let api_key = boot_inputs::seed_api_key(&storage, HMAC_KEY).await;
        boot_inputs::seed_boot_inputs(&storage, &db_path, HMAC_KEY, &boot_inputs::tmdb_only())
            .await;
        seed_library(
            &storage,
            &library_root.to_string_lossy(),
            &indexer.uri(),
            &qbit.uri(),
        )
        .await;
        seed_webhooks(&storage, &webhook_url).await;
        storage.close().await;
        api_key
    };

    let harness = builder
        .config(&binary_config(&tmdb.uri()))
        .spawn()
        .await
        .expect("ciderd boots and serves health");
    let addr = harness.addr();
    let client = ApiClient::new(addr, api_key.clone());

    // 1. Add the movie via POST /api/movies (TMDB detail served by wiremock).
    // Unmonitored on purpose: this test drives the MANUAL acquisition path, and
    // `movies::run_search_loop` walks `list_monitored()` on its very first tick at
    // boot. A monitored, file-less movie added before that tick is grabbed by the
    // loop too, so the import and its webhooks below could follow the loop's grab
    // rather than the manual one.
    let (root_id, profile_id) = library_ids(&client).await;
    let movie = client
        .post_json(
            "/api/movies",
            &json!({
                "tmdb_id": FIXTURE_TMDB_ID,
                "root_folder_id": root_id,
                "quality_profile_id": profile_id,
                "monitored": false,
            }),
            reqwest::StatusCode::CREATED,
        )
        .await;
    let movie_id = movie["id"].as_i64().expect("movie id");
    assert_eq!(FIXTURE_TITLE, movie["title"].as_str().expect("title"));
    assert_eq!(
        i64::from(FIXTURE_YEAR),
        movie["year"].as_i64().expect("year"),
    );
    assert!(
        movie["digital_release_at"].is_string(),
        "TMDB release_dates must populate the digital release date: {movie}",
    );

    // The socket an open Movies tab holds, connected before the grab so it sees
    // every library frame the grab and the import push.
    let mut socket = daemon::open_ws(addr, &api_key).await;

    // 2-3. Search (availability allows it, one release) then grab the release,
    // which pushes the magnet to the wiremock qBittorrent over the real client.
    grab_release(&client, movie_id).await;

    // 4. The background import loop polls the (now-completed) download and imports
    // the feature file. Poll the HTTP surface until the Imported history row lands.
    daemon::await_event(
        &client,
        &format!("/api/movies/{movie_id}/history"),
        MovieHistoryKind::Imported.as_str(),
    )
    .await;

    // 4b. The import told open library views that the movie changed. The queue
    // poll says so too when it sees the download begin or end.
    let frames = library_frames(&mut socket).await;
    let changed = json!({ "media_type": "movies", "action": "changed", "id": movie_id });
    assert!(
        !frames.is_empty() && frames.iter().all(|frame| *frame == changed),
        "every library.update frame of the grab and the import names the movie: {frames:?}",
    );

    // 5a. The file landed as a hardlink at the Radarr-standard target path.
    let landed = library_root.join(EXPECTED_FILE);
    assert!(
        landed.exists(),
        "the imported file exists on disk: {landed:?}"
    );
    daemon::assert_hardlinked(&source, &landed);

    let stored = client
        .get_json(&format!("/api/movies/{movie_id}"), reqwest::StatusCode::OK)
        .await;
    assert_eq!(movie_id, stored["id"].as_i64().expect("stored id"));
    assert_eq!(
        i64::from(FIXTURE_TMDB_ID),
        stored["tmdb_id"].as_i64().expect("stored tmdb id"),
    );

    assert_history_has_grab_and_import(&client, movie_id).await;

    // 5d. The binary's webhook bus delivered the imported CloudEvent to the LAN
    // subscriber, carrying the landed file's path + quality.
    assert_imported_webhook_delivered(&webhook, movie_id, &landed.to_string_lossy()).await;

    // 5d'. The grab told the same subscriber, before the import, which release
    // went to the download client.
    assert_grabbed_webhook_delivered(&webhook, movie_id).await;

    let mut harness = harness;
    harness.shutdown().await.expect("shutdown");

    assert_movie_file_links_to_its_grab(&db_path, movie_id).await;
}

// The `library.update` payloads the socket received by five seconds from now;
// queue frames, which the queue poll pushes every two seconds, are skipped.
async fn library_frames(socket: &mut WsSocket) -> Vec<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut frames = Vec::new();
    while let Ok(Some(message)) = tokio::time::timeout_at(deadline, socket.next()).await {
        let Message::Text(text) = message.expect("the socket stays open") else {
            continue;
        };
        let event: Value = serde_json::from_str(&text).expect("a frame is JSON");
        if event["type"] == "library.update" {
            frames.push(event["payload"].clone());
        }
    }
    frames
}

// The webhook worker count, `allow_private` and the loop cadences come from the
// `webhooks_settings` row, never from here: see `boot_inputs::allow_private_egress`.
fn binary_config(tmdb_uri: &str) -> String {
    format!(
        "[metadata.tmdb]\nbase_url = \"{tmdb_uri}/3/\"\n\
         image_base_url = \"{tmdb_uri}/img/\"\n",
    )
}

async fn library_ids(client: &ApiClient) -> (i64, i64) {
    let roots = client
        .get_json("/api/root-folders", reqwest::StatusCode::OK)
        .await;
    let root_id = roots.as_array().expect("roots array")[0]["id"]
        .as_i64()
        .expect("root id");
    let profiles = client
        .get_json("/api/quality-profiles", reqwest::StatusCode::OK)
        .await;
    let profile_id = profiles.as_array().expect("profiles array")[0]["id"]
        .as_i64()
        .expect("profile id");
    (root_id, profile_id)
}

async fn grab_release(client: &ApiClient, movie_id: i64) {
    let search = client
        .post_json(
            &format!("/api/movies/{movie_id}/search"),
            &json!({}),
            reqwest::StatusCode::OK,
        )
        .await;
    let releases = search["releases"].as_array().expect("releases array");
    assert_eq!(1, releases.len(), "the newznab mock returns one release");
    let release = &releases[0];
    assert_eq!(
        RELEASE_NAME,
        release["title"].as_str().expect("release title")
    );

    // The body the web's release picker sends for the release it lists.
    let grab = client
        .post_json(
            &format!("/api/movies/{movie_id}/grab"),
            &json!({
                "release_id": release["release_id"],
                "title": release["title"],
                "download_url": release["download_url"],
                "indexer": release["indexers"][0],
                "score_total": release["score"]["total"],
                "size_bytes": release["size_bytes"],
                "seeders": release["seeders"],
            }),
            reqwest::StatusCode::CREATED,
        )
        .await;
    assert!(
        grab["external_id"].as_str().is_some(),
        "the grab returns the download-client handle id: {grab}",
    );
}

async fn assert_movie_file_links_to_its_grab(db_path: &Path, movie_id: i64) {
    let storage = Storage::open(db_path)
        .await
        .expect("reopen db for assertions");
    let grab = storage
        .grab_history()
        .list()
        .await
        .expect("grab lookup")
        .into_iter()
        .find(|grab| {
            grab.media_target
                .as_ref()
                .is_some_and(|target| target.id == movie_id)
        })
        .expect("the movie's grab");
    let links = file_grab_links(&storage, FileTable::Movie).await;
    storage.close().await;
    let now = Timestamp::now().as_second();

    assert_eq!(
        vec![(Some(grab.id), true)],
        links
            .into_iter()
            .map(|link| (
                link.grab_id,
                (grab.grabbed_at..=now).contains(&link.stamped_at)
            ))
            .collect::<Vec<_>>(),
        "the imported file's row records the grab that landed it",
    );
}

async fn assert_history_has_grab_and_import(client: &ApiClient, movie_id: i64) {
    let history = client
        .get_json(
            &format!("/api/movies/{movie_id}/history"),
            reqwest::StatusCode::OK,
        )
        .await;
    let events: Vec<&str> = history
        .as_array()
        .expect("history array")
        .iter()
        .map(|row| row["event"].as_str().expect("event"))
        .collect();
    assert!(
        events.contains(&MovieHistoryKind::Imported.as_str()),
        "an Imported history row exists: {events:?}",
    );
    assert!(
        events.contains(&MovieHistoryKind::Grabbed.as_str()),
        "the prior grab recorded a Grabbed history row: {events:?}",
    );
}

// Delivery is asynchronous (the bus dispatches off a worker task), so this polls the received requests under a real timeout rather than asserting once.
async fn assert_imported_webhook_delivered(webhook: &MockServer, movie_id: i64, landed_path: &str) {
    // Delivery follows the import in milliseconds; this also covers one 5 s retry wait.
    let envelope = daemon::eventually(
        Duration::from_secs(20),
        Duration::from_millis(200),
        async || {
            let received = webhook
                .received_requests()
                .await
                .expect("request recording is enabled on the webhook mock");
            received
                .iter()
                .find_map(|req| {
                    let body: Value = serde_json::from_slice(&req.body).ok()?;
                    (body["type"] == IMPORTED_EVENT_TYPE).then_some(body)
                })
                .ok_or_else(|| {
                    "the webhook bus did not deliver the imported CloudEvent within 20s".to_owned()
                })
        },
    )
    .await;

    // CloudEvents 1.0 structured-mode envelope attributes.
    assert_eq!(
        "1.0",
        envelope["specversion"].as_str().expect("specversion"),
        "envelope carries the CloudEvents 1.0 specversion: {envelope}",
    );
    assert_eq!(
        "cider",
        envelope["source"].as_str().expect("source"),
        "envelope source is cider",
    );
    assert_eq!(
        IMPORTED_EVENT_TYPE,
        envelope["type"].as_str().expect("type"),
    );
    assert_eq!(
        "application/json",
        envelope["datacontenttype"]
            .as_str()
            .expect("datacontenttype"),
    );
    assert_eq!(
        format!("movie/{movie_id}"),
        envelope["subject"].as_str().expect("subject"),
        "subject scopes the event to the movie",
    );
    let id = envelope["id"].as_str().expect("id");
    assert!(
        id.len() == 36 && id.matches('-').count() == 4,
        "envelope id is a uuid (36 chars, 4 hyphens): {id:?}",
    );
    assert!(
        envelope["time"].as_str().is_some(),
        "envelope carries an RFC3339 time: {envelope}",
    );

    // The typed MediaImported payload — the wire surface a subscriber consumes to
    // learn what landed and where.
    let data = &envelope["data"];
    assert_eq!(movie_id, data["movie_id"].as_i64().expect("data.movie_id"),);
    assert_eq!(
        i64::from(FIXTURE_TMDB_ID),
        data["tmdb_id"].as_i64().expect("data.tmdb_id"),
    );
    assert_eq!(FIXTURE_TITLE, data["title"].as_str().expect("data.title"));
    assert_eq!(
        i64::from(FIXTURE_YEAR),
        data["year"].as_i64().expect("data.year"),
    );
    assert_eq!(
        landed_path,
        data["file"]["path"].as_str().expect("data.file.path"),
        "the delivered event carries the imported file's library path",
    );
    assert_eq!(
        "WebDl1080p",
        data["file"]["quality"].as_str().expect("data.file.quality"),
    );
}

async fn assert_grabbed_webhook_delivered(webhook: &MockServer, movie_id: i64) {
    let received = webhook
        .received_requests()
        .await
        .expect("request recording is enabled on the webhook mock");
    let grabbed: Vec<(Value, Value)> = received
        .iter()
        .filter_map(|req| serde_json::from_slice::<Value>(&req.body).ok())
        .filter(|body| body["type"] == GRABBED_EVENT_TYPE)
        .map(|body| (body["subject"].clone(), body["data"].clone()))
        .collect();
    assert_eq!(
        vec![(
            json!(format!("movie/{movie_id}")),
            json!({
                "movie_id": movie_id,
                "tmdb_id": FIXTURE_TMDB_ID,
                "title": FIXTURE_TITLE,
                "year": FIXTURE_YEAR,
                "release_name": RELEASE_NAME,
                "quality": "WebDl1080p",
            }),
        )],
        grabbed,
        "the subscriber received one cider.media.grabbed.v1 event for the movie's grab",
    );
}

async fn seed_library(storage: &Storage, root_path: &str, indexer_uri: &str, qbit_uri: &str) {
    let now = Timestamp::from_second(SEED_UNIX).expect("valid seed time");
    storage
        .root_folders()
        .create(&NewRootFolder {
            path: root_path.to_owned(),
            media_type: MediaType::Movies,
            created_at: now,
        })
        .await
        .expect("create root folder");
    storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: hd_profile(),
            created_at: now,
        })
        .await
        .expect("create profile");
    storage
        .indexers()
        .create(&NewIndexer {
            name: "primary".to_owned(),
            kind: TrackerKind::Torznab,
            url: format!("{indexer_uri}/api"),
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new("test-key".to_owned())),
            categories: cider_storage::test_util::categories(&[2040]),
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

async fn seed_webhooks(storage: &Storage, url: &str) {
    // The production `build_event_bus` re-validates this URL through the SSRF guard at boot; it passes only because the binary boots with `allow_private = true`.
    boot_inputs::seed_subscriber(storage, SUBSCRIBER_NAME, SUBSCRIBER_FILTER, url, SEED_UNIX).await;
    // The fastest import poll the loop's read-side clamp accepts: at the row's
    // shipped 15s poll the download sits unimported for a full interval,
    // leaving the import wait's bound almost no slack under load.
    boot_inputs::allow_private_egress(storage, SEED_UNIX, |row| {
        row.import_poll_secs = cadence::IMPORT_POLL.floor();
    })
    .await;
}

fn hd_profile() -> QualityProfile {
    QualityProfile {
        name: "HD English".to_owned(),
        media_type: MediaType::Movies,
        allowed: std::collections::BTreeSet::from([
            QualityTier::WebDl1080p,
            QualityTier::BluRay1080p,
            QualityTier::WebDl720p,
            QualityTier::BluRay720p,
        ]),
        preferred_order: vec![
            QualityTier::WebDl1080p,
            QualityTier::BluRay1080p,
            QualityTier::WebDl720p,
            QualityTier::BluRay720p,
        ],
        upgrade_allowed: true,
        cutoff: QualityTier::WebDl1080p,
        language: ProfileLanguage::Any,
    }
}
