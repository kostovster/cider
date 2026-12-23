//! The `/api/metadata-settings` admin surface — the movie/series/music
//! metadata-provider settings, runtime-editable.
//!
//! The TMDB API key is a secret: the GET view exposes only a presence flag,
//! never the value, and the PUT follows the omit-keeps-stored merge
//! so saving an unrelated field
//! never blanks a stored key and an explicit `null` clears it.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_storage::{MetadataSettings, MetadataSettingsUpdate, Storage};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::config_routes::render_probe_result;
use crate::config_routes::settings::{SecretUpdate, merge_secret};
use crate::config_routes::view::ProbeResult;
use crate::credential_probe::CredentialProbe;
use crate::operator_routes::OperatorRoutes;
use crate::restart::RestartTrigger;

const ROUTE_METADATA_SETTINGS: &str = "/api/metadata-settings";
const ROUTE_METADATA_SETTINGS_TEST: &str = "/api/metadata-settings/test";

/// The metadata settings as the UI reads them. Secrets are reduced to presence
/// flags — a provider key value never appears in a response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MetadataSettingsView {
    /// Whether a TMDB API key is stored.
    pub has_tmdb_api_key: bool,
    /// TMDB availability region (ISO 3166-1 alpha-2).
    pub tmdb_region: String,
    /// MusicBrainz User-Agent, or `None` when unconfigured.
    pub musicbrainz_user_agent: Option<String>,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The `PUT /api/metadata-settings` body.
///
/// `deny_unknown_fields` makes a stray key a 400. The TMDB key is a tri-state
/// secret (omitted keeps the stored key, `null` clears it, a value sets it);
/// `tmdb_region` is required; `musicbrainz_user_agent` is a plain nullable
/// non-secret field.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateMetadataSettingsRequest {
    /// New TMDB key, `null` to clear, or omitted to keep the stored one.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub tmdb_api_key: SecretUpdate,
    /// TMDB availability region.
    pub tmdb_region: String,
    /// MusicBrainz User-Agent, or `null` for unconfigured.
    #[serde(default)]
    pub musicbrainz_user_agent: Option<String>,
}

fn to_view(settings: &MetadataSettings) -> MetadataSettingsView {
    MetadataSettingsView {
        has_tmdb_api_key: settings.tmdb_api_key.is_some(),
        tmdb_region: settings.tmdb_region.clone(),
        musicbrainz_user_agent: settings.musicbrainz_user_agent.clone(),
        updated_at: settings.updated_at,
    }
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(
            ROUTE_METADATA_SETTINGS,
            get(get_metadata_settings).put(update_metadata_settings),
        )
        .route(ROUTE_METADATA_SETTINGS_TEST, post(test_metadata_settings))
}

/// Read the metadata settings. Secrets are exposed as presence flags only.
#[utoipa::path(
    get, path = "/api/metadata-settings", tag = "metadata-settings",
    responses((status = 200, description = "The current metadata settings", body = MetadataSettingsView)),
    security(("api_key" = []))
)]
pub async fn get_metadata_settings(
    State(storage): State<Storage>,
) -> Result<Json<MetadataSettingsView>, CiderError> {
    let settings = storage.metadata_settings().get().await?;
    Ok(Json(to_view(&settings)))
}

fn build_update(
    request: UpdateMetadataSettingsRequest,
    current: MetadataSettings,
) -> MetadataSettingsUpdate {
    MetadataSettingsUpdate {
        tmdb_api_key: merge_secret(request.tmdb_api_key, current.tmdb_api_key),
        tmdb_region: request.tmdb_region,
        musicbrainz_user_agent: request.musicbrainz_user_agent,
    }
}

