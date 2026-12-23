#![allow(clippy::expect_used, clippy::panic)]
use super::{
    AuthInput, AuthUpdate, CreateDownloadClientRequest, CreateIndexerRequest, HealthView,
    IndexerStats, IndexerView, ProbeDownloadClientRequest, ProbeIndexerRequest, ProbeStatusView,
    UpdateDownloadClientRequest, UpdateIndexerRequest,
};
use cider_core::{AuthKind, Health, IndexerAuth, IndexerTimeout, TrackerKind};
use cider_storage::IndexerRecord;
use cider_storage::test_util;
use serde_json::{Error as JsonError, Value};

fn stored_view(record: IndexerRecord) -> IndexerView {
    IndexerView::new(record, IndexerStats::default())
}

fn record_with(auth: IndexerAuth) -> IndexerRecord {
    IndexerRecord {
        id: 7,
        name: "primary".to_owned(),
        kind: TrackerKind::Newznab,
        url: "https://indexer.example".to_owned(),
        auth,
        categories: test_util::categories(&[2040]),
        enabled: true,
        priority: 0,
        timeout_secs: None,
        created_at: 1,
        last_health_check_at: None,
        sit_out: None,
    }
}

// Pins the timeout ceiling to the value the three utoipa annotations
// hardcode — `#[schema(minimum = 1, maximum = 25)]` on
// `IndexerView.timeout_secs`, `CreateIndexerRequest.timeout_secs`, and
// `UpdateIndexerRequest.timeout_secs` (attribute literals cannot reference
// a const). Changing `IndexerTimeout::MAX` without updating those schemas
// fails here instead of silently drifting the spec.
#[test]
fn schema_maximum_matches_the_shared_timeout_ceiling() {
    assert_eq!(25, IndexerTimeout::MAX.secs());
}

#[test]
fn view_serves_the_stored_timeout_in_seconds() {
    let mut record = record_with(IndexerAuth::None);
    record.timeout_secs = IndexerTimeout::new(12).ok();
    assert_eq!(Some(12), stored_view(record).timeout_secs);
}

#[test]
fn auth_input_none_maps_to_domain_none() {
    assert_eq!(IndexerAuth::None, AuthInput::None.into_domain());
}

#[test]
fn auth_input_api_key_maps_to_domain() {
    let domain = AuthInput::ApiKey {
        key: "abc".to_owned(),
    }
    .into_domain();
    assert_eq!(AuthKind::ApiKey, domain.kind());
    let IndexerAuth::ApiKey(cred) = domain else {
        panic!("expected ApiKey, got {domain:?}");
    };
    assert_eq!("abc", cred.key());
}

#[test]
fn auth_input_session_cookie_maps_to_domain() {
    let domain = AuthInput::SessionCookie {
        cookie: "session=1".to_owned(),
    }
    .into_domain();
    assert_eq!(AuthKind::SessionCookie, domain.kind());
    let IndexerAuth::SessionCookie(cred) = domain else {
        panic!("expected SessionCookie, got {domain:?}");
    };
    assert_eq!("session=1", cred.cookie());
}

#[test]
fn auth_input_form_login_maps_to_domain() {
    let domain = AuthInput::FormLogin {
        username: "alice".to_owned(),
        password: "hunter2".to_owned(),
    }
    .into_domain();
    assert_eq!(AuthKind::FormLogin, domain.kind());
    let IndexerAuth::FormLogin(cred) = domain else {
        panic!("expected FormLogin, got {domain:?}");
    };
    assert_eq!("alice", cred.username());
    assert_eq!("hunter2", cred.password());
}

#[test]
fn auth_input_captcha_gated_cookie_maps_to_domain() {
    let domain = AuthInput::CaptchaGatedCookie {
        cookie: "cap=xyz".to_owned(),
    }
    .into_domain();
    assert_eq!(AuthKind::CaptchaGatedCookie, domain.kind());
    let IndexerAuth::CaptchaGatedCookie(cred) = domain else {
        panic!("expected CaptchaGatedCookie, got {domain:?}");
    };
    assert_eq!("cap=xyz", cred.cookie());
}

