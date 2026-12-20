//! An authenticated HTTP client over a spawned `ciderd`, for the e2e tests.

// allow-reason: test-support e2e client; a failed request, an unreadable body or an unexpected status is an unrecoverable test failure with no fallback, and the panic names the request.
#![allow(clippy::expect_used)]

use std::net::SocketAddr;

use reqwest::{Client, Response, StatusCode};
use serde_json::Value;

/// A client presenting `api_key` as its bearer token to the binary at `addr`.
pub struct ApiClient {
    base: String,
    api_key: String,
    http: Client,
}

impl ApiClient {
    /// A client for the binary listening on `addr`, authenticating with
    /// `api_key`.
    #[must_use]
    pub fn new(addr: SocketAddr, api_key: String) -> Self {
        Self {
            base: format!("http://{addr}"),
            api_key,
            http: Client::new(),
        }
    }

    /// `POST` `body` to `path` and return the JSON reply, `Value::Null` for an
    /// empty one.
    ///
    /// # Panics
    /// When the request fails, the status is not `expect`, or a non-empty body
    /// is not JSON.
    pub async fn post_json(&self, path: &str, body: &Value, expect: StatusCode) -> Value {
        let resp = self
            .http
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.api_key)
            .json(body)
            .send()
            .await
            .expect("post request");
        let text = checked_body("POST", path, resp, expect).await;
        if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).expect("json body")
        }
    }

    /// `PUT` `body` to `path` and return the JSON reply.
    ///
    /// # Panics
    /// When the request fails, the status is not `expect`, or the body is not
    /// JSON.
    pub async fn put_json(&self, path: &str, body: &Value, expect: StatusCode) -> Value {
        let resp = self
            .http
            .put(format!("{}{path}", self.base))
            .bearer_auth(&self.api_key)
            .json(body)
            .send()
            .await
            .expect("put request");
        let text = checked_body("PUT", path, resp, expect).await;
        serde_json::from_str(&text).expect("json body")
    }

    /// The status a `GET` of `path` returns, asserting nothing about it.
    ///
    /// # Panics
    /// When the request fails.
    pub async fn get_status(&self, path: &str) -> StatusCode {
        self.http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.api_key)
            .send()
            .await
            .expect("get request")
            .status()
    }

    /// `GET` `path` and return the JSON reply.
    ///
    /// # Panics
    /// When the request fails, the status is not `expect`, or the body is not
    /// JSON.
    pub async fn get_json(&self, path: &str, expect: StatusCode) -> Value {
        let resp = self
            .http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.api_key)
            .send()
            .await
            .expect("get request");
        let text = checked_body("GET", path, resp, expect).await;
        serde_json::from_str(&text).expect("json body")
    }
}

async fn checked_body(verb: &str, path: &str, resp: Response, expect: StatusCode) -> String {
    let status = resp.status();
    let text = resp.text().await.expect("response body");
    assert_eq!(expect, status, "{verb} {path} -> {status}: {text}");
    text
}
