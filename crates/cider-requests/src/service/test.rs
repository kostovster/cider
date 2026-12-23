#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jiff::Timestamp;
use tempfile::TempDir;

use cider_common::error::CiderError;
use cider_core::{
    GrabTargetKind, MediaType, QualityProfile, QualityTier, Request, RequestStatus, RequestTarget,
    RequestTargetKind, Role, SeasonPartial, SeriesStatus, TargetSummary, TmdbId, TvdbId,
};
use cider_events::{
    BusConfig, EventBus, LibraryChange, LibraryChangeAction, LibraryPublisher,
    NoopLibraryPublisher, Subscriber,
};
use cider_storage::repo::{ApprovedTitle, LeftDownload, NewRequest, RequestDecision, TakenBack};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{
    GrabTarget, NewEpisode, NewGrab, NewMovie, NewQualityProfile, NewRootFolder, NewSeason,
    NewSeries, Storage, UserUpdate,
};
use cider_test_support::fault;

use super::{Approver, ImportedTarget, RequestService};

use crate::error::RequestError;
use crate::ports::{
    LibraryError, MetadataLookupError, RequestLibrary, RequestMetadata, SeriesListing, TitleHold,
};

fn auto_approved() -> UserUpdate {
    UserUpdate {
        auto_approve: Some(true),
        ..UserUpdate::default()
    }
}

fn tmdb() -> TmdbId {
    TmdbId::try_from(550_u32).expect("valid tmdb id")
}

fn tvdb() -> TvdbId {
    TvdbId::try_from(81189_u32).expect("valid tvdb id")
}

fn no_downloads() -> HashMap<(GrabTargetKind, i64), f32> {
    HashMap::new()
}

struct StubMetadata {
    summary: TargetSummary,
    absent_tmdb: Option<TmdbId>,
    absent_tvdb: Option<TvdbId>,
}

impl StubMetadata {
    fn known(title: &str) -> Self {
        Self {
            summary: TargetSummary {
                title: title.to_owned(),
                year: Some(1999),
                poster_url: Some("https://image.example/poster.jpg".to_owned()),
            },
            absent_tmdb: None,
            absent_tvdb: None,
        }
    }

    fn absent_movie(tmdb_id: TmdbId) -> Self {
        Self {
            summary: TargetSummary {
                title: "irrelevant".to_owned(),
                year: None,
                poster_url: None,
            },
            absent_tmdb: Some(tmdb_id),
            absent_tvdb: None,
        }
    }
}

#[async_trait]
impl RequestMetadata for StubMetadata {
    async fn movie_summary(
        &self,
        tmdb_id: TmdbId,
    ) -> Result<Option<TargetSummary>, MetadataLookupError> {
        if self.absent_tmdb == Some(tmdb_id) {
            return Ok(None);
        }
        Ok(Some(self.summary.clone()))
    }
    async fn series_listing(
        &self,
        tvdb_id: TvdbId,
    ) -> Result<Option<SeriesListing>, MetadataLookupError> {
        if self.absent_tvdb == Some(tvdb_id) {
            return Ok(None);
        }
        Ok(Some(SeriesListing {
            summary: self.summary.clone(),
            seasons: (0..=5).collect(),
        }))
    }
}

struct LibraryRows {
    storage: Storage,
    movie_root: i64,
    movie_profile: i64,
    tv_root: i64,
    tv_profile: i64,
}

impl LibraryRows {
    async fn seeded(storage: &Storage) -> Self {
        Self {
            storage: storage.clone(),
            movie_root: root_folder(storage, "/data/movies", MediaType::Movies).await,
            movie_profile: quality_profile(storage, MediaType::Movies).await,
            tv_root: root_folder(storage, "/data/tv", MediaType::Tv).await,
            tv_profile: quality_profile(storage, MediaType::Tv).await,
        }
    }

    async fn movie_id(&self, tmdb_id: TmdbId) -> Option<i64> {
        self.storage
            .movies()
            .by_tmdb_id(tmdb_id)
            .await
            .expect("movie read")
            .map(|movie| movie.id)
    }

    async fn series_id(&self, tvdb_id: TvdbId) -> Option<i64> {
        self.storage
            .series()
            .by_tvdb_id(tvdb_id)
            .await
            .expect("series read")
            .map(|series| series.id)
    }

    async fn movie(&self, tmdb_id: TmdbId, monitored: bool) -> i64 {
        match self.movie_id(tmdb_id).await {
            Some(id) => id,
            None => {
                self.storage
                    .movies()
                    .create(&NewMovie {
                        year: Some(1999),
                        monitored,
                        added_at: Timestamp::UNIX_EPOCH,
                        ..test_util::new_movie(
                            tmdb_id.get(),
                            "Fight Club",
                            Placement {
                                root_folder_id: self.movie_root,
                                quality_profile_id: self.movie_profile,
                            },
                        )
                    })
                    .await
                    .expect("movie")
                    .id
            }
        }
    }

    // A movie the library does not hold yet arrives unmonitored, as one
    // whose file reached the cutoff does.
    async fn import_movie(&self, tmdb_id: TmdbId) {
        let movie_id = self.movie(tmdb_id, false).await;
        self.storage
            .movie_files()
            .insert(&test_util::movie_file(
                movie_id,
                format!("/data/movies/{movie_id}.mkv"),
                1_000,
                QualityTier::WebDl1080p,
                Timestamp::UNIX_EPOCH,
            ))
            .await
            .expect("movie file");
    }

    async fn series(&self, tvdb_id: TvdbId) -> i64 {
        match self.series_id(tvdb_id).await {
            Some(id) => id,
            None => {
                self.storage
                    .series()
                    .create(&NewSeries {
                        year: Some(2002),
                        status: SeriesStatus::Ended,
                        added_at: Timestamp::UNIX_EPOCH,
                        ..test_util::new_series(
                            tvdb_id.get(),
                            "The Wire",
                            Placement {
                                root_folder_id: self.tv_root,
                                quality_profile_id: self.tv_profile,
                            },
                        )
                    })
                    .await
                    .expect("series")
                    .id
            }
        }
    }

    async fn wanting_season(&self, tvdb_id: TvdbId, number: u16) -> i64 {
        let series_id = self.series(tvdb_id).await;
        let season = self
            .storage
            .seasons()
            .create(&NewSeason {
                series_id,
                number,
                monitored: true,
            })
            .await
            .expect("season");
        self.storage
            .episodes()
            .create(&NewEpisode {
                series_id,
                season_id: season.id,
                number: 1,
                absolute_number: None,
                title: None,
                aired_at: Some(Timestamp::UNIX_EPOCH),
                monitored: true,
            })
            .await
            .expect("episode")
            .id
    }

    async fn file_episode(&self, episode_id: i64) {
        let files = self.storage.episode_files();
        let file = files
            .create(&test_util::episode_file(
                format!("/data/tv/{episode_id}.mkv"),
                1_000,
                Some(QualityTier::WebDl1080p),
                None,
                Timestamp::UNIX_EPOCH,
            ))
            .await
            .expect("episode file");
        files.attach(file.id, &[episode_id]).await.expect("attach");
    }

    async fn delete_movie(&self, tmdb_id: TmdbId) {
        let id = self.movie_id(tmdb_id).await.expect("movie row");
        self.storage
            .movies()
            .delete(id)
            .await
            .expect("delete movie");
    }

    async fn delete_series(&self, tvdb_id: TvdbId) {
        let id = self.series_id(tvdb_id).await.expect("series row");
        self.storage
            .series()
            .delete(id)
            .await
            .expect("delete series");
    }
}

struct RecordingLibrary {
    movie_adds: Mutex<Vec<TmdbId>>,
    series_adds: Mutex<Vec<(TvdbId, Option<SeasonPartial>)>>,
    searches: Mutex<Vec<(RequestTarget, i64)>>,
    holds: Mutex<Vec<RequestTarget>>,
    failing: AtomicBool,
    busy: AtomicBool,
    rows: Arc<LibraryRows>,
}

impl RecordingLibrary {
    fn over(rows: Arc<LibraryRows>) -> Self {
        Self {
            movie_adds: Mutex::default(),
            series_adds: Mutex::default(),
            searches: Mutex::default(),
            holds: Mutex::default(),
            failing: AtomicBool::default(),
            busy: AtomicBool::default(),
            rows,
        }
    }
    fn searches(&self) -> Vec<(RequestTarget, i64)> {
        self.searches.lock().expect("lock").clone()
    }
    fn movie_adds(&self) -> Vec<TmdbId> {
        self.movie_adds.lock().expect("lock").clone()
    }
    fn series_adds(&self) -> Vec<(TvdbId, Option<SeasonPartial>)> {
        self.series_adds.lock().expect("lock").clone()
    }
    fn holds(&self) -> Vec<RequestTarget> {
        self.holds.lock().expect("lock").clone()
    }
    fn fail_adds(&self, failing: bool) {
        self.failing.store(failing, Ordering::SeqCst);
    }
    fn refusal(&self) -> Result<(), LibraryError> {
        if self.failing.load(Ordering::SeqCst) {
            Err(LibraryError::Failed {
                reason: "no Movies root folder configured".to_owned(),
            })
        } else {
            Ok(())
        }
    }
}

