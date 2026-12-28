// The tests emit into this binary's one `LogCapture`, and each matches only on its own site marker (see the capture's isolation contract).

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_common::log_capture::LogCapture;
use cider_core::MediaType;
use cider_http::test_util;
use cider_mediaserver::{
    DEFAULT_REFRESH_TIMEOUT, HeldAlbum, LibraryNotifier, PlexClient, PlexConfig, PlexSections,
    refresh_all,
};
use serde_json::json;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn a_refreshed_notifier_logs_library_refresh_sent_with_its_site() {
    let capture = capture();
    let server = server_answering(200).await;
    let notifiers = [plex_on(&server)];

    refresh_all(
        &notifiers,
        MediaType::Movies,
        DEFAULT_REFRESH_TIMEOUT,
        "MARK_refreshed_site",
    )
    .await;

    assert!(
        capture.has_line_with(&[
            "DEBUG",
            "library refresh sent",
            "provider=\"Plex\"",
            "media=\"movies\"",
            "site=\"MARK_refreshed_site\"",
        ]),
        "a sent refresh logs one debug line naming provider, media and site; log:\n{}",
        capture.text(),
    );
}

#[tokio::test]
async fn an_unmapped_notifier_logs_nothing_at_debug() {
    let capture = capture();
    let server = server_answering(200).await;
    let notifiers = [plex_on(&server)];

    refresh_all(
        &notifiers,
        MediaType::Music,
        DEFAULT_REFRESH_TIMEOUT,
        "MARK_unmapped_site",
    )
    .await;
    refresh_all(
        &notifiers,
        MediaType::Movies,
        DEFAULT_REFRESH_TIMEOUT,
        "MARK_unmapped_control_site",
    )
    .await;

    assert!(
        capture.has_line_with(&["library refresh sent", "MARK_unmapped_control_site"]),
        "the control refresh of a mapped library is captured at debug; log:\n{}",
        capture.text(),
    );
    assert!(
        !capture.has_line_with(&["MARK_unmapped_site"]),
        "a server with no music library sent nothing, so nothing is logged; log:\n{}",
        capture.text(),
    );
}

#[tokio::test]
async fn a_failing_notifier_logs_one_warn_with_provider_and_media() {
    let capture = capture();
    let server = server_answering(500).await;
    let notifiers = [plex_on(&server)];

    refresh_all(
        &notifiers,
        MediaType::Movies,
        DEFAULT_REFRESH_TIMEOUT,
        "MARK_failing_site",
    )
    .await;

    let warns: Vec<String> = capture
        .text()
        .lines()
        .filter(|line| line.contains("MARK_failing_site"))
        .map(str::to_owned)
        .collect();
    assert_eq!(1, warns.len(), "one line for one failed refresh: {warns:?}");
    let line = &warns[0];
    for needle in [
        "WARN",
        "provider=\"Plex\"",
        "media=\"movies\"",
        "site=\"MARK_failing_site\"",
        "error=",
    ] {
        assert!(line.contains(needle), "the warn carries {needle}: {line}");
    }
    assert!(
        !line.contains("library refresh sent"),
        "a failed refresh is not reported as sent: {line}",
    );
}

// The server never answers within the test, so the bound always fires first; the
// assertion is on the line's fields, never on elapsed time.
#[tokio::test]
async fn a_timed_out_notifier_logs_one_warn_with_provider_media_and_bound() {
    let capture = capture();
    let server = MockServer::builder().start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_mins(1)))
        .mount(&server)
        .await;
    let notifiers = [plex_on(&server)];

    refresh_all(
        &notifiers,
        MediaType::Movies,
        Duration::from_millis(50),
        "MARK_timeout_site",
    )
    .await;

    let warns: Vec<String> = capture
        .text()
        .lines()
        .filter(|line| line.contains("MARK_timeout_site"))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        1,
        warns.len(),
        "one line for one timed-out refresh: {warns:?}"
    );
    let line = &warns[0];
    for needle in [
        "WARN",
        "provider=\"Plex\"",
        "media=\"movies\"",
        "site=\"MARK_timeout_site\"",
        "timeout_secs=0.05",
        "timed out",
    ] {
        assert!(line.contains(needle), "the warn carries {needle}: {line}");
    }
}

