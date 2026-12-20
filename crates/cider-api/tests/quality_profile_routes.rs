// Every write-boundary guard is asserted against BOTH a video profile and an audio profile — uniformity across media types is part of the contract.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use axum::http::StatusCode;
use cider_api::RouterDeps;
use cider_api::test_util::AdminApi;
use cider_core::MediaType;
use cider_storage::test_util::{self, Placement};
use cider_storage::{NewMovie, NewRootFolder, Storage};
use jiff::Timestamp;
use serde_json::{Value, json};

const VIDEO_ID: i64 = 1;
const AUDIO_ID: i64 = 3;

async fn serve() -> AdminApi {
    AdminApi::over(RouterDeps::for_tests).await
}

async fn seed_movies_using_profile(storage: &Storage, quality_profile_id: i64, count: u32) {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: format!("/data/movies-{quality_profile_id}"),
            media_type: MediaType::Movies,
            created_at: Timestamp::now(),
        })
        .await
        .expect("root folder");
    for tmdb in 550..550 + count {
        seed_movie(storage, tmdb, root.id, quality_profile_id).await;
    }
}

async fn seed_movie(storage: &Storage, tmdb: u32, root_folder_id: i64, quality_profile_id: i64) {
    storage
        .movies()
        .create(&NewMovie {
            year: Some(1999),
            added_at: Timestamp::now(),
            ..test_util::new_movie(
                tmdb,
                &format!("Movie {tmdb}"),
                Placement {
                    root_folder_id,
                    quality_profile_id,
                },
            )
        })
        .await
        .expect("movie");
}

async fn put(h: &AdminApi, id: i64, body: Value) -> (StatusCode, Value) {
    h.request("PUT", &format!("/api/quality-profiles/{id}"), Some(body))
        .await
}

fn video_policy() -> Value {
    json!({
        "name": "HD English",
        "media_type": "movies",
        "allowed": ["WebDl1080p", "BluRay1080p"],
        "preferred_order": ["BluRay1080p", "WebDl1080p"],
        "upgrade_allowed": true,
        "cutoff": "BluRay1080p",
        "language": "en",
    })
}

fn audio_policy() -> Value {
    json!({
        "name": "High Quality",
        "media_type": "music",
        "allowed": ["Flac", "Mp3_320"],
        "preferred_order": ["Flac", "Mp3_320"],
        "upgrade_allowed": false,
        "cutoff": "Flac",
        "language": "any",
    })
}

#[tokio::test]
async fn valid_put_round_trips_for_both_media_types() {
    let h = serve().await;

    let (status, body) = put(&h, VIDEO_ID, video_policy()).await;
    assert_eq!(StatusCode::OK, status, "video: {body}");
    // `allowed` is a BTreeSet — serialized in derived `Ord` (worst → best), so
    // WebDl1080p sorts before BluRay1080p regardless of request order.
    assert_eq!(json!(["WebDl1080p", "BluRay1080p"]), body["allowed"]);
    assert_eq!(json!("BluRay1080p"), body["cutoff"]);
    assert_eq!(json!(true), body["seeded"], "id 1 stays seeded after edit");

    let (status, body) = put(&h, AUDIO_ID, audio_policy()).await;
    assert_eq!(StatusCode::OK, status, "audio: {body}");
    assert_eq!(json!(["Flac", "Mp3_320"]), body["allowed"]);
    assert_eq!(json!("Flac"), body["cutoff"]);
}

#[tokio::test]
async fn empty_allowed_is_rejected_for_both_media_types() {
    let h = serve().await;

    let mut video = video_policy();
    video["allowed"] = json!([]);
    let (status, _) = put(&h, VIDEO_ID, video).await;
    assert_eq!(StatusCode::BAD_REQUEST, status, "video empty allowed");

    let mut audio = audio_policy();
    audio["allowed"] = json!([]);
    let (status, _) = put(&h, AUDIO_ID, audio).await;
    assert_eq!(StatusCode::BAD_REQUEST, status, "audio empty allowed");
}

#[tokio::test]
async fn cutoff_outside_allowed_is_rejected_for_both_media_types() {
    let h = serve().await;

    let mut video = video_policy();
    video["cutoff"] = json!("WebDl720p"); // in the ladder, not in allowed
    let (status, _) = put(&h, VIDEO_ID, video).await;
    assert_eq!(StatusCode::BAD_REQUEST, status, "video cutoff not allowed");

    let mut audio = audio_policy();
    audio["cutoff"] = json!("Vorbis_High"); // in the ladder, not in allowed
    let (status, _) = put(&h, AUDIO_ID, audio).await;
    assert_eq!(StatusCode::BAD_REQUEST, status, "audio cutoff not allowed");
}

