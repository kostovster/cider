#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use std::time::Duration;

use cider_core::MediaType;
use cider_storage::{Storage, test_util};
use cider_test_support::mocks::qbittorrent_mock;
use cider_test_support::{ApiClient, Harness};
use reqwest::StatusCode;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

const HMAC_KEY: &str = "e2e-hardlink-check-hmac-key";
const SEED_UNIX: i64 = 978_307_200;

// The check runs in a loop of its own, so its answer reaches the page only
// while the loop and the routes share one record, and a client added here is
// checked only while they share one request.
#[tokio::test]
async fn a_download_client_added_while_cider_runs_is_checked_against_the_root_folders() {
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let downloads = builder.dir().join("downloads");
    let library = builder.dir().join("library");
    for folder in [&downloads, &library] {
        std::fs::create_dir_all(folder).expect("mkdir");
    }
    let downloads = downloads.to_string_lossy().into_owned();
    let qbittorrent = qbittorrent_mock("cider", "nothing", &downloads).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/defaultSavePath"))
        .respond_with(ResponseTemplate::new(200).set_body_string(&downloads))
        .mount(&qbittorrent)
        .await;
    let api_key = {
        test_util::seed_at(builder.db_path());
        let storage = Storage::open(builder.db_path())
            .await
            .expect("open seed db");
        boot_inputs::seed_boot_inputs(
            &storage,
            builder.db_path(),
            HMAC_KEY,
            &boot_inputs::keyless(),
        )
        .await;
        boot_inputs::allow_private_egress(&storage, SEED_UNIX, |_| {}).await;
        test_util::seed_root_folder(&storage, &library.to_string_lossy(), MediaType::Movies).await;
        let api_key = boot_inputs::seed_api_key(&storage, HMAC_KEY).await;
        storage.close().await;
        api_key
    };
    let mut harness = builder
        .spawn()
        .await
        .expect("ciderd boots and serves health");
    let client = ApiClient::new(harness.addr(), api_key);

    let at_boot = checked(&client, |folder| !folder["hardlink_checked_at"].is_null()).await;
    client
        .post_json(
            "/api/download-clients",
            &json!({
                "name": "qBittorrent",
                "kind": "qbittorrent",
                "url": qbittorrent.uri(),
                "auth_kind": "subnet",
                "enabled": true,
            }),
            StatusCode::CREATED,
        )
        .await;
    let after_add = checked(&client, |folder| folder["hardlink"] != json!([])).await;
    harness.shutdown().await.expect("shutdown");

    assert_eq!(
        (
            json!([]),
            json!([{
                "client": "qBittorrent",
                "state": "linked",
                "downloads": downloads,
                "reason": null,
            }]),
        ),
        (at_boot["hardlink"].clone(), after_add["hardlink"].clone()),
        "the round at boot has no client to check; the one the new client asks for links",
    );
}

// The one root folder, once `is_checked` holds for it.
async fn checked(client: &ApiClient, is_checked: fn(&Value) -> bool) -> Value {
    daemon::eventually(
        Duration::from_secs(20),
        Duration::from_millis(100),
        async || {
            let folders = client.get_json("/api/root-folders", StatusCode::OK).await;
            let folder = folders[0].clone();
            if is_checked(&folder) {
                Ok(folder)
            } else {
                Err(format!("no such hard-link check within 20s: {folder}"))
            }
        },
    )
    .await
}
