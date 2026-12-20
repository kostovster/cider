//! `/api/version`: the running binary's version and build profile.

use axum::Json;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

const PROFILE_DEBUG: &str = "debug";
const PROFILE_RELEASE: &str = "release";

/// Payload returned by `GET /api/version`.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub(crate) struct VersionResponse {
    /// The running cider's version.
    pub version: &'static str,
    /// Build profile — `"release"` or `"debug"`.
    pub profile: &'static str,
}

/// The running cider's version and build profile.
#[utoipa::path(
    get, path = "/api/version", tag = "health",
    responses((status = 200, description = "The running version", body = VersionResponse))
)]
pub(crate) fn version_handler(
    version: &'static str,
) -> impl Fn() -> std::future::Ready<Json<VersionResponse>> + Clone + Send + Sync + 'static {
    let profile: &'static str = if cfg!(debug_assertions) {
        PROFILE_DEBUG
    } else {
        PROFILE_RELEASE
    };
    move || std::future::ready(Json(VersionResponse { version, profile }))
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::version_handler;

    #[tokio::test]
    async fn handler_returns_supplied_version_and_current_profile() {
        let handler = version_handler("0.1.2");
        let axum::Json(payload) = handler().await;
        assert_eq!("0.1.2", payload.version);
        let expected_profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        assert_eq!(expected_profile, payload.profile);
    }
}
