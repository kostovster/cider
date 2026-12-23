#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_common::settings_validation::{DOWNLOAD_CLIENT_URL_LABEL, EgressPolicy};
use cider_http::egress::EgressGuard;
use cider_http::error::HttpError;
use cider_http::test_util;
use url::Url;
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{NOT_ONE_TORRENT, NZB_REJECTION, QbitAuth, QbitClient, QbitConfig, map_eta, map_state};
use crate::client::{
    CIDER_CATEGORY, DownloadClient, DownloadClientId, DownloadError, DownloadHandle,
    EnqueueRequest, FileSelection, QueueState, ReleaseUrl, WantedFiles,
};
use crate::path_mapping::{PathMapping, PathMappings};

const TEST_TITLE: &str = "Show.S01E01.1080p.WEB-DL";
const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const PATH_ADD: &str = "/api/v2/torrents/add";
const PATH_FILE_PRIO: &str = "/api/v2/torrents/filePrio";
const PATH_START: &str = "/api/v2/torrents/start";
const PATH_DELETE_TAGS: &str = "/api/v2/torrents/deleteTags";
const TORRENT_A: &str = "d8:announce1:a";
const TORRENT_B: &str = "d8:announce1:b";
// What qBittorrent 5.0.0 and 5.2.4 answer a duplicate add.
const DUPLICATE_ANSWERS: [(u16, &str); 2] = [(200, "Fails."), (409, "Conflict")];
// A wrong password on 5.0.0 and on 5.2.4, then an address either has banned.
const REFUSED_LOGINS: [(u16, &str, &str); 3] = [
    (
        200,
        "Fails.",
        "qBittorrent rejected the login (HTTP 200 OK)",
    ),
    (
        401,
        "Unauthorized",
        "qBittorrent rejected the login (HTTP 401 Unauthorized)",
    ),
    (
        403,
        "",
        "qBittorrent rejected the login (HTTP 403 Forbidden)",
    ),
];
const REDIRECTS: [(u16, &str); 2] = [
    (
        307,
        "download client unreachable: upstream 307 Temporary Redirect: ",
    ),
    (
        308,
        "download client unreachable: upstream 308 Permanent Redirect: ",
    ),
];

fn info_json(hash: &str, name: &str, state: &str) -> serde_json::Value {
    info_json_in(hash, name, state, CIDER_CATEGORY)
}

fn info_json_in(hash: &str, name: &str, state: &str, category: &str) -> serde_json::Value {
    serde_json::json!({
        "hash": hash,
        "name": name,
        "category": category,
        "progress": 0.5_f32,
        "state": state,
        "size": 1000_u64,
        "downloaded": 500_u64,
        "dlspeed": 250_u64,
        "eta": 120_i64,
        "save_path": "/root/downloads",
        "content_path": format!("/root/downloads/{name}")
    })
}

fn client_for(server: &MockServer, auth: QbitAuth) -> QbitClient {
    client_with(server, auth, PathMappings::default())
}

fn client_with(server: &MockServer, auth: QbitAuth, path_mappings: PathMappings) -> QbitClient {
    guarded_client_with(server, auth, path_mappings, test_util::open_egress())
}

fn guarded_client_with(
    server: &MockServer,
    auth: QbitAuth,
    path_mappings: PathMappings,
    egress: EgressGuard,
) -> QbitClient {
    client_under(
        BaseUrl::parse(&server.uri()).expect("url"),
        auth,
        path_mappings,
        egress,
    )
}

fn client_under(
    base_url: BaseUrl,
    auth: QbitAuth,
    path_mappings: PathMappings,
    egress: EgressGuard,
) -> QbitClient {
    QbitClient::create(
        DownloadClientId::new(1),
        "qbit".to_owned(),
        QbitConfig {
            base_url,
            auth,
            path_mappings,
        },
        test_util::fast_retry(3),
        egress,
    )
    .expect("client build")
}

#[test]
fn map_state_covers_every_documented_state() {
    for s in [
        "downloading",
        "metaDL",
        "forcedMetaDL",
        "allocating",
        "stalledDL",
        "checkingDL",
        "forcedDL",
        "checkingResumeData",
    ] {
        assert_eq!(QueueState::Downloading, map_state(s), "state {s}");
    }
    for s in ["pausedDL", "stoppedDL"] {
        assert_eq!(QueueState::Paused, map_state(s), "state {s}");
    }
    assert_eq!(QueueState::Queued, map_state("queuedDL"), "state queuedDL");
    for s in [
        "uploading",
        "stalledUP",
        "checkingUP",
        "forcedUP",
        "queuedUP",
        "pausedUP",
        "stoppedUP",
    ] {
        assert_eq!(QueueState::Completed, map_state(s), "state {s}");
    }
    assert_eq!(QueueState::Relocating, map_state("moving"), "state moving");
    for s in ["error", "missingFiles"] {
        assert!(
            matches!(map_state(s), QueueState::Errored { .. }),
            "state {s}"
        );
    }
}

#[test]
fn map_state_gives_each_known_errored_state_a_human_reason() {
    match map_state("error") {
        QueueState::Errored { reason } => assert_eq!(
            "qBittorrent flagged the torrent as errored (the client exposes no further detail)",
            reason,
            "the bare `error` token carries no detail of its own"
        ),
        other => panic!("expected Errored, got {other:?}"),
    }
    match map_state("missingFiles") {
        QueueState::Errored { reason } => assert_eq!(
            "the torrent's files are missing on disk", reason,
            "missingFiles names a condition the operator can act on"
        ),
        other => panic!("expected Errored, got {other:?}"),
    }
}

#[test]
fn map_state_unrecognised_is_errored_with_raw_string() {
    match map_state("someBrandNewState") {
        QueueState::Errored { reason } => assert!(reason.contains("someBrandNewState")),
        other => panic!("expected Errored, got {other:?}"),
    }
}

#[test]
fn the_qbittorrent_config_debug_never_shows_the_password() {
    let config = QbitConfig {
        base_url: BaseUrl::parse("http://qbit.local:8080/").expect("url"),
        auth: QbitAuth::Credentials {
            username: "admin".to_owned(),
            password: SecretString::new("MARK-qbit-secret"),
        },
        path_mappings: PathMappings::default(),
    };

    let rendered = format!("{config:?}");

    assert!(
        !rendered.contains("MARK-qbit-secret"),
        "the password is hidden: {rendered}"
    );
}

#[test]
fn map_eta_handles_unknown_and_negative() {
    assert_eq!(None, map_eta(-1));
    assert_eq!(None, map_eta(-42));
    assert_eq!(Some(Duration::from_mins(1)), map_eta(60));
    assert_eq!(Some(Duration::from_secs(0)), map_eta(0));
}

#[test]
fn map_eta_treats_the_max_eta_ceiling_as_unknown() {
    assert_eq!(Some(Duration::from_secs(8_639_999)), map_eta(8_639_999));
    assert_eq!(None, map_eta(8_640_000));
    assert_eq!(None, map_eta(8_640_001));
}

// The egress guard judges a redirect before the redirect policy does, so a
// 302 toward the cloud-metadata address reads as its refusal — private
// egress allowed or not — and is never dialled.
#[tokio::test]
async fn a_redirect_to_the_metadata_address_is_refused_even_opted_in() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "http://169.254.169.254/latest/meta-data"),
        )
        .mount(&server)
        .await;
    let client = guarded_client_with(
        &server,
        QbitAuth::SubnetWhitelist,
        PathMappings::default(),
        EgressGuard::for_policy(EgressPolicy::new(true), DOWNLOAD_CLIENT_URL_LABEL),
    );

    let err = client
        .health()
        .await
        .expect_err("the metadata hop is refused");

    assert!(
        matches!(
            &err,
            DownloadError::Unreachable { source: HttpError::EgressRefused(refused) }
                if refused.reason().contains("link-local")
        ),
        "refused by the egress guard: {err:?}",
    );
}

#[tokio::test]
async fn a_login_redirected_to_another_address_is_not_followed() {
    for (status, sentence) in REDIRECTS {
        let other = MockServer::start().await;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .and(asks_a_login)
            .respond_with(redirect(status, &other.uri()))
            .expect(1)
            .mount(&server)
            .await;

        let err = client_for(&server, credentials())
            .queue()
            .await
            .expect_err("a login answered with a redirect elsewhere fails");

        assert_eq!(
            (0, sentence),
            (request_count(&other).await, err.to_string().as_str()),
            "the {status} ends the call at the client's own address"
        );
    }
}

