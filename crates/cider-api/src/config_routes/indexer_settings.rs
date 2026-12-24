//! The `/api/indexer-settings` admin surface — the background indexer
//! health-reprobe cadence, runtime-editable.

use axum::Json;
use axum::extract::State;
use axum::routing::get;
use cider_common::api::AppJson;
use cider_common::cadence::{self, Cadence};
use cider_common::error::CiderError;
use cider_storage::{IndexerHealthSettings, IndexerHealthSettingsUpdate, Storage};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::operator_routes::OperatorRoutes;

const ROUTE_INDEXER_SETTINGS: &str = "/api/indexer-settings";

/// The indexer-health settings as the UI reads them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct IndexerSettingsView {
    /// Interval the background health re-probe loop runs, in seconds.
    pub health_reprobe_secs: i64,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The `PUT /api/indexer-settings` body. `deny_unknown_fields` so a stray key
/// is a 400. The cadence is `u64` (a negative is a 400 at deserialisation).
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateIndexerSettingsRequest {
    /// Health re-probe interval, in seconds. Zero is rejected; a sub-minimum
    /// value is floored to 60 seconds.
    pub health_reprobe_secs: u64,
}

fn to_view(settings: &IndexerHealthSettings) -> IndexerSettingsView {
    IndexerSettingsView {
        health_reprobe_secs: settings.health_reprobe_secs.secs(),
        updated_at: settings.updated_at,
    }
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default().route(
        ROUTE_INDEXER_SETTINGS,
        get(get_indexer_settings).put(update_indexer_settings),
    )
}

/// Read the indexer-health settings.
#[utoipa::path(
    get, path = "/api/indexer-settings", tag = "indexer-settings",
    responses((status = 200, description = "The current indexer-health settings", body = IndexerSettingsView)),
    security(("api_key" = []))
)]
pub async fn get_indexer_settings(
    State(storage): State<Storage>,
) -> Result<Json<IndexerSettingsView>, CiderError> {
    let settings = storage.indexer_health_settings().get().await?;
    Ok(Json(to_view(&settings)))
}

/// Overwrite the indexer-health settings, enforcing the relocated cadence guard.
#[utoipa::path(
    put, path = "/api/indexer-settings", tag = "indexer-settings",
    request_body = UpdateIndexerSettingsRequest,
    responses(
        (status = 200, description = "The stored settings", body = IndexerSettingsView),
        (status = 400, description = "A field failed validation"),
    ),
    security(("api_key" = []))
)]
pub async fn update_indexer_settings(
    State(storage): State<Storage>,
    body: AppJson<UpdateIndexerSettingsRequest>,
) -> Result<Json<IndexerSettingsView>, CiderError> {
    let request = body.into_inner();
    let update = IndexerHealthSettingsUpdate {
        health_reprobe_secs: Cadence::from_request(
            request.health_reprobe_secs,
            cadence::HEALTH_REPROBE,
        )?,
    };
    let stored = storage
        .indexer_health_settings()
        .put(&update, Timestamp::now().as_second())
        .await?;
    Ok(Json(to_view(&stored)))
}

#[cfg(test)]
mod test {
    use axum::http::StatusCode;

    use crate::router::test_harness::{authed_router, json, settings_req};

    #[tokio::test]
    async fn indexer_settings_round_trips_and_rejects_zero() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) =
            settings_req(app.clone(), "GET", "/api/indexer-settings", &key, None).await;
        assert_eq!(StatusCode::OK, status);
        assert_eq!(900, json(&body)["health_reprobe_secs"]);
        let (status, body) = settings_req(
            app.clone(),
            "PUT",
            "/api/indexer-settings",
            &key,
            Some(r#"{"health_reprobe_secs":300}"#),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        assert_eq!(300, json(&body)["health_reprobe_secs"]);
        let (status, _body) = settings_req(
            app,
            "PUT",
            "/api/indexer-settings",
            &key,
            Some(r#"{"health_reprobe_secs":0}"#),
        )
        .await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        storage.close().await;
    }
}
