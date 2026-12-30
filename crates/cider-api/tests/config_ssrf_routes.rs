#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::time::Duration;

use axum::http::StatusCode;
use cider_api::RouterDeps;
use cider_api::test_util::{AdminApi, now};
use cider_common::settings_validation::EgressPolicy;
use cider_core::{
    DownloadClientAuthKind, DownloadClientKind, GrabStatus, Health, IndexerAuth, TrackerKind,
};
use cider_storage::test_util;
use cider_storage::{
    GrabbedBy, IndexerSearchOutcome, IndexerUpdate, Judge, NewDownloadClient, NewGrab, NewIndexer,
    ProbeReport, ProbeVerdict, Prober, SearchDial, SearchOutcomeKind, SourceCause,
};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const DAY: i64 = 86_400;

// One live policy cell reaches every leg, exactly as the composition root wires it, so a test can flip the opt-in mid-run through the real PUT.
async fn serve(allow_private: bool) -> AdminApi {
    let egress = EgressPolicy::new(allow_private);
    AdminApi::over(|storage| RouterDeps {
        // Production wires one cache carrying the same live policy cell the
        // write boundary uses (apps/ciderd/src/main.rs), so the harness must too
        // — otherwise the runtime-dial guard reads a policy the operator never
        // set.
        adapter_cache: cider_search::AdapterCache::with_policy(egress.clone()),
        egress,
        ..RouterDeps::for_tests(storage)
    })
    .await
}

// A public https indexer with no stored credential (so the credential-riding URL-change guard never fires and only the egress guard is under test).
fn indexer_body(url: &str) -> Value {
    json!({
        "name": "nz",
        "kind": "newznab",
        "url": url,
        "auth": { "kind": "none" },
        "categories": ["2000"],
        "enabled": true,
        "priority": 1,
    })
}

fn download_client_body(url: &str) -> Value {
    json!({
        "name": "qb",
        "kind": "qbittorrent",
        "url": url,
        "auth_kind": "subnet",
        "enabled": true,
    })
}

const PRIVATE_URLS: &[&str] = &[
    "http://169.254.169.254/latest/meta-data/",
    "http://127.0.0.1:8080/",
    "http://10.0.0.5:9117/",
    "http://192.168.1.10:8080/",
    "http://100.64.0.1:9117/",
    "http://[fd00::1]:8080/",
    // 127.0.0.1 in the deprecated `::a.b.c.d` compatible form — folded onto the
    // v4 rules, so it is gated exactly as the dotted literal is.
    "http://[::7f00:1]:8080/",
];

// The unroutable hosts the guard rejects whatever the operator opted into — no service ever legitimately answers on them.
const FORBIDDEN_URLS: &[&str] = &[
    "http://0.0.0.0:8080/",
    "http://255.255.255.255/",
    "http://224.0.0.1/",
    "http://[::]:8080/",
    "http://[ff02::1]:8080/",
];

const USERINFO_URLS: &[&str] = &[
    "https://user:pass@public.example.com/",
    "https://user@public.example.com/",
    "https://:pass@public.example.com/",
];

const INDEXER_USERINFO_REFUSAL: &str = "indexer url must not contain a username or password; \
     set the indexer's credentials under Authentication instead";

const DOWNLOAD_CLIENT_USERINFO_REFUSAL: &str = "download-client url must not contain a username \
     or password; set the client's credentials under Auth instead";

async fn create_indexer(h: &AdminApi, url: &str) -> i64 {
    let (status, body) = h
        .request("POST", "/api/indexers", Some(indexer_body(url)))
        .await;
    assert_eq!(StatusCode::CREATED, status, "seed indexer create: {body:?}");
    body["id"].as_i64().expect("indexer id")
}

async fn create_download_client(h: &AdminApi, url: &str) -> i64 {
    let (status, body) = h
        .request(
            "POST",
            "/api/download-clients",
            Some(download_client_body(url)),
        )
        .await;
    assert_eq!(StatusCode::CREATED, status, "seed client create: {body:?}");
    body["id"].as_i64().expect("client id")
}

fn requests_naming(url: &str) -> Vec<(&'static str, &'static str, Value)> {
    vec![
        ("POST", "/api/indexers", indexer_body(url)),
        (
            "POST",
            "/api/indexers/test",
            json!({ "mode": "new", "indexer": indexer_body(url) }),
        ),
        ("POST", "/api/download-clients", download_client_body(url)),
        (
            "POST",
            "/api/download-clients/test",
            json!({ "mode": "new", "download_client": download_client_body(url) }),
        ),
        (
            "PUT",
            "/api/plex-settings",
            json!({ "url": url, "token": "t" }),
        ),
        (
            "POST",
            "/api/plex-settings/test",
            json!({ "url": url, "token": "t" }),
        ),
        (
            "PUT",
            "/api/jellyfin-settings",
            json!({ "url": url, "api_key": "k" }),
        ),
        (
            "POST",
            "/api/jellyfin-settings/test",
            json!({ "url": url, "api_key": "k" }),
        ),
        ("PUT", "/api/subtitle-settings", subtitles_body(url)),
        ("POST", "/api/subtitle-settings/test", subtitles_body(url)),
    ]
}

