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
        genres_and_covers: false,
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
                genres_and_covers: false,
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
                genres_and_covers: false,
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
                    genres_and_covers: false,
                },
                1,
            )
            .await
            .expect("seed plex row");
        let (status, text) = settings_req(app, "PUT", "/api/plex-settings", &key, Some(body)).await;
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
async fn the_switch_for_genres_and_covers_is_off_until_a_save_names_it() {
    let (app, key, storage, _dir) = authed_router().await;
    let mut switched = Vec::new();
    for body in [None, Some(r#"{"genres_and_covers":true}"#), Some("{}")] {
        let verb = if body.is_some() { "PUT" } else { "GET" };
        let (status, answer) =
            settings_req(app.clone(), verb, "/api/plex-settings", &key, body).await;
        switched.push((status, json(&answer)["genres_and_covers"].clone()));
    }

    assert_eq!(
        [false, true, false]
            .map(|on| (StatusCode::OK, serde_json::Value::from(on)))
            .to_vec(),
        switched,
    );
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
