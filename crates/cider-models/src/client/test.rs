use std::net::{IpAddr, TcpListener};
use std::time::Duration;

use bytes::Bytes;
use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_http::egress::EgressGuard;
use cider_http::error::{HttpError, MAX_RESPONSE_BODY_BYTES};
use cider_http::test_util;
use serde_json::{Value, json};
use tokio::time::Instant;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{ModelsClient, ModelsConfig};
use crate::{AnswerForm, ModelError, Question, Spoken, Translator as _};

const API_KEY: &str = "sk-made-up-0123456789";
const TRANSLATING: &str = "translating-model";
const LISTENING: &str = "listening-model";
const REFUSAL: &str = "this address is refused";
const HTML: &str = "<!doctype html><title>Harbor Lights</title>";
const TEXT: AnswerForm = AnswerForm::Text { most_chars: None };

#[tokio::test]
async fn the_models_are_listed_by_name() {
    let server = answering(&ResponseTemplate::new(200).set_body_json(json!({
        "object": "list",
        "data": [{"id": TRANSLATING, "object": "model"}, {"id": LISTENING, "object": "model"}],
    })))
    .await;

    let models = client(&server).models().await.expect("the server lists");

    assert_eq!(vec![TRANSLATING, LISTENING], models);
}

#[tokio::test]
async fn the_answer_is_asked_for_in_the_given_form_without_a_temperature() {
    let server = answering(&completion("stop", &json!("{\"1\": \"Hola\"}"))).await;

    let answer = client(&server)
        .answer(&question())
        .await
        .expect("the model answers");

    assert_eq!("{\"1\": \"Hola\"}", answer);
    assert_eq!(
        [
            r#"{"model":"translating-model","messages":[{"role":"user","content":"1|Hello"}],"#,
            r#""max_tokens":600,"response_format":{"type":"json_schema","json_schema":"#,
            r#"{"name":"answer","strict":true,"schema":{"type":"object","properties":"#,
            r#"{"1":{"type":"string"}},"required":["1"],"additionalProperties":false}}}}"#,
        ]
        .concat(),
        the_body(&server).await,
    );
}

#[tokio::test]
async fn the_fields_are_asked_for_in_their_order() {
    let lines = ["98", "99", "100", "101"];
    let pairs = AnswerForm::List {
        each: Box::new(texts(&["one", "to", "form"])),
        most: 20,
    };
    let story = AnswerForm::Fields(vec![
        ("story".to_owned(), TEXT),
        ("pairs".to_owned(), pairs),
    ]);
    for (form, names) in [
        (texts(&lines), &lines[..]),
        (story, &["story", "pairs", "one", "to", "form"]),
    ] {
        let server = answering(&completion("stop", &json!("{}"))).await;
        client(&server)
            .answer(&Question { form, ..question() })
            .await
            .expect("the model answers");

        let body = the_body(&server).await;
        let places: Vec<Option<usize>> = names
            .iter()
            .map(|name| body.find(&format!("\"{name}\":{{")))
            .collect();
        assert!(
            places.iter().all(Option::is_some) && places.is_sorted(),
            "the fields {names:?} stand in this order: {body}",
        );
    }
}

#[tokio::test]
async fn the_key_goes_in_the_header_and_never_into_an_error() {
    let server = answering(
        &ResponseTemplate::new(400).set_body_string(format!("no model for Bearer {API_KEY} here")),
    )
    .await;

    let refused = client(&server)
        .answer(&question())
        .await
        .expect_err("a 400 is no answer");

    let request = the_request(&server).await;
    assert_eq!(
        Some(format!("Bearer {API_KEY}").as_str()),
        request
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok()),
    );
    for text in [refused.to_string(), format!("{refused:?}")] {
        assert!(
            text.contains("no model for") && !text.contains(API_KEY),
            "the server's words without the key: {text}",
        );
    }
}

