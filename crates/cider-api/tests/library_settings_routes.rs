//! `/api/library-settings` route tests.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use axum::http::StatusCode;
use cider_api::RouterDeps;
use cider_api::test_util::{AdminApi, send};
use serde_json::{Value, json};

const LIBRARY_SETTINGS: &str = "/api/library-settings";

async fn put(api: &AdminApi, body: Value) -> StatusCode {
    api.request("PUT", LIBRARY_SETTINGS, Some(body)).await.0
}

async fn switch(api: &AdminApi) -> Value {
    api.request("GET", LIBRARY_SETTINGS, None).await.1["tidy_music_folders"].clone()
}

#[tokio::test]
async fn the_tidy_up_is_off_until_it_is_switched_on() {
    let api = AdminApi::over(RouterDeps::for_tests).await;

    let (fresh_status, fresh) = api.request("GET", LIBRARY_SETTINGS, None).await;
    let (stored_status, stored) = api
        .request(
            "PUT",
            LIBRARY_SETTINGS,
            Some(json!({"tidy_music_folders": true})),
        )
        .await;
    let (_, reread) = api.request("GET", LIBRARY_SETTINGS, None).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!({"tidy_music_folders": false, "updated_at": null}),
            StatusCode::OK,
            json!(true),
            true,
        ),
        (
            fresh_status,
            fresh,
            stored_status,
            stored["tidy_music_folders"].clone(),
            stored["updated_at"].is_i64(),
        ),
        "the seeded row is off and was never edited, and a save stamps it",
    );
    assert_eq!(stored, reread, "a read answers what was stored");
    api.storage.close().await;
}

#[tokio::test]
async fn a_body_that_is_not_the_whole_row_is_refused_and_stores_nothing() {
    let api = AdminApi::over(RouterDeps::for_tests).await;

    let mut refused = Vec::new();
    for body in [
        json!({}),
        json!({"tidy_music_folders": "yes"}),
        json!({"tidy_music_folders": true, "tidy_movie_folders": true}),
    ] {
        refused.push(put(&api, body).await);
    }

    assert_eq!(
        (vec![StatusCode::BAD_REQUEST; 3], json!(false)),
        (refused, switch(&api).await),
    );
    api.storage.close().await;
}

#[tokio::test]
async fn only_a_signed_in_operator_reads_or_moves_the_switch() {
    let api = AdminApi::over(RouterDeps::for_tests).await;

    let mut statuses = Vec::new();
    for (method, body) in [
        ("GET", None),
        ("PUT", Some(json!({"tidy_music_folders": true}))),
    ] {
        let (status, _) = send(&api.router, method, LIBRARY_SETTINGS, &[], body).await;
        statuses.push(status);
    }

    assert_eq!(
        (vec![StatusCode::UNAUTHORIZED; 2], json!(false)),
        (statuses, switch(&api).await),
    );
    api.storage.close().await;
}