fn subtitles_body(url: &str) -> Value {
    json!({
        "make_subtitles": true,
        "languages": ["es"],
        "url": url,
        "api_key": "k",
        "translating_model": "translategemma-27b",
        "listening_model": null,
    })
}

#[tokio::test]
async fn only_an_address_the_switch_admits_answers_with_the_local_network_s_code() {
    let h = serve(false).await;
    for (url, expected) in [
        ("http://192.168.1.20:8080/", "local_network_refused"),
        ("http://127.0.0.1:8080/", "local_network_refused"),
        ("http://localhost:8080/", "local_network_refused"),
        ("http://[::1]:8080/", "local_network_refused"),
        ("http://[::ffff:10.0.0.5]:8080/", "local_network_refused"),
        ("http://169.254.169.254/latest/meta-data/", "bad_request"),
        ("http://[::ffff:169.254.169.254]/", "bad_request"),
        ("http://[fe80::1]:8080/", "bad_request"),
        ("http://0.0.0.0:8080/", "bad_request"),
    ] {
        for (method, path, body) in requests_naming(url) {
            let (status, answer) = h.request(method, path, Some(body)).await;
            assert_eq!(
                (StatusCode::BAD_REQUEST, Some(expected)),
                (status, answer["code"].as_str()),
                "{method} {path} naming {url}: {answer:?}",
            );
        }
    }
    h.storage.close().await;
}

#[tokio::test]
async fn patch_indexer_private_url_rejected_without_opt_in() {
    let h = serve(false).await;
    let id = create_indexer(&h, "https://public.example.com").await;
    for raw in PRIVATE_URLS {
        let (status, body) = h
            .request(
                "PATCH",
                &format!("/api/indexers/{id}"),
                Some(json!({ "url": raw })),
            )
            .await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "must reject {raw}: {body:?}"
        );
    }
    // The rejected PATCH never reached storage — the stored URL is unchanged.
    let (_, list) = h.request("GET", "/api/indexers", None).await;
    assert_eq!(
        json!("https://public.example.com"),
        list[0]["url"],
        "no private URL was persisted",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn patch_indexer_private_url_allowed_with_opt_in_but_metadata_never() {
    let h = serve(true).await;
    let id = create_indexer(&h, "https://public.example.com").await;
    let (status, _) = h
        .request(
            "PATCH",
            &format!("/api/indexers/{id}"),
            Some(json!({ "url": "http://10.0.0.5:9117/" })),
        )
        .await;
    assert_eq!(StatusCode::OK, status, "RFC1918 allowed once opted in");
    // Link-local / cloud-metadata stays rejected even with the opt-in.
    let (status, _) = h
        .request(
            "PATCH",
            &format!("/api/indexers/{id}"),
            Some(json!({ "url": "http://169.254.169.254/" })),
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status, "metadata never allowed");
    h.storage.close().await;
}

#[tokio::test]
async fn patch_indexer_public_url_succeeds() {
    let h = serve(false).await;
    let id = create_indexer(&h, "https://public.example.com").await;
    let (status, _) = h
        .request(
            "PATCH",
            &format!("/api/indexers/{id}"),
            Some(json!({ "url": "https://other.example.com" })),
        )
        .await;
    assert_eq!(StatusCode::OK, status, "public URL still succeeds");
    h.storage.close().await;
}

#[tokio::test]
async fn create_indexer_private_url_rejected_without_opt_in() {
    let h = serve(false).await;
    for raw in PRIVATE_URLS {
        let (status, body) = h
            .request("POST", "/api/indexers", Some(indexer_body(raw)))
            .await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "create guarded too, must reject {raw}: {body:?}"
        );
    }
    h.storage.close().await;
}

#[tokio::test]
async fn create_indexer_forbidden_url_rejected_even_with_opt_in() {
    let h = serve(true).await;
    for raw in FORBIDDEN_URLS {
        let (status, body) = h
            .request("POST", "/api/indexers", Some(indexer_body(raw)))
            .await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "opt-in must not reach {raw}: {body:?}"
        );
    }
    h.storage.close().await;
}