#[tokio::test]
async fn without_a_key_no_header_goes_out() {
    let server = answering(&ResponseTemplate::new(200).set_body_json(json!({"data": []}))).await;
    let config = ModelsConfig {
        api_key: None,
        ..config(&server.uri())
    };

    created(config).models().await.expect("the server lists");

    let headers = the_request(&server).await.headers;
    assert!(!headers.contains_key("authorization"), "{headers:?}");
}

#[test]
fn a_key_no_header_carries_builds_no_client() {
    let refused = ModelsClient::create(ModelsConfig {
        api_key: Some(SecretString::new("two\nlines")),
        ..config("http://192.0.2.1/v1")
    })
    .err();

    assert!(
        matches!(&refused, Some(ModelError::Build { .. }))
            && !format!("{refused:?}").contains("lines"),
        "a Build that does not tell the key: {refused:?}",
    );
}

#[tokio::test]
async fn an_answer_cut_off_is_told_apart() {
    for (finish_reason, content) in [
        ("length", json!("{\"1\": \"Ho")),
        ("length", Value::Null),
        ("content_filter", json!("")),
    ] {
        let server = answering(&completion(finish_reason, &content)).await;
        let cut = client(&server).answer(&question()).await;
        assert!(
            matches!(cut, Err(ModelError::CutOff)),
            "{finish_reason} with {content}: {cut:?}",
        );
    }
}

#[tokio::test]
async fn each_status_is_the_address_s_or_the_request_s() {
    for (status, expected, of_the_address) in [
        (301, "redirected", true),
        (400, "refused", false),
        (401, "auth failed", true),
        (403, "auth failed", true),
        (404, "not found", true),
        (408, "unreachable", true),
        (413, "refused", false),
        (429, "unreachable", true),
        (500, "unreachable", true),
        (502, "unreachable", true),
        (503, "unreachable", true),
    ] {
        let server = answering(
            &ResponseTemplate::new(status).insert_header("location", "http://192.0.2.1/v1"),
        )
        .await;
        let failed = client(&server)
            .answer(&question())
            .await
            .expect_err("no answer without a 2xx");
        assert_eq!(
            (expected, of_the_address),
            (kind(&failed), failed.is_of_the_address()),
            "{status}: {failed:?}",
        );
        the_request(&server).await;
    }
}

#[tokio::test]
async fn a_page_of_html_is_no_model_server() {
    let server = answering(&ResponseTemplate::new(200).set_body_string(HTML)).await;
    let client = client(&server);

    for failed in [
        client.models().await.err(),
        client.answer(&question()).await.err(),
        client.hear(LISTENING, Bytes::new()).await.err(),
    ] {
        assert_eq!(
            Some("the server is not a model server: unexpected JSON at line 1 column 1"),
            failed.map(|error| error.to_string()).as_deref(),
        );
    }
}

#[tokio::test]
async fn an_answer_without_a_text_is_no_model_server_s() {
    for body in [
        json!({"choices": []}),
        json!({"choices": [{"finish_reason": "stop", "message": {"content": null}}]}),
        json!({"choices": [{"message": {"content": "Hola"}}]}),
        json!({"error": {"message": "Hola"}}),
    ] {
        let server = answering(&ResponseTemplate::new(200).set_body_json(&body)).await;
        let failed = client(&server).answer(&question()).await;
        assert!(
            matches!(&failed, Err(ModelError::NotAModelServer { reason }) if !reason.contains("Hola")),
            "{body}: {failed:?}",
        );
    }
}

#[tokio::test]
async fn an_answer_past_the_cap_is_no_model_server_s() {
    let endless = "a".repeat(MAX_RESPONSE_BODY_BYTES + 1);
    let server = answering(&ResponseTemplate::new(200).set_body_string(endless)).await;

    let failed = client(&server).models().await;

    assert!(
        matches!(failed, Err(ModelError::NotAModelServer { .. })),
        "{failed:?}",
    );
}