#[tokio::test]
async fn a_read_redirected_to_another_address_is_not_followed() {
    for (status, sentence) in REDIRECTS {
        let other = MockServer::start().await;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(redirect(status, &other.uri()))
            .expect(1)
            .mount(&server)
            .await;

        let err = client_for(&server, credentials())
            .queue()
            .await
            .expect_err("a read answered with a redirect elsewhere fails");

        assert_eq!(
            (0, sentence),
            (request_count(&other).await, err.to_string().as_str()),
            "the {status} ends the call at the client's own address"
        );
    }
}

#[tokio::test]
async fn a_redirect_within_the_clients_own_address_is_followed() {
    for (status, _) in REDIRECTS {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(403))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(redirect(status, "/moved/login"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/moved/login"))
            .and(asks_a_login)
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(redirect(status, "/moved/info"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/moved/info"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([info_json(
                    HASH_A,
                    "Show",
                    "downloading"
                )])),
            )
            .mount(&server)
            .await;

        let items = client_for(&server, credentials())
            .queue()
            .await
            .expect("the login and the read follow the redirect");

        assert_eq!(1, items.len(), "the {status} leads to the queue");
    }
}

fn redirect(status: u16, location: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).insert_header("location", location)
}

fn credentials() -> QbitAuth {
    QbitAuth::Credentials {
        username: "admin".to_owned(),
        password: SecretString::new("secret"),
    }
}

#[tokio::test]
async fn health_subnet_whitelist_no_login() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(ResponseTemplate::new(200).set_body_string("2.11.2"))
        .expect(1)
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    client.health().await.expect("health ok");
}

// The pre-5.0 version route answers too, so a probe that never asks for the
// Web API version passes whatever that version is.
async fn health_reading(web_api_version: &str) -> Result<(), DownloadError> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/version"))
        .respond_with(ResponseTemplate::new(200).set_body_string("v4.6.7"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(ResponseTemplate::new(200).set_body_string(web_api_version))
        .mount(&server)
        .await;
    client_for(&server, QbitAuth::SubnetWhitelist)
        .health()
        .await
}

#[tokio::test]
async fn health_refuses_a_web_api_older_than_qbittorrent_5() {
    let err = health_reading("2.9.3")
        .await
        .expect_err("qBittorrent 4.6 is too old");

    assert!(
        matches!(
            &err,
            DownloadError::Rejected { reason } if reason.contains("2.9") && reason.contains("2.11")
        ),
        "refused naming both versions: {err:?}",
    );
}

#[tokio::test]
async fn health_passes_a_web_api_from_qbittorrent_5_on() {
    for version in ["2.11.0", "2.11.2", "2.12", "3.0.1\n"] {
        health_reading(version)
            .await
            .unwrap_or_else(|err| panic!("{version} is new enough: {err:?}"));
    }
}

#[tokio::test]
async fn health_refuses_a_web_api_version_it_cannot_read() {
    for junk in ["", "v5.0.0", "<html>login</html>", "2", "2.x", "2.11.2.1"] {
        let err = health_reading(junk)
            .await
            .expect_err("an unreadable version is refused");
        assert!(
            matches!(&err, DownloadError::Rejected { reason } if reason.contains("2.11")),
            "{junk:?} is refused naming the oldest version cider reads: {err:?}",
        );
    }
}

#[tokio::test]
async fn every_call_joins_under_the_base_urls_sub_path() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/qbit/api/v2/auth/login"))
        .and(asks_a_login)
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/qbit/api/v2/torrents/info"))
        .and(query_param("category", CIDER_CATEGORY))
        .respond_with(ResponseTemplate::new(403))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/qbit/api/v2/torrents/info"))
        .and(query_param("category", CIDER_CATEGORY))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([info_json(
                HASH_A,
                "Show",
                "downloading"
            )])),
        )
        .mount(&server)
        .await;
    let client = client_under(
        BaseUrl::parse(&format!("{}/qbit/", server.uri())).expect("url"),
        QbitAuth::Credentials {
            username: "admin".to_owned(),
            password: SecretString::new("secret"),
        },
        PathMappings::default(),
        test_util::open_egress(),
    );

    let items = client.queue().await.expect("the queue reads under /qbit");

    assert_eq!(1, items.len(), "the torrent under the sub-path is listed");
}

#[tokio::test]
async fn password_mode_does_not_login_when_op_succeeds() {
    // A password-mode op that the server accepts (the session cookie is
    // already valid, or the instance does not gate this call) must NOT
    // trigger a login round-trip: the unconditional pre-op login was a
    // per-call waste that made the cookie store pointless. No 403 means no
    // login.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(ResponseTemplate::new(200).set_body_string("2.11.2"))
        .mount(&server)
        .await;
    let client = client_for(
        &server,
        QbitAuth::Credentials {
            username: "admin".to_owned(),
            password: SecretString::new("secret"),
        },
    );
    client.health().await.expect("health ok");
}

#[tokio::test]
async fn password_mode_logs_in_at_most_once_across_many_ops() {
    // With lazy login, the cookie store carries the session across ops: the
    // first op 403s and triggers exactly one login, then the cookie is
    // replayed and no further op needs to re-login. Three ops must produce
    // a single login, never one per call.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .and(asks_a_login)
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&server)
        .await;
    // The first version call 403s (no session yet); every later call
    // succeeds because the post-login cookie is replayed.
    let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter_resp = std::sync::Arc::clone(&counter);
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(move |_req: &Request| {
            let n = counter_resp.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                ResponseTemplate::new(403)
            } else {
                ResponseTemplate::new(200).set_body_string("2.11.2")
            }
        })
        .mount(&server)
        .await;
    let client = client_for(
        &server,
        QbitAuth::Credentials {
            username: "admin".to_owned(),
            password: SecretString::new("secret"),
        },
    );
    client.health().await.expect("first health ok after reauth");
    client.health().await.expect("second health ok, no relogin");
    client.health().await.expect("third health ok, no relogin");
}

#[tokio::test]
async fn a_refused_login_is_auth_failed_with_the_login_sentence() {
    for (status, body, sentence) in REFUSED_LOGINS {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/webapiVersion"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .and(asks_a_login)
            .respond_with(ResponseTemplate::new(status).set_body_string(body))
            .mount(&server)
            .await;
        let client = client_for(
            &server,
            QbitAuth::Credentials {
                username: "admin".to_owned(),
                password: SecretString::new("wrong"),
            },
        );

        let err = client
            .health()
            .await
            .expect_err("a refused login fails the probe");

        assert!(
            matches!(&err, DownloadError::AuthFailed { reason } if reason == sentence),
            "a login answered {status} {body:?} reads {sentence:?}: {err:?}"
        );
    }
}

#[tokio::test]
async fn a_login_answered_with_no_body_signs_in() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .and(asks_a_login)
        .respond_with(
            ResponseTemplate::new(204)
                .insert_header("set-cookie", "QBT_SID_8080=sid; HttpOnly; path=/"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(|request: &Request| {
            if request.headers.contains_key("cookie") {
                ResponseTemplate::new(200).set_body_string("2.11.2")
            } else {
                ResponseTemplate::new(403)
            }
        })
        .mount(&server)
        .await;
    let client = client_for(
        &server,
        QbitAuth::Credentials {
            username: "admin".to_owned(),
            password: SecretString::new("secret"),
        },
    );

    client
        .health()
        .await
        .expect("the probe passes on the session a 204 login opened");
}

#[tokio::test]
async fn login_error_never_carries_the_echoed_password() {
    const PASSWORD: &str = "s3cretPassw0rd";
    for status in [200, 401, 403, 500] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/webapiVersion"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .and(asks_a_login)
            .respond_with(move |req: &Request| {
                ResponseTemplate::new(status).set_body_bytes(req.body.clone())
            })
            .mount(&server)
            .await;
        let client = client_for(
            &server,
            QbitAuth::Credentials {
                username: "admin".to_owned(),
                password: SecretString::new(PASSWORD),
            },
        );
        let err = client.health().await.expect_err("login must fail");
        let rendered = format!("{err} {err:?}");
        assert!(
            !rendered.contains(PASSWORD),
            "status {status}: error must not contain the password: {rendered}"
        );
    }
}