#[async_trait]
impl RequestLibrary for RecordingLibrary {
    async fn add_movie(&self, tmdb_id: TmdbId) -> Result<ApprovedTitle, LibraryError> {
        self.refusal()?;
        self.movie_adds.lock().expect("lock").push(tmdb_id);
        let added = self.rows.movie_id(tmdb_id).await.is_none();
        let id = self.rows.movie(tmdb_id, false).await;
        Ok(ApprovedTitle { id, added })
    }
    async fn add_series(
        &self,
        tvdb_id: TvdbId,
        partial: Option<&SeasonPartial>,
    ) -> Result<ApprovedTitle, LibraryError> {
        self.refusal()?;
        self.series_adds
            .lock()
            .expect("lock")
            .push((tvdb_id, partial.cloned()));
        let added = self.rows.series_id(tvdb_id).await.is_none();
        let id = self.rows.series(tvdb_id).await;
        Ok(ApprovedTitle { id, added })
    }
    async fn hold(&self, target: RequestTarget) -> Result<Box<dyn TitleHold + '_>, LibraryError> {
        if self.busy.load(Ordering::SeqCst) {
            return Err(LibraryError::TitleBusy);
        }
        self.holds.lock().expect("lock").push(target);
        Ok(Box::new(Held))
    }
    fn start_search(&self, target: RequestTarget, id: i64) {
        self.searches.lock().expect("lock").push((target, id));
    }
}

struct Held;

impl TitleHold for Held {}

struct DecidingLibrary<'fixture> {
    inner: &'fixture RecordingLibrary,
    storage: &'fixture Storage,
    request_id: i64,
    status: RequestStatus,
}

#[async_trait]
impl RequestLibrary for DecidingLibrary<'_> {
    async fn add_movie(&self, tmdb_id: TmdbId) -> Result<ApprovedTitle, LibraryError> {
        let row = self.inner.add_movie(tmdb_id).await?;
        self.storage
            .requests()
            .decide(
                self.request_id,
                &RequestDecision {
                    from: RequestStatus::Pending,
                    status: self.status,
                    decided_at: 250,
                    decided_by: None,
                    decline_reason: None,
                },
            )
            .await
            .expect("the racing decision commits");
        Ok(row)
    }
    async fn add_series(
        &self,
        tvdb_id: TvdbId,
        partial: Option<&SeasonPartial>,
    ) -> Result<ApprovedTitle, LibraryError> {
        self.inner.add_series(tvdb_id, partial).await
    }
    async fn hold(&self, target: RequestTarget) -> Result<Box<dyn TitleHold + '_>, LibraryError> {
        self.inner.hold(target).await
    }
    fn start_search(&self, target: RequestTarget, id: i64) {
        self.inner.start_search(target, id);
    }
}

#[derive(Default)]
struct RecordingPublisher {
    changes: Mutex<Vec<LibraryChange>>,
}

impl RecordingPublisher {
    fn changes(&self) -> Vec<LibraryChange> {
        self.changes.lock().expect("lock").clone()
    }
}

impl LibraryPublisher for RecordingPublisher {
    fn publish_library(&self, change: LibraryChange) {
        self.changes.lock().expect("lock").push(change);
    }
}

struct Fixture {
    storage: Storage,
    events: EventBus,
    metadata: StubMetadata,
    rows: Arc<LibraryRows>,
    library: RecordingLibrary,
    publisher: RecordingPublisher,
    _dispatcher: tokio::task::JoinHandle<()>,
    _dir: TempDir,
}

impl Fixture {
    async fn with_metadata(metadata: StubMetadata) -> Self {
        let TestStorage { storage, dir } = storage().await;
        let (events, dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let rows = Arc::new(LibraryRows::seeded(&storage).await);
        Self {
            library: RecordingLibrary::over(Arc::clone(&rows)),
            storage,
            events,
            metadata,
            rows,
            publisher: RecordingPublisher::default(),
            _dispatcher: dispatcher,
            _dir: dir,
        }
    }

    async fn new() -> Self {
        Self::with_metadata(StubMetadata::known("Fight Club")).await
    }

    fn service(&self) -> RequestService<'_> {
        RequestService::new(
            &self.storage,
            &self.events,
            &self.metadata,
            &self.library,
            &self.publisher,
        )
    }

    async fn user(&self, plex_user_id: i64, auto_approve: bool) -> i64 {
        let created = self
            .storage
            .users()
            .create(&format!("user{plex_user_id}"), "!seed", Role::User, 1)
            .await
            .expect("create user");
        if auto_approve {
            self.storage
                .users()
                .update_guarded(created.id, &auto_approved())
                .await
                .expect("set auto approve");
        }
        created.id
    }

    async fn approved_without_library_entry(
        &self,
        requester_id: i64,
        target: RequestTarget,
        created_at: i64,
    ) -> Request {
        let created = self
            .storage
            .requests()
            .create(&NewRequest {
                requester_id,
                target,
                target_title: "Lee Cronin's The Mummy".to_owned(),
                target_year: Some(2026),
                target_poster_url: None,
                partial: None,
                created_at,
            })
            .await
            .expect("create request");
        self.storage
            .requests()
            .decide(
                created.id,
                &RequestDecision {
                    from: RequestStatus::Pending,
                    status: RequestStatus::Approved,
                    decided_at: created_at + 1,
                    decided_by: None,
                    decline_reason: None,
                },
            )
            .await
            .expect("approve");
        created
    }

    async fn stored(&self, id: i64) -> Request {
        self.storage
            .requests()
            .by_id(id)
            .await
            .expect("by_id")
            .expect("present")
    }
}

fn movie_target() -> RequestTarget {
    RequestTarget::Movie { tmdb_id: tmdb() }
}

fn series_target() -> RequestTarget {
    RequestTarget::Series {
        tvdb_id: tvdb(),
        tmdb_id: None,
    }
}

#[tokio::test]
async fn duplicate_series_is_rejected_regardless_of_the_tmdb_cross_reference() {
    // The active-request identity of a series is its TVDB id; the optional
    // TMDB cross-reference is not part of it. A second request for the same
    // series must be rejected even when the two carry a different (or absent)
    // cross-ref, matching the browse surface's tvdb-keyed `requested` flag.
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let with_cross_ref = RequestTarget::Series {
        tvdb_id: tvdb(),
        tmdb_id: Some(tmdb()),
    };
    fx.service()
        .create_request(user, with_cross_ref, None, &no_downloads(), at(100))
        .await
        .expect("first series request");

    let err = fx
        .service()
        .create_request(user, series_target(), None, &no_downloads(), at(200))
        .await
        .expect_err("the same series must be rejected despite a differing cross-ref");
    assert!(matches!(err, RequestError::NotRequestable), "got {err:?}");
}

#[tokio::test]
async fn a_series_stored_without_its_cross_reference_is_refused_when_asked_with_one() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    fx.service()
        .create_request(user, series_target(), None, &no_downloads(), at(100))
        .await
        .expect("first series request, stored without a cross-ref");

    let err = fx
        .service()
        .create_request(
            user,
            RequestTarget::Series {
                tvdb_id: tvdb(),
                tmdb_id: Some(tmdb()),
            },
            None,
            &no_downloads(),
            at(200),
        )
        .await
        .expect_err("the series is keyed on its TVDB id alone");
    assert!(matches!(err, RequestError::NotRequestable), "got {err:?}");
    assert_eq!(
        1,
        fx.storage
            .requests()
            .history(user, 10)
            .await
            .expect("history")
            .len(),
        "no second row is written",
    );
}

#[tokio::test]
async fn duplicate_target_from_same_user_is_rejected_without_a_second_row() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let first = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("first request");
    assert_eq!(RequestStatus::Pending, first.status);

    let err = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(200))
        .await
        .expect_err("a duplicate must be rejected");
    assert!(matches!(err, RequestError::NotRequestable), "got {err:?}");

    let history = fx
        .storage
        .requests()
        .history(user, 10)
        .await
        .expect("history");
    assert_eq!(1, history.len(), "no second row was written");
}

