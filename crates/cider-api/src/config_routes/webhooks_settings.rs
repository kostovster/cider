//! The `/api/webhooks-settings` admin surface — the webhook event-bus and
//! background-loop cadence settings, runtime-editable.
//!
//! Holds no secret. The cadences group under this one endpoint because they
//! share the event bus and the import/RSS/episode-sync loops.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::routing::get;
use cider_common::api::AppJson;
use cider_common::cadence::{self, Cadence};
use cider_common::error::CiderError;
use cider_events::EventBus;
use cider_storage::{Storage, WebhooksSettings, WebhooksSettingsUpdate};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::config_routes::settings::{validate_nonzero_cadence, validate_workers};
use crate::operator_routes::OperatorRoutes;
use crate::state::WebhookPolicy;
use crate::webhook_bus;

const ROUTE_WEBHOOKS_SETTINGS: &str = "/api/webhooks-settings";

/// The webhook settings as the UI reads them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct WebhooksSettingsView {
    /// Concurrent delivery-attempt count for the event bus.
    pub workers: i64,
    /// Permit private (RFC 1918 / ULA / CGN) webhook targets; loopback /
    /// link-local / cloud-metadata stay rejected regardless.
    pub allow_private: bool,
    /// Interval the import loop polls the download client, in seconds.
    pub import_poll_secs: i64,
    /// Interval the TV RSS sync loop runs, in seconds.
    pub rss_sync_secs: i64,
    /// Minimum gap between two full RSS re-searches of one series, in seconds.
    pub rss_min_recheck_secs: i64,
    /// Minimum gap between two scheduled episode-list syncs, in seconds.
    pub episode_sync_horizon_secs: i64,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The `PUT /api/webhooks-settings` body. `deny_unknown_fields` so a stray key
/// is a 400. Durations are `u64` (a negative is a 400 at deserialisation).
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateWebhooksSettingsRequest {
    /// Concurrent delivery-attempt count.
    pub workers: u64,
    /// Private-target policy (default-deny when `false`).
    pub allow_private: bool,
    /// Import-loop poll cadence, in seconds.
    pub import_poll_secs: u64,
    /// RSS-sync loop cadence, in seconds.
    pub rss_sync_secs: u64,
    /// Per-series RSS re-search floor, in seconds.
    pub rss_min_recheck_secs: u64,
    /// Per-series episode-sync horizon, in seconds.
    pub episode_sync_horizon_secs: u64,
}

fn to_view(settings: &WebhooksSettings) -> WebhooksSettingsView {
    WebhooksSettingsView {
        workers: settings.workers,
        allow_private: settings.allow_private,
        import_poll_secs: settings.import_poll_secs.secs(),
        rss_sync_secs: settings.rss_sync_secs.secs(),
        rss_min_recheck_secs: settings.rss_min_recheck_secs,
        episode_sync_horizon_secs: settings.episode_sync_horizon_secs,
        updated_at: settings.updated_at,
    }
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default().route(
        ROUTE_WEBHOOKS_SETTINGS,
        get(get_webhooks_settings).put(update_webhooks_settings),
    )
}

/// Read the webhook settings.
#[utoipa::path(
    get, path = "/api/webhooks-settings", tag = "webhooks-settings",
    responses((status = 200, description = "The current webhook settings", body = WebhooksSettingsView)),
    security(("api_key" = []))
)]
pub async fn get_webhooks_settings(
    State(storage): State<Storage>,
) -> Result<Json<WebhooksSettingsView>, CiderError> {
    let settings = storage.webhooks_settings().get().await?;
    Ok(Json(to_view(&settings)))
}