#[tokio::test]
async fn an_op_error_never_carries_the_echoed_session_cookie() {
    const SID: &str = "qbit-session-sid";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .and(asks_a_login)
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", format!("SID={SID}; HttpOnly; path=/"))
                .set_body_string("Ok."),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(|request: &Request| {
            if request.headers.contains_key("cookie") {
                ResponseTemplate::new(400).set_body_string(format!("{:?}", request.headers))
            } else {
                ResponseTemplate::new(403)
            }
        })
        .mount(&server)
        .await;
    let client = client_for(
        &server,
        QbitAuth::Credentials {
            username: "admin".to_owned(),
            password: SecretString::new("secret"),
        },
    );
    let err = client.health().await.expect_err("the logged-in op 400s");
    let rendered = format!("{err} {err:?}");
    assert!(
        !rendered.contains(SID),
        "error must not contain the session cookie: {rendered}"
    );
    assert!(
        matches!(err, DownloadError::Rejected { .. }),
        "a 400 after login is a rejection: {err:?}"
    );
}

#[tokio::test]
async fn queue_lists_and_maps_states() {
    let server = MockServer::start().await;
    // queue() scopes to cider's category, so the request carries
    // `category=cider` and the mock answers only for it.
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("filter", "all"))
        .and(query_param("category", CIDER_CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            info_json(HASH_A, "Show.S01E01", "downloading"),
            info_json(HASH_B, "Show.S01E02", "error"),
        ])))
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let items = client.queue().await.expect("queue ok");
    assert_eq!(2, items.len());
    assert_eq!(QueueState::Downloading, items[0].state);
    assert_eq!(HASH_A, items[0].handle.external_id);
    assert!(matches!(items[1].state, QueueState::Errored { .. }));
    assert_eq!(Some(Duration::from_mins(2)), items[0].eta);
}

#[tokio::test]
async fn queue_maps_a_parked_seeding_torrent_as_completed() {
    // A fully-downloaded torrent that qBittorrent parked in `queuedUP`
    // (queued for seeding, upload slots saturated) must reach the import
    // loops as `Completed`: the loops import only `state == Completed`, so a
    // `queuedUP` row that mapped to `Queued` was silently never imported (the
    // production incident). Exercise the real adapter path — qBit JSON row →
    // mapped `QueueItem` — at progress 1.0, the shape a parked seed reports.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", CIDER_CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            serde_json::json!({
                "hash": HASH_A,
                "name": "Show.S01.COMPLETE",
                "category": CIDER_CATEGORY,
                "progress": 1.0_f32,
                "state": "queuedUP",
                "size": 1000_u64,
                "downloaded": 1000_u64,
                "dlspeed": 0_u64,
                "eta": -1_i64,
                "save_path": "/downloads",
                "content_path": "/downloads/Show.S01.COMPLETE"
            }),
        ])))
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let items = client.queue().await.expect("queue ok");
    assert_eq!(1, items.len());
    assert_eq!(
        QueueState::Completed,
        items[0].state,
        "a parked-seeding (queuedUP) torrent at progress 1.0 must surface as Completed",
    );
}

#[tokio::test]
async fn queue_maps_content_path_distinct_from_save_path() {
    // qBittorrent's info row carries both `save_path` (the shared base dir,
    // holding every torrent's files) and `content_path` (this torrent's own
    // file or subdir). The import pipeline must scan content_path, so the
    // mapping must thread it through as a field distinct from save_path.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            serde_json::json!({
                "hash": HASH_A,
                "name": "Mine.S01E01",
                "category": CIDER_CATEGORY,
                "progress": 1.0_f32,
                "state": "uploading",
                "size": 1000_u64,
                "downloaded": 1000_u64,
                "dlspeed": 0_u64,
                "eta": -1_i64,
                "save_path": "/downloads",
                "content_path": "/downloads/Mine.S01E01"
            }),
        ])))
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let items = client.queue().await.expect("queue ok");
    assert_eq!(1, items.len());
    assert_eq!(PathBuf::from("/downloads"), items[0].save_path);
    assert_eq!(
        PathBuf::from("/downloads/Mine.S01E01"),
        items[0].content_path,
        "content_path is mapped through, distinct from the shared save_path",
    );
}

#[tokio::test]
async fn queue_translates_reported_paths_through_path_mappings() {
    // qBittorrent runs in a container and reports `/downloads/...`; cider
    // runs on the host where those bytes live under `/mnt/host/downloads`.
    // A configured remote→local mapping must rebase BOTH save_path and
    // content_path so the import pipeline (which keys off content_path)
    // scans a path that exists on the host.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            serde_json::json!({
                "hash": HASH_A,
                "name": "Movie (2020)",
                "category": CIDER_CATEGORY,
                "progress": 1.0_f32,
                "state": "uploading",
                "size": 1000_u64,
                "downloaded": 1000_u64,
                "dlspeed": 0_u64,
                "eta": -1_i64,
                "save_path": "/downloads",
                "content_path": "/downloads/Movie (2020)/movie.mkv"
            }),
        ])))
        .mount(&server)
        .await;
    let mappings = PathMappings::new(vec![PathMapping::new(
        "/downloads".to_owned(),
        "/mnt/host/downloads".to_owned(),
    )]);
    let client = client_with(&server, QbitAuth::SubnetWhitelist, mappings);
    let items = client.queue().await.expect("queue ok");
    assert_eq!(1, items.len());
    assert_eq!(PathBuf::from("/mnt/host/downloads"), items[0].save_path);
    assert_eq!(
        PathBuf::from("/mnt/host/downloads/Movie (2020)/movie.mkv"),
        items[0].content_path,
        "content_path must be rebased onto the host prefix",
    );
}

#[tokio::test]
async fn queue_with_no_path_mapping_passes_paths_through_unchanged() {
    // The default single-host install configures no mapping: reported paths
    // must reach the QueueItem byte-for-byte, with no rewrite.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            serde_json::json!({
                "hash": HASH_A,
                "name": "Movie (2020)",
                "category": CIDER_CATEGORY,
                "progress": 1.0_f32,
                "state": "uploading",
                "size": 1000_u64,
                "downloaded": 1000_u64,
                "dlspeed": 0_u64,
                "eta": -1_i64,
                "save_path": "/downloads",
                "content_path": "/downloads/Movie (2020)/movie.mkv"
            }),
        ])))
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let items = client.queue().await.expect("queue ok");
    assert_eq!(1, items.len());
    assert_eq!(PathBuf::from("/downloads"), items[0].save_path);
    assert_eq!(
        PathBuf::from("/downloads/Movie (2020)/movie.mkv"),
        items[0].content_path,
        "no mapping configured must be a pure passthrough",
    );
}

#[tokio::test]
async fn default_save_path_translates_through_path_mappings() {
    // qBittorrent reports its container-view default save dir (`/downloads`);
    // the client rebases it onto the host through the configured mapping, so
    // the caller receives a path that exists on the host to hard-link against.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/defaultSavePath"))
        .respond_with(ResponseTemplate::new(200).set_body_string("/downloads"))
        .mount(&server)
        .await;
    let mappings = PathMappings::new(vec![PathMapping::new(
        "/downloads".to_owned(),
        "/mnt/host/downloads".to_owned(),
    )]);
    let client = client_with(&server, QbitAuth::SubnetWhitelist, mappings);
    assert_eq!(
        PathBuf::from("/mnt/host/downloads"),
        client.default_save_path().await.expect("default save path"),
    );
}

#[tokio::test]
async fn default_save_path_passthrough_is_trimmed() {
    // No mapping configured (the single-host default): the reported path
    // passes through unchanged, with trailing whitespace/newline trimmed.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/defaultSavePath"))
        .respond_with(ResponseTemplate::new(200).set_body_string("/downloads\n"))
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    assert_eq!(
        PathBuf::from("/downloads"),
        client.default_save_path().await.expect("default save path"),
    );
}

