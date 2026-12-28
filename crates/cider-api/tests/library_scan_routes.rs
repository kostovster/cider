// The `adopt` action routes through a no-op `ScanReviewExecutor` test double, so these route tests pin only the HTTP contract and the row resolution a decision performs.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use cider_api::config_routes::library_scan::ReviewQuery;
use cider_api::test_util::{self, bearer, cookie, csrf, now};
use cider_api::{
    AdoptionOutcome, AlbumAdoption, FileTagsView, FolderView, NamingView, NullScanReviewExecutor,
    ReviewCandidate, ReviewFileView, ReviewFilesView, ReviewSearch, RouterDeps, ScanDeferral,
    ScanLive, ScanReviewError, ScanReviewExecutor, UnrecordedCause, UnrecordedFile, build_router,
};
use cider_core::{CandidateRef, Role};
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{
    NewScanReviewItem, ParsedGuess, ReviewMedia, ReviewRefusal, ReviewStatus, ScanProgress,
    ScanReviewItem, Storage,
};
use jiff::Timestamp;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Notify;

const MAX_SEARCH_QUERY_CHARS: usize = 200;

const UNUSED_IN_THIS_TEST: &str = "this test does not use it";

// How long a second decision gets to finish while the first is held inside the executor. Real time: a paused clock would run the window out while the second still waits on real I/O.
const SECOND_DECISION_WINDOW: Duration = Duration::from_millis(500);

// Bound on every wait in these tests for a decision to move on; it elapses only when the decision never does.
const DECISION_DEADLOCK_GUARD: Duration = Duration::from_secs(10);

const MUSIC_CANDIDATE: &str =
    "mbid:b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d:0c1d2e3f-4a5b-4c6d-8e7f-901234567890";

const COMPOSED_REFUSAL: &str = "no file in the folder was recorded on the chosen album: its tags \
    name another album (1 file): \"08 - This One.m4a\"";

struct AdoptOkExecutor;

#[async_trait]
impl ScanReviewExecutor for AdoptOkExecutor {
    async fn adopt(
        &self,
        _item: &ScanReviewItem,
        _candidate: &CandidateRef,
        _now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        Ok(AdoptionOutcome::Recorded)
    }
    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        Ok(empty_folders(items))
    }

    async fn files(&self, _item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }

    async fn search(
        &self,
        _item: &ScanReviewItem,
        _query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }
}

struct RejectAdoptExecutor;

#[async_trait]
impl ScanReviewExecutor for RejectAdoptExecutor {
    async fn adopt(
        &self,
        _item: &ScanReviewItem,
        _candidate: &CandidateRef,
        _now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        Err(ScanReviewError::UnknownCandidate(
            "unlisted candidate".to_owned(),
        ))
    }
    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        Ok(empty_folders(items))
    }

    async fn files(&self, _item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }

    async fn search(
        &self,
        _item: &ScanReviewItem,
        _query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }
}

struct NoFileMatchedExecutor;

#[async_trait]
impl ScanReviewExecutor for NoFileMatchedExecutor {
    async fn adopt(
        &self,
        _item: &ScanReviewItem,
        _candidate: &CandidateRef,
        _now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        Err(ScanReviewError::NoFileMatched {
            message: Cow::Borrowed("no file in the folder matched a track of the chosen album"),
            files: Vec::new(),
        })
    }
    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        Ok(empty_folders(items))
    }

    async fn files(&self, _item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }

    async fn search(
        &self,
        _item: &ScanReviewItem,
        _query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }
}

struct ComposedRefusalExecutor;

#[async_trait]
impl ScanReviewExecutor for ComposedRefusalExecutor {
    async fn adopt(
        &self,
        _item: &ScanReviewItem,
        _candidate: &CandidateRef,
        _now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        Err(ScanReviewError::NoFileMatched {
            message: Cow::Owned(COMPOSED_REFUSAL.to_owned()),
            files: Vec::new(),
        })
    }
    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        Ok(empty_folders(items))
    }

    async fn files(&self, _item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }

    async fn search(
        &self,
        _item: &ScanReviewItem,
        _query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }
}

const CAUSES_UNIT: &str = "/music/Nemo/Nusquam (1901)";
const ANOTHER_ALBUM: &str = "its tags name another album";

struct FileCausesExecutor;

#[async_trait]
impl ScanReviewExecutor for FileCausesExecutor {
    async fn adopt(
        &self,
        _item: &ScanReviewItem,
        _candidate: &CandidateRef,
        _now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        let unit = Path::new(CAUSES_UNIT);
        Err(ScanReviewError::NoFileMatched {
            message: Cow::Borrowed(COMPOSED_REFUSAL),
            files: UnrecordedFile::new(
                unit,
                &unit.join("01 - A.flac"),
                UnrecordedCause::TaggedForAnotherAlbum,
                None,
            )
            .into_iter()
            .collect(),
        })
    }

    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        Ok(empty_folders(items))
    }

    async fn files(&self, _item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        let files = ["01 - A.flac", "02 - B.flac"].map(|name| ReviewFileView {
            name: name.to_owned(),
            size_bytes: 1_000,
            format: "FLAC".to_owned(),
            tags: None,
            refusal: None,
        });
        ReviewFilesView::listing(files.into(), |file| async move { Ok(file) }).await
    }

    async fn search(
        &self,
        _item: &ScanReviewItem,
        _query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }
}

struct AlbumAdoptExecutor;

#[async_trait]
impl ScanReviewExecutor for AlbumAdoptExecutor {
    async fn adopt(
        &self,
        item: &ScanReviewItem,
        _candidate: &CandidateRef,
        _now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        let unit = Path::new(&item.path);
        let left_out = UnrecordedFile::new(
            unit,
            &unit.join("Disc 01/01 - 20 - Acapellas & DJ Tools.m4a"),
            UnrecordedCause::NoTrack,
            None,
        )
        .expect("the left-out file is inside its unit");
        Ok(AdoptionOutcome::Album(AlbumAdoption {
            album_id: 2893,
            artist: "Mark Farina".to_owned(),
            title: "Mushroom Jazz, Volume 7".to_owned(),
            recorded: 19,
            already_recorded: 0,
            removed: 0,
            unrecorded: vec![left_out],
            monitored: false,
        }))
    }
    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        Ok(empty_folders(items))
    }

    async fn files(&self, _item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }

    async fn search(
        &self,
        _item: &ScanReviewItem,
        _query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }
}

// An adoption that panics, or proof that the state guard refuses a non-pending item BEFORE reaching the executor.
struct PanicAdoptExecutor;

#[async_trait]
impl ScanReviewExecutor for PanicAdoptExecutor {
    async fn adopt(
        &self,
        _item: &ScanReviewItem,
        _candidate: &CandidateRef,
        _now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        panic!("the panicking executor was invoked");
    }

    async fn search(
        &self,
        _item: &ScanReviewItem,
        _query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        panic!("the panicking executor was searched");
    }
    async fn folders(&self, _items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        panic!("the panicking executor read folders");
    }

    async fn files(&self, _item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        panic!("the panicking executor listed files");
    }
}

#[derive(Default)]
struct HeldAdoptExecutor {
    first_fails: bool,
    adopts: AtomicUsize,
    finished: AtomicUsize,
    first_entered: Notify,
    release: Notify,
}

#[async_trait]
impl ScanReviewExecutor for HeldAdoptExecutor {
    async fn adopt(
        &self,
        _item: &ScanReviewItem,
        _candidate: &CandidateRef,
        _now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        let first = self.adopts.fetch_add(1, Ordering::SeqCst) == 0;
        if first {
            self.first_entered.notify_one();
            self.release.notified().await;
        }
        self.finished.fetch_add(1, Ordering::SeqCst);
        if first && self.first_fails {
            Err(ScanReviewError::Failed(
                "the held adoption failed".to_owned(),
            ))
        } else {
            Ok(AdoptionOutcome::Recorded)
        }
    }
    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        Ok(empty_folders(items))
    }

    async fn files(&self, _item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }

    async fn search(
        &self,
        _item: &ScanReviewItem,
        _query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }
}