/// Overwrite the webhook settings.
#[utoipa::path(
    put, path = "/api/webhooks-settings", tag = "webhooks-settings",
    request_body = UpdateWebhooksSettingsRequest,
    responses(
        (status = 200, description = "The stored settings", body = WebhooksSettingsView),
        (status = 400, description = "A field failed validation"),
    ),
    security(("api_key" = []))
)]
pub async fn update_webhooks_settings(
    State(storage): State<Storage>,
    State(policy): State<WebhookPolicy>,
    State(events): State<Arc<EventBus>>,
    body: AppJson<UpdateWebhooksSettingsRequest>,
) -> Result<Json<WebhooksSettingsView>, CiderError> {
    let request = body.into_inner();
    let update = WebhooksSettingsUpdate {
        workers: validate_workers(request.workers)?,
        allow_private: request.allow_private,
        import_poll_secs: Cadence::from_request(request.import_poll_secs, cadence::IMPORT_POLL)?,
        rss_sync_secs: Cadence::from_request(request.rss_sync_secs, cadence::RSS_SYNC)?,
        rss_min_recheck_secs: validate_nonzero_cadence(
            request.rss_min_recheck_secs,
            "rss_min_recheck_secs",
        )?,
        episode_sync_horizon_secs: validate_nonzero_cadence(
            request.episode_sync_horizon_secs,
            "episode_sync_horizon_secs",
        )?,
    };
    let previous = storage.webhooks_settings().get().await?;
    let stored = storage
        .webhooks_settings()
        .put(&update, Timestamp::now().as_second())
        .await?;
    // Persist first, then swap: a failed write leaves the running process on the
    // policy its stored row still says it has. The swap reaches one cell every
    // dial / validation leg reads — the write boundary above, the runtime dial
    // guards, the indexer health loop, and the webhook
    // delivery bus through the rebuild below — so none of them can be left
    // enforcing the value the process booted with.
    policy.set_allow_private(stored.allow_private);
    // Must follow the swap above, or the rebuild re-filters under the outgoing
    // policy. Withdrawing the opt-in is the one direction that may not be left
    // un-applied on a rebuild failure, so it takes the fail-closed variant.
    if previous.allow_private && !stored.allow_private {
        webhook_bus::refresh_subscribers_fail_closed(&storage, &policy.egress(), &events).await;
    } else {
        webhook_bus::refresh_subscribers(&storage, &policy.egress(), &events).await;
    }
    if previous.allow_private != stored.allow_private {
        tracing::info!(
            allow_private = stored.allow_private,
            "the private-egress opt-in changed and applies to every dial, validation and webhook \
             delivery leg from now on",
        );
    }
    Ok(Json(to_view(&stored)))
}

#[cfg(test)]
mod test {
    use axum::http::StatusCode;

    use crate::router::test_harness::{authed_router, json, settings_req};

    #[tokio::test]
    async fn webhooks_settings_get_defaults_and_round_trips() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) =
            settings_req(app.clone(), "GET", "/api/webhooks-settings", &key, None).await;
        assert_eq!(StatusCode::OK, status);
        let v = json(&body);
        assert_eq!(4, v["workers"]);
        assert_eq!(false, v["allow_private"]);
        assert_eq!(15, v["import_poll_secs"]);
        let (status, body) = settings_req(
            app,
            "PUT",
            "/api/webhooks-settings",
            &key,
            Some(r#"{"workers":8,"allow_private":true,"import_poll_secs":5,"rss_sync_secs":120,"rss_min_recheck_secs":600,"episode_sync_horizon_secs":3600}"#),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        let v = json(&body);
        assert_eq!(8, v["workers"]);
        assert_eq!(true, v["allow_private"]);
        assert_eq!(3600, v["episode_sync_horizon_secs"]);
        storage.close().await;
    }

    #[tokio::test]
    async fn webhooks_settings_zero_workers_is_400() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, _body) = settings_req(
            app,
            "PUT",
            "/api/webhooks-settings",
            &key,
            Some(r#"{"workers":0,"allow_private":false,"import_poll_secs":15,"rss_sync_secs":120,"rss_min_recheck_secs":600,"episode_sync_horizon_secs":3600}"#),
        )
        .await;
        assert_eq!(StatusCode::BAD_REQUEST, status, "zero workers accepted");
        storage.close().await;
    }

    #[tokio::test]
    async fn webhooks_settings_zero_cadence_is_400() {
        let (app, key, storage, _dir) = authed_router().await;
        for field in [
            "import_poll_secs",
            "rss_sync_secs",
            "rss_min_recheck_secs",
            "episode_sync_horizon_secs",
        ] {
            let obj = serde_json::json!({
                "workers": 4,
                "allow_private": false,
                "import_poll_secs": 15,
                "rss_sync_secs": 120,
                "rss_min_recheck_secs": 600,
                "episode_sync_horizon_secs": 3600,
                field: 0,
            });
            let payload = obj.to_string();
            let (status, _body) = settings_req(
                app.clone(),
                "PUT",
                "/api/webhooks-settings",
                &key,
                Some(payload.as_str()),
            )
            .await;
            assert_eq!(
                StatusCode::BAD_REQUEST,
                status,
                "zero {field} must be rejected",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn webhooks_settings_sub_minimum_cadences_are_floored() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(
            app,
            "PUT",
            "/api/webhooks-settings",
            &key,
            Some(r#"{"workers":4,"allow_private":false,"import_poll_secs":1,"rss_sync_secs":1,"rss_min_recheck_secs":600,"episode_sync_horizon_secs":3600}"#),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        let v = json(&body);
        assert_eq!(5, v["import_poll_secs"], "import_poll not floored to 5");
        assert_eq!(60, v["rss_sync_secs"], "rss_sync not floored to 60");
        storage.close().await;
    }
}
