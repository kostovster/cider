#![allow(clippy::too_many_lines)]
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use cider_core::{Request as CoreRequest, RequestStatus, RequestTarget, TmdbId, TvdbId};
use cider_storage::{NewRequest, Storage};
use jiff::Timestamp;
use std::sync::Arc;
use tower::ServiceExt;

use crate::request_routes::test_fake::FakeRequestOps;
use crate::request_routes::test_harness::{
    is_monitored, json_body, leave_during_the_add, router_with_portal, router_with_request_ops,
    seed_approved_movie_waiting_for_cinemas, seed_library_movie, seed_user, waiting_line,
};

use super::{AdminRequestView, searchable};

fn movie_request(title: &str) -> CoreRequest {
    CoreRequest {
        id: 1,
        requester_id: 7,
        target: RequestTarget::Movie {
            tmdb_id: TmdbId::try_from(550_u32).expect("tmdb"),
        },
        target_title: title.to_owned(),
        target_year: Some(1999),
        target_poster_url: None,
        status: RequestStatus::Pending,
        partial: None,
        created_at: 100,
        decided_at: None,
        decided_by: None,
        decline_reason: None,
        turned_on_new_seasons: false,
    }
}

#[test]
fn searchable_matches_a_title_substring() {
    let haystack = searchable(&movie_request("Fight Club")).to_lowercase();
    assert!(haystack.contains("fight"), "title substring must match");
    assert!(haystack.contains("club"));
    assert!(
        !haystack.contains("matrix"),
        "an unrelated needle must not match"
    );
}

#[test]
fn searchable_still_matches_on_kind_and_ids() {
    let haystack = searchable(&movie_request("Fight Club")).to_lowercase();
    assert!(haystack.contains("movie"), "kind still searchable");
    assert!(haystack.contains("550"), "tmdb id still searchable");
}

#[test]
fn admin_view_serves_each_target_kind_as_its_word() {
    let series = CoreRequest {
        target: RequestTarget::Series {
            tvdb_id: TvdbId::try_from(81189_u32).expect("tvdb"),
            tmdb_id: None,
        },
        ..movie_request("Breaking Bad")
    };
    for (request, kind) in [(movie_request("Fight Club"), "movie"), (series, "series")] {
        let served =
            serde_json::to_value(AdminRequestView::new(request, None, None)).expect("serialize");
        assert_eq!(serde_json::json!(kind), served["kind"]);
    }
}

#[tokio::test]
async fn admin_approve_records_operator_and_adds_to_library() {
    let (app, key, storage, _dir) = router_with_portal().await;
    let user_id = seed_user(&storage, "ivan").await;
    let created = storage
        .requests()
        .create(&cider_storage::NewRequest {
            requester_id: user_id,
            target: cider_core::RequestTarget::Movie {
                tmdb_id: cider_core::TmdbId::try_from(550u32).unwrap(),
            },
            target_title: "Fight Club".to_owned(),
            target_year: Some(1999),
            target_poster_url: None,
            partial: None,
            created_at: 1,
        })
        .await
        .expect("create");

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/admin/requests/{}/approve", created.id))
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("approve");
    assert_eq!(StatusCode::OK, resp.status());
    let stored = storage
        .requests()
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(RequestStatus::Approved, stored.status);
    assert_eq!(
        None, stored.decided_by,
        "an operator approval stores no decider user FK",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_approval_whose_operator_left_during_the_add_still_commits() {
    let ops = Arc::new(FakeRequestOps::new());
    let gate = ops.hold_the_add();
    let (app, key, storage, _dir) = router_with_request_ops(Some(ops)).await;
    let user_id = seed_user(&storage, "sam").await;
    seed_library_movie(&storage, 550, false, false).await;
    let created = storage
        .requests()
        .create(&NewRequest {
            requester_id: user_id,
            target: RequestTarget::Movie {
                tmdb_id: TmdbId::try_from(550_u32).expect("tmdb"),
            },
            target_title: "Fight Club".to_owned(),
            target_year: Some(1999),
            target_poster_url: None,
            partial: None,
            created_at: 1,
        })
        .await
        .expect("create");

    leave_during_the_add(
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/admin/requests/{}/approve", created.id))
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .body(Body::empty())
                .expect("a request"),
        ),
        gate,
    )
    .await;

    let stored = storage
        .requests()
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(
        (RequestStatus::Approved, true),
        (stored.status, is_monitored(&storage, 550).await),
        "the approval that began commits and monitors the movie",
    );
    storage.close().await;
}

#[tokio::test]
async fn admin_decline_records_the_reason() {
    let (app, key, storage, _dir) = router_with_portal().await;
    let user_id = seed_user(&storage, "ivan").await;
    let created = storage
        .requests()
        .create(&cider_storage::NewRequest {
            requester_id: user_id,
            target: cider_core::RequestTarget::Movie {
                tmdb_id: cider_core::TmdbId::try_from(550u32).unwrap(),
            },
            target_title: "Fight Club".to_owned(),
            target_year: Some(1999),
            target_poster_url: None,
            partial: None,
            created_at: 1,
        })
        .await
        .expect("create");

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/admin/requests/{}/decline", created.id))
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"reason":"out of scope"}"#))
                .unwrap(),
        )
        .await
        .expect("decline");
    assert_eq!(StatusCode::OK, resp.status());
    let stored = storage
        .requests()
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(RequestStatus::Declined, stored.status);
    assert_eq!(Some("out of scope".to_owned()), stored.decline_reason);
    storage.close().await;
}