/// Overwrite the metadata settings, then restart cider to apply them. Provider
/// keys follow the omit-keeps-stored merge; an omitted or blank key is never
/// blanked.
///
/// The credentials are probed against the providers first: a failed probe is a
/// `400`, and nothing is stored and cider does not restart. A failed store is a
/// `500` with no restart.
#[utoipa::path(
    put, path = "/api/metadata-settings", tag = "metadata-settings",
    request_body = UpdateMetadataSettingsRequest,
    responses(
        (status = 200, description = "The stored settings", body = MetadataSettingsView),
        (status = 400, description = "A field failed validation or a credential failed to authenticate"),
    ),
    security(("api_key" = []))
)]
pub async fn update_metadata_settings(
    State(storage): State<Storage>,
    State(probe): State<Arc<dyn CredentialProbe>>,
    State(restart): State<RestartTrigger>,
    body: AppJson<UpdateMetadataSettingsRequest>,
) -> Result<Json<MetadataSettingsView>, CiderError> {
    let request = body.into_inner();
    let current = storage.metadata_settings().get().await?;
    let update = build_update(request, current);
    probe.probe_metadata(&update).await?;
    let stored = storage
        .metadata_settings()
        .put(&update, Timestamp::now().as_second())
        .await?;
    restart.request();
    Ok(Json(to_view(&stored)))
}

/// Validate the supplied metadata credentials against the providers WITHOUT
/// persisting or restarting.
///
/// The body follows the same omit-keeps-stored merge as the PUT, so testing with
/// a blank key probes the stored one. Mirrors the indexer / download-client
/// `/test` contract: the probe verdict is a `200` body, not an HTTP error.
#[utoipa::path(
    post, path = "/api/metadata-settings/test", tag = "metadata-settings",
    request_body = UpdateMetadataSettingsRequest,
    responses(
        (status = 200, description = "The probe verdict", body = ProbeResult),
        (status = 400, description = "The request body was malformed"),
    ),
    security(("api_key" = []))
)]
pub async fn test_metadata_settings(
    State(storage): State<Storage>,
    State(probe): State<Arc<dyn CredentialProbe>>,
    body: AppJson<UpdateMetadataSettingsRequest>,
) -> Result<(StatusCode, Json<ProbeResult>), CiderError> {
    let request = body.into_inner();
    let current = storage.metadata_settings().get().await?;
    let update = build_update(request, current);
    Ok(render_probe_result(probe.probe_metadata(&update).await))
}

#[cfg(test)]
mod test {
    use axum::extract::State;
    use axum::http::StatusCode;
    use cider_common::api::AppJson;
    use cider_common::error::CiderError;
    use cider_storage::Storage;
    use cider_storage::test_util::{TestStorage, storage};
    use std::sync::Arc;

    use crate::config_routes::{self, PROBE_REFUSED, RefusingProbe};
    use crate::credential_probe::{CredentialProbe, NoopProbe};
    use crate::restart::RestartTrigger;
    use crate::router::test_harness::{authed_router, json, settings_req};

    use super::{UpdateMetadataSettingsRequest, update_metadata_settings};

    fn request() -> UpdateMetadataSettingsRequest {
        UpdateMetadataSettingsRequest {
            tmdb_api_key: crate::config_routes::settings::SecretUpdate::Set("tmdb-key".to_owned()),
            tmdb_region: "US".to_owned(),
            musicbrainz_user_agent: None,
        }
    }

    async fn save(
        storage: &Storage,
        probe: Arc<dyn CredentialProbe>,
        restart: &RestartTrigger,
    ) -> Result<(), CiderError> {
        update_metadata_settings(
            State(storage.clone()),
            State(probe),
            State(restart.clone()),
            AppJson::new(request()),
        )
        .await
        .map(|_stored| ())
    }

    #[tokio::test]
    async fn a_save_whose_probe_fails_stores_nothing_and_asks_for_no_restart() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let restart = RestartTrigger::new();

        let refused = save(&storage, Arc::new(RefusingProbe), &restart).await;