#[tokio::test]
async fn a_failed_plex_merge_is_a_warn_and_the_pass_goes_on() {
    let capture = capture();
    let server = MockServer::builder().start().await;
    music_sections(&server, music_listing()).await;
    split_in_plex(&server, "Animals", ["101", "102"], Duration::ZERO).await;
    split_in_plex(&server, "Meddle", ["201", "202"], Duration::ZERO).await;
    for (kept, status) in [("102", 500), ("202", 200)] {
        Mock::given(method("PUT"))
            .and(path(format!("/library/metadata/{kept}/merge")))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
    }

    music_plex_on(&server)
        .merge_split_albums(
            &[held("Animals"), held("Meddle")],
            DEFAULT_REFRESH_TIMEOUT,
            "MARK_merge_site",
        )
        .await;

    let lines = lines_naming(capture, "MARK_merge_site");
    assert_eq!(2, lines.len(), "one line per album: {lines:?}");
    for needle in [
        "WARN",
        "provider=\"Plex\"",
        "album=Animals",
        "site=\"MARK_merge_site\"",
        "error=",
    ] {
        assert!(
            lines[0].contains(needle),
            "the failed merge's warn carries {needle}: {}",
            lines[0],
        );
    }
    for needle in [
        "DEBUG",
        "plex album entries merged",
        "album=Meddle",
        "kept=\"202\"",
        "merged=1",
    ] {
        assert!(
            lines[1].contains(needle),
            "the next album is still merged and says so with {needle}: {}",
            lines[1],
        );
    }
}

#[tokio::test]
async fn a_failed_plex_section_read_is_one_warn_and_looks_up_no_album() {
    let capture = capture();
    let server = MockServer::builder().start().await;
    music_sections(&server, ResponseTemplate::new(500)).await;

    music_plex_on(&server)
        .merge_split_albums(
            &[held("Animals")],
            DEFAULT_REFRESH_TIMEOUT,
            "MARK_section_failed_site",
        )
        .await;

    let lines = lines_naming(capture, "MARK_section_failed_site");
    assert_eq!(1, lines.len(), "one line for the failed read: {lines:?}");
    for needle in ["WARN", "provider=\"Plex\"", "could not be read", "error="] {
        assert!(
            lines[0].contains(needle),
            "the warn carries {needle}: {}",
            lines[0],
        );
    }
    assert_eq!(
        vec!["/library/sections".to_owned()],
        received_paths(&server).await,
        "with no section locations no album is looked up",
    );
}

// The section listing never answers within the test, so the bound always fires
// first; the assertion is on the line's fields, never on elapsed time.
#[tokio::test]
async fn a_timed_out_plex_section_read_is_one_warn_naming_the_bound() {
    let capture = capture();
    let server = MockServer::builder().start().await;
    music_sections(&server, music_listing().set_delay(Duration::from_mins(1))).await;

    music_plex_on(&server)
        .merge_split_albums(
            &[held("Animals")],
            Duration::from_millis(50),
            "MARK_section_timeout_site",
        )
        .await;

    let lines = lines_naming(capture, "MARK_section_timeout_site");
    assert_eq!(1, lines.len(), "one line for the timed-out read: {lines:?}");
    for needle in [
        "WARN",
        "provider=\"Plex\"",
        "timeout_secs=0.05",
        "timed out",
    ] {
        assert!(
            lines[0].contains(needle),
            "the warn carries {needle}: {}",
            lines[0],
        );
    }
}

