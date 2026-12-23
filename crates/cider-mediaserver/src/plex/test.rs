#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_common::settings_validation::{EgressPolicy, PLEX_URL_LABEL};
use cider_core::MediaType;
use cider_http::egress::EgressGuard;
use cider_http::test_util;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{
    LibraryNotifier, PlexClient, PlexConfig, PlexError, PlexSection, PlexSections, RefreshError,
    RefreshOutcome,
};

const TEST_TOKEN: &str = "plex-token-xyz";
const MOVIES_SECTION: &str = "1";

fn sections() -> PlexSections {
    PlexSections {
        movies: Some(MOVIES_SECTION.to_owned()),
        series: None,
        music: None,
    }
}

fn client_for(server: &MockServer) -> PlexClient {
    client_with_sections(server, sections())
}

fn client_with_sections(server: &MockServer, sections: PlexSections) -> PlexClient {
    let url = BaseUrl::parse(&server.uri()).expect("server uri");
    PlexClient::create(
        PlexConfig::new(
            url,
            SecretString::new(TEST_TOKEN),
            sections,
            test_util::open_egress(),
        ),
        test_util::roomy_bucket(),
        test_util::fast_retry(3),
    )
    .expect("client build")
}

async fn refresh_err(client: &PlexClient, media: MediaType, why: &str) -> PlexError {
    match client.refresh(media).await {
        Err(RefreshError::Plex(err)) => err,
        Err(other) => panic!("{why}: not a Plex error: {other:?}"),
        Ok(outcome) => panic!("{why}: the refresh succeeded with {outcome:?}"),
    }
}

#[tokio::test]
async fn refresh_happy_path() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/1/refresh"))
        .and(query_param("X-Plex-Token", TEST_TOKEN))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let client = client_for(&server);
    let outcome = client.refresh(MediaType::Movies).await.expect("refresh ok");
    assert_eq!(RefreshOutcome::Refreshed, outcome);
}

#[tokio::test]
async fn refresh_rescans_the_section_configured_for_each_library() {
    // Exclusive, not pooled: the test counts every request it received.
    let server = MockServer::builder().start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let client = client_with_sections(
        &server,
        PlexSections {
            movies: Some("1".to_owned()),
            series: Some("2".to_owned()),
            music: Some("3".to_owned()),
        },
    );
    for media in MediaType::ALL {
        let outcome = client.refresh(media).await.expect("refresh ok");
        assert_eq!(RefreshOutcome::Refreshed, outcome, "{media:?}");
    }
    let paths: Vec<String> = server
        .received_requests()
        .await
        .expect("request recording is on")
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect();
    assert_eq!(
        vec![
            "/library/sections/1/refresh",
            "/library/sections/2/refresh",
            "/library/sections/3/refresh",
        ],
        paths,
        "each media type rescans its own section",
    );
}

#[tokio::test]
async fn refresh_of_a_library_without_a_section_sends_no_request() {
    // Exclusive, not pooled: the test asserts nothing reached the server.
    let server = MockServer::builder().start().await;
    let client = client_for(&server);
    let outcome = client
        .refresh(MediaType::Tv)
        .await
        .expect("an unset section is not an error");
    assert_eq!(RefreshOutcome::Unmapped, outcome);
    let received = server
        .received_requests()
        .await
        .expect("request recording is on");
    assert!(
        received.is_empty(),
        "an unset section sends Plex nothing: {received:?}",
    );
}

#[tokio::test]
async fn check_auth_happy_path_hits_prefs() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/:/prefs"))
        .and(query_param("X-Plex-Token", TEST_TOKEN))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let client = client_for(&server);
    client.check_auth().await.expect("auth ok");
}

#[tokio::test]
async fn check_auth_unauthorized_is_auth_failed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/:/prefs"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let client = client_for(&server);
    let err = client.check_auth().await.expect_err("should fail");
    assert!(matches!(err, PlexError::AuthFailed { .. }), "got {err:?}");
}

#[tokio::test]
async fn refresh_unauthorized_is_auth_failed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/1/refresh"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let client = client_for(&server);
    let err = refresh_err(&client, MediaType::Movies, "should fail").await;
    assert!(matches!(err, PlexError::AuthFailed { .. }), "got {err:?}");
}

#[tokio::test]
async fn check_auth_not_found_names_the_prefs_path() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/:/prefs"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let err = client_for(&server)
        .check_auth()
        .await
        .expect_err("a 404 fails");
    match err {
        PlexError::NotFound { path } => assert_eq!("/:/prefs", path),
        other => panic!("expected NotFound, got {other:?}"),
    }
}