#[tokio::test]
async fn queue_scopes_to_the_cider_category_only() {
    let server = MockServer::start().await;
    // The mock filters by the `category` query param: a request scoped to
    // the client's own category returns only its torrent; an unscoped
    // (foreign-inclusive) request would also leak HASH_B. queue() must
    // pass `category=cider`, so only HASH_A comes back.
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", CIDER_CATEGORY))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([info_json_in(
                HASH_A,
                "Mine.S01E01",
                "uploading",
                CIDER_CATEGORY
            ),])),
        )
        .mount(&server)
        .await;
    // A foreign category (e.g. a real Sonarr/Radarr instance) is also
    // present on the same qBittorrent, but no scoped request asks for it.
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", "tv-sonarr-foreign"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([info_json_in(
                HASH_B,
                "Avatar.The.Last.Airbender",
                "uploading",
                "tv-sonarr-foreign"
            ),])),
        )
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let items = client.queue().await.expect("queue ok");
    assert_eq!(1, items.len(), "queue leaked foreign-category torrents");
    assert_eq!(HASH_A, items[0].handle.external_id);
    assert_eq!(CIDER_CATEGORY, items[0].category);
}

#[tokio::test]
async fn queue_drops_foreign_rows_from_overbroad_server_filter() {
    let server = MockServer::start().await;
    // Simulate qBittorrent's `category=` filter being over-broad (a
    // prefix/substring/locale quirk or an API change): the scoped request
    // for CIDER_CATEGORY returns BOTH a matching row AND a foreign-category
    // row. queue() must enforce isolation locally and keep only the
    // matching row, never trusting the remote filter to be exact-match.
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("category", CIDER_CATEGORY))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            info_json_in(HASH_A, "Mine.S01E01", "downloading", CIDER_CATEGORY),
            info_json_in(
                HASH_B,
                "Avatar.The.Last.Airbender",
                "uploading",
                "tv-sonarr-foreign"
            ),
        ])))
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let items = client.queue().await.expect("queue ok");
    assert_eq!(1, items.len(), "queue admitted a foreign-category row");
    assert_eq!(HASH_A, items[0].handle.external_id);
    assert_eq!(CIDER_CATEGORY, items[0].category);
}

#[tokio::test]
async fn enqueue_magnet_takes_the_torrent_listed_under_its_tag() {
    let server = MockServer::start().await;
    let new = info_json(HASH_B, "New", "downloading");
    list_torrents(&server, &[info_json(HASH_A, "Old", "uploading")], &[new]).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let handle = client
        .enqueue(EnqueueRequest {
            release_url: ReleaseUrl::Magnet("magnet:?xt=urn:btih:deadbeef".to_owned()),
            title: TEST_TITLE.to_owned(),
            save_path: None,
            files: FileSelection::Whole,
            soulseek_match: None,
        })
        .await
        .expect("enqueue ok");
    assert_eq!(HASH_B, handle.external_id);
}

#[tokio::test]
async fn enqueue_polls_until_its_torrent_appears() {
    const EMPTY_POLLS: u64 = 2;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .up_to_n_times(EMPTY_POLLS)
        .expect(EMPTY_POLLS)
        .with_priority(1)
        .mount(&server)
        .await;
    list_torrents(&server, &[], &[info_json(HASH_B, "New", "downloading")]).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&server)
        .await;
    let mut client = client_for(&server, QbitAuth::SubnetWhitelist);
    client.set_add_poll(8, Duration::from_millis(1));
    let handle = client
        .enqueue(EnqueueRequest {
            release_url: ReleaseUrl::TorrentFile {
                url: Url::parse("http://archive.org/x.torrent").expect("url"),
                content: None,
            },
            title: TEST_TITLE.to_owned(),
            save_path: None,
            files: FileSelection::Whole,
            soulseek_match: None,
        })
        .await
        .expect("enqueue ok after polling");
    assert_eq!(HASH_B, handle.external_id);
}

#[tokio::test]
async fn enqueue_errors_when_no_new_hash_within_budget() {
    const POLL_BUDGET: usize = 3;
    let server = MockServer::start().await;
    list_torrents(&server, &[info_json(HASH_A, "Old", "uploading")], &[]).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&server)
        .await;
    let mut client = client_for(&server, QbitAuth::SubnetWhitelist);
    client.set_add_poll(
        u32::try_from(POLL_BUDGET).expect("budget fits u32"),
        Duration::from_millis(0),
    );
    let err = client
        .enqueue(EnqueueRequest {
            release_url: ReleaseUrl::Magnet("magnet:?xt=urn:btih:deadbeef".to_owned()),
            title: TEST_TITLE.to_owned(),
            save_path: None,
            files: FileSelection::Whole,
            soulseek_match: None,
        })
        .await
        .expect_err("should reject after budget");
    assert!(matches!(err, DownloadError::Rejected { .. }), "got {err:?}");
    let polls = server
        .received_requests()
        .await
        .expect("the mock server records requests")
        .iter()
        .filter(|request| asked_tag(request).is_some())
        .count();
    assert_eq!(
        POLL_BUDGET, polls,
        "enqueue must poll the full budget before rejecting",
    );
}

#[tokio::test]
async fn enqueue_rejects_a_peer_folder_release() {
    // A peer-folder (slsk://) release belongs to a peer download client,
    // not qBittorrent: enqueue rejects it up front, before any HTTP.
    let server = MockServer::start().await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let err = client
        .enqueue(EnqueueRequest {
            release_url: ReleaseUrl::PeerFolder {
                peer: "peer".to_owned(),
                remote_dir: r"Music\Album".to_owned(),
            },
            title: TEST_TITLE.to_owned(),
            save_path: None,
            files: FileSelection::Whole,
            soulseek_match: None,
        })
        .await
        .expect_err("peer-folder must be rejected");
    assert!(matches!(err, DownloadError::Rejected { .. }), "got {err:?}");
}

#[tokio::test]
async fn an_nzb_is_refused_without_contacting_qbittorrent() {
    let server = MockServer::start().await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let err = client
        .enqueue(EnqueueRequest {
            release_url: ReleaseUrl::NzbFile {
                url: Url::parse("http://indexer.invalid/get/1.nzb")
                    .expect("the NZB fixture URL parses"),
                content: Some(Bytes::from_static(b"<nzb></nzb>")),
            },
            title: TEST_TITLE.to_owned(),
            save_path: None,
            files: FileSelection::Whole,
            soulseek_match: None,
        })
        .await
        .expect_err("qBittorrent must refuse an NZB");
    match err {
        DownloadError::Rejected { reason } => {
            assert_eq!(NZB_REJECTION, reason);
        }
        other => panic!("expected Rejected, got {other:?}"),
    }
    let received = server
        .received_requests()
        .await
        .expect("the mock server records requests");
    assert!(
        received.is_empty(),
        "qBittorrent must not be contacted for an NZB, saw {} request(s)",
        received.len(),
    );
}

#[tokio::test]
async fn enqueue_torrent_file_content_uses_multipart() {
    let server = MockServer::start().await;
    list_torrents(&server, &[], &[info_json(HASH_A, "New", "metaDL")]).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let handle = client
        .enqueue(EnqueueRequest {
            release_url: ReleaseUrl::TorrentFile {
                url: Url::parse("http://tracker.invalid/x.torrent").expect("url"),
                content: Some(bytes::Bytes::from_static(b"d8:announce")),
            },
            title: TEST_TITLE.to_owned(),
            save_path: None,
            files: FileSelection::Whole,
            soulseek_match: None,
        })
        .await
        .expect("enqueue ok");
    assert_eq!(HASH_A, handle.external_id);
}

#[tokio::test]
async fn remove_with_files() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .and(body_string_contains("hashes="))
        .and(body_string_contains("deleteFiles="))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let handle = DownloadHandle {
        client_id: DownloadClientId::new(1),
        external_id: HASH_A.to_owned(),
    };
    client.remove(&handle, true).await.expect("remove ok");
}

#[tokio::test]
async fn a_handle_that_is_not_one_info_hash_is_refused_without_a_request() {
    let server = MockServer::builder().start().await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let two_hashes = format!("{HASH_A}|{HASH_B}");
    let short = &HASH_A[1..];
    for selector in [
        "all",
        two_hashes.as_str(),
        "a|b",
        short,
        "",
        "g".repeat(40).as_str(),
    ] {
        let handle = DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: selector.to_owned(),
        };
        let outcomes = [
            client.remove(&handle, true).await,
            client.pause(&handle).await,
            client.resume(&handle).await,
        ];
        for outcome in outcomes {
            assert!(
                matches!(&outcome, Err(DownloadError::Rejected { reason }) if reason == NOT_ONE_TORRENT),
                "{selector:?} is refused as not one torrent: {outcome:?}"
            );
        }
    }
    assert!(
        server
            .received_requests()
            .await
            .expect("recorded")
            .is_empty(),
        "qBittorrent is never asked"
    );
}

