#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_common::settings_validation::EgressPolicy;
use cider_core::{DownloadClientAuthKind, DownloadClientKind};
use cider_search::SearchService;
use cider_storage::NewDownloadClient;
use cider_storage::test_util::{self, TestStorage, storage};
use futures_util::future;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

#[tokio::test]
async fn two_queue_calls_log_in_once_by_reusing_the_client() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .and(body_string_contains("username="))
        .and(body_string_contains("password="))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=session-cookie; path=/")
                .set_body_string("Ok."),
        )
        .expect(1)
        .mount(&server)
        .await;
    // Model qBittorrent's session gate: a request without the session cookie is
    // rejected (drives one lazy login); once the post-login cookie is replayed
    // the op succeeds. A reused client carries the cookie across calls.
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(|req: &Request| {
            if req.headers.get("cookie").is_some() {
                ResponseTemplate::new(200).set_body_json(serde_json::json!([]))
            } else {
                ResponseTemplate::new(403)
            }
        })
        .mount(&server)
        .await;

    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .download_clients()
        .create(&NewDownloadClient {
            auth_kind: DownloadClientAuthKind::Password,
            username: Some("admin".to_owned()),
            password: Some("secret".to_owned()),
            ..test_util::new_download_client("qbit", DownloadClientKind::Qbittorrent, &server.uri())
        })
        .await
        .expect("create download client");

    // The fixture client is a wiremock server on 127.0.0.1, which the runtime
    // egress guard's fail-closed default refuses; this test dials it, so it
    // carries the operator's opt-in explicitly.
    let service = SearchService::new(&storage, dialling_cache());
    service.queue().await.expect("first queue lists");
    service.queue().await.expect("second queue lists");

    server.verify().await;
    storage.close().await;
}

#[tokio::test]
async fn reads_at_the_same_moment_share_one_refused_login() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .and(body_string_contains("username=admin"))
        .and(body_string_contains("password=mistyped"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .download_clients()
        .create(&NewDownloadClient {
            auth_kind: DownloadClientAuthKind::Password,
            username: Some("admin".to_owned()),
            password: Some("mistyped".to_owned()),
            ..test_util::new_download_client("qbit", DownloadClientKind::Qbittorrent, &server.uri())
        })
        .await
        .expect("create download client");
    let service = SearchService::new(&storage, dialling_cache());

    let refusals: Vec<String> = future::join_all((0..6).map(|_read| service.queue()))
        .await
        .into_iter()
        .map(|read| read.expect_err("the login is refused").to_string())
        .collect();

    assert_eq!(
        vec![refusals[0].clone(); 6],
        refusals,
        "every read answers the one refusal"
    );
    server.verify().await;
    storage.close().await;
}

// Each iteration rebuilds `SearchService` over a CLONED shared cache, exactly as the API handlers and the poll loop do, so all calls reuse one cached client and its bucket.
#[tokio::test]
async fn shared_qbit_client_does_not_starve_on_the_rate_bucket_across_many_calls() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .and(body_string_contains("username="))
        .and(body_string_contains("password="))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=session-cookie; path=/")
                .set_body_string("Ok."),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(|req: &Request| {
            if req.headers.get("cookie").is_some() {
                ResponseTemplate::new(200).set_body_json(serde_json::json!([]))
            } else {
                ResponseTemplate::new(403)
            }
        })
        .mount(&server)
        .await;

    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .download_clients()
        .create(&NewDownloadClient {
            auth_kind: DownloadClientAuthKind::Password,
            username: Some("admin".to_owned()),
            password: Some("secret".to_owned()),
            ..test_util::new_download_client("qbit", DownloadClientKind::Qbittorrent, &server.uri())
        })
        .await
        .expect("create download client");

    // Pre-fix the cached client carried a non-refilling token bucket that drained
    // after roughly thirty ops (the first call spends extra tokens on the lazy
    // login), so a shared-client call around that boundary starved forever. 40
    // calls clears the boundary with margin.
    let cache = dialling_cache();
    for i in 0..40 {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            SearchService::new(&storage, cache.clone()).queue(),
        )
        .await
        .unwrap_or_else(|_| panic!("queue call {i} starved on the shared qbit rate bucket"))
        .unwrap_or_else(|err| panic!("queue call {i} failed: {err}"));
    }

    storage.close().await;
}

// A cache carrying the private-egress opt-in the loopback wiremock fixture needs — the runtime dial guard refuses `127.0.0.1` without it.
fn dialling_cache() -> cider_search::AdapterCache {
    cider_search::AdapterCache::with_policy(EgressPolicy::new(true))
}