#[tokio::test]
async fn refresh_not_found_names_the_section_refresh_path() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/1/refresh"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let client = client_for(&server);
    let err = refresh_err(&client, MediaType::Movies, "should fail").await;
    match err {
        PlexError::NotFound { path } => assert_eq!(
            format!("/library/sections/{MOVIES_SECTION}/refresh"),
            path,
            "the path keeps the section id",
        ),
        other => panic!("expected NotFound, got {other:?}"),
    }
}

#[tokio::test]
async fn refresh_server_error_is_unreachable() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/1/refresh"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let client = client_for(&server);
    let err = refresh_err(&client, MediaType::Movies, "should fail").await;
    assert!(matches!(err, PlexError::Unreachable { .. }), "got {err:?}");
}

#[tokio::test]
async fn refresh_other_4xx_is_rejected() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/1/refresh"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;
    let client = client_for(&server);
    let err = refresh_err(&client, MediaType::Movies, "should fail").await;
    assert!(matches!(err, PlexError::Rejected { .. }), "got {err:?}");
}

#[tokio::test]
async fn refresh_unreachable_host_maps_to_unreachable() {
    // 127.0.0.1:1 is reliably refused (no listener).
    let client = PlexClient::create(
        PlexConfig::new(
            BaseUrl::parse("http://127.0.0.1:1").expect("url"),
            SecretString::new(TEST_TOKEN),
            sections(),
            test_util::open_egress(),
        ),
        test_util::roomy_bucket(),
        test_util::fast_retry(1),
    )
    .expect("client build");
    let err = refresh_err(&client, MediaType::Movies, "should fail").await;
    assert!(matches!(err, PlexError::Unreachable { .. }), "got {err:?}");
}

#[tokio::test]
async fn auth_error_does_not_leak_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/1/refresh"))
        .respond_with(ResponseTemplate::new(401).set_body_string("Unauthorized"))
        .mount(&server)
        .await;
    let client = client_for(&server);
    let err = refresh_err(&client, MediaType::Movies, "should fail").await;
    assert!(
        !err.to_string().contains(TEST_TOKEN),
        "error must not contain the token: {err}"
    );
}

// A reverse-proxy base that carries a path (`http://host/plex`) must route the refresh under that subpath (`/plex/library/sections/1/refresh`), not the proxy root.
#[tokio::test]
async fn refresh_preserves_subpath_base() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/plex/library/sections/1/refresh"))
        .and(query_param("X-Plex-Token", TEST_TOKEN))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let url = BaseUrl::parse(&format!("{}/plex", server.uri())).expect("subpath base");
    let client = PlexClient::create(
        PlexConfig::new(
            url,
            SecretString::new(TEST_TOKEN),
            sections(),
            test_util::open_egress(),
        ),
        test_util::roomy_bucket(),
        test_util::fast_retry(3),
    )
    .expect("client build");
    client
        .refresh(MediaType::Movies)
        .await
        .expect("refresh under subpath succeeds");
}

#[tokio::test]
async fn refresh_preserves_subpath_base_with_trailing_slash() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/plex/library/sections/1/refresh"))
        .and(query_param("X-Plex-Token", TEST_TOKEN))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let url = BaseUrl::parse(&format!("{}/plex/", server.uri())).expect("subpath base");
    let client = PlexClient::create(
        PlexConfig::new(
            url,
            SecretString::new(TEST_TOKEN),
            sections(),
            test_util::open_egress(),
        ),
        test_util::roomy_bucket(),
        test_util::fast_retry(3),
    )
    .expect("client build");
    client
        .refresh(MediaType::Movies)
        .await
        .expect("refresh under trailing-slash subpath succeeds");
}

// The mock returns a 302 to a cross-host URL; following it would replay the X-Plex-Token query param to that host.
#[tokio::test]
async fn refresh_does_not_follow_redirect() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/1/refresh"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", "http://attacker.invalid/steal"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let client = client_for(&server);
    let err = refresh_err(
        &client,
        MediaType::Movies,
        "a redirect must not be followed; the call fails closed",
    )
    .await;
    assert!(matches!(err, PlexError::Redirected), "got {err:?}");
}