#[tokio::test]
async fn pause_posts_hash_to_stop_endpoint() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/stop"))
        .and(body_string_contains("hashes="))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let handle = DownloadHandle {
        client_id: DownloadClientId::new(1),
        external_id: HASH_A.to_owned(),
    };
    client.pause(&handle).await.expect("pause ok");
}

#[tokio::test]
async fn resume_posts_hash_to_start_endpoint() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/start"))
        .and(body_string_contains("hashes="))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let handle = DownloadHandle {
        client_id: DownloadClientId::new(1),
        external_id: HASH_A.to_owned(),
    };
    client.resume(&handle).await.expect("resume ok");
}

#[tokio::test]
async fn an_only_enqueue_adds_the_torrent_stopped_skips_the_other_files_and_starts() {
    let server = added_torrent(&[
        "Pack/Album A/01 - Alpha.flac",
        "Pack/Album A/02 - Beta.flac",
        "Pack/Album B/01 - Sunrise.flac",
        "Pack/Album B/02 - Moonlit.flac",
    ])
    .await;
    answer(&server, PATH_FILE_PRIO, 200).await;
    answer(&server, PATH_START, 200).await;

    let handle = client_for(&server, QbitAuth::SubnetWhitelist)
        .enqueue(only(&[
            "Album B/01 - Sunrise.flac",
            "Album B/02 - Moonlit.flac",
        ]))
        .await
        .map(|handle| handle.external_id);

    assert_eq!(
        (
            Some(HASH_A.to_owned()),
            vec![
                (PATH_ADD.to_owned(), "true".to_owned()),
                (
                    PATH_FILE_PRIO.to_owned(),
                    format!("hash={HASH_A}&id=0%7C1&priority=0"),
                ),
                (PATH_START.to_owned(), format!("hashes={HASH_A}")),
            ],
        ),
        (handle.ok(), posts(&server).await),
        "added stopped, the other album's files skipped, then started",
    );
}

#[tokio::test]
async fn an_only_enqueue_naming_every_file_sets_no_priority_and_starts() {
    let server = added_torrent(&["Album/01 - Sunrise.flac", "Album/02 - Moonlit.flac"]).await;
    answer(&server, PATH_START, 200).await;

    let handle = client_for(&server, QbitAuth::SubnetWhitelist)
        .enqueue(only(&[
            "Album/01 - Sunrise.flac",
            "Album/02 - Moonlit.flac",
        ]))
        .await
        .map(|handle| handle.external_id);

    assert_eq!(
        (
            Some(HASH_A.to_owned()),
            vec![
                (PATH_ADD.to_owned(), "true".to_owned()),
                (PATH_START.to_owned(), format!("hashes={HASH_A}")),
            ],
        ),
        (handle.ok(), posts(&server).await),
        "every file is wanted, so no priority is set before the start",
    );
}

#[tokio::test]
async fn an_only_enqueue_matching_no_file_hands_back_the_stopped_torrent() {
    // Deprioritizing every file would start a torrent that downloads nothing.
    let server = added_torrent(&[
        "Pack/Album A/01 - Alpha.flac",
        "Pack/Album A/02 - Beta.flac",
    ])
    .await;

    let err = client_for(&server, QbitAuth::SubnetWhitelist)
        .enqueue(only(&["Nonexistent Album/01 - Nope.flac"]))
        .await
        .expect_err("matching nothing must fail closed");

    assert!(
        matches!(
            &err,
            DownloadError::SelectionRefused { handle, source }
                if handle.external_id == HASH_A
                    && matches!(
                        **source,
                        DownloadError::CopyRefused {
                            fault: crate::CopyFault::Release,
                            ..
                        }
                    )
        ),
        "got {err:?}"
    );
    assert_eq!(
        vec![(PATH_ADD.to_owned(), "true".to_owned())],
        posts(&server).await,
        "no priority is set and the torrent is never started",
    );
}

#[tokio::test]
async fn an_only_enqueue_of_a_torrent_listing_no_file_hands_back_the_stopped_torrent() {
    let server = added_torrent(&[]).await;
    answer(&server, PATH_START, 200).await;

    let enqueued = client_for(&server, QbitAuth::SubnetWhitelist)
        .enqueue(only(&["A/01 - One.flac"]))
        .await;

    assert_eq!(
        (true, vec![(PATH_ADD.to_owned(), "true".to_owned())]),
        (
            matches!(
                &enqueued,
                Err(DownloadError::SelectionRefused { handle, .. }) if handle.external_id == HASH_A
            ),
            posts(&server).await,
        ),
        "a torrent listing no wanted file is never started; its handle comes back for removal: {enqueued:?}",
    );
}

#[tokio::test]
async fn an_only_enqueue_whose_priorities_fail_hands_back_the_stopped_torrent() {
    let server = added_torrent(&["Pack/A/01 - One.flac", "Pack/B/01 - Two.flac"]).await;
    answer(&server, PATH_FILE_PRIO, 409).await;

    let enqueued = client_for(&server, QbitAuth::SubnetWhitelist)
        .enqueue(only(&["A/01 - One.flac"]))
        .await;

    assert_eq!(
        (
            true,
            vec![
                (PATH_ADD.to_owned(), "true".to_owned()),
                (
                    PATH_FILE_PRIO.to_owned(),
                    format!("hash={HASH_A}&id=1&priority=0"),
                ),
            ],
        ),
        (
            matches!(
                &enqueued,
                Err(DownloadError::SelectionRefused { handle, .. }) if handle.external_id == HASH_A
            ),
            posts(&server).await,
        ),
        "a torrent whose priorities fail is never started; its handle comes back for removal: {enqueued:?}",
    );
}

#[tokio::test]
async fn a_whole_enqueue_adds_the_torrent_started() {
    let server = added_torrent(&["Album/01 - Sunrise.flac"]).await;

    let handle = client_for(&server, QbitAuth::SubnetWhitelist)
        .enqueue(EnqueueRequest {
            files: FileSelection::Whole,
            ..only(&["Album/01 - Sunrise.flac"])
        })
        .await
        .map(|handle| handle.external_id);

    assert_eq!(
        (
            Some(HASH_A.to_owned()),
            vec![(PATH_ADD.to_owned(), "false".to_owned())],
        ),
        (handle.ok(), posts(&server).await),
        "a whole torrent is added started, its files never read",
    );
}

#[tokio::test]
async fn an_only_enqueue_of_a_magnet_is_refused_before_any_request() {
    // A magnet whose metadata has not arrived lists no file.
    let server = added_torrent(&[]).await;
    answer(&server, PATH_START, 200).await;

    let enqueued = client_for(&server, QbitAuth::SubnetWhitelist)
        .enqueue(EnqueueRequest {
            release_url: ReleaseUrl::Magnet(format!("magnet:?xt=urn:btih:{HASH_A}")),
            ..only(&["A/01 - One.flac"])
        })
        .await;

    assert_eq!(
        (true, 0),
        (refused_as_a_magnet(&enqueued), request_count(&server).await),
        "the copy is refused and nothing is added, restricted or started: {enqueued:?}",
    );
}

#[tokio::test]
async fn an_only_enqueue_of_a_listed_magnet_leaves_the_listed_torrent_alone() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([info_json(
                HASH_A,
                "Pack",
                "uploading"
            )])),
        )
        .mount(&server)
        .await;
    list_files(&server, &["Pack/A/01 - One.flac", "Pack/B/01 - Two.flac"]).await;
    answer(&server, PATH_FILE_PRIO, 200).await;
    answer(&server, PATH_START, 200).await;

    let enqueued = client_for(&server, QbitAuth::SubnetWhitelist)
        .enqueue(EnqueueRequest {
            release_url: ReleaseUrl::Magnet(format!("magnet:?xt=urn:btih:{HASH_A}")),
            ..only(&["A/01 - One.flac"])
        })
        .await;

    assert_eq!(
        (true, 0),
        (refused_as_a_magnet(&enqueued), request_count(&server).await),
        "the copy is refused and the listed torrent keeps its priorities: {enqueued:?}",
    );
}

