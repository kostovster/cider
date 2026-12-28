use axum::http::StatusCode;
use cider_api::RouterDeps;
use cider_api::test_util::{AdminApi, send};
use serde_json::{Value, json};

const LIBRARY_SETTINGS: &str = "/api/library-settings";

async fn put(api: &AdminApi, body: Value) -> StatusCode {
    api.request("PUT", LIBRARY_SETTINGS, Some(body)).await.0
}

async fn read(api: &AdminApi) -> Value {
    api.request("GET", LIBRARY_SETTINGS, None).await.1
}

fn never_edited() -> Value {
    json!({"tidy_music_folders": false, "tag_music_files": false, "updated_at": null})
}

#[tokio::test]
async fn each_switch_is_off_until_it_is_switched_on_by_itself() {
    let api = AdminApi::over(RouterDeps::for_tests).await;

    let (fresh_status, fresh) = api.request("GET", LIBRARY_SETTINGS, None).await;
    assert_eq!((StatusCode::OK, never_edited()), (fresh_status, fresh));
    for (tidy, tag) in [(true, false), (false, true)] {
        let (status, stored) = api
            .request(
                "PUT",
                LIBRARY_SETTINGS,
                Some(json!({"tidy_music_folders": tidy, "tag_music_files": tag})),
            )
            .await;

        assert_eq!(
            (StatusCode::OK, json!(tidy), json!(tag), true),
            (
                status,
                stored["tidy_music_folders"].clone(),
                stored["tag_music_files"].clone(),
                stored["updated_at"].is_i64(),
            ),
            "a save stores both switches and stamps the row",
        );
        assert_eq!(stored, read(&api).await, "a read answers what was stored");
    }
    api.storage.close().await;
}

#[tokio::test]
async fn a_body_that_is_not_the_whole_row_is_refused_and_stores_nothing() {
    let api = AdminApi::over(RouterDeps::for_tests).await;

    let mut refused = Vec::new();
    for body in [
        json!({}),
        json!({"tidy_music_folders": true}),
        json!({"tag_music_files": true}),
        json!({"tidy_music_folders": "yes", "tag_music_files": true}),
        json!({"tidy_music_folders": true, "tag_music_files": true, "tag_movie_files": true}),
    ] {
        refused.push(put(&api, body).await);
    }

    assert_eq!(
        (vec![StatusCode::BAD_REQUEST; 5], never_edited()),
        (refused, read(&api).await),
    );
    api.storage.close().await;
}

#[tokio::test]
async fn only_a_signed_in_operator_reads_or_moves_the_switches() {
    let api = AdminApi::over(RouterDeps::for_tests).await;

    let mut statuses = Vec::new();
    for (method, body) in [
        ("GET", None),
        (
            "PUT",
            Some(json!({"tidy_music_folders": true, "tag_music_files": true})),
        ),
    ] {
        let (status, _) = send(&api.router, method, LIBRARY_SETTINGS, &[], body).await;
        statuses.push(status);
    }

    assert_eq!(
        (vec![StatusCode::UNAUTHORIZED; 2], never_edited()),
        (statuses, read(&api).await),
    );
    api.storage.close().await;
}