// The egress policy is a live handle, so turning private egress off reaches
// a Plex client built while it was on: the next request is refused without
// a restart or a rebuild, and never reaches the server.
#[tokio::test]
async fn a_live_opt_out_refuses_a_private_server_without_a_rebuild() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/1/refresh"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let policy = EgressPolicy::new(true);
    let client = PlexClient::create(
        PlexConfig::new(
            BaseUrl::parse(&server.uri()).expect("server uri"),
            SecretString::new(TEST_TOKEN),
            sections(),
            EgressGuard::for_policy(policy.clone(), PLEX_URL_LABEL),
        ),
        test_util::roomy_bucket(),
        test_util::fast_retry(3),
    )
    .expect("client build");
    client
        .refresh(MediaType::Movies)
        .await
        .expect("the opt-in permits the loopback server");

    policy.set_allow_private(false);

    let err = refresh_err(
        &client,
        MediaType::Movies,
        "the opt-out reaches the running client",
    )
    .await;
    assert!(
        matches!(
            &err,
            PlexError::EgressRefused { source }
                if source.reason().contains("plex url host must not be a loopback")
        ),
        "refused by the egress guard: {err:?}",
    );
}

#[test]
fn config_debug_redacts_token() {
    let config = PlexConfig::new(
        BaseUrl::parse("http://127.0.0.1:32400").expect("url"),
        SecretString::new(TEST_TOKEN),
        sections(),
        test_util::open_egress(),
    );
    let rendered = format!("{config:?}");
    assert!(
        !rendered.contains(TEST_TOKEN),
        "config Debug must redact the token: {rendered}"
    );
}

fn echo(status: u16) -> impl Fn(&Request) -> ResponseTemplate {
    move |request: &Request| {
        ResponseTemplate::new(status).set_body_string(format!(
            "{}\n{} {}\n{:?}",
            String::from_utf8_lossy(&request.body),
            request.method,
            request.url,
            request.headers,
        ))
    }
}

#[tokio::test]
async fn sections_lists_the_libraries_cider_can_refresh() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections"))
        .and(query_param("X-Plex-Token", TEST_TOKEN))
        .and(header("Accept", "application/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": {
                "size": 7,
                "Directory": [
                    {"key": "1", "title": "Movies", "type": "movie"},
                    {"key": "2", "title": "TV Shows", "type": "show"},
                    {"key": "3", "title": "Music", "type": "artist"},
                    {"key": "4", "title": "Photos", "type": "photo"},
                    {"title": "Keyless", "type": "movie"},
                    {"key": "", "title": "Empty key", "type": "movie"},
                    {"key": "6", "title": "Typeless"},
                ],
            },
        })))
        .expect(1)
        .mount(&server)
        .await;
    let sections = client_for(&server).sections().await.expect("sections ok");
    assert_eq!(
        vec![
            PlexSection {
                key: "1".to_owned(),
                title: "Movies".to_owned(),
                kind: MediaType::Movies,
            },
            PlexSection {
                key: "2".to_owned(),
                title: "TV Shows".to_owned(),
                kind: MediaType::Tv,
            },
            PlexSection {
                key: "3".to_owned(),
                title: "Music".to_owned(),
                kind: MediaType::Music,
            },
        ],
        sections,
        "photo libraries, typeless rows and keyless rows are dropped",
    );
}

#[tokio::test]
async fn sections_unauthorized_is_auth_failed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let err = client_for(&server)
        .sections()
        .await
        .expect_err("a 401 fails");
    assert!(matches!(err, PlexError::AuthFailed { .. }), "got {err:?}");
}

#[tokio::test]
async fn sections_server_error_is_unreachable() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let err = client_for(&server)
        .sections()
        .await
        .expect_err("a 503 fails");
    assert!(matches!(err, PlexError::Unreachable { .. }), "got {err:?}");
}

#[tokio::test]
async fn sections_decode_error_never_carries_the_echoed_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/sections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": {"Directory": format!("X-Plex-Token={TEST_TOKEN}")},
        })))
        .mount(&server)
        .await;
    let err = client_for(&server)
        .sections()
        .await
        .expect_err("a listing that is not a list fails");
    let rendered = format!("{err} {err:?}");
    assert!(
        !rendered.contains(TEST_TOKEN),
        "error must not contain the Plex token: {rendered}"
    );
    assert!(
        matches!(err, PlexError::Unreachable { .. }),
        "a malformed listing maps to Unreachable: {err:?}"
    );
}

#[tokio::test]
async fn check_auth_error_never_carries_the_echoed_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(echo(400))
        .mount(&server)
        .await;
    let err = client_for(&server)
        .check_auth()
        .await
        .expect_err("a 400 fails");
    let rendered = format!("{err} {err:?}");
    assert!(
        !rendered.contains(TEST_TOKEN),
        "error must not contain the Plex token: {rendered}"
    );
    assert!(
        rendered.contains("X-Plex-Token=<redacted>"),
        "the echo is kept, struck: {rendered}"
    );
    assert!(
        matches!(err, PlexError::Rejected { .. }),
        "the upstream error maps to Rejected: {err:?}"
    );
}