fn refused_as_a_magnet(enqueued: &Result<DownloadHandle, DownloadError>) -> bool {
    matches!(
        enqueued,
        Err(DownloadError::CopyRefused {
            reason,
            fault: crate::CopyFault::Release,
        }) if reason.contains("magnet")
    )
}

async fn request_count(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("the mock server records requests")
        .len()
}

#[tokio::test]
async fn two_pushes_at_once_each_take_their_own_torrent() {
    let server = registers_after_two_adds().await;
    list_files(&server, &["Pack/A/01 - One.flac", "Pack/B/01 - Two.flac"]).await;
    answer(&server, PATH_FILE_PRIO, 200).await;
    answer(&server, PATH_START, 200).await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);

    let (whole, chosen) = tokio::join!(
        client.enqueue(EnqueueRequest {
            files: FileSelection::Whole,
            ..of_torrent(TORRENT_A, only(&["A/01 - One.flac"]))
        }),
        client.enqueue(of_torrent(TORRENT_B, only(&["A/01 - One.flac"]))),
    );

    let restricted: Vec<(String, String)> = posts(&server)
        .await
        .into_iter()
        .filter(|(endpoint, _)| endpoint != PATH_ADD)
        .collect();
    assert_eq!(
        (
            Some(HASH_A.to_owned()),
            Some(HASH_B.to_owned()),
            vec![
                (
                    PATH_FILE_PRIO.to_owned(),
                    format!("hash={HASH_B}&id=1&priority=0"),
                ),
                (PATH_START.to_owned(), format!("hashes={HASH_B}")),
            ],
        ),
        (
            whole.ok().map(|handle| handle.external_id),
            chosen.ok().map(|handle| handle.external_id),
            restricted,
        ),
        "each push answers its own torrent, and the file-selected one restricts only its own",
    );
}

#[tokio::test]
async fn a_push_never_takes_the_torrent_an_earlier_push_gave_up_on() {
    let server = registers_after_two_adds().await;
    let mut client = client_for(&server, QbitAuth::SubnetWhitelist);
    client.set_add_poll(2, Duration::ZERO);
    let whole = |torrent| EnqueueRequest {
        files: FileSelection::Whole,
        ..of_torrent(torrent, only(&["A/01 - One.flac"]))
    };

    let gave_up = client.enqueue(whole(TORRENT_A)).await;
    let next = client.enqueue(whole(TORRENT_B)).await;

    assert_eq!(
        (true, Some(HASH_B.to_owned())),
        (
            matches!(gave_up, Err(DownloadError::Rejected { .. })),
            next.ok().map(|handle| handle.external_id),
        ),
        "the first torrent registers with the second push's add, which takes its own",
    );
}

#[tokio::test]
async fn a_magnet_registered_between_the_read_and_the_add_answers_its_listed_torrent() {
    for (status, body) in DUPLICATE_ANSWERS {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        list_torrents(&server, &[info_json(HASH_A, "Listed", "uploading")], &[]).await;
        Mock::given(method("POST"))
            .and(path(PATH_ADD))
            .respond_with(ResponseTemplate::new(status).set_body_string(body))
            .mount(&server)
            .await;
        let mut client = client_for(&server, QbitAuth::SubnetWhitelist);
        client.set_add_poll(2, Duration::ZERO);

        let enqueued = client
            .enqueue(EnqueueRequest {
                release_url: ReleaseUrl::Magnet(format!("magnet:?xt=urn:btih:{HASH_A}")),
                files: FileSelection::Whole,
                ..only(&["A/01 - One.flac"])
            })
            .await;

        assert!(
            matches!(&enqueued, Ok(handle) if handle.external_id == HASH_A),
            "an add answered {status} {body} takes the torrent under the magnet's own hash: \
                 {enqueued:?}",
        );
    }
}

#[tokio::test]
async fn a_duplicate_torrent_file_is_refused_and_the_listed_torrent_left_alone() {
    for (status, body) in DUPLICATE_ANSWERS {
        let server = MockServer::start().await;
        list_torrents(&server, &[info_json(HASH_A, "Listed", "uploading")], &[]).await;
        Mock::given(method("POST"))
            .and(path(PATH_ADD))
            .respond_with(ResponseTemplate::new(status).set_body_string(body))
            .mount(&server)
            .await;
        let mut client = client_for(&server, QbitAuth::SubnetWhitelist);
        client.set_add_poll(2, Duration::ZERO);

        let enqueued = client.enqueue(only(&["A/01 - One.flac"])).await;

        assert_eq!(
            (true, vec![(PATH_ADD.to_owned(), "true".to_owned())]),
            (
                matches!(enqueued, Err(DownloadError::Rejected { .. })),
                posts(&server).await,
            ),
            "a duplicate answered {status} {body} is the client's refusal: {enqueued:?}",
        );
    }
}

#[tokio::test]
async fn an_adds_tag_is_deleted_and_a_failed_delete_never_fails_the_grab() {
    for status in [200, 409] {
        let server = added_torrent(&["Album/01 - Sunrise.flac"]).await;
        answer(&server, PATH_DELETE_TAGS, status).await;

        let enqueued = client_for(&server, QbitAuth::SubnetWhitelist)
            .enqueue(EnqueueRequest {
                files: FileSelection::Whole,
                ..only(&["Album/01 - Sunrise.flac"])
            })
            .await;

        let requests = server
            .received_requests()
            .await
            .expect("the mock server records requests");
        let added = requests
            .iter()
            .find(|request| request.url.path() == PATH_ADD)
            .and_then(|request| form_field(&request.body, "tags"))
            .expect("the add carries a tag");
        let deleted: Vec<String> = requests
            .iter()
            .filter(|request| request.url.path() == PATH_DELETE_TAGS)
            .map(|request| String::from_utf8_lossy(&request.body).into_owned())
            .collect();
        assert_eq!(
            (Some(HASH_A.to_owned()), vec![format!("tags={added}")]),
            (enqueued.ok().map(|handle| handle.external_id), deleted),
            "the add's own tag is deleted once its torrent is known, the delete answered {status}",
        );
    }
}

fn of_torrent(torrent: &'static str, request: EnqueueRequest) -> EnqueueRequest {
    EnqueueRequest {
        release_url: ReleaseUrl::TorrentFile {
            url: Url::parse("http://tracker.invalid/pack.torrent")
                .expect("the torrent fixture URL parses"),
            content: Some(Bytes::from_static(torrent.as_bytes())),
        },
        ..request
    }
}

