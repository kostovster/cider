//! `/health` handler and response type.
//!
//! Liveness probe — the response indicates the process is up and the
//! Axum stack is responsive.

use axum::Json;
use serde::{Deserialize, Serialize};

const STATUS_OK: &str = "ok";

/// Wire-format payload of `/health`.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HealthResponse {
    /// Always `"ok"` when this handler runs (process is up).
    pub status: &'static str,
    /// The reporting service's name; set by the binary embedding this
    /// crate so multiple services on one host are distinguishable.
    pub service: &'static str,
    /// Crate version of the reporting service.
    pub version: &'static str,
}

/// Build a `/health` handler bound to a specific service name and
/// version. Register on the router as
/// `.route("/health", get(health_handler("cider", env!("CARGO_PKG_VERSION"))))`.
pub fn health_handler(
    service: &'static str,
    version: &'static str,
) -> impl Fn() -> std::future::Ready<Json<HealthResponse>> + Clone + Send + Sync + 'static {
    move || {
        std::future::ready(Json(HealthResponse {
            status: STATUS_OK,
            service,
            version,
        }))
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{HealthResponse, health_handler};

    #[tokio::test]
    async fn handler_returns_ok_with_service_and_version() {
        let handler = health_handler("cider-test", "0.0.1");
        let axum::Json(payload) = handler().await;
        let expected = HealthResponse {
            status: "ok",
            service: "cider-test",
            version: "0.0.1",
        };
        assert_eq!(expected, payload);
    }

    #[test]
    fn health_response_serializes_to_expected_shape() {
        let payload = HealthResponse {
            status: "ok",
            service: "svc",
            version: "1.2.3",
        };
        let json = serde_json::to_string(&payload).expect("serialize");
        assert!(json.contains(r#""status":"ok""#));
        assert!(json.contains(r#""service":"svc""#));
        assert!(json.contains(r#""version":"1.2.3""#));
    }
}
