use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_common::settings_validation::EgressPolicy;
use cider_core::{DownloadClientAuthKind, DownloadClientKind, GrabStatus, Health};
use cider_search::{AdapterCache, SearchService};
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{DownloadClientRecord, GrabbedBy, NewDownloadClient, NewGrab, Storage};
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::config_routes::hardlink_check_requested;
use crate::config_routes::view::{
    CreateDownloadClientRequest, DownloadClientView, ProbeDownloadClientRequest, ProbeResult,
    ProbeStatusView, UpdateDownloadClientRequest,
};
use crate::hardlinks::Hardlinks;
use crate::router::test_harness::{authed_router, json, settings_req};
use crate::state::WebhookPolicy;

use super::{
    create_download_client, delete_download_client, list_download_clients, test_download_client,
    test_unsaved_download_client, update_download_client, validate_create,
};

const CLIENT_NAME: &str = "qbit";
const STORED_PASSWORD: &str = "stored-secret-password";
const TYPED_PASSWORD: &str = "typed-secret-password";
// A loopback port nothing listens on, so a dial is refused at once.
const REFUSED_URL: &str = "http://127.0.0.1:1";

#[tokio::test]
async fn a_new_client_that_answers_probes_healthy_and_is_not_stored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = reachable_qbittorrent().await;

    let probed = probe(
        &storage,
        allow_private(),
        new_client(&qbittorrent.uri(), "subnet"),
    )
    .await
    .expect("the probe runs");

    assert_eq!(healthy(), probed);
    assert_eq!(
        0,
        storage.download_clients().list().await.expect("list").len(),
        "a probe of new settings creates nothing"
    );
}

#[tokio::test]
async fn a_new_client_whose_login_fails_probes_unhealthy_without_its_password() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = qbittorrent_rejecting_login().await;

    let result = probe(
        &storage,
        allow_private(),
        new_client(&qbittorrent.uri(), "password"),
    )
    .await
    .expect("the probe runs");

    assert_eq!(ProbeStatusView::Unhealthy, result.status);
    let detail = result.detail.expect("an unhealthy probe says why");
    assert!(
        !detail.contains(TYPED_PASSWORD),
        "the detail never carries the password: {detail}"
    );
}

#[tokio::test]
async fn unsaved_changes_to_a_stored_client_are_probed_and_nothing_is_written() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_client(&storage, REFUSED_URL, true).await;
    let before = stored(&storage, id).await;
    let qbittorrent = reachable_qbittorrent().await;
    let changes = UpdateDownloadClientRequest {
        url: Some(qbittorrent.uri()),
        ..UpdateDownloadClientRequest::default()
    };

    let probed = probe(&storage, allow_private(), existing(id, changes))
        .await
        .expect("the probe runs");

    assert_eq!(healthy(), probed);
    assert_eq!(
        before,
        stored(&storage, id).await,
        "neither the changes nor the probe's health are stored"
    );
}

#[tokio::test]
async fn unsaved_changes_that_keep_the_url_probe_with_the_stored_password() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = qbittorrent_accepting(STORED_PASSWORD).await;
    let id = seed_password_client(&storage, &qbittorrent.uri()).await;
    let changes = UpdateDownloadClientRequest {
        name: Some("renamed".to_owned()),
        ..UpdateDownloadClientRequest::default()
    };

    let probed = probe(&storage, allow_private(), existing(id, changes))
        .await
        .expect("the probe runs");

    assert_eq!(healthy(), probed);
}

#[tokio::test]
async fn the_unsaved_test_of_a_sabnzbd_client_stores_nothing_in_cider_or_sabnzbd() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let sabnzbd = sabnzbd_without_the_category(0).await;

    let probed = probe(
        &storage,
        allow_private(),
        ProbeDownloadClientRequest::New {
            download_client: new_sabnzbd(&sabnzbd.uri()),
        },
    )
    .await
    .expect("the probe runs");

    assert_eq!(
        healthy(),
        probed,
        "the probe of unsaved SABnzbd settings passes"
    );
    assert_eq!(
        0,
        storage.download_clients().list().await.expect("list").len(),
        "a probe of new settings creates nothing"
    );
}

#[tokio::test]
async fn the_saved_test_of_a_sabnzbd_client_creates_its_category() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let sabnzbd = sabnzbd_without_the_category(1).await;
    let id = storage
        .download_clients()
        .create(
            &validate_create(new_sabnzbd(&sabnzbd.uri()), &allow_private(), 1)
                .expect("the settings pass"),
        )
        .await
        .expect("seed client")
        .id;

    let result = test_stored(&storage, &AdapterCache::default(), id).await;

    assert_eq!(healthy(), result, "the saved SABnzbd client probes healthy");
}

async fn test_stored(storage: &Storage, clients: &AdapterCache, id: i64) -> ProbeResult {
    let Json(result) = test_download_client(
        State(storage.clone()),
        State(allow_private()),
        State(clients.clone()),
        Path(id),
    )
    .await
    .expect("the Test runs");
    result
}

async fn qbittorrent_whose_password_changes(accepts: &Arc<AtomicBool>) -> MockServer {
    let server = MockServer::start().await;
    let accepting = Arc::clone(accepts);
    Mock::given(path("/api/v2/auth/login"))
        .and(body_string_contains("username=admin"))
        .and(body_string_contains(format!("password={STORED_PASSWORD}")))
        .respond_with(move |_request: &Request| {
            if accepting.load(Ordering::SeqCst) {
                ResponseTemplate::new(204)
                    .insert_header("set-cookie", "SID=let-in; HttpOnly; path=/")
            } else {
                ResponseTemplate::new(401)
            }
        })
        .mount(&server)
        .await;
    for (page, body) in [("app/webapiVersion", "2.11.2"), ("torrents/info", "[]")] {
        Mock::given(path(format!("/api/v2/{page}")))
            .respond_with(move |request: &Request| {
                if request.headers.contains_key("cookie") {
                    ResponseTemplate::new(200).set_body_string(body)
                } else {
                    ResponseTemplate::new(403)
                }
            })
            .mount(&server)
            .await;
    }
    server
}