#[tokio::test]
async fn preferred_order_outside_allowed_is_rejected_for_both_media_types() {
    let h = serve().await;

    let mut video = video_policy();
    // In the video ladder, absent from `allowed` — only a hand-crafted body
    // can produce this; the UI derives preferred_order from the selection.
    video["preferred_order"] = json!(["BluRay1080p", "WebDl720p"]);
    let (status, _) = put(&h, VIDEO_ID, video).await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "video preferred not allowed"
    );

    let mut audio = audio_policy();
    audio["preferred_order"] = json!(["Flac", "Aac_256"]);
    let (status, _) = put(&h, AUDIO_ID, audio).await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "audio preferred not allowed"
    );
}

#[tokio::test]
async fn a_tier_outside_the_media_type_ladder_is_rejected_both_ways() {
    let h = serve().await;

    // An audio tier on a video profile.
    let mut video = video_policy();
    video["allowed"] = json!(["WebDl1080p", "Flac"]);
    let (status, _) = put(&h, VIDEO_ID, video).await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "audio tier on video profile"
    );

    // A video tier on an audio profile.
    let mut audio = audio_policy();
    audio["allowed"] = json!(["Flac", "BluRay1080p"]);
    let (status, _) = put(&h, AUDIO_ID, audio).await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "video tier on audio profile"
    );
}

#[tokio::test]
async fn a_ladder_tier_only_in_preferred_order_is_still_rejected() {
    let h = serve().await;
    // `allowed`/`cutoff` are clean, but `preferred_order` smuggles an audio tier
    // onto a video profile — the guard checks every field against the ladder.
    let mut video = video_policy();
    video["preferred_order"] = json!(["BluRay1080p", "WebDl1080p", "Flac"]);
    let (status, _) = put(&h, VIDEO_ID, video).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
}

#[tokio::test]
async fn media_type_flip_is_rejected() {
    let h = serve().await;
    // Flip the video profile to music (with an otherwise-valid audio policy):
    // the stored media_type is immutable.
    let mut flipped = audio_policy();
    flipped["name"] = json!("HD English");
    let (status, _) = put(&h, VIDEO_ID, flipped).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
}

#[tokio::test]
async fn an_unknown_tier_string_is_rejected() {
    let h = serve().await;
    let mut video = video_policy();
    video["allowed"] = json!(["WebDl1080p", "Ultra9000p"]);
    let (status, _) = put(&h, VIDEO_ID, video).await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
}

#[tokio::test]
async fn an_unknown_media_type_is_refused_as_the_body_on_create_and_put() {
    let h = serve().await;
    let mut books = video_policy();
    books["media_type"] = json!("books");

    let (created, create_body) = h
        .request("POST", "/api/quality-profiles", Some(books.clone()))
        .await;
    let (replaced, put_body) = put(&h, VIDEO_ID, books).await;

    assert_eq!(
        (
            (StatusCode::BAD_REQUEST, json!("invalid request body")),
            (StatusCode::BAD_REQUEST, json!("invalid request body")),
        ),
        (
            (created, create_body["message"].clone()),
            (replaced, put_body["message"].clone()),
        ),
        "a media type outside movies, tv and music fails the body's decoding on both writes",
    );
}

#[tokio::test]
async fn deleting_a_seeded_profile_is_conflict() {
    let h = serve().await;
    for id in [VIDEO_ID, 2, AUDIO_ID] {
        let (status, _) = h
            .request("DELETE", &format!("/api/quality-profiles/{id}"), None)
            .await;
        assert_eq!(
            StatusCode::CONFLICT,
            status,
            "seeded profile {id} delete stays 409",
        );
    }
}

async fn create_profile(h: &AdminApi, body: Value) -> i64 {
    let (status, view) = h.request("POST", "/api/quality-profiles", Some(body)).await;
    assert_eq!(StatusCode::CREATED, status, "create: {view}");
    view["id"].as_i64().expect("created id")
}

#[tokio::test]
async fn deleting_an_unreferenced_non_seeded_profile_succeeds() {
    let h = serve().await;
    let id = create_profile(&h, video_policy()).await;
    let (status, _) = h
        .request("DELETE", &format!("/api/quality-profiles/{id}"), None)
        .await;
    assert_eq!(StatusCode::NO_CONTENT, status, "unreferenced delete is 204");
    let (status, _) = h
        .request("GET", &format!("/api/quality-profiles/{id}"), None)
        .await;
    assert_eq!(StatusCode::NOT_FOUND, status, "deleted profile is 404");
}