#[tokio::test]
async fn sound_goes_out_as_english_mp3_and_comes_back_with_times() {
    let server = answering(&ResponseTemplate::new(200).set_body_json(json!({
        "task": "transcribe",
        "text": " The lights are out. All of them.",
        "segments": [
            {"id": 0, "start": 1.5, "end": 4.25, "text": " The lights are out."},
            {"id": 1, "start": 4.25, "end": 6, "text": " "},
            {"id": 2, "start": 3600, "end": 3602.5, "text": " All of them."},
        ],
    })))
    .await;

    let spoken = client(&server)
        .hear(LISTENING, Bytes::from_static(b"made-up sound"))
        .await
        .expect("the model hears");

    assert_eq!(
        vec![
            Spoken {
                from: Duration::from_millis(1500),
                until: Duration::from_millis(4250),
                text: "The lights are out.".to_owned(),
            },
            Spoken {
                from: Duration::from_hours(1),
                until: Duration::from_millis(3_602_500),
                text: "All of them.".to_owned(),
            },
        ],
        spoken,
    );
    let request = the_request(&server).await;
    let sent = String::from_utf8(request.body.clone()).expect("the form is text here");
    assert_eq!(hearing_form(boundary(&request)), sent);
}

#[tokio::test]
async fn a_transcript_without_times_is_no_model_server_s() {
    for body in [
        json!({"text": "The lights are out."}),
        json!({"segments": [{"start": -1, "end": 2, "text": "The lights are out."}]}),
    ] {
        let server = answering(&ResponseTemplate::new(200).set_body_json(&body)).await;
        let failed = client(&server).hear(LISTENING, Bytes::new()).await;
        assert!(
            matches!(&failed, Err(ModelError::NotAModelServer { reason }) if !reason.contains("lights")),
            "{body}: {failed:?}",
        );
    }
}

#[tokio::test]
async fn a_refused_literal_address_is_never_dialled() {
    let server = answering(&ResponseTemplate::new(200)).await;
    let config = ModelsConfig {
        egress: EgressGuard::new(|_address| Some(REFUSAL.to_owned())),
        ..config(&server.uri())
    };

    assert_refused_undialled(config, &server).await;
}

#[tokio::test]
async fn a_name_of_a_refused_address_is_never_dialled() {
    let server = answering(&ResponseTemplate::new(200)).await;
    let port = server.address().port();
    let config = ModelsConfig {
        egress: EgressGuard::new(|_address| Some(REFUSAL.to_owned()))
            .with_lookup(|_name| Box::pin(async { Ok(vec![IpAddr::from([127, 0, 0, 1])]) })),
        ..config(&format!("http://models.example.invalid:{port}/v1"))
    };

    assert_refused_undialled(config, &server).await;
}