#[tokio::test]
async fn a_passed_test_ends_a_refused_login_at_once() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let accepts = Arc::new(AtomicBool::new(false));
    let qbittorrent = qbittorrent_whose_password_changes(&accepts).await;
    let id = seed_password_client(&storage, &qbittorrent.uri()).await;
    let clients = AdapterCache::with_policy(EgressPolicy::new(true));
    let service = SearchService::new(&storage, clients.clone());
    let reads = async || service.queue().await.is_ok();
    let refused = reads().await;
    let failed = test_stored(&storage, &clients, id).await.status;
    accepts.store(true, Ordering::SeqCst);

    let remembered = reads().await;
    let passed = test_stored(&storage, &clients, id).await.status;
    let let_in = reads().await;

    assert_eq!(
        (
            false,
            ProbeStatusView::Unhealthy,
            false,
            ProbeStatusView::Healthy,
            true
        ),
        (refused, failed, remembered, passed, let_in),
        "the refusal stands until a Test finds the password accepted"
    );
    let logins = qbittorrent
        .received_requests()
        .await
        .expect("requests are recorded")
        .iter()
        .filter(|request| request.url.path() == "/api/v2/auth/login")
        .count();
    assert_eq!(4, logins, "the first read, each Test and the read after it");
}

#[tokio::test]
async fn a_stored_client_that_probes_unhealthy_keeps_its_health_unrecorded() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = qbittorrent_rejecting_login().await;
    let id = seed_password_client(&storage, &qbittorrent.uri()).await;
    let changes = UpdateDownloadClientRequest {
        name: Some("renamed".to_owned()),
        ..UpdateDownloadClientRequest::default()
    };

    let result = probe(&storage, allow_private(), existing(id, changes))
        .await
        .expect("the probe runs");

    assert_eq!(ProbeStatusView::Unhealthy, result.status);
    let detail = result.detail.expect("an unhealthy probe says why");
    assert!(
        !detail.contains(STORED_PASSWORD),
        "the detail never carries the stored password: {detail}"
    );
    let after = stored(&storage, id).await;
    assert_eq!(
        (None, None, CLIENT_NAME),
        (after.health, after.last_error, after.name.as_str()),
        "the probe writes neither its health nor the changes"
    );
}

#[tokio::test]
async fn changing_the_url_without_the_password_is_refused_before_dialling() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_password_client(&storage, REFUSED_URL).await;
    let elsewhere = MockServer::start().await;
    let changes = UpdateDownloadClientRequest {
        url: Some(elsewhere.uri()),
        ..UpdateDownloadClientRequest::default()
    };

    let probed = probe(&storage, allow_private(), existing(id, changes)).await;

    assert!(
        matches!(probed, Err(CiderError::BadRequest(_))),
        "the stored password must not ride to a new host: {probed:?}"
    );
    assert_eq!(0, received(&elsewhere).await, "nothing was dialled");
}

#[tokio::test]
async fn a_private_url_is_refused_without_dialling_while_private_egress_is_off() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_client(&storage, "https://qbit.example", true).await;
    let private = MockServer::start().await;
    let changes = UpdateDownloadClientRequest {
        url: Some(private.uri()),
        ..UpdateDownloadClientRequest::default()
    };

    let from_new = probe(
        &storage,
        deny_private(),
        new_client(&private.uri(), "subnet"),
    )
    .await;
    let from_stored = probe(&storage, deny_private(), existing(id, changes)).await;

    assert!(
        matches!(from_new, Err(CiderError::LocalNetworkRefused(_))),
        "new: {from_new:?}"
    );
    assert!(
        matches!(from_stored, Err(CiderError::LocalNetworkRefused(_))),
        "existing: {from_stored:?}"
    );
    assert_eq!(0, received(&private).await, "nothing was dialled");
}

#[tokio::test]
async fn probing_changes_to_an_unknown_client_is_not_found() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let probed = probe(
        &storage,
        allow_private(),
        existing(9_999, UpdateDownloadClientRequest::default()),
    )
    .await;

    assert!(matches!(probed, Err(CiderError::NotFound)), "{probed:?}");
}

#[tokio::test]
async fn disabling_a_reachable_client_with_open_grabs_keeps_them_open() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = reachable_qbittorrent().await;
    let id = seed_client(&storage, &qbittorrent.uri(), true).await;
    let first = seed_grab(&storage, id, "h-1").await;
    let second = seed_grab(&storage, id, "h-2").await;
    let before = stored(&storage, id).await;

    let disabled = patch(&storage, id, disable()).await;

    assert!(
        matches!(&disabled, Ok(view) if *view == with_enabled(before, false)),
        "the busy client is disabled: {disabled:?}"
    );
    let mut open: Vec<i64> = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs")
        .into_iter()
        .map(|grab| grab.id)
        .collect();
    open.sort_unstable();
    assert_eq!(
        vec![first, second],
        open,
        "its grabs stay open, to be judged again once it is enabled"
    );
    assert_eq!(0, received(&qbittorrent).await, "a disable dials nothing");
}

#[tokio::test]
async fn deleting_a_reachable_client_with_an_open_grab_is_refused_and_keeps_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = reachable_qbittorrent().await;
    let id = seed_client(&storage, &qbittorrent.uri(), true).await;
    let _grab = seed_grab(&storage, id, "h-1").await;
    let before = stored(&storage, id).await;

    let result = delete(&storage, id).await;

    assert_eq!(
        Some(
            "Download client \"qbit\" has 1 active download(s). Deleting it now would mark \
                 them failed and search again. Wait until they finish, then try again."
        ),
        conflict_message(&result),
        "the refusal names the client and counts its active downloads: {result:?}"
    );
    assert_eq!(
        before,
        stored(&storage, id).await,
        "the row is still present and unchanged"
    );
}

#[tokio::test]
async fn deleting_an_unreachable_client_with_open_grabs_goes_ahead() {
    for enabled in [true, false] {
        let TestStorage { storage, dir: _dir } = storage().await;
        let unhealthy = MockServer::start().await;
        let id = seed_client(&storage, &unhealthy.uri(), enabled).await;
        let _grab = seed_grab(&storage, id, "h-1").await;

        let deleted = delete(&storage, id).await.expect("delete");

        assert_eq!(StatusCode::NO_CONTENT, deleted);
        assert_eq!(
            None,
            storage.download_clients().by_id(id).await.expect("by_id"),
            "the unreachable client is deleted, enabled {enabled}"
        );
    }
}

#[tokio::test]
async fn deleting_a_disabled_reachable_client_with_open_grabs_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = reachable_qbittorrent().await;
    let id = seed_client(&storage, &qbittorrent.uri(), false).await;
    let _grab = seed_grab(&storage, id, "h-1").await;
    let before = stored(&storage, id).await;

    let result = delete(&storage, id).await;

    assert_eq!(
        Some(
            "Download client \"qbit\" has 1 active download(s). Deleting it now would mark \
                 them failed and search again. Enable it and wait until they finish, then try \
                 again."
        ),
        conflict_message(&result),
        "a disabled client's grabs wait for it to be enabled: {result:?}"
    );
    assert_eq!(
        before,
        stored(&storage, id).await,
        "the row is still present and unchanged"
    );
}