#[tokio::test]
async fn patch_indexer_forbidden_url_rejected_even_with_opt_in() {
    let h = serve(true).await;
    let id = create_indexer(&h, "https://public.example.com").await;
    for raw in FORBIDDEN_URLS {
        let (status, body) = h
            .request(
                "PATCH",
                &format!("/api/indexers/{id}"),
                Some(json!({ "url": raw })),
            )
            .await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "opt-in must not reach {raw}: {body:?}"
        );
    }
    h.storage.close().await;
}

#[tokio::test]
async fn patch_download_client_private_url_rejected_without_opt_in() {
    let h = serve(false).await;
    let id = create_download_client(&h, "https://public.example.com").await;
    for raw in PRIVATE_URLS {
        let (status, body) = h
            .request(
                "PATCH",
                &format!("/api/download-clients/{id}"),
                Some(json!({ "url": raw })),
            )
            .await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "must reject {raw}: {body:?}"
        );
    }
    let (_, list) = h.request("GET", "/api/download-clients", None).await;
    assert_eq!(
        json!("https://public.example.com"),
        list[0]["url"],
        "no private URL was persisted",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn patch_download_client_private_url_allowed_with_opt_in_but_metadata_never() {
    let h = serve(true).await;
    let id = create_download_client(&h, "https://public.example.com").await;
    let (status, _) = h
        .request(
            "PATCH",
            &format!("/api/download-clients/{id}"),
            Some(json!({ "url": "http://10.0.0.5:9091/" })),
        )
        .await;
    assert_eq!(StatusCode::OK, status, "RFC1918 allowed once opted in");
    let (status, _) = h
        .request(
            "PATCH",
            &format!("/api/download-clients/{id}"),
            Some(json!({ "url": "http://169.254.169.254/" })),
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status, "metadata never allowed");
    h.storage.close().await;
}

#[tokio::test]
async fn patch_download_client_public_url_succeeds() {
    let h = serve(false).await;
    let id = create_download_client(&h, "https://public.example.com").await;
    let (status, _) = h
        .request(
            "PATCH",
            &format!("/api/download-clients/{id}"),
            Some(json!({ "url": "https://other.example.com" })),
        )
        .await;
    assert_eq!(StatusCode::OK, status, "public URL still succeeds");
    h.storage.close().await;
}

#[tokio::test]
async fn create_download_client_private_url_rejected_without_opt_in() {
    let h = serve(false).await;
    for raw in PRIVATE_URLS {
        let (status, body) = h
            .request(
                "POST",
                "/api/download-clients",
                Some(download_client_body(raw)),
            )
            .await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "create guarded too, must reject {raw}: {body:?}"
        );
    }
    h.storage.close().await;
}

#[tokio::test]
async fn create_download_client_forbidden_url_rejected_even_with_opt_in() {
    let h = serve(true).await;
    for raw in FORBIDDEN_URLS {
        let (status, body) = h
            .request(
                "POST",
                "/api/download-clients",
                Some(download_client_body(raw)),
            )
            .await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "opt-in must not reach {raw}: {body:?}"
        );
    }
    h.storage.close().await;
}

#[tokio::test]
async fn patch_download_client_forbidden_url_rejected_even_with_opt_in() {
    let h = serve(true).await;
    let id = create_download_client(&h, "https://public.example.com").await;
    for raw in FORBIDDEN_URLS {
        let (status, body) = h
            .request(
                "PATCH",
                &format!("/api/download-clients/{id}"),
                Some(json!({ "url": raw })),
            )
            .await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "opt-in must not reach {raw}: {body:?}"
        );
    }
    h.storage.close().await;
}

#[tokio::test]
async fn test_indexer_rejects_a_legacy_private_stored_url() {
    // A row written before the write-boundary guard existed never passed it, so
    // the probe is the exploitable egress and must guard the stored URL itself.
    let h = serve(false).await;
    let record = h
        .storage
        .indexers()
        .create(&NewIndexer {
            name: "legacy".to_owned(),
            kind: TrackerKind::Newznab,
            url: "http://127.0.0.1:9/".to_owned(),
            auth: IndexerAuth::None,
            categories: test_util::categories(&[2000]),
            enabled: true,
            priority: 1,
            timeout_secs: None,
            created_at: 1,
        })
        .await
        .expect("seed legacy indexer");
    let (status, body) = h
        .request("POST", &format!("/api/indexers/{}/test", record.id), None)
        .await;
    // The guard sits inside `probe_indexer`, so the probe reports a verdict
    // carrying the guard's own wording rather than rejecting the request.
    // Nothing is dialled either way.
    assert_eq!(
        StatusCode::OK,
        status,
        "the probe runs and reports a verdict: {body:?}"
    );
    assert_eq!(
        Some("local_network_refused"),
        body.get("status").and_then(Value::as_str),
        "a stored url the switch refuses says so: {body:?}"
    );
    assert!(
        body.get("detail")
            .and_then(Value::as_str)
            .is_some_and(|detail| detail.starts_with("indexer url")),
        "the verdict carries the egress guard's wording: {body:?}"
    );
    h.storage.close().await;
}

