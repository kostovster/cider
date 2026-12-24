//! The `GET /api/security-status` admin surface — read-only posture of the
//! server's file-backed secrets.
//!
//! Today it reports only the auto-generated api-key HMAC pepper: whether one is
//! resolved and how it came to be (freshly generated, or loaded from the
//! existing sibling file). The pepper VALUE is
//! never exposed — only its presence and provenance, so the Access settings tab
//! can render a read-only status line without ever handling the secret.

use axum::Json;
use axum::extract::State;
use axum::routing::get;
use serde::Serialize;
use utoipa::ToSchema;

use crate::operator_routes::OperatorRoutes;
use crate::state::SecurityStatus;

const ROUTE_SECURITY_STATUS: &str = "/api/security-status";

/// The api-key pepper posture: present + provenance, never the value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PepperStatusView {
    /// Whether an api-key HMAC pepper is resolved and in use.
    pub present: bool,
    /// How the pepper was resolved: `"generated"` or `"loaded"`.
    pub source: String,
}

/// The security-status response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SecurityStatusView {
    /// The api-key HMAC pepper posture.
    pub api_key_pepper: PepperStatusView,
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default().route(ROUTE_SECURITY_STATUS, get(get_security_status))
}

/// Read the server's secret posture. Presence + provenance only — no value.
#[utoipa::path(
    get, path = "/api/security-status", tag = "security-status",
    responses((status = 200, description = "The current secret posture", body = SecurityStatusView)),
    security(("api_key" = []))
)]
pub async fn get_security_status(State(status): State<SecurityStatus>) -> Json<SecurityStatusView> {
    Json(SecurityStatusView {
        api_key_pepper: PepperStatusView {
            present: status.api_key_pepper_present,
            source: status.api_key_pepper_source,
        },
    })
}

#[cfg(test)]
mod test {
    use axum::http::StatusCode;

    use crate::router::test_harness::{authed_router, json, settings_req};

    #[tokio::test]
    async fn security_status_reports_pepper_presence_and_source() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(app, "GET", "/api/security-status", &key, None).await;
        assert_eq!(StatusCode::OK, status);
        let v = json(&body);
        // The unit harness boots with the default (empty) posture.
        assert_eq!(false, v["api_key_pepper"]["present"]);
        assert_eq!("loaded", v["api_key_pepper"]["source"]);
        storage.close().await;
    }
}
