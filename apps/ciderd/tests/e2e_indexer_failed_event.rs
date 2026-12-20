// The subscriber and the indexer are wiremock servers on the host's LAN address, with `allow_private` seeded on so the egress guard dials them.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use std::path::Path;
use std::time::{Duration, Instant};

use cider_core::{ApiKeyCredential, IndexerAuth, TrackerKind};
use cider_storage::{NewIndexer, Storage};
use cider_test_support::Harness;
use cider_test_support::mocks::webhook_mock_on_private_ip;
use serde_json::{Value, json};
use wiremock::MockServer;

const HOOK_PATH: &str = "/hook";
const UNUSED_PATH: &str = "/unused";
const INDEXER_NAME: &str = "failing-indexer";
const FAILED_EVENT_TYPE: &str = "cider.indexer.failed.v1";
const SEED_UNIX: i64 = 978_307_200;

#[tokio::test]
async fn a_failing_indexer_found_by_the_health_probe_is_announced_to_webhook_subscribers() {
    let (webhook, hook_url) = webhook_mock_on_private_ip(HOOK_PATH).await;
    let (_indexer, indexer_url) = webhook_mock_on_private_ip(UNUSED_PATH).await;
    let indexer_base = indexer_url
        .strip_suffix(UNUSED_PATH)
        .expect("the mock url ends in its path");

    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let db_path = builder.db_path().to_path_buf();
    {
        cider_storage::test_util::seed_at(&db_path);
        let storage = Storage::open(&db_path).await.expect("open seed db");
        seed(&storage, indexer_base, &hook_url).await;
        storage.close().await;
    }
    let mut harness = builder
        .spawn()
        .await
        .expect("ciderd boots and serves health");

    let probe_error = await_probe_failure(&db_path).await;
    let delivered = failed_events(&webhook, Duration::from_secs(10)).await;
    harness.shutdown().await.expect("shutdown");

    assert_eq!(
        vec![(
            json!(format!("indexer/{INDEXER_NAME}")),
            json!({"indexer": INDEXER_NAME, "reason": probe_error}),
        )],
        delivered,
        "the probe stored the indexer failing ({probe_error}) and the subscriber hears of it once",
    );
}

async fn seed(storage: &Storage, indexer_base: &str, hook_url: &str) {
    storage
        .indexers()
        .create(&NewIndexer {
            name: INDEXER_NAME.to_owned(),
            kind: TrackerKind::Torznab,
            url: format!("{indexer_base}/api"),
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new("test-key".to_owned())),
            categories: cider_storage::test_util::categories(&[2040]),
            enabled: true,
            priority: 0,
            timeout_secs: None,
            created_at: SEED_UNIX,
        })
        .await
        .expect("create indexer");
    boot_inputs::seed_subscriber(storage, "ops", "cider.indexer.*", hook_url, SEED_UNIX).await;
    boot_inputs::allow_private_egress(storage, SEED_UNIX, |_| {}).await;
}

async fn await_probe_failure(db_path: &Path) -> String {
    let storage = Storage::open(db_path).await.expect("open the live db");
    let error = daemon::eventually(
        Duration::from_secs(20),
        Duration::from_millis(200),
        async || {
            let indexers = storage.indexers().list().await.expect("list indexers");
            indexers
                .iter()
                .find_map(|row| {
                    row.sit_out
                        .as_ref()
                        .map(|run| run.detail().as_str().to_owned())
                })
                .ok_or_else(|| {
                    "the health probe did not record the indexer failing within 20s".to_owned()
                })
        },
    )
    .await;
    storage.close().await;
    error
}

async fn failed_events(webhook: &MockServer, within: Duration) -> Vec<(Value, Value)> {
    let deadline = Instant::now() + within;
    loop {
        let received = webhook
            .received_requests()
            .await
            .expect("request recording is enabled on the webhook mock");
        let failed: Vec<(Value, Value)> = received
            .iter()
            .filter_map(|req| serde_json::from_slice::<Value>(&req.body).ok())
            .filter(|body| body["type"] == FAILED_EVENT_TYPE)
            .map(|body| (body["subject"].clone(), body["data"].clone()))
            .collect();
        if !failed.is_empty() || deadline <= Instant::now() {
            return failed;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
