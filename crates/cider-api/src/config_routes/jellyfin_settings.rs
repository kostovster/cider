//! The `/api/jellyfin-settings` admin surface: the Jellyfin server cider asks
//! to rescan its libraries after an import.
//!
//! The API key is a secret: the GET view exposes only a presence flag, and the
//! PUT follows the omit-keeps-stored merge. A request whose URL the
//! egress policy refuses, or whose merged key Jellyfin's
//! `Authorization` header cannot carry, is a `400`.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_common::settings_validation;
use cider_storage::{JellyfinSettings, JellyfinSettingsUpdate, Storage};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::config_routes;
use crate::config_routes::settings::{self, SecretUpdate};
use crate::config_routes::view::ProbeResult;
use crate::credential_probe::{CredentialProbe, ProbeError};
use crate::operator_routes::OperatorRoutes;
use crate::restart::RestartTrigger;
use crate::state::WebhookPolicy;

const ROUTE_JELLYFIN_SETTINGS: &str = "/api/jellyfin-settings";
const ROUTE_JELLYFIN_SETTINGS_TEST: &str = "/api/jellyfin-settings/test";

const ADDRESS_MISSING: &str = "Enter the Jellyfin server address.";
const API_KEY_MISSING: &str = "Enter the Jellyfin API key.";
const JELLYFIN_CREDENTIAL: &str = "Jellyfin API key";

/// The Jellyfin settings as the UI reads them. The API key is reduced to a
/// presence flag; it never appears in a response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct JellyfinSettingsView {
    /// Base URL of the Jellyfin server, with its base path if it has one, or
    /// `None` when unconfigured.
    pub url: Option<String>,
    /// Whether an API key is stored.
    pub has_api_key: bool,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The `PUT /api/jellyfin-settings` and `POST /api/jellyfin-settings/test`
/// body.
///
/// `deny_unknown_fields` makes a stray key a 400. The API key is a tri-state
/// secret: omitted or blank keeps the stored key, `null` clears it, a value
/// sets it.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateJellyfinSettingsRequest {
    /// Base URL, or `null` for unconfigured. Validated when present.
    #[serde(default)]
    pub url: Option<String>,
    /// New API key, `null` to clear, or omitted to keep the stored one.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub api_key: SecretUpdate,
}

fn to_view(settings: &JellyfinSettings) -> JellyfinSettingsView {
    JellyfinSettingsView {
        url: settings.url.clone(),
        has_api_key: settings.api_key.is_some(),
        updated_at: settings.updated_at,
    }
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(
            ROUTE_JELLYFIN_SETTINGS,
            get(get_jellyfin_settings).put(update_jellyfin_settings),
        )
        .route(ROUTE_JELLYFIN_SETTINGS_TEST, post(test_jellyfin_settings))
}

/// Read the Jellyfin settings. The API key is exposed as a presence flag only.
#[utoipa::path(
    get, path = "/api/jellyfin-settings", tag = "jellyfin-settings",
    responses((status = 200, description = "The current Jellyfin settings", body = JellyfinSettingsView)),
    security(("api_key" = []))
)]
pub async fn get_jellyfin_settings(
    State(storage): State<Storage>,
) -> Result<Json<JellyfinSettingsView>, CiderError> {
    let settings = storage.jellyfin_settings().get().await?;
    Ok(Json(to_view(&settings)))
}

async fn checked_update(
    storage: &Storage,
    policy: &WebhookPolicy,
    request: UpdateJellyfinSettingsRequest,
) -> Result<JellyfinSettingsUpdate, CiderError> {
    if let Some(url) = request.url.as_deref() {
        settings_validation::validate_jellyfin_url(url, policy.allow_private())?;
        settings_validation::refuse_url_credentials(
            url,
            settings_validation::JELLYFIN_URL_LABEL,
            settings_validation::JELLYFIN_URL_CREDENTIALS_FIX,
        )?;
    }
    let current = storage.jellyfin_settings().get().await?;
    settings::guard_stored_secret_against_url_change(
        settings::CredentialRequest {
            url: request.url.as_deref(),
            rides_stored: request.api_key.rides_stored(),
        },
        settings::StoredCredential {
            url: current.url.as_deref(),
            present: current.api_key.is_some(),
        },
        JELLYFIN_CREDENTIAL,
    )?;
    let api_key = settings::merge_secret(request.api_key, current.api_key);
    if let Some(key) = api_key.as_deref() {
        settings_validation::validate_jellyfin_api_key(key)?;
    }
    Ok(JellyfinSettingsUpdate {
        url: request.url,
        api_key,
    })
}

/// Overwrite the Jellyfin settings, then restart cider to apply them. The API
/// key follows the omit-keeps-stored merge.
///
/// With a URL and key configured, the server must pass the Test probe first: a
/// failed probe is a `400` carrying a plain sentence, and nothing is stored and
/// cider does not restart. A failed store is a `500` with no restart. A URL or
/// key cleared leaves cider with no Jellyfin server after the restart.
#[utoipa::path(
    put, path = "/api/jellyfin-settings", tag = "jellyfin-settings",
    request_body = UpdateJellyfinSettingsRequest,
    responses(
        (status = 200, description = "The stored settings", body = JellyfinSettingsView),
        (status = 400, description = "A field failed validation or the server failed the Test probe"),
    ),
    security(("api_key" = []))
)]
pub async fn update_jellyfin_settings(
    State(storage): State<Storage>,
    State(probe): State<Arc<dyn CredentialProbe>>,
    State(restart): State<RestartTrigger>,
    State(policy): State<WebhookPolicy>,
    body: AppJson<UpdateJellyfinSettingsRequest>,
) -> Result<Json<JellyfinSettingsView>, CiderError> {
    let update = checked_update(&storage, &policy, body.into_inner()).await?;
    probe.probe_jellyfin(&update).await?;
    let stored = storage
        .jellyfin_settings()
        .put(&update, Timestamp::now().as_second())
        .await?;
    restart.request();
    Ok(Json(to_view(&stored)))
}

/// Run the Test probe against the supplied Jellyfin settings WITHOUT
/// persisting or restarting.
///
/// The API key follows the same omit-keeps-stored merge as the PUT. The probe
/// verdict is a `200` body, not an HTTP error. With no address, or no key,
/// after the merge, the verdict is `unhealthy` and names what is missing.
#[utoipa::path(
    post, path = "/api/jellyfin-settings/test", tag = "jellyfin-settings",
    request_body = UpdateJellyfinSettingsRequest,
    responses(
        (status = 200, description = "The probe verdict", body = ProbeResult),
        (status = 400, description = "The request body, URL or API key was malformed"),
    ),
    security(("api_key" = []))
)]
pub async fn test_jellyfin_settings(
    State(storage): State<Storage>,
    State(probe): State<Arc<dyn CredentialProbe>>,
    State(policy): State<WebhookPolicy>,
    body: AppJson<UpdateJellyfinSettingsRequest>,
) -> Result<(StatusCode, Json<ProbeResult>), CiderError> {
    let update = checked_update(&storage, &policy, body.into_inner()).await?;
    let outcome = if update.url.is_none() {
        Err(ProbeError::new(ADDRESS_MISSING))
    } else if update.api_key.is_none() {
        Err(ProbeError::new(API_KEY_MISSING))
    } else {
        probe.probe_jellyfin(&update).await
    };
    Ok(config_routes::render_probe_result(outcome))
}

#[cfg(test)]
mod test;
