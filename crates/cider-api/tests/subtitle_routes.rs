//! `/api/subtitle-settings` and `/api/subtitles` route tests.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use axum::http::StatusCode;
use cider_api::test_util::AdminApi;
use cider_api::{
    LibraryMediaView, RestartTrigger, RouterDeps, SubtitleStageView, SubtitlesLive, SubtitlesNow,
};
use futures_util::FutureExt as _;
use jiff::Timestamp;
use serde_json::{Value, json};

const SETTINGS: &str = "/api/subtitle-settings";
const TEST: &str = "/api/subtitle-settings/test";
const SUBTITLES: &str = "/api/subtitles";
const KEY: &str = "models-secret";

struct Harness {
    api: AdminApi,
    live: SubtitlesLive,
    restart: RestartTrigger,
}

async fn serve() -> Harness {
    let live = SubtitlesLive::default();
    let restart = RestartTrigger::new();
    let api = AdminApi::over(|storage| RouterDeps {
        subtitles_live: live.clone(),
        restart: restart.clone(),
        ..RouterDeps::for_tests(storage)
    })
    .await;
    Harness { api, live, restart }
}

impl Harness {
    async fn stored_key(&self) -> Option<String> {
        self.api
            .storage
            .subtitle_settings()
            .get()
            .await
            .expect("read the settings")
            .choices
            .api_key
    }

    async fn save(&self, body: Value) -> (StatusCode, Value) {
        self.api.request("PUT", SETTINGS, Some(body)).await
    }
}

fn whole() -> Value {
    json!({
        "make_subtitles": true,
        "languages": ["bg", "es", "es"],
        "url": " https://models.example.com/v1 ",
        "api_key": KEY,
        "translating_model": " translategemma-27b ",
        "listening_model": "whisper-large-v3",
    })
}

fn whole_with(changes: &[(&str, Value)]) -> Value {
    let mut body = whole();
    for (field, value) in changes {
        body[*field] = value.clone();
    }
    body
}

fn keeping_the_key(changes: &[(&str, Value)]) -> Value {
    let mut body = whole_with(changes);
    body.as_object_mut()
        .expect("the body is an object")
        .remove("api_key");
    body
}

#[tokio::test]
async fn a_save_keeps_the_key_it_does_not_name() {
    let h = serve().await;
    h.save(whole()).await;

    let (status, kept) = h
        .save(keeping_the_key(&[("languages", json!(["de"]))]))
        .await;
    assert_eq!(
        (StatusCode::OK, json!(true), json!(["de"])),
        (
            status,
            kept["has_api_key"].clone(),
            kept["languages"].clone()
        ),
    );
    h.save(whole_with(&[("api_key", json!("  "))])).await;
    assert_eq!(
        Some(KEY.to_owned()),
        h.stored_key().await,
        "neither an omitted nor a blank key changes the stored one",
    );

    h.save(whole_with(&[("api_key", Value::Null)])).await;
    assert_eq!(None, h.stored_key().await, "null clears it");
    h.api.storage.close().await;
}

#[tokio::test]
async fn a_new_address_needs_the_key_again() {
    let h = serve().await;
    h.save(whole()).await;
    let elsewhere = [("url", json!("https://other.example.com/v1"))];

    for (method, path) in [("PUT", SETTINGS), ("POST", TEST)] {
        let (status, answer) = h
            .api
            .request(method, path, Some(keeping_the_key(&elsewhere)))
            .await;
        assert_eq!(
            (
                StatusCode::BAD_REQUEST,
                json!("supply the models' API key when changing the URL"),
            ),
            (status, answer["message"].clone()),
            "{method} {path} would send the stored key to another address",
        );
    }
    let (status, _stored) = h.save(whole_with(&elsewhere)).await;
    assert_eq!(StatusCode::OK, status, "with the key it is saved");
    h.api.storage.close().await;
}

#[tokio::test]
async fn turning_on_needs_an_address_a_model_and_a_language() {
    let h = serve().await;
    for (field, blank, sentence) in [
        ("url", Value::Null, "Enter the address of the models."),
        ("url", json!("  "), "Enter the address of the models."),
        (
            "translating_model",
            Value::Null,
            "Enter the translating model.",
        ),
        (
            "translating_model",
            json!(" "),
            "Enter the translating model.",
        ),
        ("languages", json!([]), "Tick at least one language."),
    ] {
        let body = whole_with(&[(field, blank)]);
        let (status, answer) = h.save(body.clone()).await;
        assert_eq!(
            (StatusCode::BAD_REQUEST, json!(sentence)),
            (status, answer["message"].clone()),
            "a save with {body}",
        );
        let verdict = h.api.request("POST", TEST, Some(body.clone())).await;
        assert_eq!(
            (
                StatusCode::OK,
                json!({ "status": "unhealthy", "detail": sentence, "sentences": [] }),
            ),
            verdict,
            "a Test with {body}",
        );
    }
    let (_status, stored) = h.api.request("GET", SETTINGS, None).await;
    assert_eq!(Value::Null, stored["updated_at"], "nothing was stored");
    h.api.storage.close().await;
}

