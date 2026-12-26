// What reaches the production log of a request whose browser left before its answer.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::Request;
use cider_api::{RequestOps, RouterDeps, build_router};
use cider_common::auth::session::SessionStore as _;
use cider_common::log_capture::LogCapture;
use cider_core::{RequestTarget, Role, SeasonPartial, TargetSummary, TmdbId, TvdbId};
use cider_events::{LibraryPublisher, NoopLibraryPublisher};
use cider_requests::{
    LibraryError, MetadataLookupError, RequestLibrary, RequestMetadata, SeriesListing, TitleHold,
};
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{ApprovedTitle, SqliteSessionStore};
use jiff::Timestamp;
use tokio::sync::oneshot;
use tower::ServiceExt as _;

type Found = Result<Option<TargetSummary>, MetadataLookupError>;

const UNHEARD: &str = "its failure is not recorded";

struct HeldLookup {
    begun: oneshot::Sender<()>,
    found: oneshot::Receiver<Found>,
    ended: oneshot::Sender<()>,
}

// Answers one movie lookup, once the test lets it; nothing else is asked of it.
struct OneLookup {
    held: Mutex<Option<HeldLookup>>,
    publisher: NoopLibraryPublisher,
}

#[async_trait]
impl RequestMetadata for OneLookup {
    async fn movie_summary(&self, _tmdb_id: TmdbId) -> Found {
        let held = self.held.lock().expect("held lock").take();
        let HeldLookup {
            begun,
            found,
            ended,
        } = held.expect("one lookup");
        begun.send(()).expect("the test awaits the lookup");
        let found = found.await.expect("the test answers the lookup");
        ended.send(()).expect("the test awaits the lookup's end");
        found
    }
    async fn series_listing(
        &self,
        _tvdb_id: TvdbId,
    ) -> Result<Option<SeriesListing>, MetadataLookupError> {
        Ok(None)
    }
}

#[async_trait]
impl RequestLibrary for OneLookup {
    async fn add_movie(&self, _tmdb_id: TmdbId) -> Result<ApprovedTitle, LibraryError> {
        Err(LibraryError::TitleBusy)
    }
    async fn add_series(
        &self,
        _tvdb_id: TvdbId,
        _partial: Option<&SeasonPartial>,
    ) -> Result<ApprovedTitle, LibraryError> {
        Err(LibraryError::TitleBusy)
    }
    async fn hold(&self, _target: RequestTarget) -> Result<Box<dyn TitleHold + '_>, LibraryError> {
        Err(LibraryError::TitleBusy)
    }
    fn start_search(&self, _target: RequestTarget, _id: i64) {}
}

impl RequestOps for OneLookup {
    fn metadata(&self) -> &dyn RequestMetadata {
        self
    }
    fn library(&self) -> &dyn RequestLibrary {
        self
    }
    fn library_publisher(&self) -> &dyn LibraryPublisher {
        &self.publisher
    }
}

// The caller runs on a single-threaded runtime, which runs the request's task
// only while the test awaits: once the lookup's end is told, the task has ended.
async fn leave_during_the_lookup(tmdb_id: u32, found: Found) {
    let TestStorage { storage, dir: _dir } = storage().await;
    let member = storage
        .users()
        .create("sam", "!seed", Role::User, 1)
        .await
        .expect("a member")
        .id;
    let session = SqliteSessionStore::new(storage.pool().clone())
        .create_session(member, 86_400, Timestamp::now().as_second(), None, None)
        .await
        .expect("a session");
    let (begun_tx, begun) = oneshot::channel();
    let (answer, found_rx) = oneshot::channel();
    let (ended_tx, ended) = oneshot::channel();
    let (router, _token) = build_router(RouterDeps {
        request_ops: Some(Arc::new(OneLookup {
            held: Mutex::new(Some(HeldLookup {
                begun: begun_tx,
                found: found_rx,
                ended: ended_tx,
            })),
            publisher: NoopLibraryPublisher,
        })),
        ..RouterDeps::for_tests(storage.clone())
    });
    let mut response = Box::pin(
        router.oneshot(
            Request::post("/api/request/movies")
                .header("cookie", format!("cider_session={}", session.id))
                .header("x-csrf-token", session.csrf_token.as_str())
                .header("content-type", "application/json")
                .body(Body::from(format!(r#"{{"tmdb_id":{tmdb_id}}}"#)))
                .expect("a request"),
        ),
    );

    tokio::select! {
        early = &mut response => panic!("the answer waits for the lookup, got {early:?}"),
        begun = begun => begun.expect("the lookup begins"),
    }
    drop(response);
    answer
        .send(found)
        .expect("the request outlives its dropped answer");
    ended.await.expect("the lookup ends");
}

#[tokio::test(flavor = "current_thread")]
async fn a_failure_nobody_waits_for_is_logged_with_its_route() {
    let capture = LogCapture::ciderd();

    leave_during_the_lookup(
        550,
        Err(MetadataLookupError::Failed {
            reason: "MARK_lookup_failed".to_owned(),
        }),
    )
    .await;

    assert!(
        capture.has_line_with(&[
            " WARN ",
            "route=/api/request/movies",
            UNHEARD,
            "MARK_lookup_failed"
        ]),
        "the failed lookup is logged; log:\n{}",
        capture.text(),
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_refusal_nobody_waits_for_is_not_logged() {
    let capture = LogCapture::ciderd();

    leave_during_the_lookup(4_242, Ok(None)).await;

    assert!(
        !capture.has_line_with(&["id 4242"]),
        "an unknown movie is the requester's own mistake; log:\n{}",
        capture.text(),
    );
}
