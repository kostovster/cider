//! The `/api/library-settings` admin surface — what cider may do with the
//! library's files on disk.

use axum::extract::State;
use axum::{Json, routing};
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_storage::{LibrarySettings, LibrarySettingsUpdate, Storage};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::operator_routes::OperatorRoutes;

const ROUTE_LIBRARY_SETTINGS: &str = "/api/library-settings";

/// The library settings as the UI reads them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LibrarySettingsView {
    /// Whether the songs cider knows are to lie in the folders and under the
    /// names of new downloads.
    pub tidy_music_folders: bool,
    /// Whether the songs cider knows are to carry cider's own names, numbers,
    /// year and ids.
    pub tag_music_files: bool,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The `PUT /api/library-settings` body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateLibrarySettingsRequest {
    /// Bring the songs cider knows into the folders and under the names of new
    /// downloads.
    pub tidy_music_folders: bool,
    /// Write cider's own names, numbers, year and ids into the songs cider
    /// knows.
    pub tag_music_files: bool,
}

fn to_view(settings: &LibrarySettings) -> LibrarySettingsView {
    LibrarySettingsView {
        tidy_music_folders: settings.tidy_music_folders,
        tag_music_files: settings.tag_music_files,
        updated_at: settings.updated_at,
    }
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default().route(
        ROUTE_LIBRARY_SETTINGS,
        routing::get(get_library_settings).put(update_library_settings),
    )
}

/// Read the library settings.
#[utoipa::path(
    get, path = "/api/library-settings", tag = "library-settings",
    responses((status = 200, description = "The current library settings", body = LibrarySettingsView))
)]
pub async fn get_library_settings(
    State(storage): State<Storage>,
) -> Result<Json<LibrarySettingsView>, CiderError> {
    let settings = storage.library_settings().get().await?;
    Ok(Json(to_view(&settings)))
}

/// Overwrite the library settings.
#[utoipa::path(
    put, path = "/api/library-settings", tag = "library-settings",
    request_body = UpdateLibrarySettingsRequest,
    responses(
        (status = 200, description = "The stored settings", body = LibrarySettingsView),
        (status = 400, description = "A field failed validation"),
    )
)]
pub async fn update_library_settings(
    State(storage): State<Storage>,
    body: AppJson<UpdateLibrarySettingsRequest>,
) -> Result<Json<LibrarySettingsView>, CiderError> {
    let UpdateLibrarySettingsRequest {
        tidy_music_folders,
        tag_music_files,
    } = body.into_inner();
    let update = LibrarySettingsUpdate {
        tidy_music_folders,
        tag_music_files,
    };
    let stored = storage
        .library_settings()
        .put(&update, Timestamp::now().as_second())
        .await?;
    Ok(Json(to_view(&stored)))
}