#[tokio::test]
async fn test_download_client_rejects_a_legacy_private_stored_url() {
    let h = serve(false).await;
    let record = h
        .storage
        .download_clients()
        .create(&NewDownloadClient {
            name: "legacy".to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: "http://127.0.0.1:9/".to_owned(),
            auth_kind: DownloadClientAuthKind::Subnet,
            username: None,
            password: None,
            path_mappings: Vec::new(),
            downloads_dir: None,
            enabled: true,
            created_at: 1,
        })
        .await
        .expect("seed legacy download client");
    let (status, body) = h
        .request(
            "POST",
            &format!("/api/download-clients/{}/test", record.id),
            None,
        )
        .await;
    // As the indexer probe above: the guard lives inside
    // `probe_download_client`, so a blocked stored url is not dialled and the
    // verdict lands on the row.
    assert_eq!(
        StatusCode::OK,
        status,
        "the probe runs and reports a verdict: {body:?}"
    );
    assert_eq!(
        Some("local_network_refused"),
        body.get("status").and_then(Value::as_str),
        "a stored url the switch refuses says so: {body:?}"
    );
    assert!(
        body.get("detail")
            .and_then(Value::as_str)
            .is_some_and(|detail| detail.starts_with("download-client url")),
        "the verdict carries the egress guard's wording: {body:?}"
    );
    let stored = h
        .storage
        .download_clients()
        .by_id(record.id)
        .await
        .expect("by_id")
        .expect("some");
    assert_eq!(
        Some(Health::Unhealthy),
        stored.health,
        "the probe persists the verdict so Settings names the reason without re-probing",
    );
    h.storage.close().await;
}

// Seed a download-client row straight through the repo, bypassing the write boundary — the legacy shape a runtime dial must re-check for itself.
async fn seed_download_client(h: &AdminApi, url: &str) -> i64 {
    h.storage
        .download_clients()
        .create(&NewDownloadClient {
            name: "legacy".to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: url.to_owned(),
            auth_kind: DownloadClientAuthKind::Subnet,
            username: None,
            password: None,
            path_mappings: Vec::new(),
            downloads_dir: None,
            enabled: true,
            created_at: 1,
        })
        .await
        .expect("seed download client")
        .id
}

#[tokio::test]
async fn queue_item_read_rejects_a_legacy_private_stored_download_client() {
    // The background dial: a row written before the write guard existed —
    // or while the opt-in was on — is dialled by the reconcile / queue-poll /
    // RSS / import loops forever. `GET /api/queue/{id}` asks the clients through
    // the same translator, so it is the observable proxy for that dial.
    let h = serve(false).await;
    seed_download_client(&h, "http://127.0.0.1:9/").await;

    let (status, body) = h.request("GET", "/api/queue/abcdef", None).await;

    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "the runtime dial must not reach a private stored url: {body:?}"
    );
    h.storage.close().await;
}

#[tokio::test]
async fn grab_rejects_a_legacy_private_stored_download_client() {
    // No manual-verb bypass: the SSRF target is the same stored URL whether a
    // 60s tick or an operator triggers the dial, and `/test` is already a
    // guarded manual verb.
    let h = serve(false).await;
    seed_download_client(&h, "http://192.168.1.10:8080/").await;

    let (status, body) = h
        .request(
            "POST",
            "/api/grab",
            Some(json!({
                "release_id": "rid-1",
                "title": "Some Release 1080p",
                "download_url": "magnet:?xt=urn:btih:deadbeef",
            })),
        )
        .await;

    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "a manual grab must not reach a private stored url either: {body:?}"
    );
    h.storage.close().await;
}

// One status and one body for "no accepting client" on every grab route: a
// magnet with only a Soulseek client enabled.
#[tokio::test]
async fn no_accepting_client_is_a_400_on_every_grab_route() {
    let h = serve(false).await;
    h.storage
        .download_clients()
        .create(&NewDownloadClient {
            name: "slskd".to_owned(),
            kind: DownloadClientKind::Soulseek,
            url: "https://slskd.example/".to_owned(),
            auth_kind: DownloadClientAuthKind::ApiKey,
            username: None,
            password: Some("slskd-key".to_owned()),
            path_mappings: Vec::new(),
            downloads_dir: Some("/downloads".to_owned()),
            enabled: true,
            created_at: 1,
        })
        .await
        .expect("seed a soulseek client");

    let (status, body) = h
        .request(
            "POST",
            "/api/grab",
            Some(json!({
                "release_id": "rid-1",
                "title": "Some Release 1080p",
                "download_url": "magnet:?xt=urn:btih:rid",
            })),
        )
        .await;

    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "a release no client accepts is a 400: {body:?}",
    );
    let expected = cider_search::unserviceable_release_message(
        &cider_search::parse_release_url("magnet:?xt=urn:btih:rid").expect("a magnet"),
    );
    assert_eq!(
        Some(expected.as_str()),
        body.get("message").and_then(Value::as_str),
        "the 400 names the client the release needs",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn queue_remove_rejects_a_legacy_private_stored_download_client() {
    let h = serve(false).await;
    seed_download_client(&h, "http://10.0.0.5:8080/").await;

    let (status, body) = h.request("DELETE", "/api/queue/abcdef", None).await;

    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "an operator queue verb must not reach a private stored url: {body:?}"
    );
    h.storage.close().await;
}

