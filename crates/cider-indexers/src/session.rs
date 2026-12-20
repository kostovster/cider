use std::fmt;

use cider_common::config::SECRET_DISPLAY;
use serde::{Deserialize, Serialize};

/// A resolved authenticated session: the cookie state to replay on
/// outgoing requests plus an optional expiry.
///
/// A live cookie jar is as sensitive as the credential it
/// came from, so [`fmt::Debug`] redacts the cookie value.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    cookie_header: String,
    // Unix-seconds expiry, when the tracker declared one.
    expires_at: Option<i64>,
}

impl Session {
    /// Build a session from a resolved `Cookie:` header value and an
    /// optional unix-seconds expiry.
    #[must_use]
    pub const fn new(cookie_header: String, expires_at: Option<i64>) -> Self {
        Self {
            cookie_header,
            expires_at,
        }
    }

    /// The empty session: no cookie, no expiry.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            cookie_header: String::new(),
            expires_at: None,
        }
    }

    /// The `Cookie:` header value, or [`None`] when this is an empty
    /// (no-session) session.
    #[must_use]
    pub fn cookie_header(&self) -> Option<&str> {
        if self.cookie_header.is_empty() {
            None
        } else {
            Some(self.cookie_header.as_str())
        }
    }

    /// The unix-seconds expiry, when known.
    #[must_use]
    pub const fn expires_at(&self) -> Option<i64> {
        self.expires_at
    }

    /// Apply this session to an outgoing request by setting its `Cookie`
    /// header, returning the builder unchanged when the session is empty
    /// (no cookie to attach).
    pub fn apply(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.cookie_header() {
            Some(cookie) => request.header(reqwest::header::COOKIE, cookie),
            None => request,
        }
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cookie = if self.cookie_header.is_empty() {
            "<empty>"
        } else {
            SECRET_DISPLAY
        };
        f.debug_struct("Session")
            .field("cookie_header", &cookie)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::Session;

    #[test]
    fn empty_session_has_no_cookie_header() {
        let session = Session::empty();
        assert_eq!(None, session.cookie_header());
        assert_eq!(None, session.expires_at());
    }

    #[test]
    fn populated_session_exposes_cookie_and_expiry() {
        let session = Session::new("uid=1; pass=abc".to_owned(), Some(1_700_000_000));
        assert_eq!(Some("uid=1; pass=abc"), session.cookie_header());
        assert_eq!(Some(1_700_000_000), session.expires_at());
    }

    #[test]
    fn serde_round_trips() {
        let session = Session::new("uid=1; pass=abc".to_owned(), Some(42));
        let bytes = serde_json::to_vec(&session).expect("serialize");
        let decoded: Session = serde_json::from_slice(&bytes).expect("deserialize");
        assert_eq!(session, decoded);
    }

    #[test]
    fn empty_session_serde_round_trips() {
        let session = Session::empty();
        let bytes = serde_json::to_vec(&session).expect("serialize");
        let decoded: Session = serde_json::from_slice(&bytes).expect("deserialize");
        assert_eq!(session, decoded);
    }

    #[test]
    fn debug_redacts_cookie_but_shows_expiry() {
        let session = Session::new("secretcookievalue".to_owned(), Some(99));
        let rendered = format!("{session:?}");
        assert!(
            !rendered.contains("secretcookievalue"),
            "cookie leaked: {rendered}"
        );
        assert!(
            rendered.contains("99"),
            "expiry should be visible: {rendered}"
        );
    }

    #[test]
    fn debug_marks_empty_session() {
        let rendered = format!("{:?}", Session::empty());
        assert!(rendered.contains("<empty>"), "got: {rendered}");
    }

    #[tokio::test]
    async fn apply_sets_cookie_header_on_request() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/dl"))
            .and(header("cookie", "uid=1; pass=abc"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let session = Session::new("uid=1; pass=abc".to_owned(), None);
        let client = reqwest::Client::new();
        let request = session.apply(client.get(format!("{}/dl", server.uri())));
        let status = request.send().await.expect("request sent").status();
        assert!(status.is_success(), "cookie header must match the mock");
    }

    #[tokio::test]
    async fn apply_is_a_noop_for_empty_session() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/dl"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let client = reqwest::Client::new();
        let request = Session::empty().apply(client.get(format!("{}/dl", server.uri())));
        let sent = request.build().expect("request builds");
        assert!(
            sent.headers().get(reqwest::header::COOKIE).is_none(),
            "empty session must not attach a Cookie header",
        );
    }
}