#[tokio::test]
async fn the_operator_sees_why_an_approved_request_has_not_arrived() {
    let (app, key, storage, _dir) = router_with_portal().await;
    let user_id = seed_user(&storage, "sam").await;
    let in_cinemas = seed_approved_movie_waiting_for_cinemas(&storage, user_id, 20).await;

    let resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/admin/requests?status=approved")
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("list");
    assert_eq!(StatusCode::OK, resp.status());
    let body = json_body(resp).await;

    assert_eq!(
        (
            "waiting_for_release".to_owned(),
            "cinema".to_owned(),
            in_cinemas.strftime("%Y-%m-%d").to_string(),
        ),
        waiting_line(&body),
        "the approved row carries the title's real state, not a blanket awaiting-import: {body}",
    );
    storage.close().await;
}

async fn seed_two_requests(storage: &Storage) -> i64 {
    let user_id = seed_user(storage, "ivan").await;
    storage
        .requests()
        .create(&cider_storage::NewRequest {
            requester_id: user_id,
            target: cider_core::RequestTarget::Movie {
                tmdb_id: cider_core::TmdbId::try_from(550u32).unwrap(),
            },
            target_title: "Fight Club".to_owned(),
            target_year: Some(1999),
            target_poster_url: None,
            partial: None,
            created_at: 1,
        })
        .await
        .expect("movie request");
    let series = storage
        .requests()
        .create(&cider_storage::NewRequest {
            requester_id: user_id,
            target: cider_core::RequestTarget::Series {
                tvdb_id: cider_core::TvdbId::try_from(81189u32).unwrap(),
                tmdb_id: None,
            },
            target_title: "Breaking Bad".to_owned(),
            target_year: Some(2008),
            target_poster_url: None,
            partial: None,
            created_at: 2,
        })
        .await
        .expect("series request");
    storage
        .requests()
        .decide(
            series.id,
            &cider_storage::RequestDecision {
                from: RequestStatus::Pending,
                status: RequestStatus::Declined,
                decided_at: 3,
                decided_by: None,
                decline_reason: Some("nope".to_owned()),
            },
        )
        .await
        .expect("decline");
    user_id
}

async fn get_admin(app: &axum::Router, key: &str, uri: &str) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("get");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8(bytes.to_vec()).expect("utf-8"))
}

#[tokio::test]
async fn admin_list_requests_filters_by_status() {
    let (app, key, storage, _dir) = router_with_portal().await;
    seed_two_requests(&storage).await;

    // No filter → both the movie (pending) and the series (declined).
    let (status, all) = get_admin(&app, &key, "/api/admin/requests").await;
    assert_eq!(StatusCode::OK, status);
    assert!(all.contains("550") && all.contains("81189"), "{all}");

    // status=pending → only the movie.
    let (_s, pending) = get_admin(&app, &key, "/api/admin/requests?status=pending").await;
    assert!(pending.contains("550"), "{pending}");
    assert!(!pending.contains("81189"), "{pending}");

    let (_s, filtered) = get_admin(&app, &key, "/api/admin/requests?q=81189").await;
    assert!(filtered.contains("81189"), "{filtered}");
    assert!(!filtered.contains("550"), "{filtered}");
    storage.close().await;
}

#[tokio::test]
async fn admin_list_requests_with_unknown_status_is_400() {
    let (app, key, storage, _dir) = router_with_portal().await;
    let (status, _body) = get_admin(&app, &key, "/api/admin/requests?status=bogus").await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    storage.close().await;
}

