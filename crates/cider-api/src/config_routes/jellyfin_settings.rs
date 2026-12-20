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
use crate::restart::RestartTrigger;
use crate::state::WebhookPolicy;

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
    probe
        .probe_jellyfin(&update)
        .await
        .map_err(|err| CiderError::BadRequest(err.message().to_owned()))?;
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use axum::extract::State;
    use axum::http::StatusCode;
    use cider_common::api::AppJson;
    use cider_common::error::CiderError;
    use cider_common::settings_validation::EgressPolicy;
    use cider_storage::Storage;
    use cider_storage::test_util::{TestStorage, storage};
    use std::sync::Arc;

    use crate::config_routes::{self, PROBE_REFUSED, RefusingProbe};
    use crate::credential_probe::{CredentialProbe, NoopProbe};
    use crate::restart::RestartTrigger;
    use crate::router::test_harness::{assert_userinfo_refused, authed_router, json, settings_req};
    use crate::state::WebhookPolicy;

    use super::{UpdateJellyfinSettingsRequest, update_jellyfin_settings};

    fn request() -> UpdateJellyfinSettingsRequest {
        UpdateJellyfinSettingsRequest {
            url: None,
            api_key: crate::config_routes::settings::SecretUpdate::Set("jellyfin-key".to_owned()),
        }
    }

    async fn save(
        storage: &Storage,
        probe: Arc<dyn CredentialProbe>,
        restart: &RestartTrigger,
    ) -> Result<(), CiderError> {
        update_jellyfin_settings(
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
                .jellyfin_settings()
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
                .jellyfin_settings()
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

    async fn seed_jellyfin_row(storage: &Storage) {
        storage
            .jellyfin_settings()
            .put(
                &cider_storage::JellyfinSettingsUpdate {
                    url: Some("http://stored.example:8096".to_owned()),
                    api_key: Some("stored-secret-key".to_owned()),
                },
                1,
            )
            .await
            .expect("seed jellyfin row");
    }

    #[tokio::test]
    async fn jellyfin_settings_put_round_trips_and_hides_the_api_key() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(
            app.clone(),
            "PUT",
            "/api/jellyfin-settings",
            &key,
            Some(r#"{"url":"http://jellyfin.example.com:8096","api_key":"jellyfin-secret"}"#),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        assert!(
            !body.contains("jellyfin-secret"),
            "PUT leaked the key: {body}"
        );
        let v = json(&body);
        assert_eq!("http://jellyfin.example.com:8096", v["url"]);
        assert_eq!(true, v["has_api_key"]);
        assert!(v["updated_at"].is_i64(), "the write is stamped: {body}");
        let (status, get_body) =
            settings_req(app, "GET", "/api/jellyfin-settings", &key, None).await;
        assert_eq!(StatusCode::OK, status);
        assert!(!get_body.contains("jellyfin-secret"), "GET leaked the key");
        assert_eq!(v, json(&get_body), "GET reads back what PUT stored");
        storage.close().await;
    }

    #[tokio::test]
    async fn jellyfin_settings_omitting_the_api_key_keeps_it_and_null_clears_it() {
        let (app, key, storage, _dir) = authed_router().await;
        let _ = settings_req(
            app.clone(),
            "PUT",
            "/api/jellyfin-settings",
            &key,
            Some(r#"{"url":"http://jellyfin.example.com:8096","api_key":"jellyfin-secret"}"#),
        )
        .await;
        let (_s, kept) = settings_req(
            app.clone(),
            "PUT",
            "/api/jellyfin-settings",
            &key,
            Some(r#"{"url":"http://jellyfin.example.com:8096"}"#),
        )
        .await;
        assert_eq!(true, json(&kept)["has_api_key"], "omitted key was blanked");
        let (_s, blank) = settings_req(
            app.clone(),
            "PUT",
            "/api/jellyfin-settings",
            &key,
            Some(r#"{"url":"http://jellyfin.example.com:8096","api_key":""}"#),
        )
        .await;
        assert_eq!(true, json(&blank)["has_api_key"], "blank key was stored");
        let (_s, cleared) = settings_req(
            app,
            "PUT",
            "/api/jellyfin-settings",
            &key,
            Some(r#"{"api_key":null}"#),
        )
        .await;
        assert_eq!(
            false,
            json(&cleared)["has_api_key"],
            "explicit null did not clear"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn jellyfin_settings_invalid_url_is_400() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, _body) = settings_req(
            app,
            "PUT",
            "/api/jellyfin-settings",
            &key,
            Some(r#"{"url":"not a url","api_key":"k"}"#),
        )
        .await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        storage.close().await;
    }

    #[tokio::test]
    async fn jellyfin_settings_link_local_url_is_400() {
        let (app, key, storage, _dir) = authed_router().await;
        for uri in ["/api/jellyfin-settings", "/api/jellyfin-settings/test"] {
            let method = if uri.ends_with("/test") {
                "POST"
            } else {
                "PUT"
            };
            let (status, body) = settings_req(
                app.clone(),
                method,
                uri,
                &key,
                Some(r#"{"url":"http://169.254.169.254:8096","api_key":"k"}"#),
            )
            .await;
            assert_eq!(
                StatusCode::BAD_REQUEST,
                status,
                "{uri} must refuse a link-local URL: {body}"
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn jellyfin_settings_url_with_a_username_or_password_is_400() {
        assert_userinfo_refused(
            "jellyfin url must not contain a username or password; \
             put the Jellyfin API key in the Jellyfin API key field instead",
            &[
                ("PUT", "/api/jellyfin-settings"),
                ("POST", "/api/jellyfin-settings/test"),
            ],
            "api_key",
        )
        .await;
    }

    #[tokio::test]
    async fn jellyfin_settings_reject_unknown_fields() {
        let (app, key, storage, _dir) = authed_router().await;
        for (method, uri) in [
            ("PUT", "/api/jellyfin-settings"),
            ("POST", "/api/jellyfin-settings/test"),
        ] {
            let (status, _body) = settings_req(
                app.clone(),
                method,
                uri,
                &key,
                Some(r#"{"url":"http://jellyfin.example.com:8096","token":"k"}"#),
            )
            .await;
            assert_eq!(
                StatusCode::BAD_REQUEST,
                status,
                "{method} {uri} must refuse an unknown field"
            );
        }
        storage.close().await;
    }

    // A key goes into Jellyfin's quoted `Token="<key>"` auth-param, so a key
    // that would break out of it is refused at the write boundary with a
    // plain sentence that never quotes the key.
    #[tokio::test]
    async fn jellyfin_settings_reject_a_key_the_auth_header_cannot_carry() {
        let (app, key, storage, _dir) = authed_router().await;
        for bad in [
            r#"a\"b"#,
            r"a\\b",
            "a,b",
            "a b",
            r"a\tb",
            r"a\u0001b",
            "caf\u{e9}",
        ] {
            for (method, uri) in [
                ("PUT", "/api/jellyfin-settings"),
                ("POST", "/api/jellyfin-settings/test"),
            ] {
                let (status, body) = settings_req(
                    app.clone(),
                    method,
                    uri,
                    &key,
                    Some(&format!(
                        r#"{{"url":"http://jellyfin.example.com:8096","api_key":"{bad}"}}"#
                    )),
                )
                .await;
                assert_eq!(
                    (
                        StatusCode::BAD_REQUEST,
                        cider_common::settings_validation::JELLYFIN_API_KEY_SHAPE.to_owned(),
                    ),
                    (
                        status,
                        json(&body)["message"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned()
                    ),
                    "{method} {uri} with {bad}",
                );
            }
        }
        let (_s, view) = settings_req(app, "GET", "/api/jellyfin-settings", &key, None).await;
        assert_eq!(false, json(&view)["has_api_key"], "nothing was stored");
        storage.close().await;
    }

    // `/test` and `PUT` must not ride the stored
    // key to a caller-changed URL. Re-probing the unchanged stored URL with
    // the stored key stays allowed.
    #[tokio::test]
    async fn jellyfin_test_with_a_changed_url_and_omitted_key_is_rejected_before_egress() {
        let (app, key, storage, _dir) = authed_router().await;
        seed_jellyfin_row(&storage).await;
        for (method, uri) in [
            ("POST", "/api/jellyfin-settings/test"),
            ("PUT", "/api/jellyfin-settings"),
        ] {
            let (changed, _body) = settings_req(
                app.clone(),
                method,
                uri,
                &key,
                Some(r#"{"url":"http://attacker.example:8096"}"#),
            )
            .await;
            assert_eq!(
                StatusCode::BAD_REQUEST,
                changed,
                "{method} {uri}: changed url + omitted key must 400",
            );
            let (unchanged, _body) = settings_req(
                app.clone(),
                method,
                uri,
                &key,
                Some(r#"{"url":"http://stored.example:8096"}"#),
            )
            .await;
            assert_eq!(
                StatusCode::OK,
                unchanged,
                "{method} {uri}: the unchanged stored url with the stored key is allowed",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn jellyfin_url_change_without_a_key_says_supply_the_jellyfin_api_key() {
        let (app, key, storage, _dir) = authed_router().await;
        seed_jellyfin_row(&storage).await;
        let (status, body) = settings_req(
            app,
            "PUT",
            "/api/jellyfin-settings",
            &key,
            Some(r#"{"url":"http://changed.example:8096","api_key":"  "}"#),
        )
        .await;
        assert_eq!(
            (
                StatusCode::BAD_REQUEST,
                serde_json::json!({
                    "code": "bad_request",
                    "message": "supply the Jellyfin API key when changing the URL",
                }),
            ),
            (status, json(&body)),
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_jellyfin_url_change_answers_each_key_case() {
        let refused = || {
            (
                StatusCode::BAD_REQUEST,
                Some(serde_json::json!({
                    "code": "bad_request",
                    "message": "supply the Jellyfin API key when changing the URL",
                })),
            )
        };
        let accepted = || (StatusCode::OK, None);
        let stored = Some("stored-secret-key");
        let cases = [
            (
                "key omitted",
                stored,
                r#"{"url":"http://changed.example:8096"}"#,
                refused(),
            ),
            (
                "a blank key",
                stored,
                r#"{"url":"http://changed.example:8096","api_key":"  "}"#,
                refused(),
            ),
            (
                "a new key",
                stored,
                r#"{"url":"http://changed.example:8096","api_key":"new-key"}"#,
                accepted(),
            ),
            (
                "the key cleared",
                stored,
                r#"{"url":"http://changed.example:8096","api_key":null}"#,
                accepted(),
            ),
            (
                "no stored key",
                None,
                r#"{"url":"http://changed.example:8096"}"#,
                accepted(),
            ),
        ];
        for (case, api_key, body, expected) in cases {
            let (app, key, storage, _dir) = authed_router().await;
            storage
                .jellyfin_settings()
                .put(
                    &cider_storage::JellyfinSettingsUpdate {
                        url: Some("http://stored.example:8096".to_owned()),
                        api_key: api_key.map(str::to_owned),
                    },
                    1,
                )
                .await
                .expect("seed jellyfin row");
            let (status, text) =
                settings_req(app, "PUT", "/api/jellyfin-settings", &key, Some(body)).await;
            let answer = (
                status,
                (status == StatusCode::BAD_REQUEST).then(|| json(&text)),
            );
            assert_eq!(expected, answer, "{case}: {text}");
            storage.close().await;
        }
    }

    #[tokio::test]
    async fn jellyfin_test_probe_is_healthy_under_noop_probe() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(
            app,
            "POST",
            "/api/jellyfin-settings/test",
            &key,
            Some(r#"{"url":"http://jellyfin.example.com:8096","api_key":"jellyfin-secret"}"#),
        )
        .await;
        assert_eq!(StatusCode::OK, status);
        assert_eq!(serde_json::json!({"status": "healthy"}), json(&body));
        storage.close().await;
    }

    // A Test with nothing to probe never reads healthy: it names what is
    // missing.
    #[tokio::test]
    async fn jellyfin_test_without_an_address_asks_for_one() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(
            app,
            "POST",
            "/api/jellyfin-settings/test",
            &key,
            Some(r#"{"api_key":"jellyfin-secret"}"#),
        )
        .await;
        assert_eq!(
            (
                StatusCode::OK,
                serde_json::json!({
                    "status": "unhealthy",
                    "detail": "Enter the Jellyfin server address.",
                }),
            ),
            (status, json(&body)),
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn jellyfin_test_without_a_key_asks_for_one() {
        let (app, key, storage, _dir) = authed_router().await;
        let (status, body) = settings_req(
            app,
            "POST",
            "/api/jellyfin-settings/test",
            &key,
            Some(r#"{"url":"http://jellyfin.example.com:8096"}"#),
        )
        .await;
        assert_eq!(
            (
                StatusCode::OK,
                serde_json::json!({
                    "status": "unhealthy",
                    "detail": "Enter the Jellyfin API key.",
                }),
            ),
            (status, json(&body)),
        );
        storage.close().await;
    }
}