#[tokio::test]
async fn deleting_a_soulseek_client_off_the_soulseek_network_with_open_grabs_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let slskd = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/application"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "server": {"state": "Disconnecting", "isConnected": false, "isLoggedIn": false}
        })))
        .mount(&slskd)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&slskd)
        .await;
    let downloads = tempfile::tempdir().expect("downloads directory");
    let id = storage
        .download_clients()
        .create(&NewDownloadClient {
            name: "slskd".to_owned(),
            kind: DownloadClientKind::Soulseek,
            url: slskd.uri(),
            auth_kind: DownloadClientAuthKind::ApiKey,
            username: None,
            password: Some("slskd-key".to_owned()),
            path_mappings: Vec::new(),
            downloads_dir: Some(downloads.path().display().to_string()),
            enabled: true,
            created_at: 1,
        })
        .await
        .expect("seed client")
        .id;
    let _grab = seed_grab(&storage, id, "slsk://peer/Album").await;
    let before = stored(&storage, id).await;

    let result = delete(&storage, id).await;

    assert_eq!(
        Some(
            "Download client \"slskd\" has 1 active download(s). Deleting it now would mark \
                 them failed and search again. Wait until they finish, then try again."
        ),
        conflict_message(&result),
        "an slskd off the Soulseek network still serves its queue: {result:?}"
    );
    assert_eq!(
        before,
        stored(&storage, id).await,
        "the row is still present and unchanged"
    );
}

#[tokio::test]
async fn each_client_write_asks_for_the_hardlink_check_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = reachable_qbittorrent().await;
    let hardlinks = Hardlinks::default();

    let (_status, Json(created)) = create_download_client(
        State(storage.clone()),
        State(allow_private()),
        State(hardlinks.clone()),
        AppJson::new(CreateDownloadClientRequest {
            name: CLIENT_NAME.to_owned(),
            kind: "qbittorrent".to_owned(),
            url: qbittorrent.uri(),
            auth_kind: "subnet".to_owned(),
            username: None,
            password: None,
            downloads_dir: None,
            path_mappings: Vec::new(),
            enabled: true,
        }),
    )
    .await
    .expect("create");
    let id = created.id;
    let after_create = hardlink_check_requested(&hardlinks);
    let _disabled = update_download_client(
        State(storage.clone()),
        State(allow_private()),
        State(hardlinks.clone()),
        Path(id),
        AppJson::new(disable()),
    )
    .await
    .expect("disable");
    let after_update = hardlink_check_requested(&hardlinks);
    delete_download_client(
        State(storage.clone()),
        State(allow_private()),
        State(hardlinks.clone()),
        Path(id),
    )
    .await
    .expect("delete");
    let after_delete = hardlink_check_requested(&hardlinks);
    let refused = delete_download_client(
        State(storage.clone()),
        State(allow_private()),
        State(hardlinks.clone()),
        Path(id),
    )
    .await;
    let after_refused = hardlink_check_requested(&hardlinks);

    assert_eq!(
        (true, true, true, true, false),
        (
            after_create,
            after_update,
            after_delete,
            matches!(refused, Err(CiderError::NotFound)),
            after_refused,
        ),
        "a create, an update and a delete each ask for the hard-link check again; a \
             write that changed nothing does not",
    );
}

#[tokio::test]
async fn a_client_with_no_open_grabs_disables_and_deletes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = reachable_qbittorrent().await;
    let id = seed_client(&storage, &qbittorrent.uri(), true).await;
    let before = stored(&storage, id).await;

    let disabled = patch(&storage, id, disable()).await.expect("disable");
    let deleted = delete(&storage, id).await.expect("delete");

    assert_eq!(
        with_enabled(before, false),
        disabled,
        "the idle client is disabled"
    );
    assert_eq!(StatusCode::NO_CONTENT, deleted);
    assert_eq!(
        None,
        storage.download_clients().by_id(id).await.expect("by_id"),
        "the idle client is deleted"
    );
}

#[tokio::test]
async fn a_finished_grab_does_not_block_the_delete() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = reachable_qbittorrent().await;
    let id = seed_client(&storage, &qbittorrent.uri(), true).await;
    let grab = seed_grab(&storage, id, "h-1").await;
    storage
        .grab_history()
        .mark_status(grab, GrabStatus::Imported, 1_000)
        .await
        .expect("finish the grab");

    let deleted = delete(&storage, id).await.expect("delete");

    assert_eq!(StatusCode::NO_CONTENT, deleted);
    assert_eq!(
        None,
        storage.download_clients().by_id(id).await.expect("by_id"),
        "a terminal grab is not an active download"
    );
}

#[tokio::test]
async fn editing_a_busy_client_without_disabling_it_succeeds() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = reachable_qbittorrent().await;
    let id = seed_client(&storage, &qbittorrent.uri(), true).await;
    let _grab = seed_grab(&storage, id, "h-1").await;
    let before = stored(&storage, id).await;

    let edited = patch(
        &storage,
        id,
        UpdateDownloadClientRequest {
            name: Some("qbit-renamed".to_owned()),
            enabled: Some(true),
            ..UpdateDownloadClientRequest::default()
        },
    )
    .await
    .expect("edit");

    assert_eq!(renamed(before), edited, "an edit of a busy client writes");
}

#[tokio::test]
async fn renaming_a_busy_client_without_sending_enabled_succeeds() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = reachable_qbittorrent().await;
    let id = seed_client(&storage, &qbittorrent.uri(), true).await;
    let _grab = seed_grab(&storage, id, "h-1").await;
    let before = stored(&storage, id).await;

    let edited = patch(
        &storage,
        id,
        UpdateDownloadClientRequest {
            name: Some("qbit-renamed".to_owned()),
            ..UpdateDownloadClientRequest::default()
        },
    )
    .await
    .expect("edit");

    assert_eq!(
        renamed(before),
        edited,
        "a PATCH that omits enabled leaves the client enabled"
    );
}

#[tokio::test]
async fn enabling_a_client_with_open_grabs_is_never_blocked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = reachable_qbittorrent().await;
    let id = seed_client(&storage, &qbittorrent.uri(), false).await;
    let _grab = seed_grab(&storage, id, "h-1").await;
    let before = stored(&storage, id).await;

    let enabled = patch(
        &storage,
        id,
        UpdateDownloadClientRequest {
            enabled: Some(true),
            ..UpdateDownloadClientRequest::default()
        },
    )
    .await
    .expect("enable");

    assert_eq!(
        with_enabled(before, true),
        enabled,
        "enabling puts the client back in view"
    );
}