#[tokio::test]
async fn duplicate_movie_across_users_is_rejected_globally() {
    // The Silo case: user A requests a movie, user B's identical ask
    // for the same title is rejected even though it is B's first request.
    let fx = Fixture::new().await;
    let user_a = fx.user(1, false).await;
    let user_b = fx.user(2, false).await;
    fx.service()
        .create_request(user_a, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("user A's request");

    let err = fx
        .service()
        .create_request(user_b, movie_target(), None, &no_downloads(), at(200))
        .await
        .expect_err("user B's duplicate must be rejected globally");
    assert!(matches!(err, RequestError::NotRequestable), "got {err:?}");
}

#[tokio::test]
async fn a_season_ask_on_a_requested_series_is_refused_across_users() {
    // Once user A asks for season 1, the series reads requested for every
    // user until its first files land, and the portal offers it no Request
    // button: user B's ask for season 2 is refused as the button would
    // refuse it, and so is a re-ask for season 1.
    let fx = Fixture::new().await;
    let user_a = fx.user(1, false).await;
    let user_b = fx.user(2, false).await;
    let season_one = SeasonPartial {
        season_numbers: BTreeSet::from([1]),
    };
    fx.service()
        .create_request(
            user_a,
            series_target(),
            Some(season_one),
            &no_downloads(),
            at(100),
        )
        .await
        .expect("user A season 1");

    let err = fx
        .service()
        .create_request(
            user_b,
            series_target(),
            Some(SeasonPartial {
                season_numbers: BTreeSet::from([2]),
            }),
            &no_downloads(),
            at(200),
        )
        .await
        .expect_err("a requested series takes no ask for another season");
    assert!(matches!(err, RequestError::NotRequestable), "got {err:?}");

    let err = fx
        .service()
        .create_request(
            user_b,
            series_target(),
            Some(SeasonPartial {
                season_numbers: BTreeSet::from([1]),
            }),
            &no_downloads(),
            at(300),
        )
        .await
        .expect_err("season 1 is already active");
    assert!(matches!(err, RequestError::NotRequestable), "got {err:?}");
}

#[tokio::test]
async fn whole_series_request_blocks_a_later_partial_season_request() {
    // A whole-series active request covers every season, so a subsequent ask
    // for any specific season is a global duplicate.
    let fx = Fixture::new().await;
    let user_a = fx.user(1, false).await;
    let user_b = fx.user(2, false).await;
    fx.service()
        .create_request(user_a, series_target(), None, &no_downloads(), at(100))
        .await
        .expect("user A whole series");

    let err = fx
        .service()
        .create_request(
            user_b,
            series_target(),
            Some(SeasonPartial {
                season_numbers: BTreeSet::from([3]),
            }),
            &no_downloads(),
            at(200),
        )
        .await
        .expect_err("a season covered by a whole-series request is a duplicate");
    assert!(matches!(err, RequestError::NotRequestable), "got {err:?}");
}

#[tokio::test]
async fn create_snapshots_the_target_summary_onto_the_row() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;

    let created = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");

    assert_eq!("Fight Club", created.target_title);
    assert_eq!(Some(1999), created.target_year);
    assert_eq!(
        Some("https://image.example/poster.jpg".to_owned()),
        created.target_poster_url
    );

    let loaded = fx
        .storage
        .requests()
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("some");
    assert_eq!("Fight Club", loaded.target_title);
    assert_eq!(Some(1999), loaded.target_year);
    assert_eq!(
        Some("https://image.example/poster.jpg".to_owned()),
        loaded.target_poster_url
    );
}

#[tokio::test]
async fn auto_approve_user_movie_request_is_approved_and_added_immediately() {
    let fx = Fixture::new().await;
    let user = fx.user(1, true).await;

    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("auto-approved request");

    assert_eq!(RequestStatus::Approved, request.status);
    assert_eq!(
        vec![tmdb()],
        fx.library.movie_adds(),
        "the movie is added once",
    );
    let stored = fx
        .storage
        .requests()
        .by_id(request.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(RequestStatus::Approved, stored.status);
    assert_eq!(
        None, stored.decided_by,
        "a system approval records no admin"
    );
}

#[tokio::test]
async fn manual_user_request_stays_pending_until_approved() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;

    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");
    assert_eq!(RequestStatus::Pending, request.status);
    assert!(
        fx.library.movie_adds().is_empty(),
        "a pending request adds nothing to the library",
    );

    let approved = fx
        .service()
        .approve_request(request.id, Approver::User(user), at(200))
        .await
        .expect("approve");
    assert_eq!(RequestStatus::Approved, approved.status);
    assert_eq!(Some(user), approved.decided_by);
    assert_eq!(
        vec![tmdb()],
        fx.library.movie_adds(),
        "approval adds the movie",
    );
}

#[tokio::test]
async fn a_failed_library_add_leaves_the_request_pending_and_surfaces_the_error() {
    // An approval whose library add fails must not commit: a request left
    // Approved with no library entity never completes, blocks every user
    // from re-requesting the title, and no transition leaves Approved.
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");
    fx.library.fail_adds(true);

    let err = fx
        .service()
        .approve_request(request.id, Approver::Operator, at(200))
        .await
        .expect_err("a failed library add must fail the approval");

    assert!(
        matches!(err, RequestError::Library(_)),
        "a failed library add surfaces as a Library error: {err:?}",
    );
    let stored = fx
        .storage
        .requests()
        .by_id(request.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(
        request, stored,
        "the request stays Pending and undecided when its add fails",
    );
    assert!(
        fx.publisher.changes().is_empty(),
        "no library.update frame is published for an add that failed",
    );

    fx.library.fail_adds(false);
    let approved = fx
        .service()
        .approve_request(request.id, Approver::Operator, at(300))
        .await
        .expect("the approval succeeds once the library add does");
    assert_eq!(
        Request {
            status: RequestStatus::Approved,
            decided_at: Some(300),
            ..request
        },
        approved,
    );
    assert_eq!(
        vec![tmdb()],
        fx.library.movie_adds(),
        "the retried approval adds the movie exactly once",
    );
}

#[tokio::test]
async fn a_failed_library_add_on_auto_approve_leaves_the_request_pending_and_surfaces_the_error() {
    let fx = Fixture::new().await;
    let user = fx.user(1, true).await;
    fx.library.fail_adds(true);

    let err = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect_err("a failed library add must fail the auto-approval");

    assert!(
        matches!(err, RequestError::Library(_)),
        "a failed auto-approve add surfaces as a Library error: {err:?}",
    );
    let stored = fx.storage.requests().list(None).await.expect("list");
    let [request] = <[Request; 1]>::try_from(stored).expect("exactly one request row");
    assert_eq!(
        Request {
            id: request.id,
            requester_id: user,
            target: movie_target(),
            target_title: "Fight Club".to_owned(),
            target_year: Some(1999),
            target_poster_url: Some("https://image.example/poster.jpg".to_owned()),
            status: RequestStatus::Pending,
            partial: None,
            created_at: 100,
            decided_at: None,
            decided_by: None,
            decline_reason: None,
            turned_on_new_seasons: false,
        },
        request,
        "the request stays Pending and undecided when its auto-approve add fails",
    );
    assert!(
        fx.library.movie_adds().is_empty(),
        "a failed add records no movie add",
    );
}

#[tokio::test]
async fn a_decline_landing_during_the_add_refuses_the_approval_and_keeps_the_title() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");
    let library = DecidingLibrary {
        inner: &fx.library,
        storage: &fx.storage,
        request_id: request.id,
        status: RequestStatus::Declined,
    };
    let service = RequestService::new(
        &fx.storage,
        &fx.events,
        &fx.metadata,
        &library,
        &fx.publisher,
    );

    let err = service
        .approve_request(request.id, Approver::Operator, at(200))
        .await
        .expect_err("a decline that commits first refuses the approval");

    assert!(
        matches!(
            err,
            RequestError::IllegalTransition {
                id,
                from: RequestStatus::Declined,
                to: RequestStatus::Approved,
            } if id == request.id
        ),
        "a decline that commits during the add refuses the approval: {err:?}",
    );
    let movie = fx
        .storage
        .movies()
        .by_tmdb_id(tmdb())
        .await
        .expect("movie read");
    assert_eq!(
        Some(false),
        movie.map(|movie| movie.monitored),
        "the movie the add put in the library stays there, with nothing switched on",
    );
    assert_eq!(vec![tmdb()], fx.library.movie_adds());
    assert_eq!(
        Request {
            status: RequestStatus::Declined,
            decided_at: Some(250),
            ..request
        },
        fx.stored(request.id).await,
        "the request keeps the decline that won",
    );
}

// While it adds the title, the requester cancels and somebody else asks for `next`.
struct OvertakenLibrary<'fixture> {
    inner: &'fixture RecordingLibrary,
    storage: &'fixture Storage,
    request: Request,
    next: NewRequest,
}

