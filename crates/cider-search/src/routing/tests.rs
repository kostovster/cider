use std::sync::Arc;

use cider_common::settings_validation::EgressPolicy;
use cider_core::{DownloadClientAuthKind, DownloadClientKind, TrackerKind};
use cider_download::{DownloadError, ReleaseUrl, ReleaseUrlKind};
use cider_storage::test_util::{self, TestStorage, storage};
use cider_storage::{NewDownloadClient, Storage};
use url::Url;
use wiremock::matchers::{body_partial_json, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::AdapterCache;
use crate::error::SearchServiceError;
use crate::fixtures::{
    NZB_BYTES, QBIT_HASH, create_indexer_of_kind, dialling_cache, grab_the_nzb, grabbed_as,
    grabbed_on, qbit_add_mock, sabnzbd_accepting, usenet_indexer_serving_the_nzb, with_qbit,
    with_sabnzbd,
};
use crate::service::{GrabRelease, SearchService};

use super::{ClientRouter as _, NZB_NEEDS_USENET_CLIENT, RoutedClient, StoredClients};

// Link-local: refused whatever the operator's opt-in says.
const ALWAYS_BLOCKED_CLIENT_URL: &str = "http://169.254.169.254:8080";
// Refused until the operator turns on local-network addresses.
const PRIVATE_CLIENT_URL: &str = "http://192.168.1.10:8080";
// A public host; building its client dials nothing.
const PUBLIC_CLIENT_URL: &str = "https://qbit.example";

#[test]
fn an_nzb_release_names_the_usenet_clients_it_needs() {
    let nzb = ReleaseUrl::NzbFile {
        url: Url::parse("http://indexer.example/get/1.nzb").expect("nzb url parses"),
        content: None,
    };
    assert_eq!(
        format!("no enabled download client can service this release: {NZB_NEEDS_USENET_CLIENT}"),
        super::unserviceable_release_message(&nzb),
    );
}

#[tokio::test]
async fn a_usenet_grab_with_no_usenet_client_is_refused_before_any_fetch() {
    let TestStorage { storage, dir: _dir } = storage().await;
    with_qbit(&storage, &qbit_add_mock().await).await;
    let indexer = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(NZB_BYTES, "application/x-nzb"))
        .expect(0)
        .mount(&indexer)
        .await;
    create_indexer_of_kind(
        &storage,
        "usenet",
        TrackerKind::Newznab,
        format!("{}/api", indexer.uri()),
    )
    .await;

    let err = SearchService::new(&storage, dialling_cache())
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                download_url: format!("{}/getnzb/1.nzb?apikey=k", indexer.uri()),
                indexer: Some("usenet".to_owned()),
            },
            None,
            None,
            100,
        )
        .await
        .expect_err("no enabled client takes an NZB");

    assert!(
        matches!(
            cider_common::error::CiderError::from(err),
            cider_common::error::CiderError::BadRequest(reason)
                if reason == "no enabled download client can service this release: an .nzb \
                                  release needs an enabled SABnzbd or NZBGet download client"
        ),
        "the grab is a 400 naming the clients an NZB needs",
    );
    assert!(
        storage
            .grab_history()
            .list()
            .await
            .expect("list")
            .is_empty(),
        "a refused grab records nothing",
    );
    // The indexer's `expect(0)` verifies on drop: the NZB was never fetched.
    storage.close().await;
}

#[tokio::test]
async fn a_newznab_release_routes_to_sabnzbd_beside_qbittorrent() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = MockServer::builder().start().await;
    with_qbit(&storage, &qbittorrent).await;
    let sabnzbd = sabnzbd_accepting("SABnzbd_nzo_1", 1).await;
    let sab_id = with_sabnzbd(&storage, &sabnzbd).await;
    let indexer = usenet_indexer_serving_the_nzb(&storage).await;

    grab_the_nzb(&storage, &indexer).await;

    assert_eq!(
        vec![sab_id],
        grabbed_on(&storage).await,
        "the NZB went to SABnzbd"
    );
    assert!(
        qbittorrent
            .received_requests()
            .await
            .expect("recorded")
            .is_empty(),
        "qBittorrent, the lower id, is never asked",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_newznab_release_routes_to_nzbget_when_it_is_the_lowest_usenet_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let nzbget = nzbget_accepting().await;
    let nzbget_id = with_nzbget(&storage, &nzbget).await;
    let sabnzbd = sabnzbd_accepting("SABnzbd_nzo_1", 0).await;
    with_sabnzbd(&storage, &sabnzbd).await;
    let indexer = usenet_indexer_serving_the_nzb(&storage).await;

    let ack = grab_the_nzb(&storage, &indexer).await;

    // Job 11, the first 16 hex of the SHA-256 of its NZB file name.
    assert_eq!(
        grabbed_as("11:7d30fdb5f53b11e9"),
        ack,
        "the lower-id NZBGet takes the job"
    );
    assert_eq!(
        vec![nzbget_id],
        grabbed_on(&storage).await,
        "the grab is recorded on NZBGet"
    );
    storage.close().await;
}

#[tokio::test]
async fn two_usenet_clients_route_to_the_lowest_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let first = sabnzbd_accepting("SABnzbd_nzo_first", 1).await;
    let first_id = with_sabnzbd(&storage, &first).await;
    let second = sabnzbd_accepting("SABnzbd_nzo_second", 0).await;
    with_sabnzbd(&storage, &second).await;
    let indexer = usenet_indexer_serving_the_nzb(&storage).await;

    let ack = grab_the_nzb(&storage, &indexer).await;

    assert_eq!(
        grabbed_as("SABnzbd_nzo_first"),
        ack,
        "the lower-id SABnzbd takes the job"
    );
    assert_eq!(
        vec![first_id],
        grabbed_on(&storage).await,
        "the grab is recorded on the lower-id SABnzbd"
    );
    storage.close().await;
}

