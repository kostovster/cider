// Subtitles through the real binary: switched on over the API, they stand beside the film,
// are counted, and go with it.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use std::path::Path;
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{Map, Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use cider_core::{MediaType, QualityTier};
use cider_storage::Storage;
use cider_storage::test_util::{self, Placement, at};
use cider_test_support::mocks::tmdb_mock;
use cider_test_support::{ApiClient, Harness, media_files};

const HMAC_KEY: &str = "e2e-subtitles-hmac-key";
const SEED_UNIX: i64 = 978_307_200;
const LISTING: &str = r#"{"streams":[
    {"index":0,"codec_name":"mpeg4","codec_type":"video"},
    {"index":1,"codec_name":"subrip","codec_type":"subtitle","tags":{"language":"eng"}}
],"format":{"duration":"600.0"}}"#;
const ENGLISH: &str = "1\n00:00:01,000 --> 00:00:03,000\nWho left the lamp on?\n";
const SPANISH: &str = "¿Quién dejó la luz?";

#[tokio::test]
async fn a_film_gets_its_subtitles_and_takes_them_along() {
    let tmdb = tmdb_mock().await;
    let models = translator().await;
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd"))
        .expect("harness builder")
        .programs_in(media_files::media_tools());
    let root = builder.dir().join("library");
    let film = root.join("Harbor Lights (2020)/Harbor Lights (2020).mkv");
    let folder = film.parent().expect("a movie folder");
    std::fs::create_dir_all(folder).expect("the movie's folder");
    std::fs::write(&film, "a film").expect("the film");
    let answers = [("ffprobe.json", LISTING), ("srt.out", ENGLISH)].map(|(question, answer)| {
        let beside = film.with_extension(format!("mkv.{question}"));
        std::fs::write(&beside, answer).expect("a stand-in's answer");
        beside
    });
    let db_path = builder.db_path().to_path_buf();
    let (api_key, movie_id) = {
        test_util::seed_at(&db_path);
        let storage = Storage::open(&db_path).await.expect("open seed db");
        let api_key = boot_inputs::seed_api_key(&storage, HMAC_KEY).await;
        boot_inputs::seed_boot_inputs(&storage, &db_path, HMAC_KEY, &boot_inputs::tmdb_only())
            .await;
        boot_inputs::allow_private_egress(&storage, SEED_UNIX, |_row| {}).await;
        let movie_id = seed_film(&storage, &root, &film).await;
        storage.close().await;
        (api_key, movie_id)
    };
    let harness = builder
        .config(&format!(
            "[metadata.tmdb]\nbase_url = \"{0}/3/\"\nimage_base_url = \"{0}/img/\"\n",
            tmdb.uri()
        ))
        .spawn()
        .await
        .expect("ciderd boots and serves health");
    let client = ApiClient::new(harness.addr(), api_key.clone());

    client
        .put_json(
            "/api/subtitle-settings",
            &json!({
                "make_subtitles": true,
                "languages": ["es"],
                "url": format!("{}/v1", models.uri()),
                "translating_model": "translator",
                "listening_model": null,
            }),
            StatusCode::OK,
        )
        .await;
    let subtitle = film.with_extension("cider.es.srt");
    let text = daemon::eventually(
        Duration::from_secs(20),
        Duration::from_millis(100),
        async || std::fs::read_to_string(&subtitle).map_err(|err| format!("no subtitle: {err}")),
    )
    .await;
    assert!(text.contains(SPANISH), "the model's words: {text}");

    let served = daemon::eventually(
        Duration::from_secs(20),
        Duration::from_millis(100),
        async || {
            let served = client.get_json("/api/subtitles", StatusCode::OK).await;
            if served["now"].is_null() && served["made"] == 1 {
                Ok(served)
            } else {
                Err(format!("the work is not done: {served}"))
            }
        },
    )
    .await;
    assert_eq!(
        json!([false, 1, 1, {"state": "answering"}, 0]),
        json!([
            served["tools_missing"],
            served["videos"],
            served["looked"],
            served["models"],
            served["languages"][1]["lacking"],
        ]),
    );

    // The stand-ins' answers are no part of a library, and would keep the folder.
    for answer in answers {
        std::fs::remove_file(answer).expect("the answer goes");
    }
    let deleted = reqwest::Client::new()
        .delete(harness.url(&format!("/api/movies/{movie_id}?delete_files=true")))
        .bearer_auth(&api_key)
        .send()
        .await
        .expect("the delete is asked for")
        .status();
    assert!(deleted.is_success(), "the film is deleted: {deleted}");
    assert!(
        !folder.exists(),
        "no subtitle keeps the folder of a deleted film",
    );
}

async fn seed_film(storage: &Storage, root: &Path, film: &Path) -> i64 {
    let placement =
        Placement::on_seeded_profile(storage, MediaType::Movies, &root.to_string_lossy()).await;
    let movie_id = storage
        .movies()
        .create(&test_util::new_movie(4_711, "Harbor Lights", placement))
        .await
        .expect("the movie is stored")
        .id;
    storage
        .movie_files()
        .insert(&test_util::movie_file(
            movie_id,
            film.to_string_lossy().into_owned(),
            6,
            QualityTier::WebDl1080p,
            at(SEED_UNIX),
        ))
        .await
        .expect("its file is stored");
    movie_id
}

// Answers every line it is asked for with the same words.
async fn translator() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|request: &Request| {
            let asked: Value = request.body_json().expect("a question");
            let answer: Map<String, Value> =
                asked["response_format"]["json_schema"]["schema"]["properties"]
                    .as_object()
                    .expect("an answer of named texts")
                    .keys()
                    .map(|key| (key.clone(), SPANISH.into()))
                    .collect();
            ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "index": 0,
                    "finish_reason": "stop",
                    "message": {"role": "assistant", "content": Value::from(answer).to_string()},
                }],
            }))
        })
        .mount(&server)
        .await;
    server
}