#[tokio::test]
async fn queue_pause_rejects_a_legacy_private_stored_download_client() {
    let h = serve(false).await;
    seed_download_client(&h, "http://172.16.0.9:8080/").await;

    let (status, body) = h.request("POST", "/api/queue/abcdef/pause", None).await;

    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "an operator queue verb must not reach a private stored url: {body:?}"
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_loopback_download_client_still_dials_when_allow_private_is_set() {
    // The regression that would hurt most: nearly every cider install runs
    // qBittorrent on localhost, and production's own two clients are on
    // `http://localhost:8082` and `http://127.0.0.1:5030` with allow_private on.
    // If the boot-resolved policy failed to reach the runtime dial, every
    // download would stop. This pins the whole plumbing — webhooks row →
    // CiderdConfig.webhooks.allow_private → AdapterCache policy → translator.
    let qbit = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/api/v2/torrents/info"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "hash": "abcdef", "name": "Some Release 1080p", "category": "cider",
                "progress": 0.5_f32, "state": "downloading", "size": 1000_u64,
                "downloaded": 500_u64, "dlspeed": 0_u64, "eta": -1_i64,
                "save_path": "/dl", "content_path": "/dl/Some Release 1080p"
            }])),
        )
        .mount(&qbit)
        .await;

    let h = serve(true).await;
    seed_download_client(&h, &qbit.uri()).await;

    let (status, body) = h.request("GET", "/api/queue/abcdef", None).await;

    assert_eq!(
        StatusCode::OK,
        status,
        "an opted-in loopback client must still be dialled: {body:?}"
    );
    assert_eq!(
        Some("abcdef"),
        body.get("id").and_then(Value::as_str),
        "the client's own item is served: {body:?}"
    );
    h.storage.close().await;
}

// The qBittorrent endpoint `probe_download_client`'s health check dials, so a permitted probe of the mock reports healthy instead of a connection error.
const QBIT_WEB_API_VERSION_PATH: &str = "/api/v2/app/webapiVersion";

// The surface takes a whole row, so a partial body is a 400.
async fn put_allow_private(h: &AdminApi, allow_private: bool) {
    let (status, body) = h
        .request(
            "PUT",
            "/api/webhooks-settings",
            Some(json!({
                "workers": 4,
                "allow_private": allow_private,
                "import_poll_secs": 15,
                "rss_sync_secs": 120,
                "rss_min_recheck_secs": 600,
                "episode_sync_horizon_secs": 3600,
            })),
        )
        .await;
    assert_eq!(StatusCode::OK, status, "the opt-in must persist: {body:?}");
    assert_eq!(
        json!(allow_private),
        body["allow_private"],
        "the stored row must echo the new opt-in: {body:?}",
    );
}

async fn patch_client_url(h: &AdminApi, id: i64, url: &str) -> StatusCode {
    let (status, _) = h
        .request(
            "PATCH",
            &format!("/api/download-clients/{id}"),
            Some(json!({ "url": url })),
        )
        .await;
    status
}

// `None` on a healthy probe, which only a real dial can produce.
async fn probe_client(h: &AdminApi, id: i64) -> (String, Option<String>) {
    let (status, body) = h
        .request("POST", &format!("/api/download-clients/{id}/test"), None)
        .await;
    assert_eq!(
        StatusCode::OK,
        status,
        "the probe reports a verdict: {body:?}"
    );
    (
        body["status"].as_str().unwrap_or_default().to_owned(),
        body.get("detail")
            .and_then(Value::as_str)
            .map(str::to_owned),
    )
}

