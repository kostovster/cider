//! `/ready` — readiness probe. Returns 200 when the DB answers a
//! ping, 503 with a structured envelope otherwise.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use cider_storage::Pool;
use serde::{Serialize, Serializer};
use utoipa::ToSchema;

const STATUS_READY: &str = "ready";
const STATUS_NOT_READY: &str = "not_ready";
const NOT_READY_PUBLIC_REASON: &str = "database unavailable";

/// The id of this cider process, new each time cider starts.
#[derive(Debug, Clone)]
pub struct BootId(Arc<str>);

impl BootId {
    /// A fresh random id.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::from(cider_common::auth::session::random_token()))
    }
}

impl Default for BootId {
    fn default() -> Self {
        Self::new()
    }
}

impl Serialize for BootId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

/// Wire-format payload of `/ready`.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct ReadyResponse {
    /// `"ready"` on success, `"not_ready"` on failure.
    pub status: &'static str,
    /// Optional human-readable reason when not ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// This process's id; a different one after cider restarted.
    #[schema(value_type = String)]
    pub boot_id: BootId,
}

/// Ping the database: `200` with this process's `boot_id` while it answers,
/// `503` otherwise.
#[utoipa::path(
    get, path = "/ready", tag = "health",
    responses(
        (status = 200, description = "cider is ready", body = ReadyResponse),
        (status = 503, description = "The database does not answer", body = ReadyResponse),
    )
)]
pub async fn ready_handler(State(pool): State<Pool>, State(boot_id): State<BootId>) -> Response {
    match pool.ping().await {
        Ok(()) => (
            StatusCode::OK,
            Json(ReadyResponse {
                status: STATUS_READY,
                reason: None,
                boot_id,
            }),
        )
            .into_response(),
        Err(err) => {
            // Log the underlying error server-side; never echo it to
            // the unauthenticated probe — sqlx errors include the full
            // database file path, which is information leakage.
            tracing::warn!(error = %err, "readiness probe: db ping failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ReadyResponse {
                    status: STATUS_NOT_READY,
                    reason: Some(NOT_READY_PUBLIC_REASON.to_owned()),
                    boot_id,
                }),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{BootId, ready_handler};
    use axum::body::to_bytes;
    use axum::extract::State;
    use axum::http::StatusCode;
    use cider_storage::Pool;
    use serde_json::Value;
    use tempfile::TempDir;

    #[tokio::test]
    async fn ready_returns_200_with_the_boot_id_when_pool_pings() {
        let dir = TempDir::new().expect("tempdir");
        let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
        let boot = BootId::new();
        let resp = ready_handler(State(pool.clone()), State(boot.clone())).await;
        assert_eq!(StatusCode::OK, resp.status());
        let body: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap())
                .expect("a JSON body");
        assert_eq!(
            serde_json::json!({ "status": "ready", "boot_id": boot.0.to_string() }),
            body,
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn ready_returns_503_when_pool_is_closed() {
        let dir = TempDir::new().expect("tempdir");
        let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
        pool.close().await;
        let resp = ready_handler(State(pool), State(BootId::new())).await;
        assert_eq!(StatusCode::SERVICE_UNAVAILABLE, resp.status());
    }

    #[test]
    fn each_boot_draws_its_own_id() {
        assert_ne!(BootId::new().0, BootId::new().0);
    }
}