// Lists nothing until its second add arrived, then HASH_A before HASH_B,
// or the one torrent added with the tag asked for.
async fn registers_after_two_adds() -> MockServer {
    let server = MockServer::start().await;
    let added = Arc::new(Mutex::new(BTreeMap::<&str, Option<String>>::new()));
    let recorded = Arc::clone(&added);
    Mock::given(method("POST"))
        .and(path(PATH_ADD))
        .respond_with(move |request: &Request| {
            let body = String::from_utf8_lossy(&request.body);
            let hash = if body.contains(TORRENT_A) {
                HASH_A
            } else {
                HASH_B
            };
            recorded
                .lock()
                .expect("the record of adds is not poisoned")
                .insert(hash, form_field(&request.body, "tags"));
            ResponseTemplate::new(200).set_body_string("Ok.")
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(move |request: &Request| {
            let asked = asked_tag(request);
            let listed: Vec<serde_json::Value> = {
                let added = added.lock().expect("the record of adds is not poisoned");
                added
                    .iter()
                    .filter(|_added| added.len() == 2)
                    .filter(|(_, tag)| asked.is_none() || asked == **tag)
                    .map(|(hash, _)| info_json(hash, "Pack", "stoppedDL"))
                    .collect()
            };
            ResponseTemplate::new(200).set_body_json(listed)
        })
        .mount(&server)
        .await;
    server
}

fn asks_a_login(request: &Request) -> bool {
    let form = String::from_utf8_lossy(&request.body);
    ["username=", "password="]
        .iter()
        .all(|field| form.contains(field))
}

fn asked_tag(request: &Request) -> Option<String> {
    request
        .url
        .query_pairs()
        .find(|(name, _)| name == "tag")
        .map(|(_, tag)| tag.into_owned())
}

fn form_field(body: &[u8], name: &str) -> Option<String> {
    String::from_utf8_lossy(body)
        .split_once(&format!("name=\"{name}\"\r\n\r\n"))
        .and_then(|(_, rest)| rest.split_once("\r\n"))
        .map(|(value, _)| value.to_owned())
}

async fn added_torrent(files: &[&str]) -> MockServer {
    let server = MockServer::start().await;
    list_torrents(&server, &[], &[info_json(HASH_A, "Pack", "stoppedDL")]).await;
    answer(&server, PATH_ADD, 200).await;
    list_files(&server, files).await;
    server
}

async fn list_torrents(
    server: &MockServer,
    listed: &[serde_json::Value],
    tagged: &[serde_json::Value],
) {
    let (listed, tagged) = (listed.to_vec(), tagged.to_vec());
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(move |request: &Request| {
            let torrents = if asked_tag(request).is_some() {
                &tagged
            } else {
                &listed
            };
            ResponseTemplate::new(200).set_body_json(torrents)
        })
        .mount(server)
        .await;
}

async fn list_files(server: &MockServer, files: &[&str]) {
    let listing: Vec<serde_json::Value> = files
        .iter()
        .map(|name| serde_json::json!({ "name": name }))
        .collect();
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(listing))
        .mount(server)
        .await;
}

// A form lacking the field its route takes is answered 400, as qBittorrent
// 5.0.0 and 5.2.4 answer it.
async fn answer(server: &MockServer, endpoint: &str, status: u16) {
    let required = match endpoint {
        PATH_FILE_PRIO => "hash=",
        PATH_START => "hashes=",
        PATH_DELETE_TAGS => "tags=",
        _ => "",
    };
    Mock::given(method("POST"))
        .and(path(endpoint))
        .respond_with(move |request: &Request| {
            let form = String::from_utf8_lossy(&request.body);
            if form.split('&').any(|field| field.starts_with(required)) {
                ResponseTemplate::new(status).set_body_string("Ok.")
            } else {
                ResponseTemplate::new(400).set_body_string("Bad Request")
            }
        })
        .mount(server)
        .await;
}

fn only(files: &[&str]) -> EnqueueRequest {
    EnqueueRequest {
        release_url: ReleaseUrl::TorrentFile {
            url: Url::parse("http://tracker.invalid/pack.torrent").expect("url"),
            content: Some(Bytes::from_static(b"d8:announce")),
        },
        title: TEST_TITLE.to_owned(),
        save_path: None,
        files: FileSelection::Only(
            WantedFiles::new(files.iter().map(|&file| file.to_owned()).collect())
                .expect("a file is wanted"),
        ),
        soulseek_match: None,
    }
}

// Each POST in order but a tag's delete, whose random tag no test can name:
// an add by its `stopped` field, any other by its form.
async fn posts(server: &MockServer) -> Vec<(String, String)> {
    server
        .received_requests()
        .await
        .expect("the mock server records requests")
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .filter(|request| request.url.path() != PATH_DELETE_TAGS)
        .map(|request| {
            let detail = if request.url.path() == PATH_ADD {
                form_field(&request.body, "stopped").unwrap_or_default()
            } else {
                String::from_utf8_lossy(&request.body).into_owned()
            };
            (request.url.path().to_owned(), detail)
        })
        .collect()
}

#[tokio::test]
async fn reauth_on_403_then_succeeds() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .and(asks_a_login)
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&server)
        .await;
    // First version call 403s; second succeeds.
    let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter_resp = std::sync::Arc::clone(&counter);
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(move |_req: &Request| {
            let n = counter_resp.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                ResponseTemplate::new(403)
            } else {
                ResponseTemplate::new(200).set_body_string("2.11.2")
            }
        })
        .mount(&server)
        .await;
    let client = client_for(
        &server,
        QbitAuth::Credentials {
            username: "admin".to_owned(),
            password: SecretString::new("secret"),
        },
    );
    client.health().await.expect("health ok after reauth");
}

#[tokio::test]
async fn server_5xx_retries_then_fails_unreachable() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let err = client.health().await.expect_err("should fail");
    assert!(
        matches!(err, DownloadError::Unreachable { .. }),
        "got {err:?}"
    );
}

#[tokio::test]
async fn unreachable_host_maps_to_unreachable() {
    // 127.0.0.1:1 is reliably refused (no listener).
    let client = QbitClient::create(
        DownloadClientId::new(1),
        "qbit".to_owned(),
        QbitConfig {
            base_url: BaseUrl::parse("http://127.0.0.1:1/").expect("url"),
            auth: QbitAuth::SubnetWhitelist,
            path_mappings: PathMappings::default(),
        },
        test_util::fast_retry(1),
        test_util::open_egress(),
    )
    .expect("client build");
    let err = client.health().await.expect_err("should fail");
    assert!(
        matches!(err, DownloadError::Unreachable { .. }),
        "got {err:?}"
    );
}

#[test]
fn release_infohash_extracts_hex_btih_only() {
    use super::release_infohash;
    // A 40-char hex btih is recovered, lowercased to qBittorrent's form.
    let upper = HASH_A.to_ascii_uppercase();
    assert_eq!(
        Some(HASH_A.to_owned()),
        release_infohash(&ReleaseUrl::Magnet(format!(
            "magnet:?xt=urn:btih:{upper}&dn=Movie"
        ))),
    );
    // A short / non-hex btih (not a v1 info-hash) is not recovered.
    assert_eq!(
        None,
        release_infohash(&ReleaseUrl::Magnet(
            "magnet:?xt=urn:btih:deadbeef".to_owned()
        )),
    );
    // A `.torrent` reference has no cheaply-derivable hash.
    assert_eq!(
        None,
        release_infohash(&ReleaseUrl::TorrentFile {
            url: Url::parse("http://archive.org/x.torrent").expect("url"),
            content: None,
        }),
    );
}

#[tokio::test]
async fn enqueue_duplicate_magnet_already_present_recovers_existing_hash() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([info_json(
                HASH_A,
                "Already Here",
                "uploading"
            )])),
        )
        .mount(&server)
        .await;
    // The add endpoint must NOT be hit on the idempotent duplicate path.
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
        .expect(0)
        .mount(&server)
        .await;
    let client = client_for(&server, QbitAuth::SubnetWhitelist);
    let handle = client
        .enqueue(EnqueueRequest {
            release_url: ReleaseUrl::Magnet(format!("magnet:?xt=urn:btih:{HASH_A}")),
            title: TEST_TITLE.to_owned(),
            save_path: None,
            files: FileSelection::Whole,
            soulseek_match: None,
        })
        .await
        .expect("duplicate re-grab recovers the existing handle");
    assert_eq!(HASH_A, handle.external_id);
}

#[tokio::test]
async fn enqueue_error_never_carries_an_echoed_magnet_passkey() {
    const PASSKEY: &str = "qbit-tracker-passkey";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(|request: &Request| {
            let body = String::from_utf8_lossy(&request.body);
            let urls = body.find("magnet:").map_or("", |at| &body[at..]);
            ResponseTemplate::new(400).set_body_string(format!("invalid urls: {urls}"))
        })
        .mount(&server)
        .await;
    let err = client_for(&server, QbitAuth::SubnetWhitelist)
        .enqueue(EnqueueRequest {
            release_url: ReleaseUrl::Magnet(format!(
                "magnet:?xt=urn:btih:{HASH_B}&tr=https%3A%2F%2Ftracker.example%2Fannounce%3Fpasskey%3D{PASSKEY}"
            )),
            title: TEST_TITLE.to_owned(),
            save_path: None,
            files: FileSelection::Whole,
            soulseek_match: None,
        })
        .await
        .expect_err("a rejected add fails");
    let rendered = format!("{err} {err:?}");
    assert!(
        !rendered.contains(PASSKEY),
        "error must not contain the magnet passkey: {rendered}"
    );
    assert!(
        matches!(err, DownloadError::Rejected { .. }),
        "a rejected add is a rejection: {err:?}"
    );
}

#[tokio::test]
async fn a_client_error_keeps_qbittorrents_own_reason() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(ResponseTemplate::new(400).set_body_string("MARK_bad_request"))
        .mount(&server)
        .await;
    let err = client_for(&server, QbitAuth::SubnetWhitelist)
        .health()
        .await
        .expect_err("a 400 fails");
    let DownloadError::Rejected { reason } = err else {
        panic!("a 400 is a rejection: {err:?}");
    };
    assert!(
        reason.contains("MARK_bad_request"),
        "the rejection keeps qBittorrent's own reason: {reason}"
    );
}