#[tokio::test]
async fn resaving_an_already_disabled_busy_client_as_disabled_succeeds() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbittorrent = reachable_qbittorrent().await;
    let id = seed_client(&storage, &qbittorrent.uri(), false).await;
    let _grab = seed_grab(&storage, id, "h-1").await;
    let before = stored(&storage, id).await;

    let saved = patch(&storage, id, disable()).await.expect("re-save");

    assert_eq!(
        DownloadClientView::new(before, None),
        saved,
        "re-saving a disabled busy client changes nothing"
    );
}

async fn seed_client(storage: &Storage, url: &str, enabled: bool) -> i64 {
    storage
        .download_clients()
        .create(&NewDownloadClient {
            name: CLIENT_NAME.to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: url.to_owned(),
            auth_kind: DownloadClientAuthKind::Subnet,
            username: None,
            password: None,
            path_mappings: Vec::new(),
            downloads_dir: None,
            enabled,
            created_at: 1,
        })
        .await
        .expect("seed client")
        .id
}

async fn seed_grab(storage: &Storage, client_id: i64, external_id: &str) -> i64 {
    storage
        .grab_history()
        .insert(&NewGrab {
            release_id: format!("rid-{external_id}"),
            title: "The.Matrix.1999.1080p.WEB-DL".to_owned(),
            indexer: None,
            download_client: client_id,
            external_id: Some(external_id.to_owned()),
            target: None,
            media_target: None,
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 1,
        })
        .await
        .expect("seed grab")
        .id
}

async fn seed_password_client(storage: &Storage, url: &str) -> i64 {
    storage
        .download_clients()
        .create(&NewDownloadClient {
            name: CLIENT_NAME.to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: url.to_owned(),
            auth_kind: DownloadClientAuthKind::Password,
            username: Some("admin".to_owned()),
            password: Some(STORED_PASSWORD.to_owned()),
            path_mappings: Vec::new(),
            downloads_dir: None,
            enabled: true,
            created_at: 1,
        })
        .await
        .expect("seed client")
        .id
}

async fn seed_stored_client(storage: &Storage, client: NewDownloadClient) -> i64 {
    storage
        .download_clients()
        .create(&client)
        .await
        .expect("seed client")
        .id
}

fn password_client() -> NewDownloadClient {
    stored_client(
        DownloadClientKind::Qbittorrent,
        DownloadClientAuthKind::Password,
        Some("admin"),
        Some(STORED_PASSWORD),
    )
}

fn subnet_client() -> NewDownloadClient {
    stored_client(
        DownloadClientKind::Qbittorrent,
        DownloadClientAuthKind::Subnet,
        None,
        None,
    )
}

fn api_key_client() -> NewDownloadClient {
    NewDownloadClient {
        url: "http://stored.example:8080".to_owned(),
        ..stored_client(
            DownloadClientKind::Sabnzbd,
            DownloadClientAuthKind::ApiKey,
            None,
            Some(STORED_PASSWORD),
        )
    }
}

fn stored_client(
    kind: DownloadClientKind,
    auth_kind: DownloadClientAuthKind,
    username: Option<&str>,
    password: Option<&str>,
) -> NewDownloadClient {
    NewDownloadClient {
        name: CLIENT_NAME.to_owned(),
        kind,
        url: "http://stored.example:8082".to_owned(),
        auth_kind,
        username: username.map(str::to_owned),
        password: password.map(str::to_owned),
        path_mappings: Vec::new(),
        downloads_dir: None,
        enabled: true,
        created_at: 1,
    }
}

fn new_client(url: &str, auth_kind: &str) -> ProbeDownloadClientRequest {
    let password_auth = auth_kind == "password";
    ProbeDownloadClientRequest::New {
        download_client: CreateDownloadClientRequest {
            name: CLIENT_NAME.to_owned(),
            kind: "qbittorrent".to_owned(),
            url: url.to_owned(),
            auth_kind: auth_kind.to_owned(),
            username: password_auth.then(|| "admin".to_owned()),
            password: password_auth.then(|| TYPED_PASSWORD.to_owned()),
            downloads_dir: None,
            path_mappings: Vec::new(),
            enabled: true,
        },
    }
}

fn new_sabnzbd(url: &str) -> CreateDownloadClientRequest {
    CreateDownloadClientRequest {
        name: "sab".to_owned(),
        kind: "sabnzbd".to_owned(),
        url: url.to_owned(),
        auth_kind: "api_key".to_owned(),
        username: None,
        password: Some("sab-key".to_owned()),
        downloads_dir: None,
        path_mappings: Vec::new(),
        enabled: true,
    }
}

async fn sabnzbd_without_the_category(creations: u64) -> MockServer {
    let server = MockServer::start().await;
    // Assembled: SABnzbd's replies to the probe's reads and its write.
    Mock::given(method("GET"))
        .and(query_param("mode", "queue"))
        .and(query_param("apikey", "sab-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
            {"queue": {"paused": false, "noofslots_total": 0, "slots": []}}
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("mode", "get_cats"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"categories": ["*", "movies"]})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("mode", "set_config"))
        .and(query_param("name", "cider"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
            {"config": {"categories": [{"name": "cider"}]}}
        )))
        .expect(creations)
        .mount(&server)
        .await;
    server
}

const fn existing(id: i64, changes: UpdateDownloadClientRequest) -> ProbeDownloadClientRequest {
    ProbeDownloadClientRequest::Existing { id, changes }
}

async fn probe(
    storage: &Storage,
    policy: WebhookPolicy,
    request: ProbeDownloadClientRequest,
) -> Result<ProbeResult, CiderError> {
    test_unsaved_download_client(State(storage.clone()), State(policy), AppJson::new(request))
        .await
        .map(|Json(result)| result)
}

fn healthy() -> ProbeResult {
    ProbeResult {
        status: ProbeStatusView::Healthy,
        detail: None,
    }
}

fn deny_private() -> WebhookPolicy {
    WebhookPolicy::new(EgressPolicy::new(false))
}

async fn received(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("request recording is on")
        .len()
}

async fn reachable_qbittorrent() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(ResponseTemplate::new(200).set_body_string("2.11.2"))
        .mount(&server)
        .await;
    server
}

async fn qbittorrent_accepting(password: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(ResponseTemplate::new(403))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(ResponseTemplate::new(200).set_body_string("2.11.2"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .and(body_string_contains("username="))
        .and(body_string_contains(format!("password={password}")))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&server)
        .await;
    server
}

async fn qbittorrent_rejecting_login() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .and(body_string_contains("username="))
        .and(body_string_contains("password="))
        .respond_with(ResponseTemplate::new(200).set_body_string("Fails."))
        .mount(&server)
        .await;
    server
}

fn disable() -> UpdateDownloadClientRequest {
    UpdateDownloadClientRequest {
        enabled: Some(false),
        ..UpdateDownloadClientRequest::default()
    }
}

