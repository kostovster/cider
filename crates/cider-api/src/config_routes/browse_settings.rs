//! The `/api/browse-settings` admin surface — the filesystem-browse allowed
//! roots, runtime-editable.
//!
//! Holds no secret. This layer validates each declared root at the write
//! boundary — a root must be a non-empty absolute path with no `..`
//! component.

use std::path::PathBuf;

use axum::Json;
use axum::extract::State;
use axum::routing::get;
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_storage::{BrowseSettings, BrowseSettingsUpdate, Storage};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::config_routes::settings::validate_browse_root;
use crate::operator_routes::OperatorRoutes;

const ROUTE_BROWSE_SETTINGS: &str = "/api/browse-settings";

/// The browse settings as the UI reads them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct BrowseSettingsView {
    /// The absolute base directories the picker may traverse; with none, the
    /// top folders cider can see, without the system's and its own data folder.
    pub roots: Vec<String>,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The `PUT /api/browse-settings` body. `deny_unknown_fields` so a stray key is
/// a 400. Each root is validated (absolute, non-empty, no `..`) before storage.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateBrowseSettingsRequest {
    /// The absolute base directories the picker may traverse.
    pub roots: Vec<String>,
}

fn to_view(settings: BrowseSettings) -> BrowseSettingsView {
    BrowseSettingsView {
        roots: settings.roots,
        updated_at: settings.updated_at,
    }
}

// The browse roots as saved now; none until the operator saves some.
pub(crate) async fn stored_roots(storage: &Storage) -> Result<Vec<PathBuf>, CiderError> {
    let settings = storage.browse_settings().get().await?;
    Ok(settings.roots.into_iter().map(PathBuf::from).collect())
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default().route(
        ROUTE_BROWSE_SETTINGS,
        get(get_browse_settings).put(update_browse_settings),
    )
}

/// Read the browse settings.
#[utoipa::path(
    get, path = "/api/browse-settings", tag = "browse-settings",
    responses((status = 200, description = "The current browse roots", body = BrowseSettingsView)),
    security(("api_key" = []))
)]
pub async fn get_browse_settings(
    State(storage): State<Storage>,
) -> Result<Json<BrowseSettingsView>, CiderError> {
    let settings = storage.browse_settings().get().await?;
    Ok(Json(to_view(settings)))
}

/// Overwrite the browse roots, validating each at the write boundary.
#[utoipa::path(
    put, path = "/api/browse-settings", tag = "browse-settings",
    request_body = UpdateBrowseSettingsRequest,
    responses(
        (status = 200, description = "The stored browse roots", body = BrowseSettingsView),
        (status = 400, description = "A root failed validation"),
    ),
    security(("api_key" = []))
)]
pub async fn update_browse_settings(
    State(storage): State<Storage>,
    body: AppJson<UpdateBrowseSettingsRequest>,
) -> Result<Json<BrowseSettingsView>, CiderError> {
    let request = body.into_inner();
    for root in &request.roots {
        validate_browse_root(root)?;
    }
    let update = BrowseSettingsUpdate {
        roots: request.roots,
    };
    let stored = storage
        .browse_settings()
        .put(&update, Timestamp::now().as_second())
        .await?;
    Ok(Json(to_view(stored)))
}

#[cfg(test)]
mod test {
    use axum::http::StatusCode;

    use crate::router::test_harness::{authed_router, json, settings_req};

    #[tokio::test]
    async fn browse_settings_defaults_empty_and_round_trips() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) =
            settings_req(app.clone(), "GET", "/api/browse-settings", &key, None).await;
        assert_eq!(StatusCode::OK, status);
        assert_eq!(
            serde_json::json!([]),
            json(&body)["roots"],
            "a fresh install has no roots saved"
        );
        let (status, body) = settings_req(
            app,
            "PUT",
            "/api/browse-settings",
            &key,
            Some(r#"{"roots":["/data/movies","/mnt/media"]}"#),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        assert_eq!(
            serde_json::json!(["/data/movies", "/mnt/media"]),
            json(&body)["roots"]
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn browse_settings_rejects_relative_and_parent_roots() {
        let (app, key, storage, _dir) = authed_router().await;
        let (relative, _b) = settings_req(
            app.clone(),
            "PUT",
            "/api/browse-settings",
            &key,
            Some(r#"{"roots":["data/movies"]}"#),
        )
        .await;
        assert_eq!(StatusCode::BAD_REQUEST, relative, "relative root accepted");
        let (parent, _b) = settings_req(
            app,
            "PUT",
            "/api/browse-settings",
            &key,
            Some(r#"{"roots":["/data/../etc"]}"#),
        )
        .await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            parent,
            "parent-traversal root accepted"
        );
        storage.close().await;
    }
}