// The `library_id` each row of `GET /api/admin/requests` carries, keyed
// by the row's external id (`tmdb_id` for a movie, `tvdb_id` for a series).
async fn admin_library_ids(
    app: &axum::Router,
    key: &str,
) -> std::collections::HashMap<u64, serde_json::Value> {
    let (status, body) = get_admin(app, key, "/api/admin/requests").await;
    assert_eq!(StatusCode::OK, status, "{body}");
    let rows: Vec<serde_json::Value> = serde_json::from_str(&body).expect("json");
    rows.into_iter()
        .map(|row| {
            let external = row["tvdb_id"]
                .as_u64()
                .or_else(|| row["tmdb_id"].as_u64())
                .expect("external id");
            (external, row["library_id"].clone())
        })
        .collect()
}

#[tokio::test]
async fn admin_list_requests_links_each_tracked_title_to_its_library_row() {
    let (app, key, storage, _dir) = router_with_portal().await;
    seed_two_requests(&storage).await;
    seed_library_movie(&storage, 550, true, false).await;
    let movie = storage
        .movies()
        .by_tmdb_id(cider_core::TmdbId::try_from(550u32).expect("tmdb"))
        .await
        .expect("movie lookup")
        .expect("movie row");
    let root = storage
        .root_folders()
        .create(&cider_storage::NewRootFolder {
            path: "/data/tv".to_owned(),
            media_type: cider_core::MediaType::Tv,
            created_at: Timestamp::now(),
        })
        .await
        .expect("tv root");
    let profile = storage
        .quality_profiles()
        .list()
        .await
        .expect("profiles")
        .into_iter()
        .find(|r| r.profile.media_type == cider_core::MediaType::Tv)
        .expect("seeded tv profile");
    let series = storage
        .series()
        .create(&cider_storage::NewSeries {
            tvdb_id: cider_core::TvdbId::try_from(81189u32).expect("tvdb"),
            tmdb_id: None,
            imdb_id: None,
            title: "Breaking Bad".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(2008),
            status: cider_core::SeriesStatus::Ended,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            quality_profile_id: profile.id,
            root_folder_id: root.id,
            path: None,
            added_at: Timestamp::now(),
        })
        .await
        .expect("series");

    let linked = admin_library_ids(&app, &key).await;
    assert_eq!(serde_json::json!(movie.id), linked[&550]);
    assert_eq!(serde_json::json!(series.id), linked[&81189]);

    let _ = storage
        .movies()
        .delete(movie.id)
        .await
        .expect("delete movie");
    let after_delete = admin_library_ids(&app, &key).await;
    assert_eq!(
        serde_json::Value::Null,
        after_delete[&550],
        "a title deleted from the library must not link to its freed id"
    );
    assert_eq!(serde_json::json!(series.id), after_delete[&81189]);
    storage.close().await;
}

#[tokio::test]
async fn admin_list_requests_reads_null_when_the_library_lookup_fails() {
    let (app, key, storage, _dir) = router_with_portal().await;
    seed_two_requests(&storage).await;
    seed_library_movie(&storage, 550, true, false).await;
    cider_test_support::fault::rename_column(&storage, "movies", "genres", "genres_gone").await;

    let linked = admin_library_ids(&app, &key).await;
    assert_eq!(
        serde_json::Value::Null,
        linked[&550],
        "a failed library lookup must read null, not fail the queue"
    );
    storage.close().await;
}

#[tokio::test]
async fn admin_approve_response_links_a_tracked_title() {
    let (app, key, storage, _dir) = router_with_portal().await;
    seed_library_movie(&storage, 550, true, false).await;
    let movie = storage
        .movies()
        .by_tmdb_id(cider_core::TmdbId::try_from(550u32).expect("tmdb"))
        .await
        .expect("movie lookup")
        .expect("movie row");
    let user_id = seed_user(&storage, "ivan").await;
    let created = storage
        .requests()
        .create(&cider_storage::NewRequest {
            requester_id: user_id,
            target: cider_core::RequestTarget::Movie {
                tmdb_id: cider_core::TmdbId::try_from(550u32).unwrap(),
            },
            target_title: "Fight Club".to_owned(),
            target_year: Some(1999),
            target_poster_url: None,
            partial: None,
            created_at: 1,
        })
        .await
        .expect("create");

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/admin/requests/{}/approve", created.id))
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("approve");
    assert_eq!(StatusCode::OK, resp.status());
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    let view: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(serde_json::json!(movie.id), view["library_id"]);
    storage.close().await;
}
