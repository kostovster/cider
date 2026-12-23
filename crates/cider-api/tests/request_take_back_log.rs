// The lines have to reach the production log, whose filter holds `cider_api` at WARN unless a directive names the module.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use cider_api::{RequestOps, RouterDeps, build_router};
use cider_common::auth::session::SessionStore as _;
use cider_common::log_capture::LogCapture;
use cider_core::{
    DownloadClientKind, GrabTargetKind, MediaType, RequestTarget, Role, SeasonPartial,
    TargetSummary, TmdbId, TvdbId,
};
use cider_events::{LibraryPublisher, NoopLibraryPublisher};
use cider_requests::{
    LibraryError, MetadataLookupError, RequestLibrary, RequestMetadata, SeriesListing, TitleHold,
};
use cider_storage::repo::ApprovedTitle;
use cider_storage::test_util::{self, Placement, TestStorage, storage};
use cider_storage::{GrabTarget, NewGrab, NewRequest, SqliteSessionStore, Storage};
use jiff::Timestamp;
use tower::ServiceExt as _;

// Only the hold is asked of it: a take-back looks nothing up and adds nothing.
struct QuietLibrary(NoopLibraryPublisher);

impl TitleHold for QuietLibrary {}

#[async_trait]
impl RequestMetadata for QuietLibrary {
    async fn movie_summary(
        &self,
        _tmdb_id: TmdbId,
    ) -> Result<Option<TargetSummary>, MetadataLookupError> {
        Ok(None)
    }
    async fn series_listing(
        &self,
        _tvdb_id: TvdbId,
    ) -> Result<Option<SeriesListing>, MetadataLookupError> {
        Ok(None)
    }
}

#[async_trait]
impl RequestLibrary for QuietLibrary {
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
        Ok(Box::new(Self(NoopLibraryPublisher)))
    }
    fn start_search(&self, _target: RequestTarget, _id: i64) {}
}

impl RequestOps for QuietLibrary {
    fn metadata(&self) -> &dyn RequestMetadata {
        self
    }
    fn library(&self) -> &dyn RequestLibrary {
        self
    }
    fn library_publisher(&self) -> &dyn LibraryPublisher {
        &self.0
    }
}

const CLIENT: i64 = 1;
const GONE_CLIENT: i64 = 2;
const LINES: [&[&str]; 3] = [
    &[
        " INFO ",
        "a requester took an approved request back",
        "request_id=1",
        "title=Fight Club",
        "library=\"removed\"",
        "MARK_left",
        "MARK_shared",
    ],
    &[
        " INFO ",
        "another grab waits on it",
        "download_client=1",
        "MARK_shared",
    ],
    &[
        " WARN ",
        "remove it there by hand",
        "download_client=2",
        "MARK_left",
    ],
];

// Its movie downloads on a client that is not set up any more and, for another
// title's grab too, on one that is.
async fn downloading_request(storage: &Storage, member: i64) -> (i64, i64) {
    let placement = Placement::on_seeded_profile(storage, MediaType::Movies, "/movies").await;
    let movie = storage
        .movies()
        .create(&test_util::new_movie(550, "Fight Club", placement))
        .await
        .expect("a movie");
    let request = storage
        .requests()
        .create(&NewRequest {
            requester_id: member,
            target: RequestTarget::Movie {
                tmdb_id: movie.tmdb_id,
            },
            target_title: "Fight Club".to_owned(),
            target_year: None,
            target_poster_url: None,
            partial: None,
            created_at: 1,
        })
        .await
        .expect("a request");
    storage
        .movies()
        .set_monitored(movie.id, false)
        .await
        .expect("the movie waits for its approval");
    let title = ApprovedTitle {
        id: movie.id,
        added: true,
    };
    storage
        .requests()
        .approve(request.id, title, 2, None)
        .await
        .expect("the approval");
    let requested = GrabTarget {
        kind: GrabTargetKind::Movie,
        id: movie.id,
    };
    let another = GrabTarget {
        kind: GrabTargetKind::Series,
        id: 7,
    };
    test_util::seed_title(storage, another).await;
    for (download_client, external_id, title) in [
        (GONE_CLIENT, "MARK_left", requested),
        (CLIENT, "MARK_shared", requested),
        (CLIENT, "MARK_shared", another),
    ] {
        storage
            .grab_history()
            .insert(&NewGrab {
                download_client,
                external_id: Some(external_id.to_owned()),
                media_target: Some(title),
                ..test_util::new_grab("release", "Fight.Club", 3)
            })
            .await
            .expect("a grab");
    }
    (request.id, movie.id)
}

#[tokio::test]
async fn a_request_taken_back_logs_what_went_and_each_download_that_stays() {
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .download_clients()
        .create(&test_util::new_download_client(
            "qbit",
            DownloadClientKind::Qbittorrent,
            "https://qbit.example",
        ))
        .await
        .expect("a client");
    let member = storage
        .users()
        .create("sam", "!seed", Role::User, 1)
        .await
        .expect("a member")
        .id;
    let (request_id, movie_id) = downloading_request(&storage, member).await;
    let session = SqliteSessionStore::new(storage.pool().clone())
        .create_session(member, 86_400, Timestamp::now().as_second(), None, None)
        .await
        .expect("a session");
    let (router, _token) = build_router(RouterDeps {
        request_ops: Some(Arc::new(QuietLibrary(NoopLibraryPublisher))),
        ..RouterDeps::for_tests(storage.clone())
    });

    let response = router
        .oneshot(
            Request::delete(format!("/api/request/me/requests/{request_id}"))
                .header("cookie", format!("cider_session={}", session.id))
                .header("x-csrf-token", session.csrf_token.as_str())
                .body(Body::empty())
                .expect("a request"),
        )
        .await
        .expect("a response");
    tokio::time::timeout(Duration::from_secs(20), async {
        while !LINES.iter().all(|line| capture.has_line_with(line)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_elapsed| panic!("a line is missing; log:\n{}", capture.text()));

    assert_eq!(
        (StatusCode::NO_CONTENT, None, None),
        (
            response.status(),
            storage
                .requests()
                .by_id(request_id)
                .await
                .expect("the request reads"),
            storage
                .movies()
                .by_id(movie_id)
                .await
                .expect("the movie reads"),
        ),
    );
}