async fn patch(
    storage: &Storage,
    id: i64,
    request: UpdateDownloadClientRequest,
) -> Result<DownloadClientView, CiderError> {
    update_download_client(
        State(storage.clone()),
        State(allow_private()),
        State(Hardlinks::default()),
        Path(id),
        AppJson::new(request),
    )
    .await
    .map(|Json(view)| view)
}

async fn delete(storage: &Storage, id: i64) -> Result<StatusCode, CiderError> {
    delete_download_client(
        State(storage.clone()),
        State(allow_private()),
        State(Hardlinks::default()),
        Path(id),
    )
    .await
}

fn allow_private() -> WebhookPolicy {
    WebhookPolicy::new(EgressPolicy::new(true))
}

async fn stored(storage: &Storage, id: i64) -> DownloadClientRecord {
    storage
        .download_clients()
        .by_id(id)
        .await
        .expect("by_id")
        .expect("the client row")
}

fn with_enabled(record: DownloadClientRecord, enabled: bool) -> DownloadClientView {
    DownloadClientView::new(DownloadClientRecord { enabled, ..record }, None)
}

fn renamed(record: DownloadClientRecord) -> DownloadClientView {
    DownloadClientView::new(
        DownloadClientRecord {
            name: "qbit-renamed".to_owned(),
            ..record
        },
        None,
    )
}

fn conflict_message<T>(result: &Result<T, CiderError>) -> Option<&str> {
    match result {
        Err(CiderError::Conflict(message)) => Some(message.as_str()),
        _ => None,
    }
}

// A PATCH that
// changes the url while omitting the password would ride the STORED
// password to a caller-chosen host at /test or import. Rejected 400;
// supplying a fresh password, or leaving the url unchanged, stays allowed.
#[tokio::test]
async fn patch_download_client_changed_url_riding_stored_password_is_rejected() {
    let (app, key, storage, _dir) = authed_router().await;
    let id = storage
        .download_clients()
        .create(&cider_storage::NewDownloadClient {
            downloads_dir: None,
            name: "qbit".to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: "http://stored.example:8082".to_owned(),
            auth_kind: DownloadClientAuthKind::Password,
            username: Some("admin".to_owned()),
            password: Some("hunter2".to_owned()),
            path_mappings: Vec::new(),
            enabled: true,
            created_at: 1,
        })
        .await
        .expect("seed client")
        .id;

    let uri = format!("/api/download-clients/{id}");
    let (changed, _text) = settings_req(
        app.clone(),
        "PATCH",
        &uri,
        &key,
        Some(r#"{"url":"http://attacker.example:8082"}"#),
    )
    .await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        changed,
        "changed url + omitted password must 400, never ride the stored password to the new host",
    );

    let (resupplied, _text) = settings_req(
        app.clone(),
        "PATCH",
        &uri,
        &key,
        Some(r#"{"url":"http://attacker.example:8082","password":"fresh-secret"}"#),
    )
    .await;
    assert_eq!(
        StatusCode::OK,
        resupplied,
        "changing the url while supplying a fresh password is allowed",
    );

    let (unchanged, _text) =
        settings_req(app, "PATCH", &uri, &key, Some(r#"{"enabled":false}"#)).await;
    assert_eq!(
        StatusCode::OK,
        unchanged,
        "a PATCH that does not change the url keeps riding the stored password legitimately",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_url_change_answers_each_password_case() {
    let refused = |message: &str| {
        (
            StatusCode::BAD_REQUEST,
            Some(serde_json::json!({"code": "bad_request", "message": message})),
        )
    };
    let ride = "supply the download-client password when changing the URL";
    let accepted = || (StatusCode::OK, None);
    let cases = [
        (
            "the stored url, password omitted",
            password_client(),
            r#"{"url":"http://stored.example:8082"}"#,
            accepted(),
        ),
        (
            "a new url over no stored password",
            subnet_client(),
            r#"{"url":"http://elsewhere.example:8082"}"#,
            accepted(),
        ),
        (
            "a new url, password omitted",
            password_client(),
            r#"{"url":"http://elsewhere.example:8082"}"#,
            refused(ride),
        ),
        (
            "a new url, a blank password",
            password_client(),
            r#"{"url":"http://elsewhere.example:8082","password":"  "}"#,
            refused("password auth requires a non-empty password"),
        ),
        (
            "a new url, the username only",
            password_client(),
            r#"{"url":"http://elsewhere.example:8082","username":"new"}"#,
            refused(ride),
        ),
        (
            "a new url with password auth and both credentials",
            password_client(),
            r#"{"url":"http://elsewhere.example:8082","auth_kind":"password","username":"admin","password":"pw"}"#,
            accepted(),
        ),
        (
            "a new url, an api-key client's key omitted",
            api_key_client(),
            r#"{"url":"http://elsewhere.example:8080"}"#,
            refused(ride),
        ),
        (
            "a new url with subnet auth",
            password_client(),
            r#"{"url":"http://elsewhere.example:8082","auth_kind":"subnet"}"#,
            accepted(),
        ),
    ];
    for (case, stored, body, expected) in cases {
        let (app, key, storage, _dir) = authed_router().await;
        let id = seed_stored_client(&storage, stored).await;
        let (status, text) = settings_req(
            app,
            "PATCH",
            &format!("/api/download-clients/{id}"),
            &key,
            Some(body),
        )
        .await;
        let answer = (
            status,
            (status == StatusCode::BAD_REQUEST).then(|| json(&text)),
        );
        assert_eq!(expected, answer, "{case}: {text}");
        storage.close().await;
    }
}

#[tokio::test]
async fn each_blank_credential_answers_its_exact_message() {
    let refused = |message: &str| {
        (
            StatusCode::BAD_REQUEST,
            Some(serde_json::json!({"code": "bad_request", "message": message})),
        )
    };
    let both = "password auth requires a non-empty username and password";
    let cases = [
        (
            "create, password auth, neither field",
            None,
            r#"{"name":"c","kind":"qbittorrent","url":"http://c.example:8082","auth_kind":"password","enabled":true}"#,
            refused(both),
        ),
        (
            "create, password auth, a blank username",
            None,
            r#"{"name":"c","kind":"qbittorrent","url":"http://c.example:8082","auth_kind":"password","username":"","password":"pw","enabled":true}"#,
            refused("password auth requires a non-empty username"),
        ),
        (
            "create, password auth, the username only",
            None,
            r#"{"name":"c","kind":"qbittorrent","url":"http://c.example:8082","auth_kind":"password","username":"u","enabled":true}"#,
            refused("password auth requires a non-empty password"),
        ),
        (
            "create, api-key auth, no key",
            None,
            r#"{"name":"c","kind":"sabnzbd","url":"http://c.example:8080","auth_kind":"api_key","enabled":true}"#,
            refused("api_key auth requires a non-empty password"),
        ),
        (
            "create, api-key auth, a blank username beside the key",
            None,
            r#"{"name":"c","kind":"sabnzbd","url":"http://c.example:8080","auth_kind":"api_key","username":"","password":"k","enabled":true}"#,
            (StatusCode::CREATED, None),
        ),
        (
            "patch a subnet client to password auth with neither field",
            Some(subnet_client()),
            r#"{"auth_kind":"password"}"#,
            refused(both),
        ),
        (
            "patch, password auth, both blank",
            Some(password_client()),
            r#"{"username":"","password":""}"#,
            refused(both),
        ),
        (
            "patch, password auth, a blank username",
            Some(password_client()),
            r#"{"username":" "}"#,
            refused("password auth requires a non-empty username"),
        ),
        (
            "patch, password auth, a blank password",
            Some(password_client()),
            r#"{"password":""}"#,
            refused("password auth requires a non-empty password"),
        ),
        (
            "patch, api-key auth, a blank key",
            Some(api_key_client()),
            r#"{"password":""}"#,
            refused("api_key auth requires a non-empty password"),
        ),
        (
            "patch, api-key auth, a blank username",
            Some(api_key_client()),
            r#"{"username":""}"#,
            (StatusCode::OK, None),
        ),
        (
            "patch, subnet auth, both blank",
            Some(subnet_client()),
            r#"{"username":"","password":""}"#,
            (StatusCode::OK, None),
        ),
    ];
    for (case, stored, body, expected) in cases {
        let (app, key, storage, _dir) = authed_router().await;
        let (method, uri) = match stored {
            Some(stored) => {
                let id = seed_stored_client(&storage, stored).await;
                ("PATCH", format!("/api/download-clients/{id}"))
            }
            None => ("POST", "/api/download-clients".to_owned()),
        };
        let (status, text) = settings_req(app, method, &uri, &key, Some(body)).await;
        let answer = (
            status,
            (status == StatusCode::BAD_REQUEST).then(|| json(&text)),
        );
        assert_eq!(expected, answer, "{case}: {text}");
        storage.close().await;
    }
}

#[tokio::test]
async fn create_then_get_download_client_omits_password() {
    let (app, key, storage, _dir) = authed_router().await;
    let body = r#"{
            "name":"qbit","kind":"qbittorrent","url":"http://qbit.example:8082",
            "auth_kind":"password","username":"admin","password":"hunter2",
            "enabled":true
        }"#;
    let (status, text) = settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    assert_eq!(StatusCode::CREATED, status);
    assert!(
        !text.contains("hunter2"),
        "download-client response leaked the password: {text}"
    );
    assert!(text.contains("\"has_password\":true"));
    storage.close().await;
}

#[tokio::test]
async fn create_download_client_with_unsupported_auth_kind_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    let body = r#"{
            "name":"qbit","kind":"qbittorrent","url":"http://qbit.example:8082",
            "auth_kind":"none","enabled":true
        }"#;
    let (status, text) = settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert!(
        text.contains("none"),
        "400 message should name the offending value: {text}"
    );
    storage.close().await;
}

#[tokio::test]
async fn create_download_client_with_subnet_auth_kind_is_201() {
    let (app, key, storage, _dir) = authed_router().await;
    let body = r#"{
            "name":"qbit","kind":"qbittorrent","url":"http://qbit.example:8082",
            "auth_kind":"subnet","enabled":true
        }"#;
    let (status, _text) =
        settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    assert_eq!(StatusCode::CREATED, status);
    storage.close().await;
}

#[tokio::test]
async fn create_download_client_soulseek_api_key_is_201() {
    let (app, key, storage, _dir) = authed_router().await;
    // A Soulseek row: slskd base URL + api_key auth (the API key stores in
    // the shared encrypted-secret slot); no username/password required.
    let body = r#"{
            "name":"slskd","kind":"soulseek","url":"http://slskd.example:5030",
            "auth_kind":"api_key","password":"slskd-key",
            "downloads_dir":"/downloads","enabled":true
        }"#;
    let (status, _text) =
        settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    assert_eq!(StatusCode::CREATED, status);
    storage.close().await;
}