#[tokio::test]
async fn off_takes_a_half_filled_form() {
    let h = serve().await;
    let (status, stored) = h
        .save(json!({
            "make_subtitles": false,
            "languages": [],
            "url": null,
            "translating_model": "translategemma-27b",
            "listening_model": " ",
        }))
        .await;
    assert_eq!(StatusCode::OK, status, "{stored}");
    assert!(stored["updated_at"].is_i64(), "the write is stamped");
    assert_eq!(
        json!({
            "make_subtitles": false,
            "languages": [],
            "url": null,
            "has_api_key": false,
            "translating_model": "translategemma-27b",
            "listening_model": null,
            "updated_at": stored["updated_at"],
        }),
        stored,
    );
    let (_status, read_back) = h.api.request("GET", SETTINGS, None).await;
    assert_eq!(stored, read_back);
    h.api.storage.close().await;
}

#[tokio::test]
async fn a_home_address_never_keeps_the_switch_on() {
    let h = serve().await;
    let at =
        |url: &str, on: bool| whole_with(&[("url", json!(url)), ("make_subtitles", json!(on))]);
    let home = "http://192.168.1.10:8086/v1";
    let metadata = "http://169.254.169.254/v1";
    let refused = StatusCode::BAD_REQUEST;

    for (case, method, path, body, expected) in [
        ("on", "PUT", SETTINGS, at(home, true), refused),
        ("off", "PUT", SETTINGS, at(home, false), StatusCode::OK),
        ("on again", "PUT", SETTINGS, at(home, true), refused),
        (
            "a Test while it is off",
            "POST",
            TEST,
            at(home, false),
            refused,
        ),
        (
            "off, never allowed",
            "PUT",
            SETTINGS,
            at(metadata, false),
            refused,
        ),
    ] {
        let (status, answer) = h.api.request(method, path, Some(body)).await;
        assert_eq!(expected, status, "{case}: {answer}");
    }
    h.api.storage.close().await;
}

#[tokio::test]
async fn a_save_is_told_to_the_loop_and_restarts_nothing() {
    let h = serve().await;
    let (status, _answer) = h.save(whole_with(&[("url", json!("no address"))])).await;
    assert_eq!(
        (StatusCode::BAD_REQUEST, None),
        (status, h.live.saved().now_or_never()),
        "a refused save is none",
    );

    let (status, _stored) = h.save(whole()).await;
    assert_eq!(
        (StatusCode::OK, Some(()), None),
        (
            status,
            h.live.saved().now_or_never(),
            h.restart.requested().now_or_never(),
        ),
    );
    h.api.storage.close().await;
}

#[tokio::test]
async fn the_counts_come_for_all_four_languages_whatever_is_saved() {
    let h = serve().await;
    let none = |language: &str| json!({ "language": language, "lacking": 0, "from_text": 0, "from_sound": 0 });
    let expected = |tools_missing: bool, models: Value, now: Value| {
        json!({
            "tools_missing": tools_missing,
            "videos": 0,
            "looked": 0,
            "languages": [none("en"), none("es"), none("de"), none("bg")],
            "made": 0,
            "models": models,
            "now": now,
        })
    };

    assert_eq!(
        (StatusCode::OK, expected(false, Value::Null, Value::Null)),
        h.api.request("GET", SUBTITLES, None).await,
        "before anything is saved or known",
    );
    assert_eq!(
        (Some(()), None),
        (h.live.woken().now_or_never(), h.live.saved().now_or_never(),),
        "a read asks for a look at the videos and is no save",
    );

    h.save(whole()).await;
    h.live.set_tools_missing(true);
    h.live.note_models(Ok(()), Timestamp::UNIX_EPOCH);
    h.live.set_now(Some(SubtitlesNow {
        media_type: LibraryMediaView::Movies,
        title: "Paper Lanterns (2021)".to_owned(),
        stage: SubtitleStageView::Listening,
    }));
    assert_eq!(
        (
            StatusCode::OK,
            expected(
                true,
                json!({ "state": "answering" }),
                json!({
                    "media_type": "movies",
                    "title": "Paper Lanterns (2021)",
                    "stage": { "stage": "listening" },
                }),
            ),
        ),
        h.api.request("GET", SUBTITLES, None).await,
    );
    h.api.storage.close().await;
}

#[tokio::test]
async fn the_key_is_never_served() {
    let h = serve().await;
    let served = [
        h.save(whole()).await,
        h.api.request("GET", SETTINGS, None).await,
        h.api.request("POST", TEST, Some(whole())).await,
        h.save(whole_with(&[("api_key", json!(format!("{KEY} ")))]))
            .await,
    ];
    for (status, answer) in served {
        assert!(
            !answer.to_string().contains(KEY),
            "a {status} answer holds the key: {answer}",
        );
    }
    assert_eq!(Some(KEY.to_owned()), h.stored_key().await);
    h.api.storage.close().await;
}