#[test]
fn create_request_deserialises_tagged_auth_into_its_domain_credential() {
    let body = r#"{
            "name": "primary",
            "kind": "newznab",
            "url": "https://indexer.example",
            "auth": { "kind": "api_key", "key": "topsecret" },
            "enabled": true,
            "priority": 0
        }"#;
    let request: CreateIndexerRequest = serde_json::from_str(body).expect("deserialize");
    let IndexerAuth::ApiKey(cred) = request.auth.into_domain() else {
        panic!("expected ApiKey auth");
    };
    assert_eq!("topsecret", cred.key());
}

#[test]
fn update_request_absent_auth_keeps_stored_auth() {
    let request = UpdateIndexerRequest {
        name: Some("renamed".to_owned()),
        ..UpdateIndexerRequest::default()
    };
    let update = request.into_update(None, None);
    assert_eq!(None, update.auth);
}

#[test]
fn update_request_present_auth_replaces_it() {
    let request = UpdateIndexerRequest {
        auth: Some(AuthUpdate::SessionCookie {
            cookie: "c".to_owned(),
        }),
        ..UpdateIndexerRequest::default()
    };
    let update = request.into_update(None, None);
    assert_eq!(
        Some(AuthKind::SessionCookie),
        update.auth.as_ref().map(IndexerAuth::kind),
    );
    assert_eq!(None, update.form_login_merge);
}

#[test]
fn update_request_form_login_maps_to_per_field_merge() {
    // Only the password is supplied → merge carries password, omits username.
    let request = UpdateIndexerRequest {
        auth: Some(AuthUpdate::FormLogin {
            username: None,
            password: Some("new-pw".to_owned()),
        }),
        ..UpdateIndexerRequest::default()
    };
    let update = request.into_update(None, None);
    assert_eq!(None, update.auth, "form_login is a merge, not a replace");
    let merge = update.form_login_merge.expect("form_login_merge present");
    assert_eq!(None, merge.username);
    assert_eq!(Some("new-pw".to_owned()), merge.password);
}

#[test]
fn update_request_form_login_blank_field_is_omitted() {
    // A blank (whitespace-only) field is treated as absent server-side.
    let request = UpdateIndexerRequest {
        auth: Some(AuthUpdate::FormLogin {
            username: Some("   ".to_owned()),
            password: Some("pw".to_owned()),
        }),
        ..UpdateIndexerRequest::default()
    };
    let update = request.into_update(None, None);
    let merge = update.form_login_merge.expect("form_login_merge present");
    assert_eq!(None, merge.username, "blank username is omitted");
    assert_eq!(Some("pw".to_owned()), merge.password);
}

#[test]
fn view_exposes_kind_and_presence_flag() {
    let view = stored_view(record_with(IndexerAuth::ApiKey(
        cider_core::ApiKeyCredential::new("k".to_owned()),
    )));
    assert_eq!("api_key", view.auth_kind);
    assert!(view.has_secret);

    let none_view = stored_view(record_with(IndexerAuth::None));
    assert_eq!("none", none_view.auth_kind);
    assert!(!none_view.has_secret);
}

#[test]
fn view_response_never_serialises_a_secret() {
    let secret = "super-secret-cookie-value";
    let view = stored_view(record_with(IndexerAuth::SessionCookie(
        cider_core::SessionCookieCredential::new(secret.to_owned()),
    )));
    let json = serde_json::to_string(&view).expect("serialize");
    assert!(
        !json.contains(secret),
        "IndexerView leaked a secret in its response: {json}",
    );
    assert!(json.contains("session_cookie"), "kind should be present");
    assert!(
        json.contains("has_secret"),
        "presence flag should be present"
    );
}