fn empty_folders(items: &[ScanReviewItem]) -> Vec<FolderView> {
    vec![FolderView::default(); items.len()]
}

struct EvidenceExecutor;

#[async_trait]
impl ScanReviewExecutor for EvidenceExecutor {
    async fn adopt(
        &self,
        _item: &ScanReviewItem,
        _candidate: &CandidateRef,
        _now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        Ok(AdoptionOutcome::Recorded)
    }

    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        Ok(items
            .iter()
            .map(|_item| FolderView {
                file_count: 12,
                size_bytes: 334_393_080,
                formats: vec!["M4A".to_owned()],
            })
            .collect())
    }

    async fn files(&self, _item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        let file = ReviewFileView {
            name: "Mark Farina - Mushroom Jazz - 01 - Bosha Nova.m4a".to_owned(),
            size_bytes: 22_500_000,
            format: "M4A".to_owned(),
            tags: Some(FileTagsView {
                album: Some("Mushroom Jazz".to_owned()),
                artist: Some("Mark Farina".to_owned()),
                disc: Some(1),
                track: Some(1),
                length_ms: Some(301_000),
            }),
            refusal: None,
        };
        ReviewFilesView::listing(vec![file], |file| async move { Ok(file) }).await
    }
    async fn search(
        &self,
        _item: &ScanReviewItem,
        _query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }
}

const SEARCHED_FOLDER_TITLE: &str = "Fyte Clob";

struct SearchExecutor;

#[async_trait]
impl ScanReviewExecutor for SearchExecutor {
    async fn adopt(
        &self,
        _item: &ScanReviewItem,
        _candidate: &CandidateRef,
        _now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        Ok(AdoptionOutcome::Recorded)
    }

    async fn search(
        &self,
        _item: &ScanReviewItem,
        query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        Ok(ReviewSearch {
            parsed_guess: Some(ParsedGuess::Movie {
                title: SEARCHED_FOLDER_TITLE.to_owned(),
                year: Some(1999),
            }),
            candidates: vec![ReviewCandidate {
                id: "tmdb:550".parse().expect("a movie candidate id"),
                title: query.as_str().to_owned(),
                artist: None,
                year: Some(1999),
                poster_url: None,
                release_type: None,
                score: 1.0,
                why: None,
            }],
        })
    }
    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        Ok(empty_folders(items))
    }

    async fn files(&self, _item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }
}

struct FailingSearchExecutor(fn() -> ScanReviewError);

#[async_trait]
impl ScanReviewExecutor for FailingSearchExecutor {
    async fn adopt(
        &self,
        _item: &ScanReviewItem,
        _candidate: &CandidateRef,
        _now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        Ok(AdoptionOutcome::Recorded)
    }

    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        Ok(empty_folders(items))
    }

    async fn files(&self, _item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }

    async fn search(
        &self,
        _item: &ScanReviewItem,
        _query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        Err((self.0)())
    }
}

struct FailingAdoptExecutor(fn() -> ScanReviewError);

#[async_trait]
impl ScanReviewExecutor for FailingAdoptExecutor {
    async fn adopt(
        &self,
        _item: &ScanReviewItem,
        _candidate: &CandidateRef,
        _now: Timestamp,
    ) -> Result<AdoptionOutcome, ScanReviewError> {
        Err((self.0)())
    }

    async fn folders(&self, items: &[ScanReviewItem]) -> Result<Vec<FolderView>, ScanReviewError> {
        Ok(empty_folders(items))
    }

    async fn files(&self, _item: &ScanReviewItem) -> Result<ReviewFilesView, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }

    async fn search(
        &self,
        _item: &ScanReviewItem,
        _query: &ReviewQuery,
    ) -> Result<ReviewSearch, ScanReviewError> {
        Err(ScanReviewError::Unconfigured(UNUSED_IN_THIS_TEST))
    }
}

impl HeldAdoptExecutor {
    async fn first_held(&self) {
        tokio::time::timeout(DECISION_DEADLOCK_GUARD, self.first_entered.notified())
            .await
            .expect("the first adopt reaches the executor");
    }
}

struct Harness {
    router: axum::Router,
    storage: Storage,
    // The same live state the router reads — the scan engine writes to this handle in production.
    scan_live: ScanLive,
    _dir: TempDir,
}

async fn harness() -> Harness {
    harness_with(Arc::new(AdoptOkExecutor)).await
}

async fn harness_with(executor: Arc<dyn ScanReviewExecutor>) -> Harness {
    let TestStorage { storage, dir } = storage().await;
    let scan_live = ScanLive::default();
    let (router, _token) = build_router(RouterDeps {
        scan_live: scan_live.clone(),
        scan_review_executor: executor,
        ..RouterDeps::for_tests(storage.clone())
    });
    Harness {
        router,
        storage,
        scan_live,
        _dir: dir,
    }
}

impl Harness {
    async fn seed_user(&self, username: &str, role: Role) -> i64 {
        test_util::seed_user(&self.storage, username, "pw", role).await
    }

    async fn seed_session(&self, user_id: i64) -> (String, String) {
        test_util::seed_session(&self.storage, user_id).await
    }

    async fn seed_key(&self, user_id: i64) -> String {
        test_util::seed_key(&self.storage, user_id).await
    }

    async fn admin_key_header(&self) -> (&'static str, String) {
        let uid = self.seed_user("op", Role::Admin).await;
        bearer(&self.seed_key(uid).await)
    }

    async fn seed_review_item(&self, path: &str, candidates: Value) -> i64 {
        self.storage
            .scan_review_items()
            .upsert(&NewScanReviewItem {
                media_type: ReviewMedia::Movie,
                path: path.to_owned(),
                parsed_guess: Some(ParsedGuess::Movie {
                    title: "Some Movie".to_owned(),
                    year: None,
                }),
                candidates: candidates.to_string(),
                created_at: now(),
            })
            .await
            .expect("enqueue review item")
            .id
    }

    async fn send(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&'static str, String)],
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        test_util::send(&self.router, method, uri, headers, body).await
    }

