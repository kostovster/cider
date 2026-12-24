//! The `/api/reconcile-settings` admin surface — the failed-download
//! reconciliation policy, runtime-editable.
//!
//! Holds no secret. A zero `reconcile_interval_secs` is a
//! 400, a sub-minimum one is floored, and the orphan intervals are floored so a
//! zero-period tokio interval can never be stored.

use axum::Json;
use axum::extract::State;
use axum::routing::get;
use cider_common::api::AppJson;
use cider_common::cadence::{self, Cadence};
use cider_common::error::CiderError;
use cider_storage::{ReconcileSettings, ReconcileSettingsUpdate, Storage};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::config_routes::settings::duration_secs;
use crate::operator_routes::OperatorRoutes;

const ROUTE_RECONCILE_SETTINGS: &str = "/api/reconcile-settings";

/// The reconciliation policy as the UI reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReconcileSettingsView {
    /// Master switch — whether the reconcile loop acts on its tick.
    pub reconcile_enabled: bool,
    /// Interval the loop ticks, in seconds.
    pub reconcile_interval_secs: i64,
    /// Downloading time a grab may go without progress before it is judged
    /// stalled, in seconds; time spent paused, queued or relocating does not count.
    pub stall_ttl_secs: i64,
    /// Grace a grab absent from the client queue is tolerated, in seconds.
    pub removal_grace_secs: i64,
    /// Grace a Soulseek grab absent from the client queue is tolerated.
    pub soulseek_removal_grace_secs: i64,
    /// Whether a retired failed grab is removed from the client with its
    /// partial files.
    pub remove_failed_from_client: bool,
    /// Age a `.tmp` file must reach before the orphan sweep removes it.
    pub orphan_tmp_min_age_secs: i64,
    /// Interval the periodic orphan sweep ticks, in seconds.
    pub orphan_sweep_interval_secs: i64,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The `PUT /api/reconcile-settings` body. `deny_unknown_fields` so a stray key
/// is a 400. Durations are `u64` (a negative is a 400 at deserialisation).
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateReconcileSettingsRequest {
    /// Master switch.
    pub reconcile_enabled: bool,
    /// Loop tick interval, in seconds. Zero is rejected; a sub-minimum value is
    /// floored to 10 seconds.
    pub reconcile_interval_secs: u64,
    /// Stall TTL, in seconds.
    pub stall_ttl_secs: u64,
    /// Removal grace, in seconds.
    pub removal_grace_secs: u64,
    /// Soulseek removal grace, in seconds.
    pub soulseek_removal_grace_secs: u64,
    /// Remove a retired failed grab from the download client.
    pub remove_failed_from_client: bool,
    /// Orphan `.tmp` minimum age, in seconds. Floored to 60 seconds.
    pub orphan_tmp_min_age_secs: u64,
    /// Orphan-sweep interval, in seconds. Floored to 1 second.
    pub orphan_sweep_interval_secs: u64,
}

fn to_view(settings: &ReconcileSettings) -> ReconcileSettingsView {
    ReconcileSettingsView {
        reconcile_enabled: settings.reconcile_enabled,
        reconcile_interval_secs: settings.reconcile_interval_secs.secs(),
        stall_ttl_secs: settings.stall_ttl_secs,
        removal_grace_secs: settings.removal_grace_secs,
        soulseek_removal_grace_secs: settings.soulseek_removal_grace_secs,
        remove_failed_from_client: settings.remove_failed_from_client,
        orphan_tmp_min_age_secs: settings.orphan_tmp_min_age_secs.secs(),
        orphan_sweep_interval_secs: settings.orphan_sweep_interval_secs.secs(),
        updated_at: settings.updated_at,
    }
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default().route(
        ROUTE_RECONCILE_SETTINGS,
        get(get_reconcile_settings).put(update_reconcile_settings),
    )
}

/// Read the reconciliation policy.
#[utoipa::path(
    get, path = "/api/reconcile-settings", tag = "reconcile-settings",
    responses((status = 200, description = "The current reconciliation policy", body = ReconcileSettingsView)),
    security(("api_key" = []))
)]
pub async fn get_reconcile_settings(
    State(storage): State<Storage>,
) -> Result<Json<ReconcileSettingsView>, CiderError> {
    let settings = storage.reconcile_settings().get().await?;
    Ok(Json(to_view(&settings)))
}