#[tokio::test]
async fn deleting_a_referenced_profile_is_conflict_naming_the_references() {
    let h = serve().await;
    let id = create_profile(&h, video_policy()).await;
    seed_movies_using_profile(&h.storage, id, 1).await;

    let (status, body) = h
        .request("DELETE", &format!("/api/quality-profiles/{id}"), None)
        .await;
    assert_eq!(
        StatusCode::CONFLICT,
        status,
        "a referenced profile delete is 409, not the opaque FK 500",
    );
    let message = body["message"].as_str().expect("message");
    assert!(
        message.contains("in use by") && message.contains("1 movie"),
        "409 names the referencing rows: {message}",
    );

    // Guard fires before delete: the profile is still there.
    let (status, _) = h
        .request("GET", &format!("/api/quality-profiles/{id}"), None)
        .await;
    assert_eq!(StatusCode::OK, status, "the referenced profile is kept");
}

#[tokio::test]
async fn create_from_the_add_flow_body_round_trips() {
    let h = serve().await;
    // The exact body the Settings → Quality "Add profile" dialog POSTs: an
    // operator-named movies profile with a derived best→worst preferred_order.
    let body = json!({
        "name": "4K remux",
        "media_type": "movies",
        "allowed": ["WebDl1080p", "BluRay1080p"],
        "preferred_order": ["BluRay1080p", "WebDl1080p"],
        "upgrade_allowed": true,
        "cutoff": "BluRay1080p",
        "language": "en",
    });
    let (status, view) = h.request("POST", "/api/quality-profiles", Some(body)).await;
    assert_eq!(StatusCode::CREATED, status, "add-flow create: {view}");
    assert_eq!(json!("4K remux"), view["name"]);
    assert_eq!(json!("movies"), view["media_type"]);
    assert_eq!(
        json!(false),
        view["seeded"],
        "a created profile is not seeded"
    );
    assert_eq!(json!("BluRay1080p"), view["cutoff"]);
}

#[tokio::test]
async fn create_applies_the_same_guards_and_round_trips() {
    let h = serve().await;

    // A freshly-created invalid profile is the same bug — the guards apply.
    let mut invalid = audio_policy();
    invalid["allowed"] = json!(["Flac", "WebDl1080p"]);
    let (status, _) = h
        .request("POST", "/api/quality-profiles", Some(invalid))
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status, "create rejects bad ladder");

    let (status, body) = h
        .request("POST", "/api/quality-profiles", Some(audio_policy()))
        .await;
    assert_eq!(StatusCode::CREATED, status, "create round-trips: {body}");
    assert_eq!(
        json!(false),
        body["seeded"],
        "a created profile is not seeded"
    );
}

#[tokio::test]
async fn the_seeded_video_profiles_read_english_and_music_reads_any() {
    let h = serve().await;
    let (status, body) = h.request("GET", "/api/quality-profiles", None).await;
    assert_eq!(StatusCode::OK, status, "list: {body}");
    let languages: Vec<(i64, Value)> = body
        .as_array()
        .expect("profile list")
        .iter()
        .map(|view| (view["id"].as_i64().expect("id"), view["language"].clone()))
        .collect();

    assert_eq!(
        vec![(1, json!("en")), (2, json!("en")), (3, json!("any"))],
        languages,
        "the seeded movies and tv profiles admit English, the music profile any language",
    );
}

#[tokio::test]
async fn a_video_profile_round_trips_its_language() {
    let h = serve().await;
    let mut italian = video_policy();
    italian["language"] = json!("it");
    let (put_status, put_body) = put(&h, VIDEO_ID, italian).await;
    let (_, read) = h
        .request("GET", &format!("/api/quality-profiles/{VIDEO_ID}"), None)
        .await;
    let mut any = video_policy();
    any["language"] = json!("any");
    let (created_status, created) = h.request("POST", "/api/quality-profiles", Some(any)).await;

    assert_eq!(
        (
            (StatusCode::OK, json!("it")),
            json!("it"),
            (StatusCode::CREATED, json!("any"))
        ),
        (
            (put_status, put_body["language"].clone()),
            read["language"].clone(),
            (created_status, created["language"].clone()),
        ),
        "a PUT stores the language and a read returns it; a POST stores its own",
    );
}

#[tokio::test]
async fn a_music_profile_with_a_language_is_rejected() {
    let h = serve().await;
    let mut english = audio_policy();
    english["language"] = json!("en");
    let (put_status, put_body) = put(&h, AUDIO_ID, english.clone()).await;
    let (post_status, _) = h
        .request("POST", "/api/quality-profiles", Some(english))
        .await;
    let (_, stored) = h
        .request("GET", &format!("/api/quality-profiles/{AUDIO_ID}"), None)
        .await;

    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            StatusCode::BAD_REQUEST,
            json!("any")
        ),
        (put_status, post_status, stored["language"].clone()),
        "a music profile admits any language only, on update and create: {put_body}",
    );
}

