#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;

use cider_common::log_capture::LogCapture;
use cider_common::settings_validation::EgressPolicy;
use cider_core::{ApiKeyCredential, IndexerAuth, TrackerKind};
use cider_search::{AdapterCache, SearchService};
use cider_storage::NewIndexer;
use cider_storage::test_util::{self, TestStorage, storage};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn indexer_failure_is_logged_on_one_bounded_line() {
    let capture = LogCapture::ciderd();
    let server = MockServer::builder().start().await;
    Mock::given(wiremock::matchers::method("GET"))
        .respond_with(
            ResponseTemplate::new(502)
                .set_body_string(format!("MARK_tracker_title\r\n{}\n", "p".repeat(3000))),
        )
        .mount(&server)
        .await;
    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new("indexer-apikey".to_owned())),
            ..test_util::new_indexer(
                "failing-tracker",
                TrackerKind::Newznab,
                &format!("{}/api", server.uri()),
                &[2040],
            )
        })
        .await
        .expect("create indexer");
    // The tracker is a wiremock server on 127.0.0.1, which the egress guard's
    // fail-closed default refuses; the test carries the operator's opt-in.
    let service = SearchService::new(&storage, AdapterCache::with_policy(EgressPolicy::new(true)));

    let found = service
        .search(
            "the matrix",
            &BTreeSet::new(),
            &[],
            cider_search::default_profile(),
        )
        .await
        .expect("a failing indexer does not fail the search");

    assert!(found.releases.is_empty(), "the only indexer failed");
    let output = capture.text();
    assert!(
        capture.has_line_with(&[
            "search: indexer failed or timed out",
            r"MARK_tracker_title\r\npppp",
            "…"
        ]),
        "the indexer failure must stay on its line, escaped and cut; captured:\n{output}",
    );
    assert!(
        !output.contains(&"p".repeat(600)),
        "the logged excerpt must be bounded; captured:\n{output}",
    );
    let [failure] = found.failures.as_slice() else {
        panic!(
            "exactly the failing indexer is reported: {:?}",
            found.failures
        );
    };
    assert_eq!(
        "failing-tracker", failure.indexer,
        "the failure names the indexer"
    );
    assert!(
        capture.has_line_with(&[
            "search: indexer failed or timed out",
            failure.reason.as_str()
        ]),
        "the reported reason is the sentence the log line carries: {:?}; captured:\n{output}",
        failure.reason,
    );
    assert!(
        !failure.reason.contains("indexer-apikey"),
        "the reported reason never carries the indexer's key: {:?}",
        failure.reason,
    );
    storage.close().await;
}

#[tokio::test]
async fn a_rate_limited_indexer_warns_once_not_on_every_search() {
    const NAME: &str = "MARK_rate_limited_tracker";
    let capture = LogCapture::ciderd();
    let server = MockServer::builder().start().await;
    Mock::given(wiremock::matchers::method("GET"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new("indexer-apikey".to_owned())),
            ..test_util::new_indexer(
                NAME,
                TrackerKind::Newznab,
                &format!("{}/api", server.uri()),
                &[2040],
            )
        })
        .await
        .expect("create indexer");
    let service = SearchService::new(&storage, AdapterCache::with_policy(EgressPolicy::new(true)));

    for _ in 0..3 {
        service
            .search(
                "the matrix",
                &BTreeSet::new(),
                &[],
                cider_search::default_profile(),
            )
            .await
            .expect("a rate-limited indexer does not fail the search");
    }

    let output = capture.text();
    let lines_with = |needle: &str| {
        output
            .lines()
            .filter(|line| line.contains(NAME) && line.contains(needle))
            .count()
    };
    assert_eq!(
        1,
        lines_with("search: indexer failed or timed out"),
        "only the first search dials the rate-limited indexer; captured:\n{output}",
    );
    assert_eq!(
        1,
        lines_with("search: indexer rate limited"),
        "the start of a run of rate limits warns once; captured:\n{output}",
    );
    storage.close().await;
}