    async fn decide_while_an_adopt_is_held(
        &self,
        executor: &HeldAdoptExecutor,
        key: &(&'static str, String),
        decision: Value,
    ) -> (StatusCode, Value) {
        executor.first_held().await;
        let mut decided = std::pin::pin!(self.send(
            "POST",
            "/api/library/scan/review",
            std::slice::from_ref(key),
            Some(decision),
        ));
        // Taking turns, the decision cannot finish inside the window, so the
        // window elapsing is the success case; one running beside the held
        // decision finishes in milliseconds.
        let early = tokio::time::timeout(SECOND_DECISION_WINDOW, decided.as_mut()).await;
        executor.release.notify_one();
        match early {
            Ok(response) => response,
            Err(_elapsed) => tokio::time::timeout(DECISION_DEADLOCK_GUARD, decided)
                .await
                .expect("the second decision is decided once the held one ends"),
        }
    }
}

fn stored_candidate(id: &str, title: &str) -> Value {
    json!({ "id": id, "title": title, "year": null, "poster_url": null, "title_score": 0.9 })
}

#[tokio::test]
async fn unauthenticated_scan_status_is_401() {
    let h = harness().await;
    let (status, _body) = h.send("GET", "/api/library/scan", &[], None).await;
    assert_eq!(StatusCode::UNAUTHORIZED, status);
    h.storage.close().await;
}

#[tokio::test]
async fn non_admin_session_scan_status_is_forbidden() {
    let h = harness().await;
    let uid = h.seed_user("viewer", Role::User).await;
    let (sid, _csrf) = h.seed_session(uid).await;
    let (status, _body) = h
        .send("GET", "/api/library/scan", &[cookie(&sid)], None)
        .await;
    assert_eq!(StatusCode::FORBIDDEN, status);
    h.storage.close().await;
}

#[tokio::test]
async fn session_start_without_csrf_is_forbidden() {
    let h = harness().await;
    let uid = h.seed_user("op", Role::Admin).await;
    let (sid, _token) = h.seed_session(uid).await;
    let (status, _body) = h
        .send("POST", "/api/library/scan", &[cookie(&sid)], None)
        .await;
    assert_eq!(StatusCode::FORBIDDEN, status);
    h.storage.close().await;
}

#[tokio::test]
async fn session_start_with_csrf_clears_auth() {
    let h = harness().await;
    let uid = h.seed_user("op", Role::Admin).await;
    let (sid, token) = h.seed_session(uid).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/library/scan",
            &[cookie(&sid), csrf(&token)],
            None,
        )
        .await;
    assert!(
        status != StatusCode::UNAUTHORIZED && status != StatusCode::FORBIDDEN,
        "a CSRF-bearing admin session must clear the scan auth layer, got {status}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn api_key_reaches_scan_status() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    let (status, _body) = h.send("GET", "/api/library/scan", &[key], None).await;
    assert_ne!(
        StatusCode::UNAUTHORIZED,
        status,
        "a valid admin api key must reach the scan status route",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn start_scan_returns_ok_when_idle() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    let (status, _body) = h.send("POST", "/api/library/scan", &[key], None).await;
    assert_eq!(StatusCode::OK, status);
    h.storage.close().await;
}

#[tokio::test]
async fn start_scan_conflicts_when_already_running() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    assert!(
        h.storage.scan_run().try_start(now()).await.expect("start"),
        "the seeded scan holds the single-flight guard",
    );
    let (status, _body) = h.send("POST", "/api/library/scan", &[key], None).await;
    assert_eq!(StatusCode::CONFLICT, status);
    h.storage.close().await;
}

#[tokio::test]
async fn scan_status_reports_the_running_state() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    h.storage.scan_run().try_start(now()).await.expect("start");
    let (status, body) = h.send("GET", "/api/library/scan", &[key], None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(json!("running"), body["state"]);
    h.storage.close().await;
}

#[tokio::test]
async fn scan_status_reports_the_seeded_counters() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    h.storage.scan_run().try_start(now()).await.expect("start");
    h.storage
        .scan_run()
        .add_progress(
            ScanProgress {
                total_seen: 5,
                confident: 3,
                needs_review: 1,
                no_match: 1,
            },
            now(),
        )
        .await
        .expect("progress");
    for _album in 0..2 {
        h.storage
            .scan_run()
            .add_tidied_album(now())
            .await
            .expect("an album tidied up");
    }
    h.storage
        .scan_run()
        .add_named_songs(7, now())
        .await
        .expect("songs named");
    let (_status, body) = h.send("GET", "/api/library/scan", &[key], None).await;
    assert_eq!(
        (json!(3), json!(2), json!(7)),
        (
            body["confident"].clone(),
            body["tidied_albums"].clone(),
            body["named_songs"].clone(),
        ),
    );
    h.storage.close().await;
}

#[tokio::test]
async fn scan_status_reports_the_live_deferral_the_engine_published() {
    // A scan waiting on a silent provider must be distinguishable from a
    // hung one on the surface the panel polls, so the status route projects the
    // engine's live deferral state alongside the stored counters.
    let h = harness().await;
    let key = h.admin_key_header().await;
    h.storage.scan_run().try_start(now()).await.expect("start");
    // The engine neutralizes and bounds this text where it builds it (the
    // upstream error it wraps can carry 8 KiB of raw provider body), so what the
    // route must do is carry that value through unchanged — no re-expansion, no
    // escaping, no second truncation.
    let bounded = "series metadata provider: metadata provider unreachable: upstream 502:                    FORGED level=INFO msg=owned AAAA…";
    h.scan_live.set_deferral(ScanDeferral {
        deferred: 4,
        waiting_on: Some(bounded.to_owned()),
    });

    let (status, body) = h.send("GET", "/api/library/scan", &[key], None).await;

    assert_eq!(StatusCode::OK, status);
    assert_eq!(json!(4), body["deferred"]);
    assert_eq!(json!(bounded), body["waiting_on"]);
    h.storage.close().await;
}

#[tokio::test]
async fn scan_status_tells_how_far_the_naming_is_only_while_it_runs() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    h.storage.scan_run().try_start(now()).await.expect("start");

    let mut told = Vec::new();
    for naming in [None, Some(NamingView { done: 5, total: 9 }), None] {
        h.scan_live.set_naming(naming);
        let (_status, body) = h
            .send("GET", "/api/library/scan", std::slice::from_ref(&key), None)
            .await;
        told.push(body["naming"].clone());
    }

    assert_eq!(
        vec![json!(null), json!({"done": 5, "total": 9}), json!(null)],
        told,
    );
    h.storage.close().await;
}

#[tokio::test]
async fn scan_status_reports_no_deferral_when_nothing_is_waiting() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    h.storage.scan_run().try_start(now()).await.expect("start");

    let (_status, body) = h.send("GET", "/api/library/scan", &[key], None).await;

    assert_eq!(json!(0), body["deferred"]);
    assert_eq!(json!(null), body["waiting_on"]);
    h.storage.close().await;
}

#[tokio::test]
async fn scan_review_returns_a_bounded_page_and_total() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    for n in 0..5 {
        h.seed_review_item(&format!("/movies/title-{n}"), json!([]))
            .await;
    }
    let (status, body) = h
        .send(
            "GET",
            "/api/library/scan/review?limit=2&offset=0",
            &[key],
            None,
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(2, body["items"].as_array().expect("items array").len());
    assert_eq!(json!(5), body["total"]);
    assert_eq!(json!(2), body["limit"]);
    assert_eq!(json!(0), body["offset"]);
    h.storage.close().await;
}