#[async_trait]
impl RequestLibrary for OvertakenLibrary<'_> {
    async fn add_movie(&self, tmdb_id: TmdbId) -> Result<ApprovedTitle, LibraryError> {
        let requests = self.storage.requests();
        requests
            .take_back(self.request.id, self.request.requester_id)
            .await
            .expect("the requester cancels");
        requests
            .create(&self.next)
            .await
            .expect("another member asks");
        self.inner.add_movie(tmdb_id).await
    }
    async fn add_series(
        &self,
        tvdb_id: TvdbId,
        partial: Option<&SeasonPartial>,
    ) -> Result<ApprovedTitle, LibraryError> {
        self.inner.add_series(tvdb_id, partial).await
    }
    async fn hold(&self, target: RequestTarget) -> Result<Box<dyn TitleHold + '_>, LibraryError> {
        self.inner.hold(target).await
    }
    fn start_search(&self, target: RequestTarget, id: i64) {
        self.inner.start_search(target, id);
    }
}

#[tokio::test]
async fn an_approval_whose_request_is_cancelled_meanwhile_decides_no_other() {
    let fx = Fixture::new().await;
    let sam = fx.user(1, false).await;
    let maria = fx.user(2, false).await;
    // Held with nothing on, under the id the movie will have.
    let series = fx.rows.series(tvdb()).await;
    let season = fx
        .storage
        .seasons()
        .create(&NewSeason {
            series_id: series,
            number: 1,
            monitored: false,
        })
        .await
        .expect("season");
    let request = fx
        .service()
        .create_request(sam, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");
    let library = OvertakenLibrary {
        inner: &fx.library,
        storage: &fx.storage,
        request: request.clone(),
        next: NewRequest {
            requester_id: maria,
            target: series_target(),
            target_title: "The Wire".to_owned(),
            target_year: None,
            target_poster_url: None,
            partial: None,
            created_at: 150,
        },
    };
    let service = RequestService::new(
        &fx.storage,
        &fx.events,
        &fx.metadata,
        &library,
        &fx.publisher,
    );

    let err = service
        .approve_request(request.id, Approver::Operator, at(200))
        .await
        .expect_err("the request is gone");

    let marias = fx.storage.requests().history(maria, 5).await.expect("hers");
    let movie = fx.rows.movie_id(tmdb()).await.expect("the movie was added");
    assert_eq!(
        (
            true,
            series,
            vec![RequestStatus::Pending],
            false,
            Some(false)
        ),
        (
            matches!(err, RequestError::RequestNotFound { id } if id == request.id),
            movie,
            marias.iter().map(|request| request.status).collect(),
            fx.storage
                .seasons()
                .by_id(season.id)
                .await
                .expect("by_id")
                .expect("the season")
                .monitored,
            fx.storage
                .series()
                .monitors_new_seasons(series)
                .await
                .expect("the switch"),
        ),
        "it answers as an unknown request, and neither the other request nor the series \
             that has the movie's id is touched: {err:?}",
    );
    assert_eq!(Vec::<(RequestTarget, i64)>::new(), fx.library.searches());
}

#[tokio::test]
async fn an_approval_landing_during_the_add_refuses_the_second_approval() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");
    let library = DecidingLibrary {
        inner: &fx.library,
        storage: &fx.storage,
        request_id: request.id,
        status: RequestStatus::Approved,
    };
    let service = RequestService::new(
        &fx.storage,
        &fx.events,
        &fx.metadata,
        &library,
        &fx.publisher,
    );

    let err = service
        .approve_request(request.id, Approver::Operator, at(200))
        .await
        .expect_err("an approval that commits first refuses the second one");

    assert!(
        matches!(
            err,
            RequestError::IllegalTransition {
                id,
                from: RequestStatus::Approved,
                to: RequestStatus::Approved,
            } if id == request.id
        ),
        "a concurrent approval that wins refuses this one from Approved: {err:?}",
    );
    assert_eq!(vec![tmdb()], fx.library.movie_adds());
    assert_eq!(
        Request {
            status: RequestStatus::Approved,
            decided_at: Some(250),
            ..request
        },
        fx.stored(request.id).await,
        "the request keeps the approval that won",
    );
}

#[tokio::test]
async fn operator_approval_records_no_request_user_fk() {
    // An operator (an admin key or session) carries no user id, so the
    // `decided_by` FK stays NULL — distinct on the stored row from a
    // user's own approval (which carries the id), and from
    // `Auto` only by the emitted event label (asserted separately).
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");

    let approved = fx
        .service()
        .approve_request(request.id, Approver::Operator, at(200))
        .await
        .expect("operator approve");

    assert_eq!(RequestStatus::Approved, approved.status);
    assert_eq!(
        None, approved.decided_by,
        "an operator approval stores no decided_by user",
    );
    assert_eq!(
        vec![tmdb()],
        fx.library.movie_adds(),
        "an operator approval adds the movie to the library",
    );
}

#[tokio::test]
async fn approver_labels_are_distinct_on_the_event() {
    // The `approved_by` event label distinguishes auto / operator / user.
    assert_eq!("auto", super::Approver::Auto.label());
    assert_eq!("operator", super::Approver::Operator.label());
    assert_eq!("42", super::Approver::User(42).label());
    assert_eq!(None, super::Approver::Auto.decided_by());
    assert_eq!(None, super::Approver::Operator.decided_by());
    assert_eq!(Some(42), super::Approver::User(42).decided_by());
}

#[tokio::test]
async fn approving_a_movie_request_publishes_one_added_library_frame() {
    // An operator approval routes the target through add-to-library,
    // which must push exactly one `library.update` frame naming the movie
    // library and the resolved row id, so open library views refresh.
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");

    fx.service()
        .approve_request(request.id, Approver::Operator, at(200))
        .await
        .expect("approve");

    assert_eq!(
        vec![LibraryChange::new(
            MediaType::Movies,
            LibraryChangeAction::Added,
            fx.rows.movie_id(tmdb()).await.expect("movie row"),
        )],
        fx.publisher.changes(),
        "approving a movie request publishes exactly one Added frame for the movie row",
    );
}

#[tokio::test]
async fn approving_a_request_starts_the_added_titles_search() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let movie = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("movie request");
    let series = fx
        .service()
        .create_request(user, series_target(), None, &no_downloads(), at(100))
        .await
        .expect("series request");
    let before = fx.library.searches();

    for id in [movie.id, series.id] {
        fx.service()
            .approve_request(id, Approver::Operator, at(200))
            .await
            .expect("approve");
    }

    assert_eq!(
        (
            Vec::new(),
            vec![
                (
                    movie_target(),
                    fx.rows.movie_id(tmdb()).await.expect("movie row")
                ),
                (
                    series_target(),
                    fx.rows.series_id(tvdb()).await.expect("series row")
                )
            ],
        ),
        (before, fx.library.searches()),
        "each approval starts its added title's search once, after the add",
    );
}

#[tokio::test]
async fn a_refused_approval_starts_no_search() {
    // A decline, or a second approval, that commits while the add runs
    // refuses this approval: only a published approval searches.
    for racing in [RequestStatus::Declined, RequestStatus::Approved] {
        let fx = Fixture::new().await;
        let user = fx.user(1, false).await;
        let request = fx
            .service()
            .create_request(user, movie_target(), None, &no_downloads(), at(100))
            .await
            .expect("request");
        let library = DecidingLibrary {
            inner: &fx.library,
            storage: &fx.storage,
            request_id: request.id,
            status: racing,
        };
        let service = RequestService::new(
            &fx.storage,
            &fx.events,
            &fx.metadata,
            &library,
            &fx.publisher,
        );

        service
            .approve_request(request.id, Approver::Operator, at(200))
            .await
            .expect_err("a decision that commits first refuses the approval");

        assert_eq!(
            Vec::<(RequestTarget, i64)>::new(),
            fx.library.searches(),
            "an approval refused by a racing {racing:?} starts no search",
        );
    }
}

#[tokio::test]
async fn approving_a_series_request_publishes_one_added_library_frame() {
    // The series twin — a series approval publishes exactly one Added
    // frame naming the tv library and the resolved series row id.
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, series_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");

    fx.service()
        .approve_request(request.id, Approver::Operator, at(200))
        .await
        .expect("approve");

    assert_eq!(
        vec![LibraryChange::new(
            MediaType::Tv,
            LibraryChangeAction::Added,
            fx.rows.series_id(tvdb()).await.expect("series row"),
        )],
        fx.publisher.changes(),
        "approving a series request publishes exactly one Added frame for the series row",
    );
}

#[tokio::test]
async fn auto_approve_publishes_the_library_added_frame() {
    // The auto-approve path flows through the same add-to-library, so a
    // pre-blessed requester's request publishes the frame on creation.
    let fx = Fixture::new().await;
    let user = fx.user(1, true).await;

    fx.service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("auto-approved request");

    assert_eq!(
        vec![LibraryChange::new(
            MediaType::Movies,
            LibraryChangeAction::Added,
            fx.rows.movie_id(tmdb()).await.expect("movie row"),
        )],
        fx.publisher.changes(),
        "an auto-approved request publishes exactly one Added frame",
    );
}