#[tokio::test]
async fn flipping_the_opt_in_reaches_the_write_boundary_and_the_runtime_dial_without_a_restart() {
    // Both legs read one live policy cell, so a PUT that persists a new
    // opt-in must move them together — and neither may keep enforcing the value
    // the process booted with. The mock binds loopback, which is exactly what
    // the opt-in gates, and its request count is the proof that a blocked probe
    // never dialled and a permitted one did.
    let lan_client = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(QBIT_WEB_API_VERSION_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string("2.11.2"))
        .mount(&lan_client)
        .await;
    let lan_url = lan_client.uri();

    let h = serve(false).await;
    // Seeded past the write boundary, the way a row predating the guard exists:
    // the dial leg needs something private already stored to probe.
    let stored = h
        .storage
        .download_clients()
        .create(&NewDownloadClient {
            name: "lan qbit".to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: lan_url.clone(),
            auth_kind: DownloadClientAuthKind::Subnet,
            username: None,
            password: None,
            path_mappings: Vec::new(),
            downloads_dir: None,
            enabled: true,
            created_at: 1,
        })
        .await
        .expect("seed a private-url download client");

    assert_eq!(
        StatusCode::BAD_REQUEST,
        patch_client_url(&h, stored.id, &lan_url).await,
        "booted without the opt-in, the write boundary must refuse the LAN url",
    );
    let (status, detail) = probe_client(&h, stored.id).await;
    assert_eq!("local_network_refused", status);
    assert!(
        detail
            .as_deref()
            .is_some_and(|detail| detail.starts_with("download-client url")),
        "the dial leg must refuse with the guard's own wording, got {detail:?}",
    );
    assert_eq!(
        0,
        lan_client
            .received_requests()
            .await
            .unwrap_or_default()
            .len(),
        "a refused probe must never have dialled the private host",
    );

    put_allow_private(&h, true).await;

    assert_eq!(
        StatusCode::OK,
        patch_client_url(&h, stored.id, &lan_url).await,
        "the same running process must now accept the LAN url at the write boundary",
    );
    let (status, detail) = probe_client(&h, stored.id).await;
    assert_healthy(&status, detail.as_deref());
    assert_eq!(
        1,
        lan_client
            .received_requests()
            .await
            .unwrap_or_default()
            .len(),
        "the permitted probe must have reached the private host",
    );

    put_allow_private(&h, false).await;

    assert_eq!(
        StatusCode::BAD_REQUEST,
        patch_client_url(&h, stored.id, &lan_url).await,
        "turning the opt-in back off must re-close the write boundary",
    );
    let (status, detail) = probe_client(&h, stored.id).await;
    assert_eq!("local_network_refused", status);
    assert!(
        detail
            .as_deref()
            .is_some_and(|detail| detail.starts_with("download-client url")),
        "and re-close the dial, got {detail:?}",
    );
    assert_eq!(
        1,
        lan_client
            .received_requests()
            .await
            .unwrap_or_default()
            .len(),
        "the re-closed probe must not have dialled again",
    );

    h.storage.close().await;
}

// A healthy verdict is only reachable through a real dial, so it is the dial leg's positive assertion.
fn assert_healthy(status: &str, detail: Option<&str>) {
    assert_eq!("healthy", status, "the permitted probe reached the mock");
    assert_eq!(None, detail, "a healthy verdict carries no failure detail");
}

fn assert_refused_with(sentence: &str, raw: &str, status: StatusCode, body: &Value) {
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "must refuse {raw}: {body:?}"
    );
    assert!(
        body.to_string().contains(sentence),
        "the refusal of {raw} names the fix: {body:?}"
    );
}