#[tokio::test]
async fn scan_review_lists_only_pending_rows_after_a_decision() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    let matrix = json!([stored_candidate("tmdb:603", "The Matrix")]);
    let first = h.seed_review_item("/movies/title-0", matrix).await;
    let second = h.seed_review_item("/movies/title-1", json!([])).await;
    let third = h.seed_review_item("/movies/title-2", json!([])).await;
    let (adopt_status, _body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            std::slice::from_ref(&key),
            Some(json!({ "item_id": first, "action": "adopt", "candidate_id": "tmdb:603" })),
        )
        .await;
    assert_eq!(StatusCode::OK, adopt_status);
    let (status, body) = h
        .send("GET", "/api/library/scan/review", &[key], None)
        .await;
    assert_eq!(StatusCode::OK, status);
    let listed: Vec<i64> = body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|item| item["id"].as_i64().expect("item id"))
        .collect();
    assert_eq!(
        vec![second, third],
        listed,
        "the adopted row leaves the queue and the pending rows keep their enqueue order",
    );
    assert_eq!(
        json!(2),
        body["total"],
        "the total counts only the pending rows",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn scan_review_offset_returns_the_next_page() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    for n in 0..5 {
        h.seed_review_item(&format!("/movies/title-{n}"), json!([]))
            .await;
    }
    let (_status, body) = h
        .send(
            "GET",
            "/api/library/scan/review?limit=2&offset=4",
            &[key],
            None,
        )
        .await;
    assert_eq!(
        1,
        body["items"].as_array().expect("items array").len(),
        "the last page holds the remaining single row",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn one_review_row_is_served_by_its_id_while_pending() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    let pending = h
        .seed_review_item(
            "/movies/linked-title",
            json!([stored_candidate("tmdb:603", "The Matrix")]),
        )
        .await;
    let skipped = h.seed_review_item("/movies/skipped-title", json!([])).await;
    let (skip_status, _) = h
        .send(
            "POST",
            "/api/library/scan/review",
            std::slice::from_ref(&key),
            Some(json!({ "item_id": skipped, "action": "skip" })),
        )
        .await;
    assert_eq!(StatusCode::OK, skip_status);
    let (_, page) = h
        .send(
            "GET",
            "/api/library/scan/review",
            std::slice::from_ref(&key),
            None,
        )
        .await;
    let mut answers = Vec::new();
    for id in [pending, skipped, 999_999] {
        let (status, body) = h
            .send(
                "GET",
                &format!("/api/library/scan/review/{id}"),
                std::slice::from_ref(&key),
                None,
            )
            .await;
        answers.push((status, body));
    }
    assert_eq!(
        vec![
            (StatusCode::OK, page["items"][0].clone()),
            (
                StatusCode::CONFLICT,
                json!({
                    "code": "conflict",
                    "message": format!("review item {skipped} is already skipped"),
                }),
            ),
            (
                StatusCode::NOT_FOUND,
                json!({ "code": "not_found", "message": "not found" })
            ),
        ],
        answers,
        "a pending row answers as listed, a decided one says so, and an unknown one is a 404",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn review_skip_resolves_the_unit() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    let path = "/movies/uncertain-title";
    let id = h.seed_review_item(path, json!([])).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            &[key],
            Some(json!({ "item_id": id, "action": "skip" })),
        )
        .await;
    assert_eq!(
        (StatusCode::OK, json!({ "state": "skipped" })),
        (status, body),
        "a skip answers that the unit was skipped",
    );
    let row = h
        .storage
        .scan_review_items()
        .by_path(path)
        .await
        .expect("read")
        .expect("row");
    assert_eq!(ReviewStatus::Skipped, row.state);
    h.storage.close().await;
}

#[tokio::test]
async fn review_adopt_pick_resolves_the_unit() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    let path = "/movies/confident-title";
    let id = h
        .seed_review_item(path, json!([stored_candidate("tmdb:603", "The Matrix")]))
        .await;
    let (status, body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            &[key],
            Some(json!({ "item_id": id, "action": "adopt", "candidate_id": "tmdb:603" })),
        )
        .await;
    assert_eq!(
        (StatusCode::OK, json!({ "state": "adopted" })),
        (status, body),
        "a series or movie adopt answers that the unit was adopted",
    );
    let row = h
        .storage
        .scan_review_items()
        .by_path(path)
        .await
        .expect("read")
        .expect("row");
    assert_eq!(ReviewStatus::Adopted, row.state);
    h.storage.close().await;
}