/// Overwrite the reconciliation policy, enforcing the relocated interval guards.
#[utoipa::path(
    put, path = "/api/reconcile-settings", tag = "reconcile-settings",
    request_body = UpdateReconcileSettingsRequest,
    responses(
        (status = 200, description = "The stored policy", body = ReconcileSettingsView),
        (status = 400, description = "A field failed validation"),
    ),
    security(("api_key" = []))
)]
pub async fn update_reconcile_settings(
    State(storage): State<Storage>,
    body: AppJson<UpdateReconcileSettingsRequest>,
) -> Result<Json<ReconcileSettingsView>, CiderError> {
    let request = body.into_inner();
    let update = ReconcileSettingsUpdate {
        reconcile_enabled: request.reconcile_enabled,
        reconcile_interval_secs: Cadence::from_request(
            request.reconcile_interval_secs,
            cadence::RECONCILE_INTERVAL,
        )?,
        stall_ttl_secs: duration_secs(request.stall_ttl_secs, "stall_ttl_secs")?,
        removal_grace_secs: duration_secs(request.removal_grace_secs, "removal_grace_secs")?,
        soulseek_removal_grace_secs: duration_secs(
            request.soulseek_removal_grace_secs,
            "soulseek_removal_grace_secs",
        )?,
        remove_failed_from_client: request.remove_failed_from_client,
        orphan_tmp_min_age_secs: Cadence::from_request(
            request.orphan_tmp_min_age_secs,
            cadence::ORPHAN_TMP_MIN_AGE,
        )?,
        orphan_sweep_interval_secs: Cadence::from_request(
            request.orphan_sweep_interval_secs,
            cadence::ORPHAN_SWEEP_INTERVAL,
        )?,
    };
    let stored = storage
        .reconcile_settings()
        .put(&update, Timestamp::now().as_second())
        .await?;
    Ok(Json(to_view(&stored)))
}

#[cfg(test)]
mod test {
    use axum::http::StatusCode;

    use crate::router::test_harness::{authed_router, json, settings_req};

    #[tokio::test]
    async fn reconcile_settings_get_returns_seeded_defaults() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(app, "GET", "/api/reconcile-settings", &key, None).await;
        assert_eq!(StatusCode::OK, status);
        let v = json(&body);
        assert_eq!(true, v["reconcile_enabled"]);
        assert_eq!(60, v["reconcile_interval_secs"]);
        assert_eq!(21600, v["soulseek_removal_grace_secs"]);
        storage.close().await;
    }

    #[tokio::test]
    async fn reconcile_settings_put_round_trips() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(
            app,
            "PUT",
            "/api/reconcile-settings",
            &key,
            Some(r#"{"reconcile_enabled":false,"reconcile_interval_secs":120,"stall_ttl_secs":1800,"removal_grace_secs":600,"soulseek_removal_grace_secs":43200,"remove_failed_from_client":false,"orphan_tmp_min_age_secs":7200,"orphan_sweep_interval_secs":1800}"#),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        let v = json(&body);
        assert_eq!(false, v["reconcile_enabled"]);
        assert_eq!(120, v["reconcile_interval_secs"]);
        assert_eq!(1800, v["orphan_sweep_interval_secs"]);
        storage.close().await;
    }

    #[tokio::test]
    async fn reconcile_settings_zero_interval_is_400() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, _body) = settings_req(
            app,
            "PUT",
            "/api/reconcile-settings",
            &key,
            Some(r#"{"reconcile_enabled":true,"reconcile_interval_secs":0,"stall_ttl_secs":1800,"removal_grace_secs":600,"soulseek_removal_grace_secs":43200,"remove_failed_from_client":false,"orphan_tmp_min_age_secs":7200,"orphan_sweep_interval_secs":1800}"#),
        )
        .await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        storage.close().await;
    }

    #[tokio::test]
    async fn reconcile_settings_sub_minimum_interval_is_floored() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(
            app,
            "PUT",
            "/api/reconcile-settings",
            &key,
            Some(r#"{"reconcile_enabled":true,"reconcile_interval_secs":3,"stall_ttl_secs":1800,"removal_grace_secs":600,"soulseek_removal_grace_secs":43200,"remove_failed_from_client":false,"orphan_tmp_min_age_secs":7200,"orphan_sweep_interval_secs":1800}"#),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        assert_eq!(
            10,
            json(&body)["reconcile_interval_secs"],
            "sub-minimum not floored"
        );
        storage.close().await;
    }
}