#[test]
fn auth_input_debug_redacts_every_secret() {
    let secret = || "topsecret".to_owned();
    let rendered = [
        AuthInput::None,
        AuthInput::ApiKey { key: secret() },
        AuthInput::SessionCookie { cookie: secret() },
        AuthInput::FormLogin {
            username: "alice".to_owned(),
            password: secret(),
        },
        AuthInput::CaptchaGatedCookie { cookie: secret() },
    ]
    .map(|auth| format!("{auth:?}"));
    assert_eq!(
        [
            "None",
            r#"ApiKey { key: "<redacted>" }"#,
            r#"SessionCookie { cookie: "<redacted>" }"#,
            r#"FormLogin { username: "alice", password: "<redacted>" }"#,
            r#"CaptchaGatedCookie { cookie: "<redacted>" }"#,
        ],
        rendered.each_ref().map(String::as_str),
    );
}

#[test]
fn auth_update_debug_redacts_every_secret() {
    let secret = || "topsecret".to_owned();
    let rendered = [
        AuthUpdate::None,
        AuthUpdate::ApiKey { key: secret() },
        AuthUpdate::SessionCookie { cookie: secret() },
        AuthUpdate::FormLogin {
            username: None,
            password: Some(secret()),
        },
        AuthUpdate::FormLogin {
            username: Some("alice".to_owned()),
            password: None,
        },
        AuthUpdate::CaptchaGatedCookie { cookie: secret() },
    ]
    .map(|auth| format!("{auth:?}"));
    assert_eq!(
        [
            "None",
            r#"ApiKey { key: "<redacted>" }"#,
            r#"SessionCookie { cookie: "<redacted>" }"#,
            r#"FormLogin { username: None, password: Some("<redacted>") }"#,
            r#"FormLogin { username: Some("alice"), password: None }"#,
            r#"CaptchaGatedCookie { cookie: "<redacted>" }"#,
        ],
        rendered.each_ref().map(String::as_str),
    );
}

#[test]
fn create_download_client_request_debug_redacts_the_password() {
    let request: CreateDownloadClientRequest = serde_json::from_value(serde_json::json!({
        "name": "qbit",
        "kind": "qbittorrent",
        "url": "http://127.0.0.1:8080",
        "auth_kind": "password",
        "username": "alice",
        "password": "topsecret",
        "enabled": true,
    }))
    .expect("a create body parses");
    assert_eq!(
        r#"CreateDownloadClientRequest { name: "qbit", kind: "qbittorrent", url: "http://127.0.0.1:8080", auth_kind: "password", username: Some("alice"), password: Some("<redacted>"), downloads_dir: None, path_mappings: [], enabled: true }"#,
        format!("{request:?}"),
    );
}

#[test]
fn update_download_client_request_debug_redacts_the_password() {
    let request = UpdateDownloadClientRequest {
        username: Some("alice".to_owned()),
        password: Some("topsecret".to_owned()),
        ..UpdateDownloadClientRequest::default()
    };
    assert_eq!(
        r#"UpdateDownloadClientRequest { name: None, url: None, auth_kind: None, username: Some("alice"), password: Some("<redacted>"), path_mappings: None, downloads_dir: None, enabled: None }"#,
        format!("{request:?}"),
    );
}