#[tokio::test]
async fn declined_request_adds_nothing_to_the_library() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");

    let declined = fx
        .service()
        .decline_request(
            request.id,
            Approver::User(user),
            Some("out of scope".to_owned()),
            at(200),
        )
        .await
        .expect("decline");

    assert_eq!(RequestStatus::Declined, declined.status);
    assert_eq!(Some("out of scope".to_owned()), declined.decline_reason);
    assert!(
        fx.library.movie_adds().is_empty() && fx.library.series_adds().is_empty(),
        "a declined request never adds a library entity",
    );
    assert!(
        fx.publisher.changes().is_empty(),
        "a declined request publishes no library.update frame",
    );
}

#[tokio::test]
async fn unknown_target_is_rejected_and_writes_no_row() {
    let fx = Fixture::with_metadata(StubMetadata::absent_movie(tmdb())).await;
    let user = fx.user(1, false).await;

    let err = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect_err("an unknown target must be rejected");
    assert!(
        matches!(
            err,
            RequestError::UnknownTarget {
                kind: RequestTargetKind::Movie,
                ..
            }
        ),
        "got {err:?}",
    );
    assert!(
        fx.storage
            .requests()
            .history(user, 10)
            .await
            .expect("history")
            .is_empty(),
        "no row is written for an unknown target",
    );
}

#[tokio::test]
async fn every_approved_whole_series_request_counts_as_the_one_that_turned_new_seasons_on() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let mut recorded = Vec::new();
    for partial in [
        Some(SeasonPartial {
            season_numbers: BTreeSet::from([1]),
        }),
        None,
        None,
    ] {
        let request = fx
            .storage
            .requests()
            .create(&NewRequest {
                requester_id: user,
                target: series_target(),
                target_title: "The Wire".to_owned(),
                target_year: Some(2002),
                target_poster_url: None,
                partial,
                created_at: 100,
            })
            .await
            .expect("request");
        let approved = fx
            .service()
            .approve_request(request.id, Approver::Operator, at(200))
            .await
            .expect("approve");
        recorded.push((
            approved.turned_on_new_seasons,
            fx.stored(request.id).await.turned_on_new_seasons,
        ));
    }

    assert_eq!(
        vec![(false, false), (true, true), (true, true)],
        recorded,
        "a request for chosen seasons turns nothing on, the first whole-series one does, and \
             the next one finds it on by a request that is still approved",
    );
}

#[tokio::test]
async fn partial_season_request_completes_only_when_every_season_imports() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let partial = SeasonPartial {
        season_numbers: BTreeSet::from([1, 2, 3]),
    };
    let request = fx
        .service()
        .create_request(
            user,
            series_target(),
            Some(partial),
            &no_downloads(),
            at(100),
        )
        .await
        .expect("request");
    let approved = fx
        .service()
        .approve_request(request.id, Approver::User(user), at(200))
        .await
        .expect("approve");
    assert_eq!(
        vec![(
            tvdb(),
            Some(SeasonPartial {
                season_numbers: BTreeSet::from([1, 2, 3]),
            })
        )],
        fx.library.series_adds(),
        "the series is added for exactly the requested seasons",
    );

    let mut episodes = Vec::new();
    for season in [1, 2, 3] {
        episodes.push(fx.rows.wanting_season(tvdb(), season).await);
    }

    // Season 1 imports — not yet complete.
    fx.rows.file_episode(episodes[0]).await;
    let completed = fx
        .service()
        .reconcile_imports(&ImportedTarget::Series { tvdb_id: tvdb() }, at(300))
        .await
        .expect("reconcile after season 1");
    assert!(completed.is_empty(), "one of three seasons is not complete");
    let after_one = fx
        .storage
        .requests()
        .by_id(approved.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(
        RequestStatus::Approved,
        after_one.status,
        "a partially-imported request stays Approved",
    );

    // Seasons 2 and 3 import — now complete.
    fx.rows.file_episode(episodes[1]).await;
    fx.rows.file_episode(episodes[2]).await;
    let completed = fx
        .service()
        .reconcile_imports(&ImportedTarget::Series { tvdb_id: tvdb() }, at(400))
        .await
        .expect("reconcile after all seasons");
    assert_eq!(vec![approved.id], completed);
    let after_all = fx
        .storage
        .requests()
        .by_id(approved.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(RequestStatus::Completed, after_all.status);
}

#[tokio::test]
async fn movie_request_completes_when_the_movie_imports() {
    let fx = Fixture::new().await;
    let user = fx.user(1, true).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("auto-approved request");
    assert_eq!(RequestStatus::Approved, request.status);

    // No import yet — reconcile completes nothing.
    let none = fx
        .service()
        .reconcile_imports(&ImportedTarget::Movie { tmdb_id: tmdb() }, at(200))
        .await
        .expect("reconcile before import");
    assert!(none.is_empty());

    fx.rows.import_movie(tmdb()).await;
    let completed = fx
        .service()
        .reconcile_imports(&ImportedTarget::Movie { tmdb_id: tmdb() }, at(300))
        .await
        .expect("reconcile after import");
    assert_eq!(vec![request.id], completed);
    let stored = fx
        .storage
        .requests()
        .by_id(request.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(RequestStatus::Completed, stored.status);
}

#[tokio::test]
async fn approving_an_already_imported_movie_completes_immediately() {
    // The race the fix targets: the target is already in the library and
    // imported at approve time (no future import event will arrive to drive
    // `reconcile_imports`), so approve must emit RequestApproved, then
    // complete the request right away and return the Completed row.
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");
    // The movie is already present + imported before the approval lands.
    fx.rows.import_movie(tmdb()).await;

    let approved = fx
        .service()
        .approve_request(request.id, Approver::Operator, at(200))
        .await
        .expect("approve");

    assert_eq!(
        RequestStatus::Completed,
        approved.status,
        "an already-imported target completes on approve, not stuck Approved",
    );
    let stored = fx
        .storage
        .requests()
        .by_id(request.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(RequestStatus::Completed, stored.status);
}

#[tokio::test]
async fn approving_an_unimported_movie_stays_approved() {
    // The complement: the target is NOT yet imported at approve time, so
    // approve must leave the request Approved (no spurious completion) — it
    // completes later via `reconcile_imports` when the import lands.
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");

    let approved = fx
        .service()
        .approve_request(request.id, Approver::Operator, at(200))
        .await
        .expect("approve");

    assert_eq!(
        RequestStatus::Approved,
        approved.status,
        "an unimported target stays Approved until a reconcile",
    );
    let stored = fx
        .storage
        .requests()
        .by_id(request.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(RequestStatus::Approved, stored.status);
}

#[tokio::test]
async fn requesting_an_already_imported_movie_is_rejected() {
    // Defense-in-depth: a title already owned (imported file present)
    // cannot be re-requested — create rejects it as a duplicate before a row
    // is written, mirroring the browse surface hiding the Request affordance
    // for a `have` title.
    let fx = Fixture::new().await;
    let user = fx.user(1, true).await;
    fx.rows.import_movie(tmdb()).await;

    let err = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect_err("an already-imported movie must be rejected");
    assert!(matches!(err, RequestError::NotRequestable), "got {err:?}");
    assert!(
        fx.storage
            .requests()
            .history(user, 10)
            .await
            .expect("history")
            .is_empty(),
        "no row is written for an already-owned target",
    );
}

#[tokio::test]
async fn requesting_a_monitored_fileless_movie_is_rejected() {
    // A monitored (wanted) but not-yet-downloaded title is already in the
    // pipeline — re-requesting it is a duplicate even though no file exists
    // yet, the server-side twin of the hidden Request button.
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    fx.rows.movie(tmdb(), true).await;

    let err = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect_err("a monitored-fileless movie must be rejected");
    assert!(matches!(err, RequestError::NotRequestable), "got {err:?}");
}

#[tokio::test]
async fn requesting_a_season_that_still_wants_an_episode_is_rejected() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    fx.rows.wanting_season(tvdb(), 1).await;

    let err = fx
        .service()
        .create_request(
            user,
            series_target(),
            Some(SeasonPartial {
                season_numbers: BTreeSet::from([1]),
            }),
            &no_downloads(),
            at(100),
        )
        .await
        .expect_err("a season still wanting an episode must be rejected");
    assert!(matches!(err, RequestError::NotRequestable), "got {err:?}");

    fx.service()
        .create_request(
            user,
            series_target(),
            Some(SeasonPartial {
                season_numbers: BTreeSet::from([2]),
            }),
            &no_downloads(),
            at(200),
        )
        .await
        .expect("a season wanting no episode stays requestable");
}

#[tokio::test]
async fn a_whole_series_ask_once_a_regular_season_is_wanted_is_refused() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    fx.rows.wanting_season(tvdb(), 1).await;

    let err = fx
        .service()
        .create_request(user, series_target(), None, &no_downloads(), at(100))
        .await
        .expect_err("the portal offers no whole series once a season is taken");
    assert!(matches!(err, RequestError::NotRequestable), "got {err:?}");
}

#[tokio::test]
async fn a_season_ask_naming_a_taken_season_is_refused() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    fx.rows.wanting_season(tvdb(), 1).await;

    let err = fx
        .service()
        .create_request(
            user,
            series_target(),
            Some(SeasonPartial {
                season_numbers: BTreeSet::from([1, 2]),
            }),
            &no_downloads(),
            at(100),
        )
        .await
        .expect_err("season 1 is locked on the title page");
    assert!(matches!(err, RequestError::NotRequestable), "got {err:?}");
}

#[tokio::test]
async fn an_ask_for_a_season_nobody_lists_is_refused_and_stores_nothing() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    // The library may list a season its provider dropped since.
    let series_id = fx.rows.series(tvdb()).await;
    fx.storage
        .seasons()
        .create(&NewSeason {
            series_id,
            number: 8,
            monitored: false,
        })
        .await
        .expect("season");
    let ask = async |season: u16| {
        fx.service()
            .create_request(
                user,
                series_target(),
                Some(SeasonPartial {
                    season_numbers: BTreeSet::from([season]),
                }),
                &no_downloads(),
                at(100),
            )
            .await
    };

    let refused = ask(99).await.expect_err("no season 99");
    let stored = fx.storage.requests().history(user, 5).await.expect("none");
    ask(8).await.expect("the library lists season 8");

    assert!(
        matches!(
            refused,
            RequestError::Library(LibraryError::SeasonNotListed { number: 99 })
        ) && stored.is_empty(),
        "got {refused:?} with {stored:?}",
    );
}

