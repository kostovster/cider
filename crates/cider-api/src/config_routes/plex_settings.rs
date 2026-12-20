//! The `/api/plex-settings` admin surface — the Plex library-refresh settings,
//! runtime-editable.
//!
//! The Plex token is a secret: the GET view exposes only a presence flag, never
//! the value, and the PUT follows the omit-keeps-stored merge
//! so saving an unrelated
//! field never blanks the stored token and an explicit `null` clears it. When a
//! URL is supplied it is shape-validated at the write boundary.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_common::settings_validation::{self, PLEX_URL_CREDENTIALS_FIX, PLEX_URL_LABEL};
use cider_storage::{PlexSettings, PlexSettingsUpdate, Storage};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::config_routes::render_probe_result;
use crate::config_routes::settings::{self, SecretUpdate, merge_secret, validate_plex_url};
use crate::config_routes::view::ProbeResult;
use crate::credential_probe::{CredentialProbe, ProbeError};
use crate::restart::RestartTrigger;
use crate::state::WebhookPolicy;

const ADDRESS_MISSING: &str = "Enter the Plex server address.";
const TOKEN_MISSING: &str = "Enter the Plex token.";
const PLEX_CREDENTIAL: &str = "Plex token";

/// The Plex settings as the UI reads them. The token is reduced to a presence
/// flag — it never appears in a response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PlexSettingsView {
    /// Base URL of the Plex server, or `None` when unconfigured.
    pub url: Option<String>,
    /// Whether a Plex token is stored.
    pub has_token: bool,
    /// Movies library section id.
    pub movies_section: Option<String>,
    /// TV-series library section id.
    pub series_section: Option<String>,
    /// Music library section id.
    pub music_section: Option<String>,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The cider library a Plex section's media belongs to — which section field
/// it can fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlexSectionKind {
    /// A movie library (`movies_section`).
    Movies,
    /// A TV library (`series_section`).
    Series,
    /// A music library (`music_section`).
    Music,
}

/// One library section on the Plex server, as the section pickers offer it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PlexSectionView {
    /// The section id a `*_section` field stores.
    pub key: String,
    /// The library's name on the Plex server.
    pub title: String,
    /// Which section field the library fits.
    pub kind: PlexSectionKind,
}

/// The `PUT /api/plex-settings` body.
///
/// `deny_unknown_fields` makes a stray key a 400. The token is a tri-state
/// secret (omitted keeps the stored token, `null` clears it, a value sets it);
/// the URL and section ids are plain nullable non-secret fields.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdatePlexSettingsRequest {
    /// Base URL, or `null` for unconfigured. Shape-validated when present.
    #[serde(default)]
    pub url: Option<String>,
    /// New token, `null` to clear, or omitted to keep the stored one.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub token: SecretUpdate,
    /// Movies section id, or `null` for unconfigured.
    #[serde(default)]
    pub movies_section: Option<String>,
    /// Series section id, or `null` for unconfigured.
    #[serde(default)]
    pub series_section: Option<String>,
    /// Music section id, or `null` for unconfigured.
    #[serde(default)]
    pub music_section: Option<String>,
}

fn to_view(settings: &PlexSettings) -> PlexSettingsView {
    PlexSettingsView {
        url: settings.url.clone(),
        has_token: settings.token.is_some(),
        movies_section: settings.movies_section.clone(),
        series_section: settings.series_section.clone(),
        music_section: settings.music_section.clone(),
        updated_at: settings.updated_at,
    }
}

/// Read the Plex settings. The token is exposed as a presence flag only.
#[utoipa::path(
    get, path = "/api/plex-settings", tag = "plex-settings",
    responses((status = 200, description = "The current Plex settings", body = PlexSettingsView)),
    security(("api_key" = []))
)]
pub async fn get_plex_settings(
    State(storage): State<Storage>,
) -> Result<Json<PlexSettingsView>, CiderError> {
    let settings = storage.plex_settings().get().await?;
    Ok(Json(to_view(&settings)))
}