#[tokio::test]
async fn create_download_client_soulseek_without_downloads_dir_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    // A soulseek row reconstructs content_path from downloads_dir, so a
    // row without one must be rejected up front, not fail at import time.
    let body = r#"{
            "name":"slskd","kind":"soulseek","url":"http://slskd.example:5030",
            "auth_kind":"api_key","password":"slskd-key","enabled":true
        }"#;
    let (status, _text) =
        settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    storage.close().await;
}

#[tokio::test]
async fn create_download_client_soulseek_without_secret_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    // api_key auth requires the slskd API key (the shared secret slot); a
    // keyless soulseek row must be rejected up front, not fail at /test.
    let body = r#"{
            "name":"slskd","kind":"soulseek","url":"http://slskd.example:5030",
            "auth_kind":"api_key","downloads_dir":"/downloads","enabled":true
        }"#;
    let (status, _text) =
        settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    storage.close().await;
}

#[tokio::test]
async fn create_download_client_qbittorrent_with_api_key_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    // api_key is the Soulseek auth mode; a qbittorrent row must reject it so
    // the kind/auth_kind allowlists are not merely cosmetic.
    let body = r#"{
            "name":"qbit","kind":"qbittorrent","url":"http://qbit.example:8080",
            "auth_kind":"api_key","password":"x","enabled":true
        }"#;
    let (status, _text) =
        settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    storage.close().await;
}

#[tokio::test]
async fn create_download_client_soulseek_with_password_auth_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    // A soulseek row must use api_key, not password/subnet.
    let body = r#"{
            "name":"slskd","kind":"soulseek","url":"http://slskd.example:5030",
            "auth_kind":"password","username":"u","password":"p","enabled":true
        }"#;
    let (status, _text) =
        settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    storage.close().await;
}

#[tokio::test]
async fn a_sabnzbd_client_with_its_api_key_is_created() {
    assert_eq!(
        StatusCode::CREATED,
        create_download_client_status(
            r#"{"name":"sab","kind":"sabnzbd","url":"http://sab.example:8080",
                    "auth_kind":"api_key","password":"sab-key","enabled":true}"#,
        )
        .await,
        "a SABnzbd client with its key is stored"
    );
}

