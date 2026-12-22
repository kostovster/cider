//! One slskd is two rows, a source and a download client, that the routes of
//! either keep at one address and key.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use axum::http::StatusCode;
use cider_api::RouterDeps;
use cider_api::test_util::AdminApi;
use cider_common::settings_validation::EgressPolicy;
use cider_core::{ApiKeyCredential, IndexerAuth};
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HERE: &str = "http://slskd.example:5030";
const MOVED: &str = "http://moved.example:5030";
const KEY: &str = "MARK_first_slskd_key";
const NEW_KEY: &str = "MARK_second_slskd_key";
const FOLDER: &str = "/downloads/soulseek";

async fn serve() -> AdminApi {
    let egress = EgressPolicy::new(true);
    AdminApi::over(|storage| RouterDeps {
        adapter_cache: cider_search::AdapterCache::with_policy(egress.clone()),
        egress,
        ..RouterDeps::for_tests(storage)
    })
    .await
}

fn source_body(url: &str, key: &str) -> Value {
    json!({
        "name": "slskd",
        "kind": "soulseek",
        "url": url,
        "auth": { "kind": "api_key", "key": key },
        "enabled": true,
        "priority": 1,
        "downloads_dir": FOLDER,
    })
}

fn client_body(url: &str, key: &str) -> Value {
    json!({
        "name": "slskd",
        "kind": "soulseek",
        "url": url,
        "auth_kind": "api_key",
        "password": key,
        "downloads_dir": FOLDER,
        "enabled": true,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    url: String,
    key: String,
}

fn row(url: &str, key: &str) -> Row {
    Row {
        url: url.to_owned(),
        key: key.to_owned(),
    }
}

async fn sources(h: &AdminApi) -> Vec<Row> {
    h.storage
        .indexers()
        .list()
        .await
        .expect("the indexers")
        .into_iter()
        .map(|indexer| match indexer.auth {
            IndexerAuth::ApiKey(credential) => row(&indexer.url, credential.key()),
            other => panic!("an slskd source holds an API key: {other:?}"),
        })
        .collect()
}

async fn clients(h: &AdminApi) -> Vec<Row> {
    h.storage
        .download_clients()
        .list()
        .await
        .expect("the clients")
        .into_iter()
        .map(|client| row(&client.url, client.password.as_deref().unwrap_or("none")))
        .collect()
}

// Adds an slskd as a client, and its source's and client's ids.
async fn add(h: &AdminApi, url: &str, key: &str) -> (i64, i64) {
    let (status, body) = h
        .request("POST", "/api/download-clients", Some(client_body(url, key)))
        .await;
    assert_eq!(StatusCode::CREATED, status, "{body}");
    let client = body["id"].as_i64().expect("the client's id");
    let source = body["indexer_id"].as_i64().expect("the source's id");
    (source, client)
}

fn indexer_path(id: i64) -> String {
    format!("/api/indexers/{id}")
}

fn client_path(id: i64) -> String {
    format!("/api/download-clients/{id}")
}

#[tokio::test]
async fn adding_slskd_on_either_side_adds_it_on_both() {
    for (route, body) in [
        ("/api/download-clients", client_body(HERE, KEY)),
        ("/api/indexers", source_body(HERE, KEY)),
    ] {
        let h = serve().await;

        let (status, answer) = h.request("POST", route, Some(body)).await;

        assert_eq!(StatusCode::CREATED, status, "{route}: {answer}");
        assert_eq!(
            (vec![row(HERE, KEY)], vec![row(HERE, KEY)]),
            (sources(&h).await, clients(&h).await),
            "{route} stores a source and a client at one address and key",
        );
        let (_, listed_sources) = h.request("GET", "/api/indexers", None).await;
        let (_, listed_clients) = h.request("GET", "/api/download-clients", None).await;
        assert_eq!(
            (
                listed_clients[0]["id"].clone(),
                listed_sources[0]["id"].clone(),
                json!(FOLDER),
                json!("slskd"),
                json!("slskd"),
            ),
            (
                listed_sources[0]["download_client_id"].clone(),
                listed_clients[0]["indexer_id"].clone(),
                listed_clients[0]["downloads_dir"].clone(),
                listed_sources[0]["name"].clone(),
                listed_clients[0]["name"].clone(),
            ),
            "{route}: each row names the other",
        );
        h.storage.close().await;
    }
}

#[tokio::test]
async fn the_missing_half_alone_is_added_beside_the_other() {
    let h = serve().await;
    let (source, client) = add(&h, HERE, KEY).await;
    h.request("DELETE", &indexer_path(source), None).await;

    let mut lone = source_body("HTTP://SLSKD.example:5030/", NEW_KEY);
    lone.as_object_mut()
        .expect("a body")
        .remove("downloads_dir");
    let (status, added) = h.request("POST", "/api/indexers", Some(lone)).await;

    assert_eq!(
        (StatusCode::CREATED, json!(client)),
        (status, added["download_client_id"].clone()),
        "{added}",
    );
    assert_eq!(
        (
            vec![row("HTTP://SLSKD.example:5030/", NEW_KEY)],
            vec![row(HERE, KEY)]
        ),
        (sources(&h).await, clients(&h).await),
        "the stored client is left as it is",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_new_address_and_key_on_either_side_reach_both_rows() {
    for from_the_client in [true, false] {
        let h = serve().await;
        let (source, client) = add(&h, HERE, KEY).await;
        let (path, body) = if from_the_client {
            (
                client_path(client),
                json!({ "url": MOVED, "auth_kind": "api_key", "password": NEW_KEY }),
            )
        } else {
            (
                indexer_path(source),
                json!({ "url": MOVED, "auth": { "kind": "api_key", "key": NEW_KEY } }),
            )
        };

        let (status, answer) = h.request("PATCH", &path, Some(body)).await;

        assert_eq!(StatusCode::OK, status, "{answer}");
        assert_eq!(
            (vec![row(MOVED, NEW_KEY)], vec![row(MOVED, NEW_KEY)]),
            (sources(&h).await, clients(&h).await),
            "from the client {from_the_client}",
        );
        h.storage.close().await;
    }
}

#[tokio::test]
async fn an_edit_that_types_no_key_keeps_each_row_s_own() {
    let h = serve().await;
    let (source, client) = add(&h, HERE, KEY).await;
    // Two rows an older cider stored may hold two keys of one slskd.
    h.storage
        .indexers()
        .create(&cider_storage::NewIndexer {
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new(NEW_KEY.to_owned())),
            ..cider_storage::test_util::new_indexer(
                "other",
                cider_core::TrackerKind::Newznab,
                "https://usenet.example",
                &[2040],
            )
        })
        .await
        .expect("an indexer that is no slskd");

    for (path, body) in [
        (
            client_path(client),
            json!({ "name": "renamed", "url": HERE, "downloads_dir": FOLDER }),
        ),
        (
            indexer_path(source),
            json!({ "name": "renamed", "url": HERE }),
        ),
    ] {
        let (status, answer) = h.request("PATCH", &path, Some(body)).await;
        assert_eq!(StatusCode::OK, status, "{answer}");
    }

    assert_eq!(
        (
            vec![row("https://usenet.example", NEW_KEY), row(HERE, KEY)],
            vec![row(HERE, KEY)]
        ),
        (sources(&h).await, clients(&h).await),
    );
    h.storage.close().await;
}

#[tokio::test]
async fn switching_off_or_deleting_one_leaves_the_other_and_brings_nothing_back() {
    let h = serve().await;
    let (source, client) = add(&h, HERE, KEY).await;

    h.request(
        "PATCH",
        &indexer_path(source),
        Some(json!({ "enabled": false })),
    )
    .await;
    let (_, after_disable) = h.request("GET", "/api/download-clients", None).await;
    h.request("DELETE", &indexer_path(source), None).await;
    let (status, edited) = h
        .request(
            "PATCH",
            &client_path(client),
            Some(json!({ "url": MOVED, "auth_kind": "api_key", "password": NEW_KEY })),
        )
        .await;

    assert_eq!(
        (json!(true), StatusCode::OK, Value::Null),
        (
            after_disable[0]["enabled"].clone(),
            status,
            edited["indexer_id"].clone()
        ),
        "{edited}",
    );
    assert_eq!(
        (Vec::<Row>::new(), vec![row(MOVED, NEW_KEY)]),
        (sources(&h).await, clients(&h).await),
        "a deleted source does not come back with the client's next save",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_second_slskd_stays_apart_and_no_edit_or_add_may_meet_it() {
    let h = serve().await;
    let (source, client) = add(&h, HERE, KEY).await;
    add(&h, MOVED, NEW_KEY).await;
    let before = (sources(&h).await, clients(&h).await);
    let moved_again = format!("{MOVED}/");
    let refused = |what: &str| {
        (
            StatusCode::CONFLICT,
            json!({ "code": "conflict", "message": format!("The slskd at {moved_again} is already {what}.") }),
        )
    };

    for (method, path, body, what) in [
        (
            "PATCH",
            indexer_path(source),
            json!({ "url": moved_again, "auth": { "kind": "api_key", "key": KEY } }),
            "a source",
        ),
        (
            "PATCH",
            client_path(client),
            json!({ "url": moved_again, "auth_kind": "api_key", "password": KEY }),
            "a source",
        ),
        (
            "POST",
            "/api/indexers".to_owned(),
            source_body(&moved_again, KEY),
            "a source",
        ),
        (
            "POST",
            "/api/download-clients".to_owned(),
            client_body(&moved_again, KEY),
            "a download client",
        ),
    ] {
        assert_eq!(
            refused(what),
            h.request(method, &path, Some(body)).await,
            "{method} {path}",
        );
    }

    assert_eq!(
        before,
        (sources(&h).await, clients(&h).await),
        "a refused write writes neither row",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_half_its_own_route_would_refuse_stores_neither() {
    let h = serve().await;
    let without = |body: Value, field: &str| {
        let mut body = body;
        body.as_object_mut().expect("a body").remove(field);
        body
    };
    for (path, body) in [
        (
            "/api/indexers",
            without(source_body(HERE, KEY), "downloads_dir"),
        ),
        (
            "/api/indexers",
            json!({ "name": "slskd", "kind": "soulseek", "url": HERE, "enabled": true, "priority": 1,
                "auth": { "kind": "api_key", "key": KEY }, "downloads_dir": "  " }),
        ),
        ("/api/indexers", source_body(HERE, "  ")),
        ("/api/indexers", source_body("http://169.254.169.254/", KEY)),
        (
            "/api/download-clients",
            client_body("http://169.254.169.254/", KEY),
        ),
        ("/api/download-clients", client_body(HERE, "")),
    ] {
        let (status, answer) = h.request("POST", path, Some(body)).await;
        assert_eq!(StatusCode::BAD_REQUEST, status, "{path}: {answer}");
    }

    assert_eq!(
        (Vec::<Row>::new(), Vec::<Row>::new()),
        (sources(&h).await, clients(&h).await),
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_blank_key_never_blanks_the_other_row_s() {
    let h = serve().await;
    let (source, _client) = add(&h, HERE, KEY).await;

    let (status, answer) = h
        .request(
            "PATCH",
            &indexer_path(source),
            Some(json!({ "auth": { "kind": "api_key", "key": " " } })),
        )
        .await;

    assert_eq!(StatusCode::BAD_REQUEST, status, "{answer}");
    assert_eq!(
        (vec![row(HERE, KEY)], vec![row(HERE, KEY)]),
        (sources(&h).await, clients(&h).await),
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_downloads_folder_is_refused_for_a_source_that_is_no_slskd() {
    let h = serve().await;

    let (status, answer) = h
        .request(
            "POST",
            "/api/indexers",
            Some(json!({
                "name": "nz", "kind": "newznab", "url": "https://usenet.example",
                "auth": { "kind": "none" }, "categories": ["2040"], "enabled": true,
                "priority": 1, "downloads_dir": FOLDER,
            })),
        )
        .await;

    assert_eq!(StatusCode::BAD_REQUEST, status, "{answer}");
    h.storage.close().await;
}

async fn slskd(logged_in: bool) -> MockServer {
    let server = MockServer::start().await;
    let state = if logged_in {
        "Connected, LoggedIn"
    } else {
        "Disconnecting"
    };
    Mock::given(method("GET"))
        .and(path("/api/v0/application"))
        .and(header("X-API-Key", KEY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "server": { "state": state, "isConnected": logged_in, "isLoggedIn": logged_in }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .and(header("X-API-Key", KEY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    server
}

fn with_folder(body: Value, folder: &str) -> Value {
    let mut body = body;
    body["downloads_dir"] = json!(folder);
    body
}

#[tokio::test]
async fn a_test_of_a_new_slskd_tries_both_halves_and_says_which_failed() {
    let folder = tempfile::tempdir().expect("a downloads folder");
    let readable = folder.path().display().to_string();
    let gone = folder.path().join("gone").display().to_string();
    let not_found = format!("cider can't find the folder {gone}.");
    let up = slskd(true).await;
    let off = slskd(false).await;

    for (url, downloads, starts, holds) in [
        (up.uri(), &readable, "", ""),
        (
            up.uri(),
            &gone,
            "As a download client: ",
            not_found.as_str(),
        ),
        (off.uri(), &readable, "", "slskd is not logged in"),
        (
            "http://127.0.0.1:1".to_owned(),
            &readable,
            "No answer from 127.0.0.1:1.",
            "Is slskd running there?",
        ),
    ] {
        for (path, mode) in [
            ("/api/indexers/test", "indexer"),
            ("/api/download-clients/test", "download_client"),
        ] {
            let h = serve().await;
            let half = if mode == "indexer" {
                source_body(&url, KEY)
            } else {
                client_body(&url, KEY)
            };

            let (status, answer) = h
                .request(
                    "POST",
                    path,
                    Some(json!({ "mode": "new", mode: with_folder(half, downloads) })),
                )
                .await;

            let detail = answer["detail"].as_str().unwrap_or_default();
            assert_eq!(StatusCode::OK, status, "{answer}");
            assert_eq!(
                if holds.is_empty() {
                    "healthy"
                } else {
                    "unhealthy"
                },
                answer["status"],
                "{path} {url} {downloads}: {answer}",
            );
            assert!(
                detail.starts_with(starts) && detail.contains(holds) && !detail.contains(KEY),
                "{path} {url} {downloads}: {answer}",
            );
            assert_eq!(
                (Vec::<Row>::new(), Vec::<Row>::new()),
                (sources(&h).await, clients(&h).await),
                "a Test stores nothing",
            );
            h.storage.close().await;
        }
    }
}

#[tokio::test]
async fn no_answer_about_an_slskd_carries_its_key() {
    let h = serve().await;
    let mut answers = Vec::new();
    for (method, path, body) in [
        (
            "POST",
            "/api/download-clients",
            Some(client_body(HERE, KEY)),
        ),
        (
            "POST",
            "/api/download-clients",
            Some(client_body(HERE, KEY)),
        ),
        ("POST", "/api/indexers", Some(source_body(HERE, KEY))),
        (
            "PATCH",
            "/api/indexers/1",
            Some(json!({ "url": MOVED, "auth": { "kind": "api_key", "key": NEW_KEY } })),
        ),
        (
            "PATCH",
            "/api/download-clients/1",
            Some(json!({ "url": HERE, "auth_kind": "api_key", "password": KEY })),
        ),
        ("GET", "/api/indexers", None),
        ("GET", "/api/download-clients", None),
        ("GET", "/api/home", None),
    ] {
        answers.push(h.request(method, path, body).await);
    }

    assert_eq!(
        vec![201, 409, 409, 200, 200, 200, 200, 200],
        answers
            .iter()
            .map(|(status, _)| status.as_u16())
            .collect::<Vec<_>>(),
        "{answers:?}",
    );
    let served = format!("{answers:?}");
    assert!(
        !served.contains(KEY) && !served.contains(NEW_KEY),
        "{served}"
    );
    h.storage.close().await;
}

#[tokio::test]
async fn one_slskd_added_leaves_no_gap_for_a_client_or_a_source() {
    let h = serve().await;
    add(&h, HERE, KEY).await;

    let (_, home) = h.request("GET", "/api/home", None).await;
    let (_, setup) = h.request("GET", "/api/setup/status", None).await;

    let gaps = home["attention"]["setup_gaps"].to_string();
    assert!(
        !gaps.contains("download_client") && !gaps.contains("indexer"),
        "{gaps}"
    );
    assert_eq!(json!(true), setup["has_indexer"], "{setup}");
    h.storage.close().await;
}
