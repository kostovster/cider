use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use cider_common::api::AppJson;
use cider_common::settings_validation::{EgressPolicy, MODELS_API_KEY_SHAPE};
use cider_storage::test_util::{TestStorage, storage};
use serde_json::{Value, json};

use crate::config_routes::{PROBE_REFUSED, RefusingProbe};
use crate::router::test_harness::{USERINFO_URLS, authed_router, json as parsed, settings_req};
use crate::state::WebhookPolicy;
use crate::subtitles_live::SubtitleLanguageView;

use super::{SubtitleSample, SubtitleTestResult, test_subtitle_settings};

const ROUTES: [(&str, &str); 2] = [
    ("PUT", "/api/subtitle-settings"),
    ("POST", "/api/subtitle-settings/test"),
];

fn body() -> Value {
    json!({
        "make_subtitles": true,
        "languages": ["es", "bg"],
        "url": "https://models.example.com/v1",
        "translating_model": "translategemma-27b",
        "listening_model": null,
    })
}

fn body_with(field: &str, value: Value) -> Value {
    let mut body = body();
    body[field] = value;
    body
}

#[tokio::test]
async fn a_test_the_models_fail_reads_unhealthy_with_its_sentence_and_stores_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let Json(result) = test_subtitle_settings(
        State(storage.clone()),
        State(Arc::new(RefusingProbe)),
        State(WebhookPolicy::new(EgressPolicy::new(false))),
        AppJson::new(serde_json::from_value(body()).expect("the body reads")),
    )
    .await
    .expect("a failed Test is a verdict, not an error");

    assert_eq!(
        json!({ "status": "unhealthy", "detail": PROBE_REFUSED, "sentences": [] }),
        serde_json::to_value(&result).expect("the verdict serialises"),
    );
    assert_eq!(
        None,
        storage
            .subtitle_settings()
            .get()
            .await
            .expect("read the row")
            .updated_at,
        "a Test stores nothing",
    );
    storage.close().await;
}

#[test]
fn a_test_that_passed_serves_the_sentence_of_each_language() {
    let result = SubtitleTestResult::from(Ok(vec![SubtitleSample {
        language: SubtitleLanguageView::Es,
        text: "¿Me echaste de menos?".to_owned(),
    }]));

    assert_eq!(
        json!({
            "status": "healthy",
            "detail": null,
            "sentences": [{ "language": "es", "text": "¿Me echaste de menos?" }],
        }),
        serde_json::to_value(&result).expect("the verdict serialises"),
    );
}

#[tokio::test]
async fn a_body_without_a_required_field_or_with_a_stray_one_is_refused() {
    let (app, key, storage, _dir) = authed_router().await;
    let without = |field: &str| {
        let mut body = body();
        body.as_object_mut()
            .expect("the body is an object")
            .remove(field);
        body
    };
    for wrong in [
        without("make_subtitles"),
        without("languages"),
        without("url"),
        without("translating_model"),
        without("listening_model"),
        body_with("languages", json!(["fr"])),
        body_with("model", json!("translategemma-27b")),
    ] {
        for (method, uri) in ROUTES {
            let (status, answer) =
                settings_req(app.clone(), method, uri, &key, Some(&wrong.to_string())).await;
            assert_eq!(
                StatusCode::BAD_REQUEST,
                status,
                "{method} {uri} must refuse {wrong}: {answer}",
            );
        }
    }
    storage.close().await;
}

#[tokio::test]
async fn an_address_with_a_username_or_password_is_refused() {
    let (app, key, storage, _dir) = authed_router().await;
    for url in USERINFO_URLS {
        for (method, uri) in ROUTES {
            let (status, answer) = settings_req(
                app.clone(),
                method,
                uri,
                &key,
                Some(&body_with("url", json!(url)).to_string()),
            )
            .await;
            assert_eq!(
                (
                    StatusCode::BAD_REQUEST,
                    json!(
                        "models url must not contain a username or password; put the models' \
                         API key in the API key field instead"
                    ),
                ),
                (status, parsed(&answer)["message"].clone()),
                "{method} {uri} with {url}",
            );
        }
    }
    storage.close().await;
}

#[tokio::test]
async fn a_key_no_header_carries_is_refused_and_not_quoted() {
    let (app, key, storage, _dir) = authed_router().await;
    for bad in ["a b", "a\tb", "a\n", "a\u{1}b", "caf\u{e9}"] {
        for (method, uri) in ROUTES {
            let (status, answer) = settings_req(
                app.clone(),
                method,
                uri,
                &key,
                Some(&body_with("api_key", json!(bad)).to_string()),
            )
            .await;
            assert_eq!(
                (StatusCode::BAD_REQUEST, json!(MODELS_API_KEY_SHAPE)),
                (status, parsed(&answer)["message"].clone()),
                "{method} {uri} with {bad:?}",
            );
        }
    }
    storage.close().await;
}