// Password mode with no username or password: permitted, but it does not build.
fn qbit_without_login() -> NewDownloadClient {
    NewDownloadClient {
        auth_kind: DownloadClientAuthKind::Password,
        ..qbit_row(PUBLIC_CLIENT_URL)
    }
}

fn qbit_row(url: &str) -> NewDownloadClient {
    test_util::new_download_client(
        &format!("qbit at {url}"),
        DownloadClientKind::Qbittorrent,
        url,
    )
}

#[tokio::test]
async fn a_grab_whose_lowest_capable_client_is_egress_blocked_lands_on_the_next() {
    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .download_clients()
        .create(&qbit_row(ALWAYS_BLOCKED_CLIENT_URL))
        .await
        .expect("create the blocked client");
    let server = qbit_add_mock().await;
    with_qbit(&storage, &server).await;

    let ack = SearchService::new(&storage, dialling_cache())
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .map(|ack| ack.external_id);

    assert_eq!(
        (Ok(Some(QBIT_HASH.to_owned())), vec![2]),
        (
            ack.map_err(|err| err.to_string()),
            grabbed_on(&storage).await
        ),
        "the grab passes over the blocked client 1 and lands on client 2",
    );
    storage.close().await;
}

#[derive(Debug, PartialEq, Eq)]
enum Routed {
    To(i64),
    EgressBlocked,
    Unbuildable,
    Other(String),
}

fn routed(outcome: &Result<RoutedClient, SearchServiceError>) -> Routed {
    match outcome {
        Ok(chosen) => Routed::To(chosen.id),
        Err(SearchServiceError::EgressBlocked(_)) => Routed::EgressBlocked,
        Err(SearchServiceError::Download(DownloadError::Rejected { .. })) => Routed::Unbuildable,
        Err(other) => Routed::Other(other.to_string()),
    }
}

// A flip of the opt-in between the two routes would let the private row
// build; one router keeps the verdict its first route read.
#[tokio::test]
async fn a_router_answers_accepts_any_exactly_when_a_route_lands_and_takes_each_verdict_once() {
    let magnet = ReleaseUrl::Magnet("magnet:?xt=urn:btih:deadbeef".to_owned());
    let cases = [
        (
            "blocked, permitted",
            vec![qbit_row(PRIVATE_CLIENT_URL), qbit_row(PUBLIC_CLIENT_URL)],
        ),
        ("blocked alone", vec![qbit_row(PRIVATE_CLIENT_URL)]),
        (
            "unbuildable, permitted",
            vec![qbit_without_login(), qbit_row(PUBLIC_CLIENT_URL)],
        ),
        ("unbuildable alone", vec![qbit_without_login()]),
    ];
    let mut seen = Vec::new();
    for (case, rows) in cases {
        let TestStorage { storage, dir: _dir } = storage().await;
        for row in &rows {
            storage
                .download_clients()
                .create(row)
                .await
                .expect("create client");
        }
        let policy = EgressPolicy::new(false);
        let router = StoredClients::new(storage.clone(), AdapterCache::with_policy(policy.clone()));

        let accepts = router
            .accepts_any(ReleaseUrlKind::Magnet)
            .await
            .expect("the rows read");
        let first = router.route(&magnet).await;
        policy.set_allow_private(true);
        let second = router.route(&magnet).await;
        let same_client = match (&first, &second) {
            (Ok(first), Ok(second)) => Arc::ptr_eq(&first.client, &second.client),
            _ => true,
        };
        seen.push((case, accepts, routed(&first), routed(&second), same_client));
        storage.close().await;
    }

    assert_eq!(
        vec![
            (
                "blocked, permitted",
                true,
                Routed::To(2),
                Routed::To(2),
                true
            ),
            (
                "blocked alone",
                false,
                Routed::EgressBlocked,
                Routed::EgressBlocked,
                true
            ),
            (
                "unbuildable, permitted",
                true,
                Routed::To(2),
                Routed::To(2),
                true
            ),
            (
                "unbuildable alone",
                false,
                Routed::Unbuildable,
                Routed::Unbuildable,
                true
            ),
        ],
        seen,
        "accepts_any is false exactly when the route fails, and a second route of one \
             router answers what the first did, with the same client",
    );
}

// An NZBGet that takes one NZB as job 11 and then lists it.
async fn nzbget_accepting() -> MockServer {
    let server = MockServer::start().await;
    // Assembled: NZBGet's reply to an append and its group list after it.
    Mock::given(method("POST"))
        .and(body_partial_json(serde_json::json!({"method": "append"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"version": "1.1", "result": 11})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_partial_json(
            serde_json::json!({"method": "listgroups"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "version": "1.1",
            "result": [{
                "NZBID": 11,
                "NZBName": "The.Matrix.1999.1080p.WEB-DL-FLUX",
                "NZBFilename": "The.Matrix.1999.1080p.WEB-DL-FLUX.nzb",
                "Kind": "NZB",
                "Category": "cider",
                "Status": "QUEUED",
                "FileSizeLo": 4400,
                "FileSizeHi": 0,
                "RemainingSizeLo": 4400,
                "RemainingSizeHi": 0
            }]
        })))
        .mount(&server)
        .await;
    server
}

async fn with_nzbget(storage: &Storage, server: &MockServer) -> i64 {
    storage
        .download_clients()
        .create(&NewDownloadClient {
            auth_kind: DownloadClientAuthKind::Password,
            username: Some("nzbget".to_owned()),
            password: Some("nzbget-pass".to_owned()),
            ..test_util::new_download_client("nzbget", DownloadClientKind::Nzbget, &server.uri())
        })
        .await
        .expect("create client")
        .id
}