// A session-holding qBittorrent: every route but the login answers 403
// until the request carries the cookie the login set.
async fn session_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=s1; path=/")
                .set_body_string("Ok."),
        )
        .mount(&server)
        .await;
    Mock::given(wiremock::matchers::any())
        .respond_with(|request: &Request| {
            if !request.headers.contains_key("cookie") {
                return ResponseTemplate::new(403);
            }
            match request.url.path() {
                "/api/v2/app/webapiVersion" => ResponseTemplate::new(200).set_body_string("2.11.2"),
                "/api/v2/app/defaultSavePath" => {
                    ResponseTemplate::new(200).set_body_string("/downloads")
                }
                "/api/v2/torrents/info" if asked_tag(request).is_some() => ResponseTemplate::new(
                    200,
                )
                .set_body_json(serde_json::json!([info_json(HASH_A, "Pack", "stoppedDL")])),
                "/api/v2/torrents/info" => {
                    ResponseTemplate::new(200).set_body_json(serde_json::json!([]))
                }
                "/api/v2/torrents/files" => ResponseTemplate::new(200).set_body_json(
                    serde_json::json!([{"name": "Pack/01.flac"}, {"name": "Pack/02.flac"}]),
                ),
                _ => ResponseTemplate::new(200).set_body_string("Ok."),
            }
        })
        .mount(&server)
        .await;
    server
}

// Each request in order, as one line: method, path and query, every header
// but `host` as sent, then the body; the add's random tag and multipart
// boundary are masked.
async fn sent(server: &MockServer) -> Vec<String> {
    let requests = server
        .received_requests()
        .await
        .expect("the mock server records requests");
    let tag = requests
        .iter()
        .find(|request| request.url.path() == PATH_ADD)
        .and_then(|request| form_field(&request.body, "tags"))
        .expect("the add names its tag");
    requests
        .iter()
        .map(|request| {
            let boundary = request
                .headers
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split_once("boundary="))
                .map(|(_, boundary)| boundary.to_owned());
            let headers = request
                .headers
                .iter()
                .filter(|(name, _value)| name.as_str() != "host")
                .map(|(name, value)| format!("{name}: {}", value.to_str().expect("a text header")))
                .collect::<Vec<_>>()
                .join("; ");
            let query = request
                .url
                .query()
                .map(|query| format!("?{query}"))
                .unwrap_or_default();
            let line = format!(
                "{} {}{query} [{headers}] {}",
                request.method,
                request.url.path(),
                String::from_utf8_lossy(&request.body)
            )
            .replace(&tag, "<tag>");
            match boundary {
                Some(boundary) => line.replace(&boundary, "<boundary>"),
                None => line,
            }
        })
        .collect()
}

#[tokio::test]
async fn every_web_api_call_sends_its_exact_request() {
    const CLIENT: &str = concat!(
        "accept: */*; user-agent: cider/",
        env!("CARGO_PKG_VERSION"),
        "; accept-encoding: gzip"
    );
    const FORM: &str = "content-type: application/x-www-form-urlencoded";
    let server = session_server().await;
    let client = client_for(
        &server,
        QbitAuth::Credentials {
            username: "admin".to_owned(),
            password: SecretString::new("secret"),
        },
    );
    let handle = DownloadHandle {
        client_id: DownloadClientId::new(1),
        external_id: HASH_A.to_owned(),
    };

    client.health().await.expect("the probe passes");
    client
        .default_save_path()
        .await
        .expect("the save path reads");
    client.queue().await.expect("the queue reads");
    client
        .enqueue(only(&["01.flac"]))
        .await
        .expect("the selected add lands");
    client.pause(&handle).await.expect("the pause lands");
    client.resume(&handle).await.expect("the resume lands");
    client
        .remove(&handle, true)
        .await
        .expect("the removal with files lands");
    client
        .remove(&handle, false)
        .await
        .expect("the removal without files lands");

    let session = format!("cookie: SID=s1; {CLIENT}");
    let add = format!(
        "POST /api/v2/torrents/add [content-type: multipart/form-data; boundary=<boundary>; content-length: 650; {session}] \
             --<boundary>\r\nContent-Disposition: form-data; name=\"category\"\r\n\r\ncider\r\n\
             --<boundary>\r\nContent-Disposition: form-data; name=\"stopped\"\r\n\r\ntrue\r\n\
             --<boundary>\r\nContent-Disposition: form-data; name=\"tags\"\r\n\r\n<tag>\r\n\
             --<boundary>\r\nContent-Disposition: form-data; name=\"torrents\"; filename=\"release.torrent\"\r\n\r\nd8:announce\r\n\
             --<boundary>--\r\n"
    );
    assert_eq!(
        vec![
            format!("GET /api/v2/app/webapiVersion [{CLIENT}] "),
            format!(
                "POST /api/v2/auth/login [{FORM}; {CLIENT}; content-length: 30] username=admin&password=secret"
            ),
            format!("GET /api/v2/app/webapiVersion [{session}] "),
            format!("GET /api/v2/app/defaultSavePath [{session}] "),
            format!("GET /api/v2/torrents/info?filter=all&category=cider [{session}] "),
            add,
            format!("GET /api/v2/torrents/info?filter=all&category=cider&tag=<tag> [{session}] "),
            format!(
                "POST /api/v2/torrents/deleteTags [{FORM}; {session}; content-length: 43] tags=<tag>"
            ),
            format!("GET /api/v2/torrents/files?hash={HASH_A} [{session}] "),
            format!(
                "POST /api/v2/torrents/filePrio [{FORM}; {session}; content-length: 61] hash={HASH_A}&id=1&priority=0"
            ),
            format!(
                "POST /api/v2/torrents/start [{FORM}; {session}; content-length: 47] hashes={HASH_A}"
            ),
            format!(
                "POST /api/v2/torrents/stop [{FORM}; {session}; content-length: 47] hashes={HASH_A}"
            ),
            format!(
                "POST /api/v2/torrents/start [{FORM}; {session}; content-length: 47] hashes={HASH_A}"
            ),
            format!(
                "POST /api/v2/torrents/delete [{FORM}; {session}; content-length: 64] hashes={HASH_A}&deleteFiles=true"
            ),
            format!(
                "POST /api/v2/torrents/delete [{FORM}; {session}; content-length: 65] hashes={HASH_A}&deleteFiles=false"
            ),
        ],
        sent(&server).await
    );
}

#[tokio::test]
async fn each_status_maps_to_its_error_as_at_base() {
    for (status, verdict, logins) in [
        (
            400,
            "download client rejected request: upstream 400 Bad Request: refused",
            0,
        ),
        (
            401,
            "download client rejected request: upstream 401 Unauthorized: refused",
            0,
        ),
        (
            403,
            "download client authentication failed: upstream 403 Forbidden: refused",
            1,
        ),
        (
            404,
            "download client error: another program answers at this address",
            0,
        ),
        (
            409,
            "download client rejected request: upstream 409 Conflict: refused",
            0,
        ),
        (
            500,
            "download client unreachable: upstream 500 Internal Server Error: refused",
            0,
        ),
        (
            503,
            "download client unreachable: upstream 503 Service Unavailable: refused",
            0,
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/webapiVersion"))
            .respond_with(ResponseTemplate::new(status).set_body_string("refused"))
            .mount(&server)
            .await;

        let err = client_for(
            &server,
            QbitAuth::Credentials {
                username: "admin".to_owned(),
                password: SecretString::new("secret"),
            },
        )
        .health()
        .await
        .expect_err("a non-success status fails the probe");

        let login_requests = server
            .received_requests()
            .await
            .expect("the mock server records requests")
            .iter()
            .filter(|request| request.url.path() == "/api/v2/auth/login")
            .count();
        assert_eq!(
            (verdict, logins),
            (err.to_string().as_str(), login_requests),
            "a {status} maps as at base"
        );
    }
    let err = client_under(
        BaseUrl::parse("http://127.0.0.1:1/").expect("url"),
        QbitAuth::SubnetWhitelist,
        PathMappings::default(),
        test_util::open_egress(),
    )
    .health()
    .await
    .expect_err("a refused connection fails the probe");
    assert!(
        matches!(err, DownloadError::Unreachable { .. }),
        "a refused connection is unreachable: {err:?}"
    );
}