#[tokio::test]
async fn a_movie_with_a_live_download_is_refused() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let movie_id = fx.rows.movie(tmdb(), false).await;

    let err = fx
        .service()
        .create_request(
            user,
            movie_target(),
            None,
            &HashMap::from([((GrabTargetKind::Movie, movie_id), 0.4)]),
            at(100),
        )
        .await
        .expect_err("an unmonitored movie downloading now is not open to request");
    assert!(matches!(err, RequestError::NotRequestable), "got {err:?}");
}

#[tokio::test]
async fn approve_completes_and_delivers_both_approved_and_completed_events() {
    // An already-imported target must emit RequestApproved THEN
    // RequestCompleted — both deliver to a matching subscriber on one
    // approve.
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = wiremock_server().await;
    let sub = Subscriber::new(
        "requests",
        cider_events::SafeWebhookUrl::from_url_trusted(
            url::Url::parse(&format!("{}/hook", server.uri())).expect("url"),
        ),
        None,
        vec!["cider.request.*".to_owned()],
    );
    let (events, _dispatcher) = EventBus::start_with_client(fast_config(), vec![sub], client());
    let metadata = StubMetadata::known("Fight Club");
    let rows = Arc::new(LibraryRows::seeded(&storage).await);
    let library = RecordingLibrary::over(Arc::clone(&rows));
    let publisher = NoopLibraryPublisher;
    let user = storage
        .users()
        .create("ivan", "!seed", Role::User, 1)
        .await
        .expect("user");
    let service = RequestService::new(&storage, &events, &metadata, &library, &publisher);
    // The request is created while the target is NOT yet available (an
    // already-owned target would be rejected up front), then the file lands
    // before approval — the race the complete-on-approve path handles.
    let request = service
        .create_request(user.id, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");
    rows.import_movie(tmdb()).await;

    let approved = service
        .approve_request(request.id, Approver::Operator, at(200))
        .await
        .expect("approve");
    assert_eq!(RequestStatus::Completed, approved.status);

    // Three request events: created, approved, completed.
    let delivered = await_deliveries(&events, "requests", 3).await;
    assert_eq!(3, delivered, "created + approved + completed all delivered");
}

#[tokio::test]
async fn approve_missing_request_is_not_found() {
    let fx = Fixture::new().await;
    let err = fx
        .service()
        .approve_request(9_999, Approver::User(1), at(100))
        .await
        .expect_err("absent request must be RequestNotFound");
    assert!(matches!(err, RequestError::RequestNotFound { id: 9_999 }));
}

#[tokio::test]
async fn decline_missing_request_is_not_found() {
    let fx = Fixture::new().await;
    let err = fx
        .service()
        .decline_request(9_999, Approver::User(1), None, at(100))
        .await
        .expect_err("absent request must be RequestNotFound");
    assert!(matches!(err, RequestError::RequestNotFound { id: 9_999 }));
}

#[tokio::test]
async fn approving_an_already_approved_request_is_an_illegal_transition() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");
    let approved = fx
        .service()
        .approve_request(request.id, Approver::User(user), at(200))
        .await
        .expect("first approve");
    assert_eq!(RequestStatus::Approved, approved.status);
    assert_eq!(vec![tmdb()], fx.library.movie_adds(), "added once");

    let err = fx
        .service()
        .approve_request(request.id, Approver::User(user), at(300))
        .await
        .expect_err("a second approve must be refused");
    assert!(
        matches!(
            err,
            RequestError::IllegalTransition {
                from: RequestStatus::Approved,
                to: RequestStatus::Approved,
                ..
            }
        ),
        "got {err:?}",
    );
    let stored = fx
        .storage
        .requests()
        .by_id(request.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(
        RequestStatus::Approved,
        stored.status,
        "status is unchanged by the refused transition",
    );
    assert_eq!(
        vec![tmdb()],
        fx.library.movie_adds(),
        "the library is not re-added on the refused re-approve",
    );
}

#[tokio::test]
async fn approving_an_already_declined_request_is_an_illegal_transition() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");
    let declined = fx
        .service()
        .decline_request(
            request.id,
            Approver::User(user),
            Some("no".to_owned()),
            at(200),
        )
        .await
        .expect("decline");
    assert_eq!(RequestStatus::Declined, declined.status);

    let err = fx
        .service()
        .approve_request(request.id, Approver::User(user), at(300))
        .await
        .expect_err("approving a declined request must be refused");
    assert!(
        matches!(
            err,
            RequestError::IllegalTransition {
                from: RequestStatus::Declined,
                to: RequestStatus::Approved,
                ..
            }
        ),
        "got {err:?}",
    );
    let stored = fx
        .storage
        .requests()
        .by_id(request.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(
        RequestStatus::Declined,
        stored.status,
        "the declined request stays declined — never silently re-approved",
    );
    assert!(
        fx.library.movie_adds().is_empty() && fx.library.series_adds().is_empty(),
        "nothing is added to the library for the refused re-approve",
    );
}

#[tokio::test]
async fn declining_an_approved_request_is_an_illegal_transition() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");
    fx.service()
        .approve_request(request.id, Approver::User(user), at(200))
        .await
        .expect("approve");

    let err = fx
        .service()
        .decline_request(
            request.id,
            Approver::User(user),
            Some("changed mind".to_owned()),
            at(300),
        )
        .await
        .expect_err("declining an approved request must be refused");
    assert!(
        matches!(
            err,
            RequestError::IllegalTransition {
                from: RequestStatus::Approved,
                to: RequestStatus::Declined,
                ..
            }
        ),
        "got {err:?}",
    );
    let stored = fx
        .storage
        .requests()
        .by_id(request.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(
        RequestStatus::Approved,
        stored.status,
        "the approved request stays approved",
    );
}

#[tokio::test]
async fn reconcile_does_not_complete_a_declined_request() {
    // A request that was declined (not approved) must never be flipped to
    // Completed by an import that lands for its target — `reconcile_imports`
    // scans only approved rows, and the guarded write would refuse it even
    // in a race. The declined request is skipped, not errored.
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");
    fx.service()
        .decline_request(
            request.id,
            Approver::User(user),
            Some("no".to_owned()),
            at(200),
        )
        .await
        .expect("decline");

    fx.rows.import_movie(tmdb()).await;
    let completed = fx
        .service()
        .reconcile_imports(&ImportedTarget::Movie { tmdb_id: tmdb() }, at(300))
        .await
        .expect("reconcile");
    assert!(
        completed.is_empty(),
        "a declined request is not completed by an import",
    );
    let stored = fx
        .storage
        .requests()
        .by_id(request.id)
        .await
        .expect("by_id")
        .expect("present");
    assert_eq!(
        RequestStatus::Declined,
        stored.status,
        "the declined request is not flipped to Completed",
    );
}

#[tokio::test]
async fn a_deleted_movie_returns_its_approved_request_to_pending_so_it_can_be_declined() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");
    let approved = fx
        .service()
        .approve_request(request.id, Approver::Operator, at(200))
        .await
        .expect("approve");
    fx.rows.delete_movie(tmdb()).await;

    let reconcile = fx.service().reconcile_removed_targets().await;

    assert!(
        reconcile.error.is_none(),
        "a pass whose reads and writes succeed reports no error: {:?}",
        reconcile.error,
    );
    assert_eq!(vec![approved], reconcile.reopened);
    assert_eq!(
        request,
        fx.stored(request.id).await,
        "the request is Pending and undecided again once its movie is deleted",
    );
    let declined = fx
        .service()
        .decline_request(request.id, Approver::Operator, None, at(300))
        .await
        .expect("the operator can decline the returned request");
    assert_eq!(
        Request {
            status: RequestStatus::Declined,
            decided_at: Some(300),
            ..request
        },
        declined,
    );
}

