//! A Plex server for the lookups' tests.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_http::retry::RetryPolicy;
use cider_http::test_util;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::{PlexClient, PlexConfig, PlexItemLink, PlexLookup, PlexSections};

const IDENTITY: &str = include_str!("../../tests/fixtures/plex/identity.json");
const MACHINE: &str = "0123456789abcdef0123456789abcdef01234567";
pub const TOKEN: &str = "plex-token-xyz";

pub fn listed(key: &str) -> PlexLookup {
    PlexLookup::Listed(PlexItemLink::new(MACHINE, key).expect("both ids are plain"))
}

pub fn client(server: &MockServer) -> PlexClient {
    client_over(server, all_sections())
}

pub fn all_sections() -> PlexSections {
    PlexSections {
        movies: Some("1".to_owned()),
        series: Some("2".to_owned()),
        music: Some("7".to_owned()),
    }
}

pub fn client_over(server: &MockServer, sections: PlexSections) -> PlexClient {
    client_at(&server.uri(), sections, test_util::fast_retry(1))
}

pub fn client_at(uri: &str, sections: PlexSections, retry: RetryPolicy) -> PlexClient {
    PlexClient::create(
        PlexConfig::new(
            BaseUrl::parse(uri).expect("server uri"),
            SecretString::new(TOKEN),
            sections,
            test_util::open_egress(),
        ),
        test_util::roomy_bucket(),
        retry,
    )
    .expect("client build")
}

pub async fn plex() -> MockServer {
    let server = MockServer::start().await;
    answers(&server, "/identity", IDENTITY).await;
    let sections = json!({ "MediaContainer": { "Directory": [
        { "key": "7", "type": "artist", "Location": [{ "id": 1, "path": "/Music" }] },
    ] } });
    answers(&server, "/library/sections", &sections.to_string()).await;
    server
}

pub async fn answers(server: &MockServer, at: &str, body: &str) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(json_answer(body))
        .mount(server)
        .await;
}

pub fn json_answer(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.to_owned(), "application/json")
}

// Each request as `path?query`, its query pairs sorted, the token left out.
pub async fn asked(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("request recording is on")
        .iter()
        .map(|request| {
            let mut pairs: Vec<String> = request
                .url
                .query_pairs()
                .filter(|(name, _)| name != "X-Plex-Token")
                .map(|(name, value)| format!("{name}={value}"))
                .collect();
            pairs.sort();
            let query = if pairs.is_empty() {
                String::new()
            } else {
                format!("?{}", pairs.join("&"))
            };
            format!("{}{query}", request.url.path())
        })
        .collect()
}