#[tokio::test]
async fn a_sabnzbd_client_requires_api_key_auth() {
    for auth in [
        r#""auth_kind":"subnet""#,
        r#""auth_kind":"password","username":"u","password":"p""#,
    ] {
        assert_eq!(
            StatusCode::BAD_REQUEST,
            create_download_client_status(&format!(
                r#"{{"name":"sab","kind":"sabnzbd","url":"http://sab.example:8080",{auth},"enabled":true}}"#
            ))
            .await,
            "{auth} is refused for a SABnzbd client"
        );
    }
}

#[tokio::test]
async fn a_sabnzbd_client_requires_its_key() {
    assert_eq!(
        StatusCode::BAD_REQUEST,
        create_download_client_status(
            r#"{"name":"sab","kind":"sabnzbd","url":"http://sab.example:8080",
                    "auth_kind":"api_key","enabled":true}"#,
        )
        .await,
        "a SABnzbd client without its key is refused"
    );
}

#[tokio::test]
async fn an_nzbget_client_with_its_login_is_created() {
    assert_eq!(
        StatusCode::CREATED,
        create_download_client_status(
            r#"{"name":"nzbget","kind":"nzbget","url":"http://nzbget.example:6789",
                    "auth_kind":"password","username":"nzbget","password":"pw","enabled":true}"#,
        )
        .await,
        "an NZBGet client with its username and password is stored"
    );
}

#[tokio::test]
async fn an_nzbget_client_requires_password_auth_with_both_credentials() {
    for auth in [
        r#""auth_kind":"subnet""#,
        r#""auth_kind":"api_key","password":"pw""#,
        r#""auth_kind":"password","password":"pw""#,
        r#""auth_kind":"password","username":"nzbget""#,
        r#""auth_kind":"password","username":"","password":"pw""#,
    ] {
        assert_eq!(
            StatusCode::BAD_REQUEST,
            create_download_client_status(&format!(
                r#"{{"name":"nzbget","kind":"nzbget","url":"http://nzbget.example:6789",{auth},"enabled":true}}"#
            ))
            .await,
            "{auth} is refused for an NZBGet client"
        );
    }
}

#[tokio::test]
async fn create_download_client_password_without_credentials_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    let body = r#"{
            "name":"qbit","kind":"qbittorrent","url":"http://qbit.example:8082",
            "auth_kind":"password","enabled":true
        }"#;
    let (status, text) = settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert!(
        text.contains("username") && text.contains("password"),
        "400 message should name the missing credential field(s): {text}"
    );
    storage.close().await;
}

#[tokio::test]
async fn create_download_client_with_empty_remote_path_mapping_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    // An empty `remote` prefix starts-with every path, so it would
    // silently rewrite every reported path — reject it up front.
    let body = r#"{
            "name":"qbit","kind":"qbittorrent","url":"http://qbit.example:8082",
            "auth_kind":"subnet","enabled":true,
            "path_mappings":[{"remote":"","local":"/mnt/host"}]
        }"#;
    let (status, text) = settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert!(
        text.contains("remote"),
        "400 message should name the offending field: {text}"
    );
    storage.close().await;
}

#[tokio::test]
async fn create_download_client_with_empty_local_path_mapping_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    let body = r#"{
            "name":"qbit","kind":"qbittorrent","url":"http://qbit.example:8082",
            "auth_kind":"subnet","enabled":true,
            "path_mappings":[{"remote":"/downloads","local":"  "}]
        }"#;
    let (status, text) = settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert!(
        text.contains("local"),
        "400 message should name the offending field: {text}"
    );
    storage.close().await;
}

#[tokio::test]
async fn create_download_client_with_valid_path_mapping_is_201() {
    let (app, key, storage, _dir) = authed_router().await;
    let body = r#"{
            "name":"qbit","kind":"qbittorrent","url":"http://qbit.example:8082",
            "auth_kind":"subnet","enabled":true,
            "path_mappings":[{"remote":"/downloads","local":"/mnt/host/downloads"}]
        }"#;
    let (status, _text) =
        settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    assert_eq!(StatusCode::CREATED, status);
    storage.close().await;
}

// `POST /api/download-clients/{id}/test` must persist the probe
// outcome on the row, mirroring the indexer `/test` route: the columns
// stay null until a probe runs, then carry its verdict. The stored
// `health` matches the wire `status` the probe returned — the exact
// verdict depends on what the probed URL answers, so the test asserts
// the persist-and-agree invariant rather than a fixed verdict.
#[tokio::test]
async fn test_download_client_persists_probe_outcome() {
    let (app, key, storage, _dir) = authed_router().await;
    let created = storage
        .download_clients()
        .create(&cider_storage::NewDownloadClient {
            downloads_dir: None,
            name: "qbit".to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: "http://qbit.example:8082".to_owned(),
            auth_kind: DownloadClientAuthKind::Subnet,
            username: None,
            password: None,
            path_mappings: Vec::new(),
            enabled: true,
            created_at: 1,
        })
        .await
        .expect("seed client");
    assert_eq!(None, created.last_health_check_at);
    assert_eq!(None, created.health);

    let (answered, text) = settings_req(
        app,
        "POST",
        &format!("/api/download-clients/{}/test", created.id),
        &key,
        None,
    )
    .await;
    assert_eq!(StatusCode::OK, answered);
    let status = json(&text)
        .get("status")
        .and_then(serde_json::Value::as_str)
        .expect("status")
        .to_owned();

    let stored = storage
        .download_clients()
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("some");
    assert!(
        stored.last_health_check_at.is_some(),
        "a /test probe must stamp last_health_check_at, got {:?}",
        stored.last_health_check_at,
    );
    assert_eq!(
        Some(status.as_str()),
        stored.health.map(Health::as_str),
        "the stored health must match the probe status returned on the wire",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_test_with_no_answer_says_since_when_and_a_passed_one_ends_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_client(&storage, REFUSED_URL, true).await;
    let qbittorrent = reachable_qbittorrent().await;
    let test = async || {
        test_stored(&storage, &AdapterCache::default(), id).await;
        let Json(listed) = list_download_clients(State(storage.clone()))
            .await
            .expect("the clients are listed");
        listed.into_iter().next().expect("the one client")
    };

    let silent = test().await;
    let moved = UpdateDownloadClientRequest {
        url: Some(qbittorrent.uri()),
        ..UpdateDownloadClientRequest::default()
    };
    patch(&storage, id, moved).await.expect("the URL is fixed");
    let answering = test().await;

    assert!(
        silent.unread_since.is_some() && silent.unread_since == silent.last_health_check_at,
        "the silence starts at the Test that met it: {silent:?}"
    );
    assert_eq!(
        (None, None),
        (answering.unread_since, answering.last_error),
        "the passed Test ends it"
    );
}

async fn create_download_client_status(body: &str) -> StatusCode {
    let (app, key, storage, _dir) = authed_router().await;
    let (status, _text) =
        settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    storage.close().await;
    status
}

#[tokio::test]
async fn patch_download_client_with_empty_remote_path_mapping_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    let created = storage
        .download_clients()
        .create(&cider_storage::NewDownloadClient {
            downloads_dir: None,
            name: "qbit".to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: "http://qbit.example:8082".to_owned(),
            auth_kind: DownloadClientAuthKind::Subnet,
            username: None,
            password: None,
            path_mappings: Vec::new(),
            enabled: true,
            created_at: 1,
        })
        .await
        .expect("seed client");
    let body = r#"{"path_mappings":[{"remote":"","local":"/mnt/host"}]}"#;
    let (status, _text) = settings_req(
        app,
        "PATCH",
        &format!("/api/download-clients/{}", created.id),
        &key,
        Some(body),
    )
    .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    storage.close().await;
}