async fn checked_update(
    storage: &Storage,
    policy: &WebhookPolicy,
    request: UpdatePlexSettingsRequest,
) -> Result<PlexSettingsUpdate, CiderError> {
    if let Some(url) = request.url.as_deref() {
        validate_plex_url(url, policy.allow_private())?;
        settings_validation::refuse_url_credentials(url, PLEX_URL_LABEL, PLEX_URL_CREDENTIALS_FIX)?;
    }
    let current = storage.plex_settings().get().await?;
    settings::guard_stored_secret_against_url_change(
        settings::CredentialRequest {
            url: request.url.as_deref(),
            rides_stored: request.token.rides_stored(),
        },
        settings::StoredCredential {
            url: current.url.as_deref(),
            present: current.token.is_some(),
        },
        PLEX_CREDENTIAL,
    )?;
    Ok(PlexSettingsUpdate {
        url: request.url,
        token: merge_secret(request.token, current.token),
        movies_section: request.movies_section,
        series_section: request.series_section,
        music_section: request.music_section,
    })
}

/// Overwrite the Plex settings, then restart cider to apply them. The token
/// follows the omit-keeps-stored merge; a supplied URL is shape-validated first.
///
/// With a URL and token configured, the token is checked against the server
/// first: a failed check is a `400`, and nothing is stored and cider does not
/// restart. A failed store is a `500` with no restart.
#[utoipa::path(
    put, path = "/api/plex-settings", tag = "plex-settings",
    request_body = UpdatePlexSettingsRequest,
    responses(
        (status = 200, description = "The stored settings", body = PlexSettingsView),
        (status = 400, description = "A field failed validation or the token failed to authenticate"),
    ),
    security(("api_key" = []))
)]
pub async fn update_plex_settings(
    State(storage): State<Storage>,
    State(probe): State<Arc<dyn CredentialProbe>>,
    State(restart): State<RestartTrigger>,
    State(policy): State<WebhookPolicy>,
    body: AppJson<UpdatePlexSettingsRequest>,
) -> Result<Json<PlexSettingsView>, CiderError> {
    let update = checked_update(&storage, &policy, body.into_inner()).await?;
    probe
        .probe_plex(&update)
        .await
        .map_err(|err| CiderError::BadRequest(err.message().to_owned()))?;
    let stored = storage
        .plex_settings()
        .put(&update, Timestamp::now().as_second())
        .await?;
    restart.request();
    Ok(Json(to_view(&stored)))
}

/// Validate the supplied Plex credential against the server WITHOUT persisting
/// or restarting.
///
/// The token follows the same omit-keeps-stored merge as the PUT. Mirrors the
/// indexer / download-client `/test` contract: the probe verdict is a `200`
/// body, not an HTTP error. With no address, or no token, after the merge,
/// the verdict is `unhealthy` and names what is missing.
#[utoipa::path(
    post, path = "/api/plex-settings/test", tag = "plex-settings",
    request_body = UpdatePlexSettingsRequest,
    responses(
        (status = 200, description = "The probe verdict", body = ProbeResult),
        (status = 400, description = "The request body or URL was malformed"),
    ),
    security(("api_key" = []))
)]
pub async fn test_plex_settings(
    State(storage): State<Storage>,
    State(probe): State<Arc<dyn CredentialProbe>>,
    State(policy): State<WebhookPolicy>,
    body: AppJson<UpdatePlexSettingsRequest>,
) -> Result<(StatusCode, Json<ProbeResult>), CiderError> {
    let update = checked_update(&storage, &policy, body.into_inner()).await?;
    let outcome = if update.url.is_none() {
        Err(ProbeError::new(ADDRESS_MISSING))
    } else if update.token.is_none() {
        Err(ProbeError::new(TOKEN_MISSING))
    } else {
        probe.probe_plex(&update).await
    };
    Ok(render_probe_result(outcome))
}