#[tokio::test]
async fn the_base_path_is_kept() {
    for base in ["/proxied/v1", "/proxied/v1/"] {
        let server = answering(&ResponseTemplate::new(404)).await;
        let client = created(config(&format!("{}{base}", server.uri())));

        client.models().await.expect_err("404");
        client.answer(&question()).await.expect_err("404");
        client.hear(LISTENING, Bytes::new()).await.expect_err("404");

        let asked: Vec<String> = received(&server)
            .await
            .iter()
            .map(|request| format!("{} {}", request.method, request.url.path()))
            .collect();
        assert_eq!(
            vec![
                "GET /proxied/v1/models",
                "POST /proxied/v1/chat/completions",
                "POST /proxied/v1/audio/transcriptions",
            ],
            asked,
            "under {base}",
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_silent_server_is_given_up_after_minutes_not_seconds() {
    // Connections wait in the listener's queue: nobody accepts or answers one.
    let silent = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let address = silent.local_addr().expect("the port is bound");
    let client = created(config(&format!("http://{address}/v1")));

    let asked = Instant::now();
    let unanswered = client.answer(&question()).await;
    let answer_limit = asked.elapsed();
    let asked = Instant::now();
    let unheard = client.hear(LISTENING, Bytes::new()).await;
    let hearing_limit = asked.elapsed();

    for given_up in [unanswered.err(), unheard.err()] {
        assert!(
            matches!(
                given_up,
                Some(ModelError::Unreachable {
                    source: HttpError::Timeout
                })
            ),
            "{given_up:?}",
        );
    }
    assert_eq!(
        (15, 30),
        (answer_limit.as_secs() / 60, hearing_limit.as_secs() / 60),
        "minutes for an answer, minutes for a hearing",
    );
}

#[tokio::test]
async fn an_address_nobody_listens_at_is_unreachable() {
    let failed = created(config("http://127.0.0.1:1/v1")).models().await;

    assert!(
        matches!(
            failed,
            Err(ModelError::Unreachable {
                source: HttpError::Connect(_)
            })
        ),
        "{failed:?}",
    );
}

async fn assert_refused_undialled(config: ModelsConfig, server: &MockServer) {
    let refused = created(config).models().await;
    assert!(
        matches!(&refused, Err(ModelError::EgressRefused { source }) if source.reason() == REFUSAL),
        "{refused:?}",
    );
    assert_eq!(0, received(server).await.len(), "nothing was sent");
}

// A server that gives every request `response` (not pooled, so it records only this test's requests).
async fn answering(response: &ResponseTemplate) -> MockServer {
    let server = MockServer::builder().start().await;
    Mock::given(any())
        .respond_with(response.clone())
        .mount(&server)
        .await;
    server
}

fn completion(finish_reason: &str, content: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "finish_reason": finish_reason,
            "message": {"role": "assistant", "content": content},
        }],
    }))
}

fn client(server: &MockServer) -> ModelsClient {
    created(config(&server.uri()))
}

fn created(config: ModelsConfig) -> ModelsClient {
    ModelsClient::create(config).expect("the client builds")
}

fn config(url: &str) -> ModelsConfig {
    ModelsConfig {
        url: BaseUrl::parse(url).expect("an http address"),
        api_key: Some(SecretString::new(API_KEY)),
        translating_model: TRANSLATING.to_owned(),
        egress: test_util::open_egress(),
    }
}

fn question() -> Question {
    Question {
        prompt: "1|Hello".to_owned(),
        form: texts(&["1"]),
        answer_tokens: 600,
    }
}

fn texts(names: &[&str]) -> AnswerForm {
    AnswerForm::Fields(
        names
            .iter()
            .map(|name| ((*name).to_owned(), TEXT))
            .collect(),
    )
}

async fn received(server: &MockServer) -> Vec<Request> {
    server
        .received_requests()
        .await
        .expect("request recording is on")
}

async fn the_request(server: &MockServer) -> Request {
    let mut requests = received(server).await;
    assert_eq!(1, requests.len(), "one request, never repeated");
    requests.remove(0)
}

async fn the_body(server: &MockServer) -> String {
    String::from_utf8(the_request(server).await.body).expect("the request is text")
}

fn boundary(request: &Request) -> &str {
    request
        .headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("multipart/form-data; boundary="))
        .expect("a form with its boundary")
}

fn hearing_form(boundary: &str) -> String {
    let text = |name: &str, value: &str| {
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
    };
    [
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"sound.mp3\"\r\nContent-Type: audio/mpeg\r\n\r\nmade-up sound\r\n"
        ),
        text("model", LISTENING),
        text("response_format", "verbose_json"),
        text("timestamp_granularities[]", "segment"),
        text("language", "en"),
        format!("--{boundary}--\r\n"),
    ]
    .concat()
}

const fn kind(error: &ModelError) -> &'static str {
    match error {
        ModelError::EgressRefused { .. } => "egress refused",
        ModelError::Unreachable { .. } => "unreachable",
        ModelError::AuthFailed => "auth failed",
        ModelError::NotFound => "not found",
        ModelError::Redirected => "redirected",
        ModelError::NotAModelServer { .. } => "not a model server",
        ModelError::Refused { .. } => "refused",
        ModelError::CutOff => "cut off",
        ModelError::Build { .. } => "build",
    }
}