async fn seed_soulseek(storage: &Storage) -> i64 {
    storage
        .download_clients()
        .create(&cider_storage::NewDownloadClient {
            downloads_dir: Some("/downloads".to_owned()),
            name: "slskd".to_owned(),
            kind: DownloadClientKind::Soulseek,
            url: "http://slskd.example:5030".to_owned(),
            auth_kind: DownloadClientAuthKind::ApiKey,
            username: None,
            password: Some("slskd-key".to_owned()),
            path_mappings: Vec::new(),
            enabled: true,
            created_at: 1,
        })
        .await
        .expect("seed soulseek client")
        .id
}

#[tokio::test]
async fn patch_soulseek_download_client_to_empty_downloads_dir_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    let id = seed_soulseek(&storage).await;
    // A soulseek client must never be left without a downloads dir; a PATCH
    // that blanks it is rejected (the request value takes precedence over
    // the stored one for the guard).
    let body = r#"{"downloads_dir":""}"#;
    let (status, _text) = settings_req(
        app,
        "PATCH",
        &format!("/api/download-clients/{id}"),
        &key,
        Some(body),
    )
    .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    storage.close().await;
}

#[tokio::test]
async fn patch_soulseek_download_client_downloads_dir_is_200() {
    let (app, key, storage, _dir) = authed_router().await;
    let id = seed_soulseek(&storage).await;
    // A non-empty downloads_dir replaces the stored one and persists.
    let body = r#"{"downloads_dir":"/mnt/host/music"}"#;
    let (status, _text) = settings_req(
        app,
        "PATCH",
        &format!("/api/download-clients/{id}"),
        &key,
        Some(body),
    )
    .await;
    assert_eq!(StatusCode::OK, status);
    let stored = storage
        .download_clients()
        .by_id(id)
        .await
        .expect("by_id")
        .expect("client");
    assert_eq!(Some("/mnt/host/music".to_owned()), stored.downloads_dir);
    storage.close().await;
}

#[tokio::test]
async fn patch_download_client_transition_to_password_without_credentials_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    let create_body = r#"{
            "name":"qbit","kind":"qbittorrent","url":"http://qbit.example:8082",
            "auth_kind":"subnet","enabled":true
        }"#;
    let (status, created) = settings_req(
        app.clone(),
        "POST",
        "/api/download-clients",
        &key,
        Some(create_body),
    )
    .await;
    assert_eq!(StatusCode::CREATED, status);
    let id = json(&created)
        .get("id")
        .and_then(serde_json::Value::as_i64)
        .expect("id");

    let (status, text) = settings_req(
        app,
        "PATCH",
        &format!("/api/download-clients/{id}"),
        &key,
        Some(r#"{"auth_kind":"password"}"#),
    )
    .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert!(
        text.contains("username") && text.contains("password"),
        "400 message should name the missing credential field(s): {text}"
    );
    storage.close().await;
}

#[tokio::test]
async fn patch_download_client_with_unsupported_auth_kind_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    let create_body = r#"{
            "name":"qbit","kind":"qbittorrent","url":"http://qbit.example:8082",
            "auth_kind":"subnet","enabled":true
        }"#;
    let (status, created) = settings_req(
        app.clone(),
        "POST",
        "/api/download-clients",
        &key,
        Some(create_body),
    )
    .await;
    assert_eq!(StatusCode::CREATED, status);
    let id = json(&created)
        .get("id")
        .and_then(serde_json::Value::as_i64)
        .expect("id");

    let (status, text) = settings_req(
        app,
        "PATCH",
        &format!("/api/download-clients/{id}"),
        &key,
        Some(r#"{"auth_kind":"none"}"#),
    )
    .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert!(
        text.contains("none"),
        "400 message should name the offending value: {text}"
    );
    storage.close().await;
}

#[tokio::test]
async fn create_download_client_with_unsupported_kind_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    let body = r#"{
            "name":"transmission","kind":"transmission",
            "url":"http://qbit.example:8082","auth_kind":"subnet","enabled":true
        }"#;
    let (status, text) = settings_req(app, "POST", "/api/download-clients", &key, Some(body)).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert!(
        text.contains("transmission"),
        "400 message should name the offending kind: {text}"
    );
    storage.close().await;
}

#[tokio::test]
async fn patch_download_client_omitted_auth_kind_empty_credentials_is_400() {
    let (app, key, storage, _dir) = authed_router().await;
    let create_body = r#"{
            "name":"qbit","kind":"qbittorrent","url":"http://qbit.example:8082",
            "auth_kind":"password","username":"admin","password":"hunter2",
            "enabled":true
        }"#;
    let (status, created) = settings_req(
        app.clone(),
        "POST",
        "/api/download-clients",
        &key,
        Some(create_body),
    )
    .await;
    assert_eq!(StatusCode::CREATED, status);
    let id = json(&created)
        .get("id")
        .and_then(serde_json::Value::as_i64)
        .expect("id");

    // PATCH omits auth_kind (effective kind stays `password`) but sends
    // empty credential strings. Without an effective-kind check this
    // sails through and rotates the stored secret to empty.
    let (status, text) = settings_req(
        app,
        "PATCH",
        &format!("/api/download-clients/{id}"),
        &key,
        Some(r#"{"username":"","password":""}"#),
    )
    .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert!(
        text.contains("username") && text.contains("password"),
        "400 message should name the missing credential field(s): {text}"
    );

    // The stored credentials must survive the rejected PATCH.
    let stored = storage
        .download_clients()
        .by_id(id)
        .await
        .expect("by_id")
        .expect("some");
    assert_eq!(Some("admin".to_owned()), stored.username);
    assert_eq!(Some("hunter2".to_owned()), stored.password);
    storage.close().await;
}
