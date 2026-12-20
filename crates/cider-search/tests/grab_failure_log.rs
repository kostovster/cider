// The release title is indexer-authored and the category is caller input, so both must reach the production log escaped on one line.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_common::log_capture::LogCapture;
use cider_common::settings_validation::EgressPolicy;
use cider_core::{
    ApiKeyCredential, DownloadClientAuthKind, DownloadClientKind, IndexerAuth, TrackerKind,
};
use cider_search::{AdapterCache, GrabRelease, SearchService};
use cider_storage::test_util::{self, TestStorage, storage};
use cider_storage::{NewDownloadClient, NewIndexer};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn grab_failure_logs_the_title_escaped_on_one_line() {
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _dir } = storage().await;
    let service = SearchService::new(
        &storage,
        AdapterCache::with_policy(EgressPolicy::new(false)),
    );

    let result = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "MARK_grab_failure\nFORGED level=INFO\u{202e}1080p".to_owned(),
                download_url: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"
                    .to_owned(),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await;

    assert!(result.is_err(), "no download client is configured");
    assert!(
        capture.has_line_with(&[
            "grab failed",
            r"MARK_grab_failure\nFORGED level=INFO\u{202e}1080p",
        ]),
        "the title stays on the warning's line with its line breaks and bidi override \
         escaped; captured:\n{}",
        capture.text(),
    );
    storage.close().await;
}

#[tokio::test]
async fn an_nzb_grab_failure_never_logs_its_link() {
    const PATH_KEY: &str = "MARK_nzb_path_key";
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new("indexer-apikey".to_owned())),
            ..test_util::new_indexer(
                "usenet",
                TrackerKind::Newznab,
                "https://indexer.example/api",
                &[2040],
            )
        })
        .await
        .expect("create indexer");
    storage
        .download_clients()
        .create(&test_util::new_download_client(
            "qbit",
            DownloadClientKind::Qbittorrent,
            "http://192.0.2.1:8080",
        ))
        .await
        .expect("create client");
    let service = SearchService::new(
        &storage,
        AdapterCache::with_policy(EgressPolicy::new(false)),
    );

    let result = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "MARK_nzb_grab_failure".to_owned(),
                download_url: format!(
                    "https://indexer.example/getnzb/{PATH_KEY}/1.nzb?apikey={PATH_KEY}"
                ),
                indexer: Some("usenet".to_owned()),
            },
            None,
            None,
            100,
        )
        .await;

    assert!(result.is_err(), "no enabled client takes an NZB");
    assert!(
        capture.has_line_with(&[
            "grab failed",
            "MARK_nzb_grab_failure",
            "an .nzb release needs an enabled SABnzbd or NZBGet download client",
        ]),
        "the warning names why the NZB went nowhere; captured:\n{}",
        capture.text(),
    );
    assert!(
        !capture.text().contains(PATH_KEY),
        "no captured line carries the link's path or query; captured:\n{}",
        capture.text(),
    );
    storage.close().await;
}

#[tokio::test]
async fn a_failed_nzb_fetch_on_a_sabnzbd_grab_logs_only_the_link_origin() {
    const PATH_KEY: &str = "MARK_sab_nzb_path_key";
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = MockServer::start().await;
    Mock::given(wiremock::matchers::method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&indexer)
        .await;
    storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new("indexer-apikey".to_owned())),
            ..test_util::new_indexer(
                "usenet",
                TrackerKind::Newznab,
                &format!("{}/api", indexer.uri()),
                &[2040],
            )
        })
        .await
        .expect("create indexer");
    // The NZB fetch fails before the client is dialled, so nothing listens here.
    storage
        .download_clients()
        .create(&NewDownloadClient {
            auth_kind: DownloadClientAuthKind::ApiKey,
            password: Some("sab-key".to_owned()),
            ..test_util::new_download_client(
                "sab",
                DownloadClientKind::Sabnzbd,
                "http://192.0.2.1:8080",
            )
        })
        .await
        .expect("create client");
    let service = SearchService::new(&storage, AdapterCache::with_policy(EgressPolicy::new(true)));

    let result = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "MARK_sab_nzb_grab_failure".to_owned(),
                download_url: format!(
                    "{}/getnzb/{PATH_KEY}/1.nzb?apikey={PATH_KEY}",
                    indexer.uri()
                ),
                indexer: Some("usenet".to_owned()),
            },
            None,
            None,
            100,
        )
        .await;

    assert!(result.is_err(), "the indexer refused the NZB");
    assert!(
        capture.has_line_with(&[
            "grab failed",
            "MARK_sab_nzb_grab_failure",
            &format!("NZB fetch from {}/<redacted>", indexer.uri()),
        ]),
        "the warning names the link by its origin; captured:\n{}",
        capture.text(),
    );
    assert!(
        !capture.text().contains(PATH_KEY),
        "no captured line carries the link's path or query; captured:\n{}",
        capture.text(),
    );
    storage.close().await;
}