#[tokio::test]
async fn an_indexer_url_with_a_username_or_password_is_refused_at_every_write() {
    let h = serve(false).await;
    let id = create_indexer(&h, "https://public.example.com").await;
    for raw in USERINFO_URLS {
        let (status, body) = h
            .request("POST", "/api/indexers", Some(indexer_body(raw)))
            .await;
        assert_refused_with(INDEXER_USERINFO_REFUSAL, raw, status, &body);

        let (status, body) = h
            .request(
                "PATCH",
                &format!("/api/indexers/{id}"),
                Some(json!({ "url": raw })),
            )
            .await;
        assert_refused_with(INDEXER_USERINFO_REFUSAL, raw, status, &body);

        let (status, body) = h
            .request(
                "POST",
                "/api/indexers/test",
                Some(json!({ "mode": "new", "indexer": indexer_body(raw) })),
            )
            .await;
        assert_refused_with(INDEXER_USERINFO_REFUSAL, raw, status, &body);

        let (status, body) = h
            .request(
                "POST",
                "/api/indexers/test",
                Some(json!({ "mode": "existing", "id": id, "changes": { "url": raw } })),
            )
            .await;
        assert_refused_with(INDEXER_USERINFO_REFUSAL, raw, status, &body);
    }
    let (_, list) = h.request("GET", "/api/indexers", None).await;
    assert_eq!(
        json!(["https://public.example.com"]),
        json!(
            list.as_array()
                .expect("indexer list")
                .iter()
                .map(|row| row["url"].clone())
                .collect::<Vec<_>>()
        ),
        "no URL carrying credentials was persisted",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_download_client_url_with_a_username_or_password_is_refused_at_every_write() {
    let h = serve(false).await;
    let id = create_download_client(&h, "https://public.example.com").await;
    for raw in USERINFO_URLS {
        let (status, body) = h
            .request(
                "POST",
                "/api/download-clients",
                Some(download_client_body(raw)),
            )
            .await;
        assert_refused_with(DOWNLOAD_CLIENT_USERINFO_REFUSAL, raw, status, &body);

        let (status, body) = h
            .request(
                "PATCH",
                &format!("/api/download-clients/{id}"),
                Some(json!({ "url": raw })),
            )
            .await;
        assert_refused_with(DOWNLOAD_CLIENT_USERINFO_REFUSAL, raw, status, &body);

        let (status, body) = h
            .request(
                "POST",
                "/api/download-clients/test",
                Some(json!({ "mode": "new", "download_client": download_client_body(raw) })),
            )
            .await;
        assert_refused_with(DOWNLOAD_CLIENT_USERINFO_REFUSAL, raw, status, &body);

        let (status, body) = h
            .request(
                "POST",
                "/api/download-clients/test",
                Some(json!({ "mode": "existing", "id": id, "changes": { "url": raw } })),
            )
            .await;
        assert_refused_with(DOWNLOAD_CLIENT_USERINFO_REFUSAL, raw, status, &body);
    }
    let stored = h
        .storage
        .download_clients()
        .by_id(id)
        .await
        .expect("the client row reads back")
        .expect("the client created above is stored");
    assert_eq!(
        "https://public.example.com", stored.url,
        "no URL carrying credentials was persisted",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_stored_download_client_url_with_userinfo_is_still_dialled() {
    // The refusal lives at the write boundary only: a row already stored with
    // userinfo keeps working, so the runtime dial guard must not refuse it.
    let client = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(QBIT_WEB_API_VERSION_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string("2.11.2"))
        .mount(&client)
        .await;
    let with_userinfo = client.uri().replacen("http://", "http://user:pass@", 1);

    let h = serve(true).await;
    let id = seed_download_client(&h, &with_userinfo).await;
    let (status, detail) = probe_client(&h, id).await;
    assert_healthy(&status, detail.as_deref());
    assert_eq!(
        1,
        client.received_requests().await.unwrap_or_default().len(),
        "the probe reached the stored host",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn patching_an_indexer_with_an_unknown_key_is_refused_with_400() {
    let h = serve(false).await;
    let id = create_indexer(&h, "https://stored.example").await;

    let (status, body) = h
        .request(
            "PATCH",
            &format!("/api/indexers/{id}"),
            Some(json!({"enabled": false, "surprise": true})),
        )
        .await;

    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "an unknown PATCH key is refused like the download-client DTOs refuse it: {body}",
    );
}

fn indexer_stats(body: &Value) -> Vec<(Value, Value, Value, Value, Value)> {
    body.as_array()
        .expect("indexers")
        .iter()
        .map(|indexer| {
            (
                indexer["name"].clone(),
                indexer["imported_count"].clone(),
                indexer["avg_search_ms"].clone(),
                indexer["last_search_at"].clone(),
                indexer["sit_out"].clone(),
            )
        })
        .collect()
}

#[tokio::test]
async fn each_indexer_serves_its_imported_grabs_and_how_long_it_takes_to_answer() {
    let h = serve(false).await;
    let pirate_bay = seed_indexer(&h, "The Pirate Bay", None).await;
    seed_indexer(&h, "Internet Archive", None).await;
    for status in [
        GrabStatus::Imported,
        GrabStatus::Imported,
        GrabStatus::Failed,
        GrabStatus::Grabbed,
    ] {
        record_grab(&h, Some("The Pirate Bay"), status).await;
    }
    record_grab(&h, Some("MixtapeTorrent"), GrabStatus::Imported).await;
    record_grab(&h, None, GrabStatus::Imported).await;
    let base = now();
    record_search(&h, pirate_bay, base - 30, SearchOutcomeKind::Answered, 20).await;
    record_search(&h, pirate_bay, base - 20, SearchOutcomeKind::TimedOut, 28).await;
    record_search(&h, pirate_bay, base - 10, SearchOutcomeKind::Answered, 28).await;
    // Recorded last, so the write's own 30-day prune keeps it.
    record_search(
        &h,
        pirate_bay,
        base - 31 * DAY,
        SearchOutcomeKind::Answered,
        100,
    )
    .await;
    h.storage
        .indexers()
        .update(
            pirate_bay,
            &IndexerUpdate {
                name: Some("TPB".to_owned()),
                ..IndexerUpdate::default()
            },
            base,
        )
        .await
        .expect("the indexer is renamed");

    let (status, body) = h.request("GET", "/api/indexers", None).await;

    assert_eq!(
        (
            StatusCode::OK,
            vec![
                (
                    json!("TPB"),
                    json!(2),
                    json!(24_000),
                    json!(base - 10),
                    Value::Null
                ),
                (
                    json!("Internet Archive"),
                    json!(0),
                    Value::Null,
                    Value::Null,
                    Value::Null
                ),
            ],
        ),
        (status, indexer_stats(&body)),
        "an indexer counts the imported grabs it was recorded on, renamed or not, and \
         averages its answered searches of the last 30 days, and serves its newest search",
    );
}

#[tokio::test]
async fn a_benched_indexer_serves_its_run_of_timeouts() {
    let h = serve(false).await;
    let rutracker = seed_indexer(&h, "RuTracker", None).await;
    let refused = seed_indexer(&h, "Refused", Some("indexer auth failed: no")).await;
    let base = now();
    for at in [base - 30, base - 20, base - 10] {
        record_search(&h, rutracker, at, SearchOutcomeKind::TimedOut, 28).await;
    }
    record_search(&h, refused, base - 10, SearchOutcomeKind::Unreachable, 28).await;

    let refused_run = h
        .storage
        .indexers()
        .by_id(refused)
        .await
        .expect("read the refused indexer")
        .and_then(|record| record.sit_out)
        .expect("the refused indexer sits out");

    let (status, body) = h.request("GET", "/api/indexers", None).await;

    assert_eq!(
        (
            StatusCode::OK,
            vec![
                (
                    json!("RuTracker"),
                    json!(0),
                    Value::Null,
                    json!(base - 10),
                    json!({
                        "cause": "timed_out",
                        "since": base - 10,
                        "until": base - 10 + 120,
                        "strikes": 1,
                        "detail": "indexer said timed_out",
                        "timeouts_in_a_row": 3,
                    }),
                ),
                (
                    json!("Refused"),
                    json!(0),
                    Value::Null,
                    json!(base - 10),
                    json!({
                        "cause": "unreachable",
                        "since": refused_run.since(),
                        "until": refused_run.until(),
                        "strikes": 2,
                        "detail": "indexer said unreachable",
                        "timeouts_in_a_row": 0,
                    }),
                ),
            ],
        ),
        (status, indexer_stats(&body)),
        "an indexer whose third search in a row timed out is benched since that search, with \
         its run of timeouts; one sitting out for another reason serves that cause",
    );
}

async fn seed_indexer(h: &AdminApi, name: &str, refused: Option<&str>) -> i64 {
    let id = h
        .storage
        .indexers()
        .create(&NewIndexer {
            name: name.to_owned(),
            kind: TrackerKind::Torznab,
            url: "https://indexer.example/api".to_owned(),
            auth: IndexerAuth::None,
            categories: test_util::categories(&[2040]),
            enabled: true,
            priority: 10,
            timeout_secs: None,
            created_at: now(),
        })
        .await
        .expect("indexer")
        .id;
    let verdict = refused.map_or(ProbeVerdict::Passed { cache: None }, |reason| {
        ProbeVerdict::Failed {
            cause: SourceCause::AuthRefused,
            reason: reason.to_owned(),
        }
    });
    h.storage
        .sit_outs()
        .note_probe(&ProbeReport {
            indexer_id: id,
            probed_at: now(),
            by: Prober::Loop,
            judge: Judge::Probe,
            duration: Duration::from_secs(1),
            verdict,
        })
        .await
        .expect("health");
    id
}

async fn record_grab(h: &AdminApi, indexer: Option<&str>, status: GrabStatus) {
    h.storage
        .grab_history()
        .insert(&NewGrab {
            release_id: format!("rid-{}-{}", status.as_str(), indexer.unwrap_or("none")),
            title: "Heat".to_owned(),
            indexer: indexer.map(str::to_owned),
            download_client: 1,
            external_id: None,
            target: None,
            media_target: None,
            by: GrabbedBy::Cider,
            status,
            grabbed_at: now(),
        })
        .await
        .expect("grab");
}

async fn record_search(h: &AdminApi, indexer_id: i64, at: i64, kind: SearchOutcomeKind, secs: u64) {
    h.storage
        .sit_outs()
        .note_search(
            at,
            &[SearchDial {
                outcome: IndexerSearchOutcome {
                    indexer_id,
                    kind,
                    cache: None,
                    duration: Duration::from_secs(secs),
                },
                reason: format!("indexer said {}", kind.as_str()),
                retry_after: None,
            }],
        )
        .await
        .expect("outcome");
}