#[tokio::test]
async fn an_adopt_answers_the_album_it_recorded_on() {
    let h = harness_with(Arc::new(AlbumAdoptExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h
        .seed_review_item(
            "/music/Mark Farina/Mushroom Jazz, Volume 7 (disc 1 Collector's Edition)",
            json!([stored_candidate(MUSIC_CANDIDATE, "Album")]),
        )
        .await;
    let (status, body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            &[key],
            Some(json!({ "item_id": id, "action": "adopt", "candidate_id": MUSIC_CANDIDATE })),
        )
        .await;
    assert_eq!(
        (
            StatusCode::OK,
            json!({
                "state": "album_adopted",
                "album_id": 2893,
                "artist": "Mark Farina",
                "title": "Mushroom Jazz, Volume 7",
                "recorded": 19,
                "already_recorded": 0,
                "removed": 0,
                "unrecorded": [{
                    "file": "Disc 01/01 - 20 - Acapellas & DJ Tools.m4a",
                    "reason": "it matches no track of the album",
                    "cause": "no_track",
                }],
                "monitored": false,
            }),
        ),
        (status, body),
        "an album adopt answers the album, the files it recorded, the file it left out by its \
         path in the folder, and whether the album is monitored",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn review_adopt_without_a_candidate_is_400() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    let id = h.seed_review_item("/movies/needs-a-pick", json!([])).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            &[key],
            Some(json!({ "item_id": id, "action": "adopt" })),
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    h.storage.close().await;
}

#[tokio::test]
async fn review_unknown_item_is_404() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            &[key],
            Some(json!({ "item_id": 999_999, "action": "skip" })),
        )
        .await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.storage.close().await;
}

#[tokio::test]
async fn review_rejects_an_unknown_body_field() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    let id = h.seed_review_item("/movies/strict-body", json!([])).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            &[key],
            Some(json!({ "item_id": id, "action": "skip", "path": "/etc/passwd" })),
        )
        .await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "a stray field (notably a path) must be rejected at the deny_unknown_fields boundary",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn review_adopt_with_a_rejected_candidate_is_400() {
    let h = harness_with(Arc::new(RejectAdoptExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h.seed_review_item("/movies/rejected", json!([])).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            &[key],
            Some(json!({ "item_id": id, "action": "adopt", "candidate_id": "tmdb:603" })),
        )
        .await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "an executor-rejected candidate surfaces as a 400, never a 500 or a silent 200",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_garbled_candidate_on_a_pending_row_is_400_and_leaves_its_refusal_unchanged() {
    let h = harness_with(Arc::new(AdoptOkExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h
        .seed_review_item(
            "/music/Nemo/Malformed (1902)",
            json!([stored_candidate(MUSIC_CANDIDATE, "Album")]),
        )
        .await;
    let earlier = ReviewRefusal {
        message: "the metadata provider did not answer".to_owned(),
        refused_at: 9,
        candidate_id: MUSIC_CANDIDATE.to_owned(),
        files: "[]".to_owned(),
        retryable: true,
    };
    h.storage
        .scan_review_items()
        .record_refusal(id, &earlier)
        .await
        .expect("an earlier refusal is kept");
    let (status, body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            &[key],
            Some(json!({ "item_id": id, "action": "adopt", "candidate_id": "nonsense" })),
        )
        .await;
    let row = h
        .storage
        .scan_review_items()
        .get(id)
        .await
        .expect("get")
        .expect("row");
    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            json!("`nonsense` is not among the review row's candidates"),
            ReviewStatus::Pending,
            Some(earlier),
        ),
        (status, body["message"].clone(), row.state, row.last_refusal),
        "a candidate id that does not parse is refused as one the row does not list, \
         and the row keeps the refusal it had",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_garbled_candidate_on_a_missing_or_decided_row_is_400_before_the_row_is_read() {
    let h = harness_with(Arc::new(AdoptOkExecutor)).await;
    let key = h.admin_key_header().await;
    let decided = h.seed_review_item("/movies/decided", json!([])).await;
    h.storage
        .scan_review_items()
        .resolve(decided, ReviewStatus::Skipped, now())
        .await
        .expect("resolve");
    let mut answers = Vec::new();
    for item_id in [decided + 1_000, decided] {
        let (status, body) = h
            .send(
                "POST",
                "/api/library/scan/review",
                std::slice::from_ref(&key),
                Some(json!({ "item_id": item_id, "action": "adopt", "candidate_id": "nonsense" })),
            )
            .await;
        answers.push((status, body["message"].clone()));
    }
    let refused = (
        StatusCode::BAD_REQUEST,
        json!("`nonsense` is not among the review row's candidates"),
    );
    assert_eq!(
        vec![refused.clone(), refused],
        answers,
        "a garbled id answers 400 whether its row is missing or already decided",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn review_adopt_that_records_no_file_is_422_and_leaves_the_row_pending() {
    let h = harness_with(Arc::new(NoFileMatchedExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h
        .seed_review_item(
            "/music/Artist/Album",
            json!([stored_candidate(MUSIC_CANDIDATE, "Album")]),
        )
        .await;
    let (status, body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            &[key],
            Some(json!({ "item_id": id, "action": "adopt", "candidate_id": MUSIC_CANDIDATE })),
        )
        .await;
    assert_eq!(
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "code": "unprocessable",
                "message": "no file in the folder matched a track of the chosen album",
            }),
        ),
        (status, body),
        "an adopt that records no file answers a 422 carrying the executor's sentence",
    );
    let row = h
        .storage
        .scan_review_items()
        .get(id)
        .await
        .expect("get review item")
        .expect("the row is still there");
    assert_eq!(
        ReviewStatus::Pending,
        row.state,
        "a refused adopt leaves the row pending"
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_refused_adopt_answers_its_composed_sentence() {
    let h = harness_with(Arc::new(ComposedRefusalExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h
        .seed_review_item(
            "/music/Chinese Man/The Groove Sessions, Volume 5 (2020)",
            json!([stored_candidate(MUSIC_CANDIDATE, "Album")]),
        )
        .await;
    let (status, body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            &[key],
            Some(json!({ "item_id": id, "action": "adopt", "candidate_id": MUSIC_CANDIDATE })),
        )
        .await;
    let row = h
        .storage
        .scan_review_items()
        .get(id)
        .await
        .expect("get review item")
        .expect("the row is still there");
    assert_eq!(
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({ "code": "unprocessable", "message": COMPOSED_REFUSAL }),
            "pending",
        ),
        (status, body, row.state.as_str()),
        "a refused adopt answers the sentence the executor composed and leaves the row pending",
    );
    h.storage.close().await;
}

// A refused Adopt is kept on its row, so the review screen shows it after a
// reload or in another tab.
#[tokio::test]
async fn a_refused_adopt_is_kept_on_its_row() {
    let h = harness_with(Arc::new(ComposedRefusalExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h
        .seed_review_item(
            "/music/Chinese Man/The Groove Sessions, Volume 5 (2020)",
            json!([stored_candidate(MUSIC_CANDIDATE, "Album")]),
        )
        .await;
    let before = now();
    let (status, _) = h
        .send(
            "POST",
            "/api/library/scan/review",
            std::slice::from_ref(&key),
            Some(json!({ "item_id": id, "action": "adopt", "candidate_id": MUSIC_CANDIDATE })),
        )
        .await;
    let after = now();
    let (_, page) = h
        .send("GET", "/api/library/scan/review", &[key], None)
        .await;
    let refusal = &page["items"][0]["last_refusal"];
    let refused_at = refusal["refused_at"].as_i64().unwrap_or(i64::MIN);
    assert_eq!(
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!(COMPOSED_REFUSAL),
            true
        ),
        (
            status,
            refusal["message"].clone(),
            (before..=after).contains(&refused_at),
        ),
        "the refused adopt's message and time are listed on its row",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_refused_adopt_keeps_the_candidate_it_was_refused_for() {
    let h = harness_with(Arc::new(RejectAdoptExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h
        .seed_review_item(
            "/music/Chinese Man/The Groove Sessions, Volume 5 (2020)",
            json!([stored_candidate(MUSIC_CANDIDATE, "Album")]),
        )
        .await;
    h.send(
        "POST",
        "/api/library/scan/review",
        std::slice::from_ref(&key),
        Some(json!({ "item_id": id, "action": "adopt", "candidate_id": MUSIC_CANDIDATE })),
    )
    .await;
    let (_, page) = h
        .send("GET", "/api/library/scan/review", &[key], None)
        .await;
    let mut refusal = page["items"][0]["last_refusal"].clone();
    // `refused_at` is the clock's; a_refused_adopt_is_kept_on_its_row checks it.
    if let Some(fields) = refusal.as_object_mut() {
        fields.remove("refused_at");
    }

    assert_eq!(
        json!({
            "message": "unlisted candidate",
            "candidate_id": MUSIC_CANDIDATE,
            "files": [],
            "retryable": false,
        }),
        refusal,
        "the kept refusal names the candidate it was refused for and no file",
    );
    h.storage.close().await;
}

// A retry can clear a 5xx refusal, so the row keeps it as retryable and the
// review screen leaves Adopt on for its candidate; a 4xx one it would meet again.
#[tokio::test]
async fn a_kept_refusal_is_retryable_only_when_the_adoption_answered_a_5xx() {
    let refusals: [fn() -> ScanReviewError; 6] = [
        || ScanReviewError::ProviderFailed("the chosen album's tracks could not be listed"),
        || ScanReviewError::Failed("the tracks could not be written".to_owned()),
        || ScanReviewError::Unconfigured("music library disabled"),
        || ScanReviewError::UnknownCandidate("unlisted candidate".to_owned()),
        || ScanReviewError::Conflict("a stored series already uses one of its ids"),
        || ScanReviewError::NoFileMatched {
            message: "no file in the folder was recorded on the chosen album".into(),
            files: Vec::new(),
        },
    ];
    let mut kept = Vec::new();
    for refusal in refusals {
        let h = harness_with(Arc::new(FailingAdoptExecutor(refusal))).await;
        let key = h.admin_key_header().await;
        let id = h
            .seed_review_item(
                "/music/Colette/House Of OM",
                json!([stored_candidate(MUSIC_CANDIDATE, "Album")]),
            )
            .await;
        let (status, _) = h
            .send(
                "POST",
                "/api/library/scan/review",
                std::slice::from_ref(&key),
                Some(json!({ "item_id": id, "action": "adopt", "candidate_id": MUSIC_CANDIDATE })),
            )
            .await;
        let (_, page) = h
            .send("GET", "/api/library/scan/review", &[key], None)
            .await;
        let refusal = &page["items"][0]["last_refusal"];
        kept.push((
            status,
            refusal["candidate_id"].clone(),
            refusal["retryable"].clone(),
        ));
        h.storage.close().await;
    }
    let candidate = json!(MUSIC_CANDIDATE);
    assert_eq!(
        vec![
            (StatusCode::BAD_GATEWAY, candidate.clone(), json!(true)),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                candidate.clone(),
                json!(true)
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                candidate.clone(),
                json!(true)
            ),
            (StatusCode::BAD_REQUEST, candidate.clone(), json!(false)),
            (StatusCode::CONFLICT, candidate.clone(), json!(false)),
            (StatusCode::UNPROCESSABLE_ENTITY, candidate, json!(false)),
        ],
        kept,
        "a 502, 500 or 503 refusal is kept as retryable, a 400, 409 or 422 one is not, and \
         each names the candidate it was refused for",
    );
}

#[tokio::test]
async fn a_refused_adopt_keeps_each_files_cause_and_the_files_route_names_it() {
    let h = harness_with(Arc::new(FileCausesExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h
        .seed_review_item(
            CAUSES_UNIT,
            json!([stored_candidate(MUSIC_CANDIDATE, "Album")]),
        )
        .await;
    h.send(
        "POST",
        "/api/library/scan/review",
        std::slice::from_ref(&key),
        Some(json!({ "item_id": id, "action": "adopt", "candidate_id": MUSIC_CANDIDATE })),
    )
    .await;
    let (_, page) = h
        .send(
            "GET",
            "/api/library/scan/review",
            std::slice::from_ref(&key),
            None,
        )
        .await;
    let (status, files) = h
        .send(
            "GET",
            &format!("/api/library/scan/review/{id}/files"),
            &[key],
            None,
        )
        .await;

    assert_eq!(
        (
            json!([{
                "file": "01 - A.flac",
                "reason": ANOTHER_ALBUM,
                "cause": "tagged_for_another_album",
            }]),
            StatusCode::OK,
            json!({
                "files": [
                    {
                        "name": "01 - A.flac",
                        "size_bytes": 1_000,
                        "format": "FLAC",
                        "tags": null,
                        "refusal": "tagged_for_another_album",
                    },
                    {
                        "name": "02 - B.flac",
                        "size_bytes": 1_000,
                        "format": "FLAC",
                        "tags": null,
                        "refusal": null,
                    },
                ],
                "more": 0,
            }),
        ),
        (
            page["items"][0]["last_refusal"]["files"].clone(),
            status,
            files,
        ),
        "the kept refusal lists each file's cause, and the files route names it beside the file",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_kept_refusal_naming_a_file_outside_its_unit_answers_500() {
    let h = harness_with(Arc::new(FileCausesExecutor)).await;
    let key = h.admin_key_header().await;
    let mut file_statuses = Vec::new();
    for (unit, file) in [
        (
            "/music/Nemo/Absolute (1902)",
            "/music/Nemo/Absolute (1902)/01 - A.flac",
        ),
        (
            "/music/Nemo/Climbing (1903)",
            "../Nusquam (1901)/01 - A.flac",
        ),
    ] {
        let id = h
            .seed_review_item(unit, json!([stored_candidate(MUSIC_CANDIDATE, "Album")]))
            .await;
        h.storage
            .scan_review_items()
            .record_refusal(
                id,
                &ReviewRefusal {
                    message: COMPOSED_REFUSAL.to_owned(),
                    refused_at: 9,
                    candidate_id: MUSIC_CANDIDATE.to_owned(),
                    files: json!([{
                        "file": file,
                        "reason": ANOTHER_ALBUM,
                        "cause": "tagged_for_another_album",
                    }])
                    .to_string(),
                    retryable: false,
                },
            )
            .await
            .expect("the refusal is kept");
        let (status, _) = h
            .send(
                "GET",
                &format!("/api/library/scan/review/{id}/files"),
                std::slice::from_ref(&key),
                None,
            )
            .await;
        file_statuses.push(status);
    }
    let (list_status, _) = h
        .send("GET", "/api/library/scan/review", &[key], None)
        .await;

    assert_eq!(
        (
            vec![StatusCode::INTERNAL_SERVER_ERROR; 2],
            StatusCode::INTERNAL_SERVER_ERROR
        ),
        (file_statuses, list_status),
        "a kept refused file with an absolute path or one climbing out of its unit is a \
         storage failure, on the files route and on the list",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn review_adopt_when_scan_is_unconfigured_is_503() {
    let h = harness_with(Arc::new(NullScanReviewExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h.seed_review_item("/movies/unconfigured", json!([])).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            &[key],
            Some(json!({ "item_id": id, "action": "adopt", "candidate_id": "tmdb:1" })),
        )
        .await;
    assert_eq!(
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({
                "code": "unavailable",
                "message": "library scan is not configured on this server",
            }),
        ),
        (status, body),
        "adopt against a scan-less deployment answers a 503 carrying the executor's sentence",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn review_decision_on_a_resolved_item_is_409_and_skips_the_executor() {
    let h = harness_with(Arc::new(PanicAdoptExecutor)).await;
    let key = h.admin_key_header().await;
    let path = "/movies/already-adopted";
    let id = h
        .seed_review_item(path, json!([stored_candidate("tmdb:1", "X")]))
        .await;
    h.storage
        .scan_review_items()
        .resolve(id, ReviewStatus::Adopted, now())
        .await
        .expect("pre-resolve the row to adopted");
    let (status, _body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            &[key],
            Some(json!({ "item_id": id, "action": "adopt", "candidate_id": "tmdb:1" })),
        )
        .await;
    assert_eq!(
        StatusCode::CONFLICT,
        status,
        "a repeat decision on a resolved item is refused; the PanicAdoptExecutor proves the executor never ran",
    );
    let row = h
        .storage
        .scan_review_items()
        .by_path(path)
        .await
        .expect("read")
        .expect("row");
    assert_eq!(
        ReviewStatus::Adopted,
        row.state,
        "the resolved row state is unchanged"
    );
    h.storage.close().await;
}

#[tokio::test]
async fn concurrent_adopts_of_one_row_adopt_it_once_and_the_later_one_is_409() {
    let executor = Arc::new(HeldAdoptExecutor::default());
    let h = harness_with(executor.clone()).await;
    let key = h.admin_key_header().await;
    let path = "/movies/adopted-twice-at-once";
    let id = h
        .seed_review_item(path, json!([stored_candidate("tmdb:603", "The Matrix")]))
        .await;
    let adopt = json!({ "item_id": id, "action": "adopt", "candidate_id": "tmdb:603" });

    let ((first, _), (second, _)) = tokio::join!(
        h.send(
            "POST",
            "/api/library/scan/review",
            std::slice::from_ref(&key),
            Some(adopt.clone()),
        ),
        h.decide_while_an_adopt_is_held(&executor, &key, adopt),
    );

    let row = h
        .storage
        .scan_review_items()
        .by_path(path)
        .await
        .expect("read")
        .expect("row");
    assert_eq!(
        (StatusCode::OK, StatusCode::CONFLICT, 1, "adopted"),
        (
            first,
            second,
            executor.adopts.load(Ordering::SeqCst),
            row.state.as_str(),
        ),
        "the second adopt waits for the first, finds the row adopted and is refused; the unit \
         is adopted once",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_skip_sent_while_an_adopt_runs_is_409_and_the_adoption_stands() {
    let executor = Arc::new(HeldAdoptExecutor::default());
    let h = harness_with(executor.clone()).await;
    let key = h.admin_key_header().await;
    let path = "/movies/skipped-mid-adopt";
    let id = h
        .seed_review_item(path, json!([stored_candidate("tmdb:603", "The Matrix")]))
        .await;

    let ((adopted, _), (skipped, _)) = tokio::join!(
        h.send(
            "POST",
            "/api/library/scan/review",
            std::slice::from_ref(&key),
            Some(json!({ "item_id": id, "action": "adopt", "candidate_id": "tmdb:603" })),
        ),
        h.decide_while_an_adopt_is_held(
            &executor,
            &key,
            json!({ "item_id": id, "action": "skip" }),
        ),
    );

    let row = h
        .storage
        .scan_review_items()
        .by_path(path)
        .await
        .expect("read")
        .expect("row");
    assert_eq!(
        (StatusCode::OK, StatusCode::CONFLICT, "adopted"),
        (adopted, skipped, row.state.as_str()),
        "the skip waits for the adopt and is refused, instead of being reported done and then \
         overwritten by the adopt",
    );
    h.storage.close().await;
}

// The scan resolves a re-searched row it adopted itself without waiting for the
// decisions in flight; a decision that finds the row resolved when it comes to
// resolve it is refused and leaves the scan's resolution as it stands.
#[tokio::test]
async fn a_decision_on_a_row_resolved_while_it_ran_is_409_and_keeps_that_resolution() {
    let executor = Arc::new(HeldAdoptExecutor::default());
    let h = harness_with(executor.clone()).await;
    let key = h.admin_key_header().await;
    let path = "/movies/resolved-meanwhile";
    let id = h
        .seed_review_item(path, json!([stored_candidate("tmdb:603", "The Matrix")]))
        .await;

    let ((status, _), resolved_meanwhile) = tokio::join!(
        h.send(
            "POST",
            "/api/library/scan/review",
            std::slice::from_ref(&key),
            Some(json!({ "item_id": id, "action": "adopt", "candidate_id": "tmdb:603" })),
        ),
        async {
            executor.first_held().await;
            h.storage
                .scan_review_items()
                .resolve(id, ReviewStatus::Adopted, 1_000)
                .await
                .expect("the scan resolves the row");
            let row = h
                .storage
                .scan_review_items()
                .by_path(path)
                .await
                .expect("read")
                .expect("row");
            executor.release.notify_one();
            row
        },
    );

    let row = h
        .storage
        .scan_review_items()
        .by_path(path)
        .await
        .expect("read")
        .expect("row");
    assert_eq!(
        (StatusCode::CONFLICT, resolved_meanwhile),
        (status, row),
        "the decision is refused and the row keeps the resolution the scan wrote",
    );
    h.storage.close().await;
}

// A client that disconnects, or a proxy that gives up on a long adoption, drops
// the request and never the decision: the adoption runs to its end and resolves
// the row.
#[tokio::test]
async fn a_dropped_adopt_request_still_adopts_and_resolves_the_row() {
    let executor = Arc::new(HeldAdoptExecutor::default());
    let h = harness_with(executor.clone()).await;
    let key = h.admin_key_header().await;
    let path = "/movies/adopted-after-a-disconnect";
    let id = h
        .seed_review_item(path, json!([stored_candidate("tmdb:603", "The Matrix")]))
        .await;

    let adopt = h.send(
        "POST",
        "/api/library/scan/review",
        std::slice::from_ref(&key),
        Some(json!({ "item_id": id, "action": "adopt", "candidate_id": "tmdb:603" })),
    );
    tokio::select! {
        () = executor.first_held() => {}
        response = adopt => panic!("the adopt answered while its adoption was held: {response:?}"),
    }
    executor.release.notify_one();
    let (skipped, _) = tokio::time::timeout(
        DECISION_DEADLOCK_GUARD,
        h.send(
            "POST",
            "/api/library/scan/review",
            std::slice::from_ref(&key),
            Some(json!({ "item_id": id, "action": "skip" })),
        ),
    )
    .await
    .expect("the skip is decided once the dropped request's decision ends");

    let row = h
        .storage
        .scan_review_items()
        .by_path(path)
        .await
        .expect("read")
        .expect("row");
    assert_eq!(
        (StatusCode::CONFLICT, 1, "adopted"),
        (
            skipped,
            executor.finished.load(Ordering::SeqCst),
            row.state.as_str(),
        ),
        "the adoption of the dropped request ran to its end and resolved the row, so the skip \
         sent after it is refused",
    );
    h.storage.close().await;
}

// A decision whose client left and whose adoption then fails still runs to its
// end: the row stays pending, and the next decision on it is applied.
#[tokio::test]
async fn a_dropped_adopt_whose_adoption_fails_leaves_the_row_to_the_next_decision() {
    let executor = Arc::new(HeldAdoptExecutor {
        first_fails: true,
        ..HeldAdoptExecutor::default()
    });
    let h = harness_with(executor.clone()).await;
    let key = h.admin_key_header().await;
    let path = "/movies/failed-after-a-disconnect";
    let id = h
        .seed_review_item(path, json!([stored_candidate("tmdb:603", "The Matrix")]))
        .await;
    let adopt = json!({ "item_id": id, "action": "adopt", "candidate_id": "tmdb:603" });

    let dropped = h.send(
        "POST",
        "/api/library/scan/review",
        std::slice::from_ref(&key),
        Some(adopt.clone()),
    );
    tokio::select! {
        () = executor.first_held() => {}
        response = dropped => panic!("the adopt answered while its adoption was held: {response:?}"),
    }
    executor.release.notify_one();
    let (retried, _) = tokio::time::timeout(
        DECISION_DEADLOCK_GUARD,
        h.send(
            "POST",
            "/api/library/scan/review",
            std::slice::from_ref(&key),
            Some(adopt),
        ),
    )
    .await
    .expect("the retry is decided once the dropped request's decision ends");

    let row = h
        .storage
        .scan_review_items()
        .by_path(path)
        .await
        .expect("read")
        .expect("row");
    assert_eq!(
        (StatusCode::OK, 2, "adopted"),
        (
            retried,
            executor.finished.load(Ordering::SeqCst),
            row.state.as_str(),
        ),
        "the failed adoption of the dropped request ran to its end and left the row pending, \
         so the retry adopted it",
    );
    h.storage.close().await;
}

// A decision whose client left still keeps its refusal on the row, where the
// review screen reads it once it reloads.
#[tokio::test]
async fn a_dropped_adopt_whose_adoption_fails_keeps_its_refusal_on_the_row() {
    let executor = Arc::new(HeldAdoptExecutor {
        first_fails: true,
        ..HeldAdoptExecutor::default()
    });
    let h = harness_with(executor.clone()).await;
    let key = h.admin_key_header().await;
    let id = h
        .seed_review_item(
            "/movies/refused-after-a-disconnect",
            json!([stored_candidate("tmdb:603", "The Matrix")]),
        )
        .await;

    let dropped = h.send(
        "POST",
        "/api/library/scan/review",
        std::slice::from_ref(&key),
        Some(json!({ "item_id": id, "action": "adopt", "candidate_id": "tmdb:603" })),
    );
    tokio::select! {
        () = executor.first_held() => {}
        response = dropped => panic!("the adopt answered while its adoption was held: {response:?}"),
    }
    executor.release.notify_one();
    // The skip takes its turn once the dropped request's decision has ended.
    tokio::time::timeout(
        DECISION_DEADLOCK_GUARD,
        h.send(
            "POST",
            "/api/library/scan/review",
            std::slice::from_ref(&key),
            Some(json!({ "item_id": id, "action": "skip" })),
        ),
    )
    .await
    .expect("the skip is decided once the dropped request's decision ends");

    let row = h
        .storage
        .scan_review_items()
        .get(id)
        .await
        .expect("get review item")
        .expect("the row is still there");
    assert_eq!(
        Some("internal server error"),
        row.last_refusal
            .as_ref()
            .map(|refusal| refusal.message.as_str()),
        "the failed adoption of the dropped request kept its refusal on the row",
    );
    h.storage.close().await;
}

// An adoption that panics takes its decision down with it: the decision answers
// the generic 500 and the row stays pending.
#[tokio::test]
async fn an_adoption_that_panics_answers_500_and_leaves_the_row_pending() {
    let h = harness_with(Arc::new(PanicAdoptExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h
        .seed_review_item(
            "/movies/panicked-adoption",
            json!([stored_candidate("tmdb:1", "X")]),
        )
        .await;

    let (status, body) = h
        .send(
            "POST",
            "/api/library/scan/review",
            &[key],
            Some(json!({ "item_id": id, "action": "adopt", "candidate_id": "tmdb:1" })),
        )
        .await;

    let row = h
        .storage
        .scan_review_items()
        .get(id)
        .await
        .expect("get review item")
        .expect("the row is still there");
    assert_eq!(
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "code": "internal", "message": "internal server error" }),
            "pending",
        ),
        (status, body, row.state.as_str()),
        "a panicked adoption answers the generic 500 and leaves the row pending",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_review_candidate_carries_its_match_score() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    h.seed_review_item(
        "/music/Gregory Porter/Liquid Spirit",
        json!([{
            "id": MUSIC_CANDIDATE,
            "title": "Gregory Porter – Liquid Spirit",
            "year": 2013,
            "poster_url": null,
            "title_score": 0.96,
        }]),
    )
    .await;
    let (status, page) = h
        .send("GET", "/api/library/scan/review", &[key], None)
        .await;
    assert_eq!(
        (
            StatusCode::OK,
            json!({
                "id": MUSIC_CANDIDATE,
                "title": "Gregory Porter – Liquid Spirit",
                "artist": null,
                "year": 2013,
                "poster_url": null,
                "release_type": null,
                "score": 0.96,
                "why": null,
            }),
        ),
        (status, page["items"][0]["candidates"][0].clone()),
        "each listed candidate carries the score the scan matched it with",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_review_row_serves_its_folder_and_its_files() {
    let h = harness_with(Arc::new(EvidenceExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h
        .seed_review_item("/music/Mark Farina/Mushroom Jazz (1996)", json!([]))
        .await;
    let (_, page) = h
        .send(
            "GET",
            "/api/library/scan/review",
            std::slice::from_ref(&key),
            None,
        )
        .await;
    let (files_status, files) = h
        .send(
            "GET",
            &format!("/api/library/scan/review/{id}/files"),
            std::slice::from_ref(&key),
            None,
        )
        .await;
    let (unknown_status, _) = h
        .send("GET", "/api/library/scan/review/999999/files", &[key], None)
        .await;
    assert_eq!(
        (
            json!({ "file_count": 12, "size_bytes": 334_393_080, "formats": ["M4A"] }),
            StatusCode::OK,
            json!({
                "files": [{
                    "name": "Mark Farina - Mushroom Jazz - 01 - Bosha Nova.m4a",
                    "size_bytes": 22_500_000,
                    "format": "M4A",
                    "tags": {
                        "album": "Mushroom Jazz",
                        "artist": "Mark Farina",
                        "disc": 1,
                        "track": 1,
                        "length_ms": 301_000,
                    },
                    "refusal": null,
                }],
                "more": 0,
            }),
            StatusCode::NOT_FOUND,
        ),
        (
            page["items"][0]["folder"].clone(),
            files_status,
            files,
            unknown_status,
        ),
        "a row lists its folder's summary and its files with their tags; an unknown row is a 404",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_review_search_refuses_an_empty_an_overlong_or_a_stray_field_body() {
    let h = harness().await;
    let key = h.admin_key_header().await;
    let id = h.seed_review_item("/movies/search-bounds", json!([])).await;
    let uri = format!("/api/library/scan/review/{id}/search");
    let mut statuses = Vec::new();
    for body in [
        json!({ "query": "" }),
        json!({ "query": "   " }),
        json!({ "query": "x".repeat(MAX_SEARCH_QUERY_CHARS + 1) }),
        json!({ "query": "Fight Club", "path": "/etc/passwd" }),
    ] {
        let (status, _) = h
            .send("POST", &uri, std::slice::from_ref(&key), Some(body))
            .await;
        statuses.push(status);
    }
    assert_eq!(
        vec![StatusCode::BAD_REQUEST; 4],
        statuses,
        "a search needs a title of 1 to 200 characters and takes no other field, never a path",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_review_search_on_a_resolved_row_is_409_and_searches_nothing() {
    let h = harness_with(Arc::new(PanicAdoptExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h
        .seed_review_item("/movies/searched-after-adopt", json!([]))
        .await;
    h.storage
        .scan_review_items()
        .resolve(id, ReviewStatus::Adopted, now())
        .await
        .expect("pre-resolve the row to adopted");
    let (status, _) = h
        .send(
            "POST",
            &format!("/api/library/scan/review/{id}/search"),
            &[key],
            Some(json!({ "query": "Fight Club" })),
        )
        .await;
    assert_eq!(
        StatusCode::CONFLICT,
        status,
        "only a pending row is searched; the panicking executor proves no search ran",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_review_search_keeps_its_candidates_as_the_rows() {
    let h = harness_with(Arc::new(SearchExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h
        .seed_review_item(
            "/movies/Fyte Clob (1999)/Fyte Clob (1999).mkv",
            json!([stored_candidate("tmdb:1", "Fyte")]),
        )
        .await;
    let (status, searched) = h
        .send(
            "POST",
            &format!("/api/library/scan/review/{id}/search"),
            std::slice::from_ref(&key),
            Some(json!({ "query": "  Fight Club  " })),
        )
        .await;
    let (_, page) = h
        .send("GET", "/api/library/scan/review", &[key], None)
        .await;
    // The row's candidates are compared whole with the answer's; of the answer
    // itself only its ids and the title the fake executor copies from the query.
    assert_eq!(
        (
            StatusCode::OK,
            json!(["tmdb:550"]),
            json!("Fight Club"),
            searched["candidates"].clone(),
        ),
        (
            status,
            json!([searched["candidates"][0]["id"]]),
            searched["candidates"][0]["title"].clone(),
            page["items"][0]["candidates"].clone(),
        ),
        "the search answers one candidate for the trimmed title, and the row now holds exactly \
         the answered candidates",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_review_search_keeps_the_folders_reading_beside_its_candidates() {
    let h = harness_with(Arc::new(SearchExecutor)).await;
    let key = h.admin_key_header().await;
    let id = h
        .seed_review_item(
            "/movies/Fyte Clob (1999)/Fyte Clob (1999).mkv",
            json!([stored_candidate("tmdb:1", "Fyte")]),
        )
        .await;

    let (status, _) = h
        .send(
            "POST",
            &format!("/api/library/scan/review/{id}/search"),
            std::slice::from_ref(&key),
            Some(json!({ "query": "Fight Club" })),
        )
        .await;
    let stored = h
        .storage
        .scan_review_items()
        .get(id)
        .await
        .expect("get")
        .and_then(|row| row.parsed_guess);

    assert_eq!(
        (
            StatusCode::OK,
            Some(ParsedGuess::Movie {
                title: SEARCHED_FOLDER_TITLE.to_owned(),
                year: Some(1999),
            }),
        ),
        (status, stored),
        "the row's stored reading is the one the search read its folder as",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_review_search_answers_why_it_found_nothing() {
    let refusals: [fn() -> ScanReviewError; 3] = [
        || ScanReviewError::Unsearchable("this folder names no artist"),
        || ScanReviewError::ProviderFailed("the metadata provider did not answer"),
        || ScanReviewError::Unconfigured("music library disabled"),
    ];
    let mut answers = Vec::new();
    for refusal in refusals {
        let h = harness_with(Arc::new(FailingSearchExecutor(refusal))).await;
        let key = h.admin_key_header().await;
        let id = h
            .seed_review_item(
                "/music/Nemo/Nusquam (1901)",
                json!([stored_candidate(MUSIC_CANDIDATE, "Album")]),
            )
            .await;
        let (_, before) = h
            .send(
                "GET",
                "/api/library/scan/review",
                std::slice::from_ref(&key),
                None,
            )
            .await;
        let (status, body) = h
            .send(
                "POST",
                &format!("/api/library/scan/review/{id}/search"),
                std::slice::from_ref(&key),
                Some(json!({ "query": "Nusquam" })),
            )
            .await;
        let (_, after) = h
            .send("GET", "/api/library/scan/review", &[key], None)
            .await;
        assert_eq!(
            (1, &before["items"][0]["candidates"]),
            (
                before["items"][0]["candidates"]
                    .as_array()
                    .map_or(0, Vec::len),
                &after["items"][0]["candidates"],
            ),
            "the row's one stored candidate reads the same after the refused search as before",
        );
        answers.push((status, body));
        h.storage.close().await;
    }
    assert_eq!(
        vec![
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({ "code": "unprocessable", "message": "this folder names no artist" }),
            ),
            (
                StatusCode::BAD_GATEWAY,
                json!({ "code": "upstream", "message": "an upstream service failed" }),
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "code": "unavailable", "message": "music library disabled" }),
            ),
        ],
        answers,
        "a search that cannot run answers 422, 502 or 503 with its error body",
    );
}
