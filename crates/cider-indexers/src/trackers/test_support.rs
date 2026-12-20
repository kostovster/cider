// [`fixture`] reads them relative to `CARGO_MANIFEST_DIR`, so the path is stable regardless of the test runner's working directory.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;

use reqwest::header::HOST;
use url::Url;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// The headers every adapter client sends after a request's own, in the order sent.
pub const CLIENT_HEADERS: &str = concat!(
    "accept: */*; user-agent: cider/",
    env!("CARGO_PKG_VERSION"),
    "; accept-encoding: gzip"
);

// Each request `server` received, in order, as one line: method, path and query, every header but `host` as sent, then the body.
pub async fn received(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("the mock server records requests")
        .iter()
        .map(|request| {
            let headers = request
                .headers
                .iter()
                .filter(|(name, _value)| **name != HOST)
                .map(|(name, value)| format!("{name}: {}", value.to_str().expect("a text header")))
                .collect::<Vec<_>>()
                .join("; ");
            let query = request
                .url
                .query()
                .map(|query| format!("?{query}"))
                .unwrap_or_default();
            format!(
                "{} {}{query} [{headers}] {}",
                request.method,
                request.url.path(),
                String::from_utf8_lossy(&request.body)
            )
        })
        .collect()
}

#[must_use]
pub fn fixture(kind: &str, file: &str) -> String {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", kind, file]
        .iter()
        .collect();
    fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("fixture {} unreadable: {err}", path.display()))
}

// For fixtures stored in a non-UTF-8 encoding (e.g. the windows-1251 pages the RuTracker adapter decodes).
#[must_use]
pub fn fixture_bytes(kind: &str, file: &str) -> Vec<u8> {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", kind, file]
        .iter()
        .collect();
    fs::read(&path).unwrap_or_else(|err| panic!("fixture {} unreadable: {err}", path.display()))
}

pub struct MockTracker {
    server: MockServer,
}

impl MockTracker {
    pub async fn start() -> Self {
        Self {
            server: MockServer::start().await,
        }
    }

    pub fn base_url(&self, path: &str) -> Url {
        Url::parse(&format!("{}{path}", self.server.uri())).expect("mock tracker url")
    }

    #[must_use]
    pub const fn server(&self) -> &MockServer {
        &self.server
    }

    // Repeated calls stack additional matchers on the same server.
    pub async fn mount_get(&self, request_path: &str, body: String) {
        Mock::given(method("GET"))
            .and(path(request_path.to_owned()))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&self.server)
            .await;
    }

    pub async fn mount_get_bytes(&self, request_path: &str, body: Vec<u8>) {
        Mock::given(method("GET"))
            .and(path(request_path.to_owned()))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&self.server)
            .await;
    }

    // Without the matching cookie the request misses this mock and wiremock returns its no-match status.
    pub async fn mount_get_bytes_with_cookie(
        &self,
        request_path: &str,
        cookie: &str,
        body: Vec<u8>,
    ) {
        Mock::given(method("GET"))
            .and(path(request_path.to_owned()))
            .and(header("cookie", cookie))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&self.server)
            .await;
    }

    pub async fn mount_status(&self, request_path: &str, status: u16) {
        Mock::given(method("GET"))
            .and(path(request_path.to_owned()))
            .respond_with(ResponseTemplate::new(status))
            .mount(&self.server)
            .await;
    }
}

#[cfg(test)]
mod test {
    use super::{MockTracker, fixture};

    #[test]
    fn fixture_loader_reads_sample_body() {
        let body = fixture("newznab", "caps.xml");
        assert!(body.contains("<caps>"));
    }

    #[tokio::test]
    async fn mock_tracker_serves_mounted_fixture() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get("/api", fixture("newznab", "caps.xml"))
            .await;
        let url = tracker.base_url("/api");
        let body = reqwest::get(url)
            .await
            .expect("request sent")
            .text()
            .await
            .expect("body read");
        assert!(body.contains("<server"));
    }
}
