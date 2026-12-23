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
    let (status, get_body) = settings_req(app, "GET", "/api/jellyfin-settings", &key, None).await;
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