#[tokio::test]
async fn an_approved_request_with_no_library_entry_returns_to_pending_on_the_first_reconcile() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let stuck = fx
        .approved_without_library_entry(user, movie_target(), 100)
        .await;
    let before = fx.stored(stuck.id).await;

    let first = fx.service().reconcile_removed_targets().await;
    let second = fx.service().reconcile_removed_targets().await;

    assert!(
        first.error.is_none(),
        "the first pass reports no error: {:?}",
        first.error,
    );
    assert_eq!(vec![before], first.reopened);
    assert!(
        second.error.is_none(),
        "the second pass reports no error: {:?}",
        second.error,
    );
    assert!(
        second.reopened.is_empty(),
        "a request already returned is not returned again"
    );
    assert_eq!(stuck, fx.stored(stuck.id).await);
    assert!(
        fx.library.movie_adds().is_empty(),
        "the reconcile never adds to the library itself",
    );
    let approved = fx
        .service()
        .approve_request(stuck.id, Approver::Operator, at(300))
        .await
        .expect("the operator can approve the returned request again");
    assert_eq!(
        Request {
            status: RequestStatus::Approved,
            decided_at: Some(300),
            ..stuck
        },
        approved,
    );
    assert_eq!(
        vec![tmdb()],
        fx.library.movie_adds(),
        "approving it again adds the movie back",
    );
}

#[tokio::test]
async fn an_approved_request_whose_title_is_present_without_a_file_is_untouched() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let request = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request");
    let approved = fx
        .service()
        .approve_request(request.id, Approver::Operator, at(200))
        .await
        .expect("approve");

    let reconcile = fx.service().reconcile_removed_targets().await;

    assert!(
        reconcile.error.is_none(),
        "a pass over a present title reports no error: {:?}",
        reconcile.error,
    );
    assert!(
        reconcile.reopened.is_empty(),
        "a request whose title is present stays approved: {:?}",
        reconcile.reopened
    );
    assert_eq!(approved, fx.stored(request.id).await);
}

#[tokio::test]
async fn a_deleted_series_returns_its_approved_request_to_pending_and_approving_re_adds_it() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let season_one = SeasonPartial {
        season_numbers: BTreeSet::from([1]),
    };
    let request = fx
        .service()
        .create_request(
            user,
            series_target(),
            Some(season_one.clone()),
            &no_downloads(),
            at(100),
        )
        .await
        .expect("request");
    let approved = fx
        .service()
        .approve_request(request.id, Approver::Operator, at(200))
        .await
        .expect("approve");
    fx.rows.delete_series(tvdb()).await;

    let reconcile = fx.service().reconcile_removed_targets().await;

    assert!(
        reconcile.error.is_none(),
        "a pass whose reads and writes succeed reports no error: {:?}",
        reconcile.error,
    );
    assert_eq!(vec![approved], reconcile.reopened);
    assert_eq!(request, fx.stored(request.id).await);
    fx.service()
        .approve_request(request.id, Approver::Operator, at(300))
        .await
        .expect("approve again");
    assert_eq!(
        vec![
            (tvdb(), Some(season_one.clone())),
            (tvdb(), Some(season_one))
        ],
        fx.library.series_adds(),
        "approving the returned request adds the series back with its seasons",
    );
}

async fn requested_movie(fx: &Fixture, auto_approve: bool) -> Request {
    let user = fx.user(1, auto_approve).await;
    fx.service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("request")
}

async fn downloading(fx: &Fixture, movie_id: i64) {
    fx.storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            }),
            ..test_util::new_grab("release", "Fight.Club.1999.1080p", 200)
        })
        .await
        .expect("grab");
}

#[tokio::test]
async fn taking_a_request_back_tells_open_pages_and_returns_its_downloads() {
    for held in [false, true] {
        let fx = Fixture::new().await;
        if held {
            fx.rows.movie(tmdb(), false).await;
        }
        let request = requested_movie(&fx, true).await;
        let movie_id = fx.rows.movie_id(tmdb()).await.expect("the movie row");
        downloading(&fx, movie_id).await;

        let taken_back = fx
            .service()
            .take_back(request.id, request.requester_id)
            .await
            .expect("the request is taken back");

        let action = if held {
            LibraryChangeAction::Changed
        } else {
            LibraryChangeAction::Removed
        };
        assert_eq!(
            (
                vec![LeftDownload {
                    download_client: 1,
                    external_id: "hash".to_owned(),
                }],
                vec![
                    LibraryChange::new(MediaType::Movies, LibraryChangeAction::Added, movie_id),
                    LibraryChange::new(MediaType::Movies, action, movie_id),
                ],
                vec![movie_target()],
                held.then_some(movie_id),
            ),
            (
                taken_back.undone.downloads,
                fx.publisher.changes(),
                fx.library.holds(),
                fx.rows.movie_id(tmdb()).await,
            ),
            "in the library before the request: {held}",
        );
    }
}

#[tokio::test]
async fn a_request_still_waiting_is_taken_back_without_waiting_for_its_title() {
    let fx = Fixture::new().await;
    let request = requested_movie(&fx, false).await;
    fx.library.busy.store(true, Ordering::SeqCst);

    let taken_back = fx
        .service()
        .take_back(request.id, request.requester_id)
        .await
        .expect("the request is taken back");

    assert_eq!(
        (TakenBack::default(), Vec::new(), None),
        (
            taken_back.undone,
            fx.publisher.changes(),
            fx.storage
                .requests()
                .by_id(request.id)
                .await
                .expect("by_id"),
        ),
    );
}

#[tokio::test]
async fn a_refused_take_back_changes_nothing_and_answers_for_its_reason() {
    let fx = Fixture::new().await;
    let request = requested_movie(&fx, true).await;
    let other = fx.user(2, false).await;
    let service = fx.service();
    let mut answers = Vec::new();
    for (id, requester) in [(9_999, other), (request.id, other)] {
        answers.push(service.take_back(id, requester).await);
    }
    fx.library.busy.store(true, Ordering::SeqCst);
    answers.push(service.take_back(request.id, request.requester_id).await);
    fx.library.busy.store(false, Ordering::SeqCst);
    fx.rows.import_movie(tmdb()).await;
    answers.push(service.take_back(request.id, request.requester_id).await);

    let answers: Vec<(u16, String)> = answers
        .into_iter()
        .map(|answer| {
            let err = CiderError::from(answer.expect_err("the take-back is refused"));
            (err.status().as_u16(), err.public_message())
        })
        .collect();
    assert_eq!(
        vec![
            (404, "not found".to_owned()),
            (404, "not found".to_owned()),
            (
                409,
                "This is just being added to the library. Try again in a moment.".to_owned()
            ),
            (
                409,
                "Part of this has already arrived, so it can't be cancelled.".to_owned()
            ),
        ],
        answers,
    );
    assert_eq!(request, fx.stored(request.id).await);
}

#[tokio::test]
async fn a_declined_request_says_that_it_was_declined() {
    let fx = Fixture::new().await;
    let request = requested_movie(&fx, false).await;
    fx.service()
        .decline_request(request.id, Approver::Operator, None, at(200))
        .await
        .expect("decline");

    let err = CiderError::from(
        fx.service()
            .take_back(request.id, request.requester_id)
            .await
            .expect_err("a declined request is over"),
    );

    assert_eq!(
        (
            409,
            "This request was declined, so there is nothing to cancel.".to_owned()
        ),
        (err.status().as_u16(), err.public_message()),
    );
}