#[test]
fn probe_indexer_request_debug_redacts_the_secret_in_either_mode() {
    let new = serde_json::json!({ "mode": "new", "indexer": {
        "name": "primary",
        "kind": "newznab",
        "url": "https://indexer.example",
        "auth": { "kind": "api_key", "key": "topsecret" },
        "enabled": true,
        "priority": 1,
    }});
    let existing = serde_json::json!({ "mode": "existing", "id": 4, "changes": {
        "auth": { "kind": "api_key", "key": "topsecret" },
    }});
    for body in [new, existing] {
        let request: ProbeIndexerRequest =
            serde_json::from_value(body).expect("a probe body parses");
        let rendered = format!("{request:?}");
        assert!(
            rendered.contains(r#"ApiKey { key: "<redacted>" }"#),
            "the key must print redacted: {rendered}",
        );
    }
}

#[test]
fn probe_download_client_request_debug_redacts_the_password_in_either_mode() {
    let new = serde_json::json!({ "mode": "new", "download_client": {
        "name": "qbit",
        "kind": "qbittorrent",
        "url": "http://127.0.0.1:8080",
        "auth_kind": "password",
        "password": "topsecret",
        "enabled": true,
    }});
    let existing = serde_json::json!({ "mode": "existing", "id": 4, "changes": {
        "password": "topsecret",
    }});
    for body in [new, existing] {
        let request: ProbeDownloadClientRequest =
            serde_json::from_value(body).expect("a probe body parses");
        let rendered = format!("{request:?}");
        assert!(
            rendered.contains(r#"password: Some("<redacted>")"#),
            "the password must print redacted: {rendered}",
        );
    }
}

// Without `deny_unknown_fields` a caller still setting it would get a 201 / 200 and no signal the value went nowhere.
#[test]
fn download_client_bodies_reject_the_retired_category_field() {
    let create = serde_json::json!({
        "name": "qbit",
        "kind": "qbittorrent",
        "url": "http://127.0.0.1:8080",
        "auth_kind": "subnet",
        "category": "tv-sonarr",
    });
    let err = serde_json::from_value::<CreateDownloadClientRequest>(create)
        .expect_err("create must reject an unknown category key");
    assert!(
        err.to_string().contains("category"),
        "the rejection must name the offending field, got: {err}",
    );

    let err = serde_json::from_value::<UpdateDownloadClientRequest>(
        serde_json::json!({ "category": "tv-sonarr" }),
    )
    .expect_err("update must reject an unknown category key");
    assert!(
        err.to_string().contains("category"),
        "the rejection must name the offending field, got: {err}",
    );
}

#[test]
fn probe_bodies_reject_a_key_from_the_other_mode() {
    let indexer = serde_json::json!({
        "name": "primary",
        "kind": "newznab",
        "url": "https://indexer.example",
        "auth": { "kind": "api_key", "key": "k" },
        "categories": ["2040"],
        "enabled": true,
        "priority": 1,
    });
    let client = serde_json::json!({
        "name": "qbit",
        "kind": "qbittorrent",
        "url": "http://127.0.0.1:8080",
        "auth_kind": "subnet",
        "enabled": true,
    });
    serde_json::from_value::<ProbeIndexerRequest>(
        serde_json::json!({ "mode": "new", "indexer": indexer }),
    )
    .expect("a new-mode indexer body parses");
    serde_json::from_value::<ProbeDownloadClientRequest>(
        serde_json::json!({ "mode": "new", "download_client": client }),
    )
    .expect("a new-mode download-client body parses");

    let err = serde_json::from_value::<ProbeIndexerRequest>(
        serde_json::json!({ "mode": "new", "indexer": indexer, "id": 4 }),
    )
    .expect_err("an indexer probe must reject a stray id");
    assert!(
        err.to_string().contains("unknown field `id`"),
        "the rejection must name the stray id, got: {err}",
    );
    let err = serde_json::from_value::<ProbeDownloadClientRequest>(
        serde_json::json!({ "mode": "new", "download_client": client, "id": 4 }),
    )
    .expect_err("a download-client probe must reject a stray id");
    assert!(
        err.to_string().contains("unknown field `id`"),
        "the rejection must name the stray id, got: {err}",
    );
}

#[test]
fn each_verdict_is_served_as_its_stored_word_and_a_probe_s_own_as_theirs() {
    let (healthy, unhealthy) = (Health::Healthy, Health::Unhealthy);
    let served = |view: Result<Value, JsonError>| view.expect("serialises");

    assert_eq!(
        vec![
            serde_json::json!(healthy.as_str()),
            serde_json::json!(unhealthy.as_str()),
            serde_json::json!(healthy.as_str()),
            serde_json::json!(unhealthy.as_str()),
            serde_json::json!("rate_limited"),
            serde_json::json!("local_network_refused"),
        ],
        vec![
            served(serde_json::to_value(HealthView::from(healthy))),
            served(serde_json::to_value(HealthView::from(unhealthy))),
            served(serde_json::to_value(ProbeStatusView::Healthy)),
            served(serde_json::to_value(ProbeStatusView::Unhealthy)),
            served(serde_json::to_value(ProbeStatusView::RateLimited)),
            served(serde_json::to_value(ProbeStatusView::LocalNetworkRefused)),
        ],
        "a served health and a probe's status spell each verdict as storage does"
    );
}