/// List the Plex server's movie, TV and music library sections with the
/// supplied credential, WITHOUT persisting or restarting, so the settings form
/// can offer each section field as a picker.
///
/// The request is validated and merged exactly as `/test` does it, including
/// the guard that refuses to ride the stored token to a changed URL.
#[utoipa::path(
    post, path = "/api/plex-settings/sections", tag = "plex-settings",
    request_body = UpdatePlexSettingsRequest,
    responses(
        (status = 200, description = "The server's library sections", body = [PlexSectionView]),
        (status = 400, description = "The request was malformed, or Plex could not be listed with the supplied URL and token"),
    ),
    security(("api_key" = []))
)]
pub async fn list_plex_sections(
    State(storage): State<Storage>,
    State(probe): State<Arc<dyn CredentialProbe>>,
    State(policy): State<WebhookPolicy>,
    body: AppJson<UpdatePlexSettingsRequest>,
) -> Result<Json<Vec<PlexSectionView>>, CiderError> {
    let update = checked_update(&storage, &policy, body.into_inner()).await?;
    probe
        .plex_sections(&update)
        .await
        .map(Json)
        .map_err(|err| CiderError::BadRequest(err.message().to_owned()))
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{Request, StatusCode, header};
    use cider_common::api::AppJson;
    use cider_common::error::CiderError;
    use cider_common::settings_validation::EgressPolicy;
    use cider_storage::Storage;
    use cider_storage::test_util::{TestStorage, storage};
    use std::sync::Arc;
    use tower::ServiceExt;

    use crate::config_routes::{self, PROBE_REFUSED, RefusingProbe};
    use crate::credential_probe::{CredentialProbe, NoopProbe};
    use crate::restart::RestartTrigger;
    use crate::router::test_harness::{
        assert_userinfo_refused, auth, authed_router, json, settings_req,
    };
    use crate::state::WebhookPolicy;

    use super::{UpdatePlexSettingsRequest, update_plex_settings};

    fn request() -> UpdatePlexSettingsRequest {
        UpdatePlexSettingsRequest {
            url: None,
            token: crate::config_routes::settings::SecretUpdate::Set("plex-token".to_owned()),
            movies_section: Some("1".to_owned()),
            series_section: None,
            music_section: None,
        }
    }

    async fn save(
        storage: &Storage,
        probe: Arc<dyn CredentialProbe>,
        restart: &RestartTrigger,
    ) -> Result<(), CiderError> {
        update_plex_settings(
            State(storage.clone()),
            State(probe),
            State(restart.clone()),
            State(WebhookPolicy::new(EgressPolicy::new(false))),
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
                .plex_settings()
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
                .plex_settings()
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

    // `POST /api/plex-settings/test` and `/sections` must not
    // ride the stored Plex token to a caller-changed URL — that would
    // exfiltrate the stored token to an attacker host. Changing the URL while
    // omitting the token is a 400 (rejected before any probe egress);
    // re-probing the unchanged persisted URL with the stored token stays the
    // legitimate path.
    #[tokio::test]
    async fn plex_probes_with_changed_url_omitted_token_are_rejected_before_egress() {
        let (app, key, storage, _dir) = authed_router().await;
        let (name, value) = auth(&key);
        storage
            .plex_settings()
            .put(
                &cider_storage::PlexSettingsUpdate {
                    url: Some("http://stored.example:32400".to_owned()),
                    token: Some("stored-secret-token".to_owned()),
                    movies_section: None,
                    series_section: None,
                    music_section: None,
                },
                1,
            )
            .await
            .expect("seed plex row");

        for uri in ["/api/plex-settings/test", "/api/plex-settings/sections"] {
            let changed = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .header(name.clone(), value.clone())
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"url":"http://attacker.example:32400"}"#))
                        .unwrap(),
                )
                .await
                .expect("response");
            assert_eq!(
                StatusCode::BAD_REQUEST,
                changed.status(),
                "{uri}: changed url + omitted token must 400, never probe the new host with the stored token",
            );

            let unchanged = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .header(name.clone(), value.clone())
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"url":"http://stored.example:32400"}"#))
                        .unwrap(),
                )
                .await
                .expect("response");
            assert_eq!(
                StatusCode::OK,
                unchanged.status(),
                "{uri}: re-probing the unchanged persisted url with the stored token is allowed",
            );
        }
        storage.close().await;
    }

    // PlexCard shows this 400 message verbatim, so its wording is a contract
    // the shared stored-secret guard must keep.
    #[tokio::test]
    async fn plex_url_change_without_a_token_says_supply_the_plex_token() {
        let (app, key, storage, _dir) = authed_router().await;
        storage
            .plex_settings()
            .put(
                &cider_storage::PlexSettingsUpdate {
                    url: Some("http://stored.example:32400".to_owned()),
                    token: Some("stored-secret-token".to_owned()),
                    movies_section: None,
                    series_section: None,
                    music_section: None,
                },
                1,
            )
            .await
            .expect("seed plex row");

        let (status, body) = settings_req(
            app,
            "PUT",
            "/api/plex-settings",
            &key,
            Some(r#"{"url":"http://changed.example:32400"}"#),
        )
        .await;

        assert_eq!(
            (
                StatusCode::BAD_REQUEST,
                serde_json::json!({
                    "code": "bad_request",
                    "message": "supply the Plex token when changing the URL",
                }),
            ),
            (status, json(&body)),
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_plex_url_change_answers_each_token_case() {
        let refused = || {
            (
                StatusCode::BAD_REQUEST,
                Some(serde_json::json!({
                    "code": "bad_request",
                    "message": "supply the Plex token when changing the URL",
                })),
            )
        };
        let accepted = || (StatusCode::OK, None);
        let stored = Some("stored-secret-token");
        let cases = [
            (
                "token omitted",
                stored,
                r#"{"url":"http://changed.example:32400"}"#,
                refused(),
            ),
            (
                "a blank token",
                stored,
                r#"{"url":"http://changed.example:32400","token":"  "}"#,
                refused(),
            ),
            (
                "a new token",
                stored,
                r#"{"url":"http://changed.example:32400","token":"new-token"}"#,
                accepted(),
            ),
            (
                "the token cleared",
                stored,
                r#"{"url":"http://changed.example:32400","token":null}"#,
                accepted(),
            ),
            (
                "no stored token",
                None,
                r#"{"url":"http://changed.example:32400"}"#,
                accepted(),
            ),
        ];
        for (case, token, body, expected) in cases {
            let (app, key, storage, _dir) = authed_router().await;
            storage
                .plex_settings()
                .put(
                    &cider_storage::PlexSettingsUpdate {
                        url: Some("http://stored.example:32400".to_owned()),
                        token: token.map(str::to_owned),
                        movies_section: None,
                        series_section: None,
                        music_section: None,
                    },
                    1,
                )
                .await
                .expect("seed plex row");
            let (status, text) =
                settings_req(app, "PUT", "/api/plex-settings", &key, Some(body)).await;
            let answer = (
                status,
                (status == StatusCode::BAD_REQUEST).then(|| json(&text)),
            );
            assert_eq!(expected, answer, "{case}: {text}");
            storage.close().await;
        }
    }

    #[tokio::test]
    async fn plex_sections_list_is_empty_under_noop_probe() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) =
            settings_req(app, "POST", "/api/plex-settings/sections", &key, Some("{}")).await;
        assert_eq!(StatusCode::OK, status);
        assert_eq!(serde_json::json!([]), json(&body));
        storage.close().await;
    }

    #[tokio::test]
    async fn plex_sections_reject_a_malformed_url_before_egress() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, _body) = settings_req(
            app,
            "POST",
            "/api/plex-settings/sections",
            &key,
            Some(r#"{"url":"not a url","token":"t"}"#),
        )
        .await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        storage.close().await;
    }

    #[tokio::test]
    async fn plex_settings_test_probe_is_healthy_under_noop_probe() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(
            app,
            "POST",
            "/api/plex-settings/test",
            &key,
            Some(r#"{"url":"http://plex.example.com:32400","token":"plex-secret"}"#),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        assert_eq!(serde_json::json!({"status": "healthy"}), json(&body));
        storage.close().await;
    }

    #[tokio::test]
    async fn plex_test_without_an_address_asks_for_one() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(
            app,
            "POST",
            "/api/plex-settings/test",
            &key,
            Some(r#"{"token":"plex-secret"}"#),
        )
        .await;
        assert_eq!(
            (
                StatusCode::OK,
                serde_json::json!({
                    "status": "unhealthy",
                    "detail": "Enter the Plex server address.",
                }),
            ),
            (status, json(&body)),
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn plex_test_without_a_token_asks_for_one() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(
            app,
            "POST",
            "/api/plex-settings/test",
            &key,
            Some(r#"{"url":"http://plex.example.com:32400"}"#),
        )
        .await;
        assert_eq!(
            (
                StatusCode::OK,
                serde_json::json!({
                    "status": "unhealthy",
                    "detail": "Enter the Plex token.",
                }),
            ),
            (status, json(&body)),
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn plex_settings_put_round_trips_and_hides_the_token() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(
            app.clone(),
            "PUT",
            "/api/plex-settings",
            &key,
            Some(r#"{"url":"http://plex.example.com:32400","token":"plex-secret","movies_section":"1","series_section":"2","music_section":"3"}"#),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        assert!(
            !body.contains("plex-secret"),
            "PUT leaked the token: {body}"
        );
        let v = json(&body);
        assert_eq!("http://plex.example.com:32400", v["url"]);
        assert_eq!(true, v["has_token"]);
        let (_s, get_body) = settings_req(app, "GET", "/api/plex-settings", &key, None).await;
        assert!(!get_body.contains("plex-secret"), "GET leaked the token");
        storage.close().await;
    }

    #[tokio::test]
    async fn plex_settings_omitting_token_keeps_it_and_null_clears_it() {
        let (app, key, storage, _dir) = authed_router().await;
        let _ = settings_req(
            app.clone(),
            "PUT",
            "/api/plex-settings",
            &key,
            Some(r#"{"url":"http://plex.example.com:32400","token":"plex-secret"}"#),
        )
        .await;
        let (_s, kept) = settings_req(
            app.clone(),
            "PUT",
            "/api/plex-settings",
            &key,
            Some(r#"{"url":"http://plex.example.com:32400"}"#),
        )
        .await;
        assert_eq!(true, json(&kept)["has_token"], "omitted token was blanked");
        let (_s, cleared) = settings_req(
            app,
            "PUT",
            "/api/plex-settings",
            &key,
            Some(r#"{"token":null}"#),
        )
        .await;
        assert_eq!(
            false,
            json(&cleared)["has_token"],
            "explicit null did not clear"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn plex_settings_invalid_url_is_400() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, _body) = settings_req(
            app,
            "PUT",
            "/api/plex-settings",
            &key,
            Some(r#"{"url":"not a url","token":"x"}"#),
        )
        .await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        storage.close().await;
    }

    #[tokio::test]
    async fn plex_settings_url_with_a_username_or_password_is_400() {
        assert_userinfo_refused(
            "plex url must not contain a username or password; \
             put the Plex token in the Plex token field instead",
            &[
                ("PUT", "/api/plex-settings"),
                ("POST", "/api/plex-settings/test"),
                ("POST", "/api/plex-settings/sections"),
            ],
            "token",
        )
        .await;
    }
}