#[tokio::test]
async fn a_failed_library_read_changes_nothing_that_tick() {
    // The movie request is read first and its movie is gone, but the series
    // read fails after it: no request may move on a partial picture.
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    fx.approved_without_library_entry(user, movie_target(), 100)
        .await;
    fx.approved_without_library_entry(user, series_target(), 200)
        .await;
    let before = fx.storage.requests().approved().await.expect("approved");
    fault::drop_table(&fx.storage, "series").await;

    let reconcile = fx.service().reconcile_removed_targets().await;

    assert!(
        matches!(reconcile.error, Some(RequestError::Storage(_))),
        "a failed series presence read is the pass's Storage error: {:?}",
        reconcile.error
    );
    assert!(
        reconcile.reopened.is_empty(),
        "no request returns to pending when a library read fails: {:?}",
        reconcile.reopened
    );
    assert_eq!(
        before,
        fx.storage.requests().approved().await.expect("approved"),
        "every approved request stays approved when a library read fails",
    );
}

#[tokio::test]
async fn a_failed_movie_read_answers_500_on_create_import_and_removal() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    fx.approved_without_library_entry(user, movie_target(), 100)
        .await;
    fault::drop_table(&fx.storage, "movies").await;
    assert_answers_500(
        "movie read on create",
        fx.service()
            .create_request(user, movie_target(), None, &no_downloads(), at(200))
            .await
            .expect_err("the movie read fails"),
    );

    assert_answers_500(
        "movie read on import",
        fx.service()
            .reconcile_imports(&ImportedTarget::Movie { tmdb_id: tmdb() }, at(300))
            .await
            .expect_err("the movie read fails"),
    );
    assert_answers_500(
        "movie presence read",
        fx.service()
            .reconcile_removed_targets()
            .await
            .error
            .expect("the movie read fails"),
    );
}

#[tokio::test]
async fn a_failed_season_read_answers_500_on_create_and_import() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    fx.rows.series(tvdb()).await;
    fault::drop_table(&fx.storage, "seasons").await;
    assert_answers_500(
        "wanted seasons read on create",
        fx.service()
            .create_request(user, series_target(), None, &no_downloads(), at(100))
            .await
            .expect_err("the seasons read fails"),
    );
    fx.approved_without_library_entry(user, series_target(), 200)
        .await;

    assert_answers_500(
        "season delivery read on import",
        fx.service()
            .reconcile_imports(&ImportedTarget::Series { tvdb_id: tvdb() }, at(300))
            .await
            .expect_err("the seasons read fails"),
    );
}

#[tokio::test]
async fn a_failed_series_presence_read_answers_500() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    fx.approved_without_library_entry(user, series_target(), 100)
        .await;
    fault::drop_table(&fx.storage, "series").await;

    assert_answers_500(
        "series presence read",
        fx.service()
            .reconcile_removed_targets()
            .await
            .error
            .expect("the series read fails"),
    );
}

#[tokio::test]
async fn an_import_for_a_title_not_in_the_library_completes_nothing() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    fx.approved_without_library_entry(user, movie_target(), 100)
        .await;
    fx.approved_without_library_entry(user, series_target(), 200)
        .await;

    let movie = fx
        .service()
        .reconcile_imports(&ImportedTarget::Movie { tmdb_id: tmdb() }, at(300))
        .await
        .expect("movie reconcile");
    let series = fx
        .service()
        .reconcile_imports(&ImportedTarget::Series { tvdb_id: tvdb() }, at(300))
        .await
        .expect("series reconcile");

    assert_eq!(
        (Vec::<i64>::new(), Vec::<i64>::new()),
        (movie, series),
        "a title with no library row holds no file and no aired season",
    );
}

#[tokio::test]
async fn a_request_decided_between_the_scan_and_its_write_is_skipped() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let stuck = fx
        .approved_without_library_entry(user, movie_target(), 100)
        .await;
    let service = fx.service();

    // The pass's scan and its writes, with the other loop's return to
    // pending and the operator's decline landing between them.
    let removed = service
        .removed_targets()
        .await
        .expect("the scan reads the library");
    let requests = fx.storage.requests();
    requests
        .reopen(stuck.id)
        .await
        .expect("the other loop returns the request to pending");
    requests
        .decide(
            stuck.id,
            &RequestDecision {
                from: RequestStatus::Pending,
                status: RequestStatus::Declined,
                decided_at: 250,
                decided_by: None,
                decline_reason: None,
            },
        )
        .await
        .expect("the operator declines the returned request");
    let reconcile = service.reopen_all(removed).await;

    assert!(
        reconcile.error.is_none(),
        "a request decided away before its write is skipped, not an error: {:?}",
        reconcile.error,
    );
    assert!(
        reconcile.reopened.is_empty(),
        "a request declined before its write is not returned to pending: {:?}",
        reconcile.reopened
    );
    assert_eq!(
        Request {
            status: RequestStatus::Declined,
            decided_at: Some(250),
            ..stuck
        },
        fx.stored(stuck.id).await,
        "the request keeps the decline that landed during the pass",
    );
}

#[tokio::test]
async fn only_approved_requests_return_to_pending() {
    let fx = Fixture::new().await;
    let user = fx.user(1, false).await;
    let pending = fx
        .service()
        .create_request(user, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("pending request");
    let series = fx
        .service()
        .create_request(user, series_target(), None, &no_downloads(), at(200))
        .await
        .expect("series request");
    let declined = fx
        .service()
        .decline_request(series.id, Approver::Operator, None, at(300))
        .await
        .expect("decline");

    let reconcile = fx.service().reconcile_removed_targets().await;

    assert!(
        reconcile.error.is_none(),
        "a pass with no removed title reports no error: {:?}",
        reconcile.error,
    );
    assert!(
        reconcile.reopened.is_empty(),
        "a pending or declined request is never returned to pending: {:?}",
        reconcile.reopened
    );
    assert_eq!(pending, fx.stored(pending.id).await);
    assert_eq!(declined, fx.stored(declined.id).await);
}

#[tokio::test]
async fn created_and_approved_events_reach_a_subscriber() {
    // Drive the public event surface: an auto-approve request must deliver a
    // created then an approved event to a matching subscriber.
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = wiremock_server().await;
    let sub = Subscriber::new(
        "requests",
        cider_events::SafeWebhookUrl::from_url_trusted(
            url::Url::parse(&format!("{}/hook", server.uri())).expect("url"),
        ),
        None,
        vec!["cider.request.*".to_owned()],
    );
    let (events, _dispatcher) = EventBus::start_with_client(fast_config(), vec![sub], client());
    let metadata = StubMetadata::known("Fight Club");
    let library = RecordingLibrary::over(Arc::new(LibraryRows::seeded(&storage).await));
    let publisher = NoopLibraryPublisher;
    let user = storage
        .users()
        .create("ivan", "!seed", Role::User, 1)
        .await
        .expect("user");
    storage
        .users()
        .update_guarded(user.id, &auto_approved())
        .await
        .expect("auto approve");
    let service = RequestService::new(&storage, &events, &metadata, &library, &publisher);

    service
        .create_request(user.id, movie_target(), None, &no_downloads(), at(100))
        .await
        .expect("auto-approved request");

    // Two request events (created, approved) must be delivered.
    let delivered = await_deliveries(&events, "requests", 2).await;
    assert_eq!(2, delivered, "created + approved both delivered");
}

fn assert_answers_500(read: &str, err: RequestError) {
    assert!(
        matches!(err, RequestError::Storage(_)),
        "a failed {read} is a Storage error: {err:?}",
    );
    assert_eq!(
        500,
        CiderError::from(err).status().as_u16(),
        "a failed {read} answers 500",
    );
}

async fn root_folder(storage: &Storage, path: &str, media_type: MediaType) -> i64 {
    storage
        .root_folders()
        .create(&NewRootFolder {
            path: path.to_owned(),
            media_type,
            created_at: Timestamp::UNIX_EPOCH,
        })
        .await
        .expect("root folder")
        .id
}

async fn quality_profile(storage: &Storage, media_type: MediaType) -> i64 {
    storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                upgrade_allowed: false,
                ..test_util::quality_profile(
                    &format!("HD {media_type:?}"),
                    media_type,
                    &[QualityTier::WebDl1080p],
                    QualityTier::WebDl1080p,
                )
            },
            created_at: Timestamp::UNIX_EPOCH,
        })
        .await
        .expect("quality profile")
        .id
}

async fn wiremock_server() -> wiremock::MockServer {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    server
}

fn client() -> reqwest::Client {
    cider_http::client::Builder::new()
        .build()
        .expect("client build")
}

fn fast_config() -> BusConfig {
    BusConfig {
        queue_capacity: 16,
        workers: 2,
        retry_schedule: vec![std::time::Duration::from_millis(1)],
        ..BusConfig::default()
    }
}

async fn await_deliveries(events: &EventBus, name: &str, want: usize) -> usize {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let health = events.subscriber_health(name).expect("health handle");
            let count = health.snapshot().recent.len();
            if count >= want {
                return count;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("deliveries recorded within timeout")
}
