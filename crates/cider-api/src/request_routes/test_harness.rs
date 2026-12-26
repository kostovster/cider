use std::convert::Infallible;
use std::sync::Arc;

use axum::Router;
use axum::http::header;
use axum::response::Response;
use cider_core::{
    MediaType, QualityProfile, QualityTier, RequestStatus, RequestTarget, Role, TmdbId,
};
use cider_storage::test_util::{self, Placement};
use cider_storage::{
    NewMovie, NewQualityProfile, NewRequest, NewRootFolder, RequestDecision, Storage,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use tempfile::TempDir;

use crate::request_routes::RequestOps;
use crate::request_routes::test_fake::{AddGate, FakeRequestOps};
use crate::router::RouterDeps;
use crate::router::test_harness::{authed_router_over, deps};
pub use crate::test_util::seed_session;

pub const SESSION_COOKIE: &str = "cider_session";

pub const PORTAL_SENTENCE: &str =
    "request portal disabled: set a TMDB API key in Settings → Media servers";

pub async fn router_with_portal() -> (Router, String, Storage, TempDir) {
    router_with_request_ops(Some(Arc::new(FakeRequestOps::new()))).await
}

pub async fn router_with_request_ops(
    request_ops: Option<Arc<dyn RequestOps>>,
) -> (Router, String, Storage, TempDir) {
    authed_router_over(|storage| RouterDeps {
        request_ops,
        ..deps(storage)
    })
    .await
}

pub async fn seed_user(storage: &Storage, username: &str) -> i64 {
    storage
        .users()
        .create(username, "!seed", Role::User, 1)
        .await
        .expect("user")
        .id
}

// Seed a `users` row (username `user{n}`) plus a live unified session,
// returning the session id, its CSRF token, and the user id.
pub async fn seed_user_session(storage: &Storage, n: i64) -> (String, String, i64) {
    let uid = seed_user(storage, &format!("user{n}")).await;
    let (session, csrf) = seed_session(storage, uid).await;
    (session, csrf, uid)
}

pub fn cookie(name: &str, value: &str) -> (header::HeaderName, String) {
    (header::COOKIE, format!("{name}={value}"))
}

pub fn api_key(key: &str) -> (header::HeaderName, String) {
    (header::AUTHORIZATION, format!("Bearer {key}"))
}

// Store Fight Club (tmdb 550) as a monitored, file-less movie whose
// cinema release is `cinema_in_days` away, with a request for it from
// `requester_id` approved, returning the cinema release date.
pub async fn seed_approved_movie_waiting_for_cinemas(
    storage: &Storage,
    requester_id: i64,
    cinema_in_days: i64,
) -> Timestamp {
    let now = Timestamp::now();
    let in_cinemas = now + SignedDuration::from_hours(24 * cinema_in_days);
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/data/movies".to_owned(),
            media_type: MediaType::Movies,
            created_at: now,
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                upgrade_allowed: false,
                ..test_util::quality_profile(
                    "HD",
                    MediaType::Movies,
                    &[QualityTier::WebDl1080p],
                    QualityTier::WebDl1080p,
                )
            },
            created_at: now,
        })
        .await
        .expect("profile");
    let tmdb_id = TmdbId::try_from(550u32).unwrap();
    let placement = Placement {
        root_folder_id: root.id,
        quality_profile_id: profile.id,
    };
    storage
        .movies()
        .create(&NewMovie {
            year: Some(1999),
            in_cinemas_at: Some(in_cinemas),
            digital_release_at: Some(in_cinemas + SignedDuration::from_hours(24 * 90)),
            added_at: now,
            ..test_util::new_movie(tmdb_id.get(), "Fight Club", placement)
        })
        .await
        .expect("movie");
    let request = storage
        .requests()
        .create(&NewRequest {
            requester_id,
            target: RequestTarget::Movie { tmdb_id },
            target_title: "Fight Club".to_owned(),
            target_year: Some(1999),
            target_poster_url: None,
            partial: None,
            created_at: 1,
        })
        .await
        .expect("create");
    storage
        .requests()
        .decide(
            request.id,
            &RequestDecision {
                from: RequestStatus::Pending,
                status: RequestStatus::Approved,
                decided_at: 2,
                decided_by: None,
                decline_reason: None,
            },
        )
        .await
        .expect("approve");
    in_cinemas
}

// Drops `answer` while the library add waits at `gate`, as a closed connection
// and the router's time limit do, then lets the add go and waits for the search
// that follows an approval.
pub async fn leave_during_the_add<A>(answer: A, gate: AddGate)
where
    A: Future<Output = Result<Response, Infallible>>,
{
    let AddGate {
        begun,
        go,
        searched,
    } = gate;
    let mut answer = Box::pin(answer);
    tokio::select! {
        early = &mut answer => panic!("the answer waits for the add, got {early:?}"),
        begun = begun => begun.expect("the add begins"),
    }
    drop(answer);
    go.send(()).expect("the add outlives the answer");
    searched
        .await
        .expect("the approval commits and starts the search");
}

pub async fn is_monitored(storage: &Storage, tmdb_id: u32) -> bool {
    storage
        .movies()
        .by_tmdb_id(TmdbId::try_from(tmdb_id).expect("tmdb id"))
        .await
        .expect("the movie reads")
        .expect("the movie is in the library")
        .monitored
}

pub async fn json_body(resp: Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    serde_json::from_slice(&bytes).expect("json body")
}

// The served status line of the first request in `body`: its kind, the
// release it waits for and that release's day.
pub fn waiting_line(body: &Value) -> (String, String, String) {
    let progress = &body[0]["progress"];
    (
        progress["kind"].as_str().unwrap_or_default().to_owned(),
        progress["release"].as_str().unwrap_or_default().to_owned(),
        progress["on"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(10)
            .collect(),
    )
}

// Seed a monitored movie library row for `tmdb_id`. When `with_file`, an
// imported `movie_files` row is attached so the browse `available` flag
// reads true; without it the row is present but file-less (the
// requested-but-not-imported state).
pub async fn seed_library_movie(storage: &Storage, tmdb_id: u32, monitored: bool, with_file: bool) {
    let root = storage
        .root_folders()
        .create(&cider_storage::NewRootFolder {
            path: "/data/movies".to_owned(),
            media_type: cider_core::MediaType::Movies,
            created_at: Timestamp::now(),
        })
        .await
        .expect("root folder");
    let profile = storage
        .quality_profiles()
        .list()
        .await
        .expect("profiles")
        .into_iter()
        .find(|r| r.profile.media_type == cider_core::MediaType::Movies)
        .expect("seeded movies profile");
    let placement = Placement {
        root_folder_id: root.id,
        quality_profile_id: profile.id,
    };
    let movie = storage
        .movies()
        .create(&cider_storage::NewMovie {
            year: Some(1999),
            monitored,
            added_at: Timestamp::now(),
            ..test_util::new_movie(tmdb_id, "Fight Club", placement)
        })
        .await
        .expect("movie");
    if with_file {
        storage
            .movie_files()
            .insert(&cider_storage::test_util::movie_file(
                movie.id,
                "/data/movies/fight-club.mkv".to_owned(),
                8_000_000_000,
                cider_core::QualityTier::BluRay1080p,
                Timestamp::now(),
            ))
            .await
            .expect("movie file");
    }
}