#[tokio::test]
async fn an_unknown_language_is_rejected() {
    let h = serve().await;
    let mut statuses = Vec::new();
    for language in ["xx", "english", "EN", ""] {
        let mut video = video_policy();
        video["language"] = json!(language);
        statuses.push(put(&h, VIDEO_ID, video).await.0);
    }

    assert_eq!(
        vec![StatusCode::BAD_REQUEST; 4],
        statuses,
        "a language that is neither any nor a supported lowercase ISO 639-1 code is a 400",
    );
}

#[tokio::test]
async fn a_request_without_language_is_rejected() {
    let h = serve().await;
    let mut video = video_policy();
    video.as_object_mut().expect("object").remove("language");
    let (put_status, _) = put(&h, VIDEO_ID, video.clone()).await;
    let (post_status, _) = h
        .request("POST", "/api/quality-profiles", Some(video))
        .await;
    let (_, stored) = h
        .request("GET", &format!("/api/quality-profiles/{VIDEO_ID}"), None)
        .await;

    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            StatusCode::BAD_REQUEST,
            json!("en")
        ),
        (put_status, post_status, stored["language"].clone()),
        "a body without language is refused, so an old client never blanks the stored one",
    );
}

#[tokio::test]
async fn a_music_profile_cannot_turn_on_the_upgrades_music_never_makes() {
    let h = serve().await;
    let mut upgrading = audio_policy();
    upgrading["upgrade_allowed"] = json!(true);
    let (put_status, put_body) = put(&h, AUDIO_ID, upgrading.clone()).await;
    let (created_status, created) = h
        .request("POST", "/api/quality-profiles", Some(upgrading))
        .await;

    assert_eq!(
        (StatusCode::BAD_REQUEST, StatusCode::BAD_REQUEST),
        (put_status, created_status),
        "no search looks for a better copy of music, so a music profile is refused upgrades: {put_body} {created}",
    );
}

#[tokio::test]
async fn a_music_profile_lists_mp3_v0_after_every_other_tier() {
    let h = serve().await;
    let mut v0_first = audio_policy();
    v0_first["allowed"] = json!(["Flac", "Mp3_V0"]);
    v0_first["preferred_order"] = json!(["Mp3_V0", "Flac"]);
    let mut v0_last = v0_first.clone();
    v0_last["preferred_order"] = json!(["Flac", "Mp3_V0"]);

    let (first_status, _) = put(&h, AUDIO_ID, v0_first).await;
    let (last_status, last) = put(&h, AUDIO_ID, v0_last).await;

    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            StatusCode::OK,
            json!({
                "id": AUDIO_ID,
                "name": "High Quality",
                "media_type": "music",
                "allowed": ["Flac", "Mp3_V0"],
                "preferred_order": ["Flac", "Mp3_V0"],
                "upgrade_allowed": false,
                "cutoff": "Flac",
                "language": "any",
                "seeded": true,
                "created_at": 0,
                "title_count": 0,
            }),
        ),
        (first_status, last_status, last.clone()),
        "MP3 V0, the last resort, ranks after every other tier: {last}",
    );
}

#[tokio::test]
async fn every_profile_view_counts_the_titles_using_it() {
    let h = serve().await;
    seed_movies_using_profile(&h.storage, VIDEO_ID, 2).await;

    let (list_status, list) = h.request("GET", "/api/quality-profiles", None).await;
    let (get_status, got) = h
        .request("GET", &format!("/api/quality-profiles/{VIDEO_ID}"), None)
        .await;
    let (put_status, put) = put(&h, VIDEO_ID, video_policy()).await;
    let (create_status, created) = h
        .request("POST", "/api/quality-profiles", Some(video_policy()))
        .await;

    let counts: Vec<(i64, i64)> = list
        .as_array()
        .expect("list")
        .iter()
        .map(|view| {
            (
                view["id"].as_i64().expect("id"),
                view["title_count"].as_i64().expect("title_count"),
            )
        })
        .collect();
    assert_eq!(
        (
            StatusCode::OK,
            vec![(1, 2), (2, 0), (AUDIO_ID, 0)],
            (StatusCode::OK, json!(2)),
            (StatusCode::OK, json!(2)),
            (StatusCode::CREATED, json!(0)),
        ),
        (
            list_status,
            counts,
            (get_status, got["title_count"].clone()),
            (put_status, put["title_count"].clone()),
            (create_status, created["title_count"].clone()),
        ),
    );
}