// Real clock by necessity, since a paused one would skip ahead through the stall:
// the first album's search stalls past the bound while the second album's six
// requests must land inside it, so the bound is 1 s, as for the refresh tests.
#[tokio::test]
async fn a_timed_out_album_is_a_warn_and_the_next_album_is_still_asked() {
    let capture = capture();
    let server = MockServer::builder().start().await;
    music_sections(&server, music_listing()).await;
    split_in_plex(&server, "Animals", ["101", "102"], Duration::from_secs(10)).await;
    split_in_plex(&server, "Meddle", ["201", "202"], Duration::ZERO).await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    music_plex_on(&server)
        .merge_split_albums(
            &[held("Animals"), held("Meddle")],
            Duration::from_secs(1),
            "MARK_album_timeout_site",
        )
        .await;

    let lines = lines_naming(capture, "MARK_album_timeout_site");
    assert_eq!(2, lines.len(), "one line per album: {lines:?}");
    for needle in ["WARN", "album=Animals", "timeout_secs=1", "timed out"] {
        assert!(
            lines[0].contains(needle),
            "the stalled album's warn carries {needle}: {}",
            lines[0],
        );
    }
    for needle in ["DEBUG", "plex album entries merged", "album=Meddle"] {
        assert!(
            lines[1].contains(needle),
            "the next album is still merged and says so with {needle}: {}",
            lines[1],
        );
    }
}

fn music_listing() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "MediaContainer": { "Directory": [
            { "key": "7", "type": "artist", "Location": [{ "id": 1, "path": "/Music" }] }
        ] }
    }))
}

async fn music_sections(server: &MockServer, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path("/library/sections"))
        .respond_with(response)
        .mount(server)
        .await;
}

// Plex lists `title` twice, its search answering after `delay`: the first entry
// holds track 1, the second tracks 2 and 3.
async fn split_in_plex(
    server: &MockServer,
    title: &str,
    [smaller, larger]: [&str; 2],
    delay: Duration,
) {
    Mock::given(method("GET"))
        .and(path("/library/sections/7/all"))
        .and(query_param("file", format!("/Pink Floyd/{title}/")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({
                    "MediaContainer": { "Metadata": [
                        { "ratingKey": smaller, "type": "album" },
                        { "ratingKey": larger, "type": "album" }
                    ] }
                }))
                .set_delay(delay),
        )
        .mount(server)
        .await;
    for (key, tracks) in [(smaller, &[1][..]), (larger, &[2, 3][..])] {
        let tracks: Vec<_> = tracks
            .iter()
            .map(|track| {
                json!({ "Media": [{ "Part": [
                    { "file": format!("/Music/Pink Floyd/{title}/0{track}.flac") }
                ] }] })
            })
            .collect();
        Mock::given(method("GET"))
            .and(path(format!("/library/metadata/{key}/children")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": { "Metadata": tracks }
            })))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/library/metadata/{key}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": { "Metadata": [{ "ratingKey": key }] }
            })))
            .mount(server)
            .await;
    }
}

fn held(title: &str) -> HeldAlbum {
    HeldAlbum::new(
        title.to_owned(),
        &[1, 2, 3].map(|track| format!("/music/Pink Floyd/{title}/0{track}.flac")),
        &[PathBuf::from("/music")],
    )
}

fn lines_naming(capture: &LogCapture, marker: &str) -> Vec<String> {
    capture
        .text()
        .lines()
        .filter(|line| line.contains(marker))
        .map(str::to_owned)
        .collect()
}

async fn received_paths(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("request recording is on")
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect()
}

fn music_plex_on(server: &MockServer) -> PlexClient {
    PlexClient::create(
        PlexConfig::new(
            BaseUrl::parse(&server.uri()).expect("server uri"),
            SecretString::new("plex-token"),
            PlexSections {
                movies: None,
                series: None,
                music: Some("7".to_owned()),
            },
            test_util::open_egress(),
        ),
        test_util::roomy_bucket(),
        test_util::fast_retry(1),
    )
    .expect("plex client builds")
}

fn capture() -> &'static LogCapture {
    LogCapture::global("warn,cider_mediaserver=debug")
}

async fn server_answering(status: u16) -> MockServer {
    let server = MockServer::builder().start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(status))
        .mount(&server)
        .await;
    server
}

fn plex_on(server: &MockServer) -> Arc<dyn LibraryNotifier> {
    Arc::new(
        PlexClient::create(
            PlexConfig::new(
                BaseUrl::parse(&server.uri()).expect("server uri"),
                SecretString::new("plex-token"),
                PlexSections {
                    movies: Some("1".to_owned()),
                    series: None,
                    music: None,
                },
                test_util::open_egress(),
            ),
            test_util::roomy_bucket(),
            test_util::fast_retry(1),
        )
        .expect("plex client builds"),
    )
}