        assert!(
            matches!(&refused, Err(CiderError::BadRequest(message)) if message == PROBE_REFUSED),
            "a refused probe is a 400 carrying its sentence: {refused:?}",
        );
        assert_eq!(
            None,
            storage
                .metadata_settings()
                .get()
                .await
                .expect("read the row")
                .updated_at,
            "nothing is stored",
        );
        assert!(
            !config_routes::restart_requested(&restart),
            "no restart is asked for"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_save_whose_probe_passes_stores_the_row_then_asks_for_a_restart() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let restart = RestartTrigger::new();

        save(&storage, Arc::new(NoopProbe), &restart)
            .await
            .expect("the save succeeds");

        assert!(
            storage
                .metadata_settings()
                .get()
                .await
                .expect("read the row")
                .updated_at
                .is_some(),
            "the row is stored",
        );
        assert!(
            config_routes::restart_requested(&restart),
            "a restart is asked for"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn metadata_settings_get_returns_seeded_defaults() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(app, "GET", "/api/metadata-settings", &key, None).await;
        assert_eq!(StatusCode::OK, status);
        let v = json(&body);
        assert_eq!(false, v["has_tmdb_api_key"]);
        assert_eq!("US", v["tmdb_region"]);
        assert!(v["musicbrainz_user_agent"].is_null());
        storage.close().await;
    }

    // The `/test` probe routes go through the injected probe; the router
    // unit harness wires `NoopProbe`, which validates nothing, so a probe
    // is a `healthy` 200. The real credential-rejection path is exercised by
    // the ciderd integration tests with a wiremocked provider.
    #[tokio::test]
    async fn metadata_settings_test_probe_is_healthy_under_noop_probe() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(
            app,
            "POST",
            "/api/metadata-settings/test",
            &key,
            Some(r#"{"tmdb_region":"US"}"#),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        assert_eq!("healthy", json(&body)["status"]);
        storage.close().await;
    }

    #[tokio::test]
    async fn metadata_settings_put_round_trips_and_hides_secrets() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(
            app.clone(),
            "PUT",
            "/api/metadata-settings",
            &key,
            Some(
                r#"{"tmdb_api_key":"tmdb-secret","tmdb_region":"GB","musicbrainz_user_agent":"cider/0.1"}"#,
            ),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        assert!(
            !body.contains("tmdb-secret"),
            "PUT response leaked a provider key: {body}"
        );
        let v = json(&body);
        assert_eq!(true, v["has_tmdb_api_key"]);
        assert_eq!("GB", v["tmdb_region"]);
        let (_s, get_body) = settings_req(app, "GET", "/api/metadata-settings", &key, None).await;
        assert!(
            !get_body.contains("tmdb-secret"),
            "GET response leaked a provider key: {get_body}"
        );
        assert_eq!(true, json(&get_body)["has_tmdb_api_key"]);
        storage.close().await;
    }

    #[tokio::test]
    async fn metadata_settings_omitting_a_secret_keeps_it_stored() {
        let (app, key, storage, _dir) = authed_router().await;
        let _ = settings_req(
            app.clone(),
            "PUT",
            "/api/metadata-settings",
            &key,
            Some(r#"{"tmdb_api_key":"tmdb-secret","tmdb_region":"US"}"#),
        )
        .await;
        // A PUT that touches only an unrelated field must leave the key stored.
        let (status, body) = settings_req(
            app.clone(),
            "PUT",
            "/api/metadata-settings",
            &key,
            Some(r#"{"tmdb_region":"FR"}"#),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        let v = json(&body);
        assert_eq!("FR", v["tmdb_region"]);
        assert_eq!(true, v["has_tmdb_api_key"], "omitted key was blanked");
        storage.close().await;
    }

    #[tokio::test]
    async fn metadata_settings_explicit_null_clears_a_secret() {
        let (app, key, storage, _dir) = authed_router().await;
        let _ = settings_req(
            app.clone(),
            "PUT",
            "/api/metadata-settings",
            &key,
            Some(r#"{"tmdb_api_key":"tmdb-secret","tmdb_region":"US"}"#),
        )
        .await;
        let (status, body) = settings_req(
            app,
            "PUT",
            "/api/metadata-settings",
            &key,
            Some(r#"{"tmdb_region":"US","tmdb_api_key":null}"#),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        let v = json(&body);
        assert_eq!(false, v["has_tmdb_api_key"], "explicit null did not clear");
        storage.close().await;
    }

    #[tokio::test]
    async fn metadata_settings_put_and_test_carrying_a_tvdb_key_are_400() {
        let (app, key, storage, _dir) = authed_router().await;
        for (method, uri) in [
            ("PUT", "/api/metadata-settings"),
            ("POST", "/api/metadata-settings/test"),
        ] {
            let (status, body) = settings_req(
                app.clone(),
                method,
                uri,
                &key,
                Some(r#"{"tmdb_region":"US","tvdb_api_key":"tvdb-secret"}"#),
            )
            .await;
            assert_eq!(
                (StatusCode::BAD_REQUEST, false),
                (status, body.contains("tvdb-secret")),
                "{method} {uri} refuses a body naming tvdb_api_key and does not echo \
                 the key: {body}",
            );
        }
        storage.close().await;
    }
}
