use jiff::Timestamp;
use std::collections::HashSet;
use std::fs;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use cider_core::{MediaType, QualityTier};
use cider_metadata::MetadataError;
use cider_storage::test_util::{Placement, TestStorage, new_movie, storage};
use cider_storage::{
    NewMovieFile, NewRootFolder, NewScanReviewItem, ReviewMedia, ReviewStatus, ScanEnd, ScanPhase,
    Storage,
};
use cider_test_support::{FakeFailure, as_plain_user};
use tempfile::TempDir;
use tokio::sync::Notify;
use tokio::sync::broadcast::Receiver;

use cider_api::folder::FolderJudge;
use cider_api::{
    EventHub, LibraryMediaView, MissingSetting, NamingView, RootWalk, ScanLive,
    ScanProgressPayload, ScanRootView, ServerEvent,
};

use crate::stopping::StopSignal;

use super::waits::MAX_CONSECUTIVE_DEFERRALS;
use super::walk::ScanUnit;
use super::walk::tests::walk;
use super::{
    DEFERRAL_REASON_MAX_CHARS, Deferral, LibraryScanEngine, NAMING_FRAME_EVERY, POLL, RunEnd,
    SCAN_MAX_UNITS_PER_TICK, ScanError, ScanPipeline, TickOutcome, Unanswered, UnitVerdict,
    run_library_scan_loop,
};

const RUN_START: i64 = 1_000;
const DEFERRAL_REASON: &str = "series metadata provider: metadata provider rate limited";
const UNCONFIGURED_REASON: &str = "the movie library is unconfigured: no TMDB API key is set";
const DEADLOCK_GUARD: Duration = Duration::from_mins(1);

struct LostFolder {
    folder: PathBuf,
    unit: PathBuf,
}

#[derive(Default)]
struct FakePipeline {
    processed: AtomicUsize,
    finalized: AtomicUsize,
    verdict_needs_review: bool,
    defer_first: AtomicUsize,
    // When non-zero, the fake defers only the third staged movie unit (`Film 02`) and decides the ones before it.
    defer_last: AtomicUsize,
    defer_unconfigured: bool,
    unconfigured_media: Mutex<HashSet<MediaType>>,
    processed_keys: Mutex<Vec<String>>,
    processed_files: Mutex<Vec<String>>,
    adopted_keys: Mutex<HashSet<String>>,
    // A folder that goes away while the tick looks at a unit, so after it walked the unit's root.
    lost_at: Mutex<Option<LostFolder>>,
    stops_at: Mutex<Option<(usize, StopSignal)>>,
    // From that stop until the next start.
    stopping: AtomicBool,
    last_step_fails: bool,
    // How far the last step says the naming is, one after the other, each until `goes_on` wakes it.
    names: Vec<NamingView>,
    goes_on: Notify,
    unit_takes: Duration,
    last_step_takes: Duration,
}

impl FakePipeline {
    fn stops(&self, unit: usize, stop: StopSignal) {
        *self.stops_at.lock().expect("lock") = Some((unit, stop));
    }

    fn starts_anew(&self) {
        self.stopping.store(false, Ordering::SeqCst);
    }

    fn adopts(&self, units: impl IntoIterator<Item = PathBuf>) {
        self.adopted_keys.lock().expect("lock").extend(
            units
                .into_iter()
                .map(|unit| unit.to_string_lossy().into_owned()),
        );
    }

    fn loses(&self, folder: PathBuf, unit: &Path) {
        *self.lost_at.lock().expect("lock") = Some(LostFolder {
            folder,
            unit: unit.to_path_buf(),
        });
    }

    fn unconfigured(media: &[MediaType]) -> Self {
        Self {
            unconfigured_media: Mutex::new(media.iter().copied().collect()),
            ..Self::default()
        }
    }

    fn configure(&self, media: MediaType) {
        self.unconfigured_media.lock().expect("lock").remove(&media);
    }

    fn deferral_kind(&self) -> Deferral {
        if self.defer_unconfigured {
            Deferral::Unconfigured(UNCONFIGURED_REASON.to_owned())
        } else {
            Deferral::Unanswered(
                Unanswered::of(MediaType::Tv, MetadataError::RateLimited)
                    .expect("a rate limit goes unanswered"),
            )
        }
    }
}

fn unconfigured_reason(media: MediaType) -> String {
    format!("the {media} library is unconfigured: no key is set")
}

#[async_trait]
impl ScanPipeline for FakePipeline {
    async fn is_adopted(&self, unit: &ScanUnit) -> Result<bool, ScanError> {
        let lost = self
            .lost_at
            .lock()
            .expect("lock")
            .take_if(|lost| lost.unit == unit.key_path());
        if let Some(lost) = lost {
            fs::remove_dir_all(lost.folder).expect("the folder goes away");
        }
        Ok(self.adopted_keys.lock().expect("lock").contains(&unit.key))
    }

    async fn process(&self, unit: &ScanUnit, _now: i64) -> Result<UnitVerdict, ScanError> {
        pass(self.unit_takes).await;
        let nth = self.processed.fetch_add(1, Ordering::SeqCst) + 1;
        let stops = self
            .stops_at
            .lock()
            .expect("lock")
            .take_if(|(unit, _)| *unit == nth);
        if let Some((_, stop)) = stops {
            stop.give();
            self.stopping.store(true, Ordering::SeqCst);
        }
        self.processed_keys
            .lock()
            .expect("lock")
            .push(unit.key.clone());
        self.processed_files
            .lock()
            .expect("lock")
            .extend(unit.files.iter().cloned());
        if self
            .unconfigured_media
            .lock()
            .expect("lock")
            .contains(&unit.media_type)
        {
            return Ok(UnitVerdict::Deferred(Deferral::Unconfigured(
                unconfigured_reason(unit.media_type),
            )));
        }
        if 0 < self.defer_first.load(Ordering::SeqCst) {
            self.defer_first.fetch_sub(1, Ordering::SeqCst);
            return Ok(UnitVerdict::Deferred(self.deferral_kind()));
        }
        if 0 < self.defer_last.load(Ordering::SeqCst) && unit.key.contains("Film 02") {
            return Ok(UnitVerdict::Deferred(self.deferral_kind()));
        }
        if self.verdict_needs_review {
            Ok(UnitVerdict::NeedsReview)
        } else {
            Ok(UnitVerdict::NoMatch)
        }
    }

    async fn list_for_operator(&self, unit: &ScanUnit, now: i64) -> Result<UnitVerdict, ScanError> {
        self.process(unit, now).await
    }

    async fn settle_review(&self, _id: i64) -> Result<bool, ScanError> {
        Ok(false)
    }

    async fn finalize(&self, live: &ScanLive) -> Result<RunEnd, ScanError> {
        if self.stopping.load(Ordering::SeqCst) {
            return Ok(RunEnd::Stopped);
        }
        for naming in self.names.iter().copied() {
            live.set_naming(Some(naming));
            pass(NAMING_FRAME_EVERY).await;
            self.goes_on.notified().await;
        }
        if self.last_step_fails {
            return Err(ScanError::Config("the last step failed".to_owned()));
        }
        pass(self.last_step_takes).await;
        self.finalized.fetch_add(1, Ordering::SeqCst);
        Ok(RunEnd::Finished)
    }
}

async fn pass(time: Duration) {
    if !time.is_zero() {
        tokio::time::pause();
        tokio::time::advance(time).await;
        tokio::time::resume();
    }
}

async fn engine() -> (LibraryScanEngine, TempDir) {
    let (engine, dir, _pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    (engine, dir)
}

async fn engine_with(
    pipeline: Arc<FakePipeline>,
) -> (LibraryScanEngine, TempDir, Arc<FakePipeline>) {
    let TestStorage { storage, dir } = storage().await;
    (engine_over(storage, pipeline.clone()), dir, pipeline)
}

fn engine_over(storage: Storage, pipeline: Arc<dyn ScanPipeline>) -> LibraryScanEngine {
    LibraryScanEngine::new(
        storage,
        EventHub::new(),
        ScanLive::default(),
        FolderJudge::default(),
        pipeline,
        StopSignal::default(),
    )
}

async fn add_root(storage: &Storage, path: &Path, media: MediaType) {
    storage
        .root_folders()
        .create(&NewRootFolder {
            path: path.to_string_lossy().into_owned(),
            media_type: media,
            created_at: Timestamp::now(),
        })
        .await
        .expect("root folder");
}

async fn start_scan(storage: &Storage) {
    assert!(
        storage
            .scan_run()
            .try_start(RUN_START)
            .await
            .expect("start"),
        "a scan starts",
    );
}

async fn end_scan(storage: &Storage) {
    storage
        .scan_run()
        .finish(ScanEnd::Completed, 1_500, None)
        .await
        .expect("end the scan");
}

#[tokio::test]
async fn a_music_root_walks_and_resumes_in_path_order() {
    // By component `Artist/Album` comes before `Artist A/Album`; as strings
    // the space sorts first.
    let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let root = TempDir::new().expect("tempdir");
    for artist in ["Artist A", "Artist"] {
        let album = root.path().join(artist).join("Album");
        fs::create_dir_all(&album).expect("mkdir");
        fs::write(album.join("01 - Track.flac"), b"x").expect("write");
    }
    let first = root.path().join("Artist").join("Album");
    let second = root.path().join("Artist A").join("Album");
    add_root(&engine.storage, root.path(), MediaType::Music).await;
    start_scan(&engine.storage).await;
    let cursor = serde_json::json!({
        "root_folder_id": root_id(&engine, MediaType::Music).await,
        "after": first,
        "pending": [],
        "finished": [],
    });
    engine
        .storage
        .scan_run()
        .save_cursor(&cursor.to_string(), 1_050)
        .await
        .expect("seed a cursor past `Artist/Album`");

    engine.scan_tick(1_100).await.expect("tick");

    let walked: Vec<PathBuf> = walk(root.path(), MediaType::Music)
        .units
        .into_iter()
        .map(|unit| PathBuf::from(unit.key))
        .collect();
    let resumed: Vec<PathBuf> = pipeline
        .processed_keys
        .lock()
        .expect("lock")
        .iter()
        .map(PathBuf::from)
        .collect();

    assert_eq!(
        (vec![first, second.clone()], vec![second]),
        (walked, resumed),
        "the walk lists `Artist/Album` first and resumes after it at `Artist A/Album`",
    );
}

// Paths are relative to the outer root.
#[derive(Debug, PartialEq)]
struct NestedScan {
    units: Vec<PathBuf>,
    files: Vec<PathBuf>,
    // The units under each root, the outer one first.
    totals: Vec<Option<usize>>,
}

impl NestedScan {
    fn of(units: &[&str], files: &[&str], totals: [usize; 2]) -> Self {
        Self {
            units: units.iter().map(PathBuf::from).collect(),
            files: files.iter().map(PathBuf::from).collect(),
            totals: totals.into_iter().map(Some).collect(),
        }
    }
}

async fn scan_nested(outer: MediaType, inner: (MediaType, &str), files: &[&str]) -> NestedScan {
    let (engine, _db, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let root = TempDir::new().expect("tempdir");
    for file in files {
        let file = root.path().join(file);
        fs::create_dir_all(file.parent().expect("the file's folder")).expect("mkdir");
        fs::write(file, b"x").expect("write");
    }
    let (inner_media, inner_path) = inner;
    add_root(&engine.storage, root.path(), outer).await;
    add_root(&engine.storage, &root.path().join(inner_path), inner_media).await;
    start_scan(&engine.storage).await;

    engine.scan_tick(1_100).await.expect("tick");

    let relative = |paths: &Mutex<Vec<String>>| {
        paths
            .lock()
            .expect("lock")
            .iter()
            .map(|path| {
                Path::new(path)
                    .strip_prefix(root.path())
                    .expect("a path under the outer root")
                    .to_path_buf()
            })
            .collect()
    };
    NestedScan {
        units: relative(&pipeline.processed_keys),
        files: relative(&pipeline.processed_files),
        totals: shown(&engine).await.iter().map(|root| root.total).collect(),
    }
}

#[tokio::test]
async fn a_root_nested_in_a_root_of_its_media_is_walked_only_as_itself() {
    let tv = [
        "Show/Season 01/S01E01.mkv",
        "anime/Naruto/Season 01/S01E01.mkv",
    ];
    let music = [
        "Artist/Album/01.flac",
        "classical/Bach/Mass in B minor/01.flac",
    ];
    let movies = ["Film (2020)/Film.mkv", "kids/Toy (1995)/Toy.mkv"];

    assert_eq!(
        [
            NestedScan::of(&["Show", "anime/Naruto"], &tv, [1, 1]),
            NestedScan::of(
                &["Artist/Album", "classical/Bach/Mass in B minor"],
                &music,
                [1, 1]
            ),
            NestedScan::of(&movies, &movies, [1, 1]),
        ],
        [
            scan_nested(MediaType::Tv, (MediaType::Tv, "anime"), &tv).await,
            scan_nested(MediaType::Music, (MediaType::Music, "classical"), &music).await,
            scan_nested(MediaType::Movies, (MediaType::Movies, "kids"), &movies).await,
        ],
        "the outer root's walk steps over the inner root, whose own walk reads it",
    );
}

#[tokio::test]
async fn a_unit_leaves_out_the_files_of_a_root_nested_in_its_folder() {
    let files = [
        "Kids/Season 01/S01E01.mkv",
        "Kids/Cartoons/Bluey/Season 01/S01E01.mkv",
    ];

    let scan = scan_nested(MediaType::Tv, (MediaType::Tv, "Kids/Cartoons"), &files).await;

    assert_eq!(
        NestedScan::of(&["Kids", "Kids/Cartoons/Bluey"], &files, [1, 1]),
        scan,
        "each file is handed over once, with the unit of its own root",
    );
}

#[tokio::test]
async fn a_root_nested_in_a_root_of_another_media_is_walked_by_both() {
    let files = ["Films/Film (2020)/Film.mkv"];

    let scan = scan_nested(MediaType::Tv, (MediaType::Movies, "Films"), &files).await;

    assert_eq!(
        NestedScan::of(
            &["Films", "Films/Film (2020)/Film.mkv"],
            &[files[0], files[0]],
            [1, 1],
        ),
        scan,
        "only a root of the same media is stepped over",
    );
}

#[test]
fn an_unanswered_reason_is_bounded() {
    let err = FakeFailure::Unreachable("A".repeat(9_000)).error();

    let unanswered =
        Unanswered::of(MediaType::Tv, err).expect("an unreachable provider goes unanswered");

    let reason = unanswered.as_str();
    assert!(
        reason.chars().count() <= DEFERRAL_REASON_MAX_CHARS + 1,
        "the reason is bounded (+1 for the truncation mark), got {} chars",
        reason.chars().count(),
    );
}

#[test]
fn per_tick_cap_matches_the_episode_sync_idiom() {
    assert_eq!(10, SCAN_MAX_UNITS_PER_TICK);
}

#[tokio::test]
async fn start_refuses_a_second_concurrent_scan() {
    let (engine, _dir) = engine().await;
    start_scan(&engine.storage).await;
    let second = engine.storage.scan_run().try_start(2_000).await;
    assert!(
        !second.expect("second start"),
        "a second start while running is refused",
    );
}

#[tokio::test]
async fn a_tick_leaves_an_ended_scan_alone_and_a_fresh_one_may_start() {
    let (engine, _dir) = engine().await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 1);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;
    end_scan(&engine.storage).await;

    let tick = engine.scan_tick(1_600).await.expect("tick");

    assert_eq!(
        TickOutcome::default(),
        tick,
        "a tick after the end walks no unit"
    );
    let restarted = engine.storage.scan_run().try_start(2_000).await;
    assert!(
        restarted.expect("fresh start"),
        "an ended scan releases the single-flight guard",
    );
}

fn write_movie_files(root: &Path, count: usize) {
    for n in 0..count {
        let film = root.join(format!("Film {n:02}"));
        fs::create_dir_all(&film).expect("mkdir");
        fs::write(
            film.join(format!("Film {n:02} (2020) Bluray-1080p.mkv")),
            b"x",
        )
        .expect("write");
    }
}

#[tokio::test]
async fn scan_tick_honors_the_per_tick_cap_at_runtime() {
    // A tick drains at most SCAN_MAX_UNITS_PER_TICK units, and
    // the durable cursor lets the next tick pick up the remainder.
    let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), SCAN_MAX_UNITS_PER_TICK + 3);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;

    let first = engine.scan_tick(1_100).await.expect("first tick");
    assert_eq!(
        SCAN_MAX_UNITS_PER_TICK, first.units_processed,
        "a tick processes at most the per-tick cap"
    );
    assert!(first.more_remaining, "units remain after a capped tick");
    assert_eq!(
        SCAN_MAX_UNITS_PER_TICK,
        pipeline.processed.load(Ordering::SeqCst)
    );

    let second = engine.scan_tick(1_200).await.expect("second tick");
    assert_eq!(
        3, second.units_processed,
        "the next tick drains the remainder"
    );
    assert!(!second.more_remaining, "the walk is exhausted");
    assert_eq!(
        SCAN_MAX_UNITS_PER_TICK + 3,
        pipeline.processed.load(Ordering::SeqCst),
        "every unit is processed exactly once across ticks"
    );
}

fn movie_file(root: &Path, n: usize) -> PathBuf {
    root.join(format!("Film {n:02}"))
        .join(format!("Film {n:02} (2020) Bluray-1080p.mkv"))
}

fn series_dir(root: &Path, n: usize) -> PathBuf {
    root.join(format!("Show {n:02} (2019)"))
}

async fn seen(engine: &LibraryScanEngine) -> i64 {
    engine
        .storage
        .scan_run()
        .get()
        .await
        .expect("run row")
        .total_seen
}

#[tokio::test]
async fn a_tick_passes_adopted_units_beyond_the_ones_it_hands_to_the_pipeline() {
    let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 40);
    // Every third film is new, so the tenth new one is film 27.
    pipeline.adopts(
        (0..40)
            .filter(|n| n % 3 != 0)
            .map(|n| movie_file(lib.path(), n)),
    );
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;

    let first = engine.scan_tick(1_100).await.expect("first tick");
    let (seen_first, shown_first) = (seen(&engine).await, shown(&engine).await);
    let second = engine.scan_tick(1_200).await.expect("second tick");

    let expected: Vec<String> = (0..40)
        .step_by(3)
        .map(|n| movie_file(lib.path(), n).to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        (10, 28, Some((28, Some(40))), 4, 40, expected),
        (
            first.units_processed,
            seen_first,
            shown_first.first().map(|root| (root.done, root.total)),
            second.units_processed,
            seen(&engine).await,
            pipeline.processed_keys.lock().expect("lock").clone(),
        ),
        "the 18 adopted films before the tenth new one use up none of the ten",
    );
}

#[tokio::test]
async fn a_tick_passes_at_most_two_hundred_adopted_units() {
    let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 203);
    pipeline.adopts((0..203).map(|n| movie_file(lib.path(), n)));
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;

    let first = engine.scan_tick(1_100).await.expect("first tick");
    let seen_first = seen(&engine).await;
    let second = engine.scan_tick(1_200).await.expect("second tick");

    assert_eq!(
        (true, 200, false, 203, 0),
        (
            first.more_remaining,
            seen_first,
            second.more_remaining,
            seen(&engine).await,
            pipeline.processed.load(Ordering::SeqCst),
        ),
    );
}

#[tokio::test]
async fn a_folder_emptied_after_the_walk_listed_it_is_not_handed_to_the_pipeline() {
    let staged = two_root_scan(FakePipeline::default(), 0, 13).await;
    let shows = staged.tv.path();
    staged
        .pipeline
        .adopts((0..11).map(|n| series_dir(shows, n)));
    staged.pipeline.loses(
        series_dir(shows, 11).join("Season 01"),
        &series_dir(shows, 0),
    );

    for now in [1_100, 1_200] {
        staged.engine.scan_tick(now).await.expect("tick");
    }

    assert_eq!(
        (
            ScanPhase::Completed,
            12,
            Some((RootWalk::Finished, 12, Some(12))),
            vec![series_dir(shows, 12).to_string_lossy().into_owned()],
        ),
        (
            run_state(&staged.engine).await,
            seen(&staged.engine).await,
            shown(&staged.engine)
                .await
                .last()
                .map(|root| (root.walk, root.done, root.total)),
            staged.pipeline.processed_keys.lock().expect("lock").clone(),
        ),
        "the emptied show is neither asked for nor counted, and the one after it is scanned",
    );
}

#[tokio::test]
async fn a_disk_lost_during_a_tick_never_makes_the_run_skip_its_folders() {
    let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 1, 13).await;
    let shows = staged.tv.path();
    staged
        .pipeline
        .adopts((0..13).map(|n| series_dir(shows, n)));
    staged
        .pipeline
        .loses(shows.to_path_buf(), &series_dir(shows, 0));

    for now in [1_100, 1_101] {
        staged.engine.scan_tick(now).await.expect("tick");
    }
    let lost = shown(&staged.engine).await;
    write_series_dirs(shows, 13);
    for now in [1_200, 1_300] {
        staged.engine.scan_tick(now).await.expect("a later tick");
    }

    let of_series =
        |roots: Vec<ScanRootView>| roots.last().map(|root| (root.walk, root.done, root.total));
    assert_eq!(
        (
            Some((RootWalk::NotFound, 10, Some(13))),
            Some((RootWalk::Finished, 13, Some(13))),
            13,
        ),
        (
            of_series(lost),
            of_series(shown(&staged.engine).await),
            seen(&staged.engine).await,
        ),
        "the folders the tick had not read yet are scanned once the disk is back",
    );
}

#[tokio::test]
async fn finalize_fires_once_per_scan_not_per_unit() {
    // The scan-grain side effect, the media servers' refresh,
    // runs once at completion, never per file — asserted via the fake's
    // finalize counter against a multi-unit scan that completes in one tick.
    let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 3);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;

    let tick = engine.scan_tick(1_100).await.expect("tick");
    assert!(!tick.more_remaining, "three units complete in one tick");
    assert_eq!(
        3,
        pipeline.processed.load(Ordering::SeqCst),
        "one process per unit"
    );
    assert_eq!(
        1,
        pipeline.finalized.load(Ordering::SeqCst),
        "finalize runs exactly once, at scan completion"
    );
    let run = engine.storage.scan_run().get().await.expect("run");
    assert_eq!(
        ScanPhase::Completed,
        run.state,
        "an exhausted walk completes the run"
    );
}

#[tokio::test]
async fn a_deferred_unit_is_left_unprocessed_and_retried_on_the_next_tick() {
    // A provider that did not answer defers its
    // unit. The tick must not count it, must not advance past it, and must
    // not let the run reach `completed` — the next tick re-processes the very
    // same unit, which then decides normally.
    let pipeline = Arc::new(FakePipeline {
        defer_first: AtomicUsize::new(1),
        ..FakePipeline::default()
    });
    let (engine, _dir, pipeline) = engine_with(pipeline).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 2);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;

    let first = engine.scan_tick(1_100).await.expect("first tick");
    assert_eq!(
        1, first.deferred,
        "the unit whose provider went silent is deferred, not decided",
    );
    assert_eq!(
        0, first.units_processed,
        "a deferred unit is not a processed unit",
    );
    assert_eq!(
        (0, 0, 0),
        (first.confident, first.needs_review, first.no_match),
        "a deferral lands in no verdict bucket",
    );
    assert!(
        first.more_remaining,
        "the run must not reach the completed arm with a unit still owed a verdict",
    );
    let run = engine.storage.scan_run().get().await.expect("run row");
    assert_eq!(
        ScanPhase::Running,
        run.state,
        "a provider outage does not fail the whole run",
    );
    assert_eq!(0, run.total_seen, "a deferred unit is not counted as seen");

    let second = engine.scan_tick(1_200).await.expect("second tick");
    assert_eq!(0, second.deferred, "the retry answered this time");
    let keys = pipeline.processed_keys.lock().expect("lock").clone();
    assert_eq!(
        keys.first(),
        keys.get(1),
        "the next tick resumed AT the deferred unit, not past it: {keys:?}",
    );
    assert_eq!(
        2, second.units_processed,
        "both units are decided once the provider answers",
    );
}

#[tokio::test]
async fn the_tick_after_an_unanswered_deferral_processes_no_units() {
    // The loop's back-off keys on this pair: a tick that deferred AND
    // decided nothing waits the idle interval instead of the drain one.
    // The retry resumes AT the wedged unit, so it cannot decide anything first.
    let pipeline = Arc::new(FakePipeline {
        defer_last: AtomicUsize::new(1),
        ..FakePipeline::default()
    });
    let (engine, _dir, _pipeline) = engine_with(pipeline).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 3);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;

    let first = engine.scan_tick(1_100).await.expect("first tick");
    assert_eq!(
        2, first.units_processed,
        "the units ahead of the wedged one are decided",
    );
    let retry = engine.scan_tick(1_200).await.expect("retry tick");

    assert_eq!(
        0, retry.units_processed,
        "the retry resumes at the wedged unit, so it decides nothing",
    );
    assert_eq!(1, retry.deferred, "and defers that unit again");
}

#[tokio::test]
async fn a_deferring_unit_is_reported_on_the_live_status_surface() {
    // A scan whose provider went silent must look different from a hung
    // one. The engine mirrors the streak + what it is waiting on onto the live
    // state the status route and the `scan.progress` frame both read.
    let pipeline = Arc::new(FakePipeline {
        defer_first: AtomicUsize::new(1),
        ..FakePipeline::default()
    });
    let (engine, _dir, _pipeline) = engine_with(pipeline).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 2);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;

    engine.scan_tick(1_100).await.expect("deferring tick");
    let waiting = engine.live.deferral();
    assert_eq!(1, waiting.deferred, "the first deferral is visible as one");
    assert_eq!(
        Some(DEFERRAL_REASON.to_owned()),
        waiting.waiting_on,
        "the status surface names what the unit is waiting on",
    );

    engine.scan_tick(1_200).await.expect("answering tick");
    assert_eq!(
        cider_api::ScanDeferral::default(),
        engine.live.deferral(),
        "the wait is cleared once the unit reaches a verdict",
    );
}

#[tokio::test]
async fn the_scan_progress_frame_carries_the_deferral() {
    // The ws frame is the push half of the same projection the status
    // route pulls — a panel that never polls must still see the wait.
    let pipeline = Arc::new(FakePipeline {
        defer_first: AtomicUsize::new(1),
        ..FakePipeline::default()
    });
    let (engine, _dir, _pipeline) = engine_with(pipeline).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 2);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;
    let mut frames = engine.hub.subscribe();

    engine.scan_tick(1_100).await.expect("deferring tick");

    let progress = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match frames.recv().await.expect("a frame is published per tick") {
                cider_api::ServerEvent::ScanProgress(progress) => break progress,
                _other => {}
            }
        }
    })
    .await
    .expect("a scan.progress frame arrives within 5s");
    assert_eq!(
        1, progress.deferred,
        "the frame carries the deferral streak"
    );
    assert_eq!(
        Some(DEFERRAL_REASON.to_owned()),
        progress.waiting_on,
        "the frame names what the unit is waiting on",
    );
}

#[tokio::test]
async fn the_scan_progress_frame_carries_what_the_run_tidied_up_and_named() {
    let staged = two_root_scan(FakePipeline::default(), 1, 1).await;
    let engine = &staged.engine;
    for _album in 0..2 {
        engine
            .storage
            .scan_run()
            .add_tidied_album(1_050)
            .await
            .expect("an album is counted");
    }
    engine
        .storage
        .scan_run()
        .add_named_songs(7, 1_050)
        .await
        .expect("songs are counted");
    let mut frames = engine.hub.subscribe();

    engine.scan_tick(1_100).await.expect("tick");

    let progress = next_progress(&mut frames).await;
    assert_eq!(
        (2, 7, None),
        (
            progress.tidied_albums,
            progress.named_songs,
            progress.naming
        ),
        "the tick's own counts leave those of the last step alone and the frame tells them",
    );
}

#[tokio::test]
async fn open_pages_follow_the_naming_while_it_runs_and_it_is_over_however_the_step_ends() {
    const NAMES: [NamingView; 2] = [
        NamingView { done: 5, total: 9 },
        NamingView { done: 8, total: 9 },
    ];

    for fails in [false, true] {
        let staged = two_root_scan(
            FakePipeline {
                names: NAMES.to_vec(),
                last_step_fails: fails,
                ..FakePipeline::default()
            },
            1,
            1,
        )
        .await;
        let mut frames = staged.engine.hub.subscribe();
        let engine = staged.engine.clone();

        let ticking = tokio::spawn(async move { engine.scan_tick(1_100).await });
        let mut told = Vec::new();
        for _naming in NAMES {
            let progress = next_progress(&mut frames).await;
            told.push((
                progress.state,
                progress.naming,
                progress.roots.iter().map(|root| root.walk).collect(),
            ));
            staged.pipeline.goes_on.notify_one();
        }
        let ended = ticking.await.expect("the tick joins");

        assert_eq!(
            (
                NAMES
                    .map(|naming| {
                        (
                            "running".to_owned(),
                            Some(naming),
                            vec![RootWalk::Finished; 2],
                        )
                    })
                    .to_vec(),
                fails,
                None,
            ),
            (told, ended.is_err(), staged.engine.live.naming()),
        );
        if !fails {
            let last = next_progress(&mut frames).await;
            assert_eq!(("completed", None), (last.state.as_str(), last.naming));
        }
    }
}

async fn next_progress(frames: &mut Receiver<ServerEvent>) -> ScanProgressPayload {
    tokio::time::timeout(DEADLOCK_GUARD, async {
        loop {
            if let ServerEvent::ScanProgress(progress) =
                frames.recv().await.expect("the hub stays open")
            {
                break progress;
            }
        }
    })
    .await
    .expect("a scan.progress frame comes")
}

#[tokio::test]
async fn the_scan_progress_frame_carries_each_root_s_progress() {
    let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 2, 3).await;
    let roots = staged
        .engine
        .storage
        .root_folders()
        .list()
        .await
        .expect("roots");
    let mut frames = staged.engine.hub.subscribe();

    staged.engine.scan_tick(1_100).await.expect("tick");

    let progress = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match frames.recv().await.expect("a frame is published per tick") {
                cider_api::ServerEvent::ScanProgress(progress) => break progress,
                _other => {}
            }
        }
    })
    .await
    .expect("a scan.progress frame arrives within 5s");
    assert_eq!(
        vec![
            ScanRootView {
                path: roots[0].path.clone(),
                media_type: LibraryMediaView::Movies,
                walk: RootWalk::Waiting {
                    waiting_for: Some(MissingSetting::TmdbApiKey),
                },
                done: 0,
                total: Some(2),
            },
            ScanRootView {
                path: roots[1].path.clone(),
                media_type: LibraryMediaView::Tv,
                walk: RootWalk::Finished,
                done: 3,
                total: Some(3),
            },
        ],
        progress.roots,
        "the frame names each root's walk: the keyless movie root waiting on the TMDB \
             key, the tv root walked through",
    );
}

#[tokio::test]
async fn a_root_that_is_gone_or_unmounted_is_named_and_the_others_are_scanned() {
    let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let library = TempDir::new().expect("tempdir");
    let [gone, unmounted, movies] =
        ["gone", "unmounted", "movies"].map(|name| library.path().join(name));
    fs::create_dir(&unmounted).expect("a mount point");
    write_movie_files(&movies, SCAN_MAX_UNITS_PER_TICK + 1);
    add_root(&engine.storage, &gone, MediaType::Tv).await;
    add_root(&engine.storage, &unmounted, MediaType::Movies).await;
    record_movie_file(&engine, &unmounted.join("Heat (1995).mkv")).await;
    add_root(&engine.storage, &movies, MediaType::Movies).await;
    start_scan(&engine.storage).await;

    engine.scan_tick(1_100).await.expect("first tick");
    engine.scan_tick(1_200).await.expect("second tick");

    let units = SCAN_MAX_UNITS_PER_TICK + 1;
    assert_eq!(
        (
            ScanPhase::Completed,
            units,
            vec![
                (gone, RootWalk::NotFound, 0),
                (unmounted, RootWalk::NotFound, 0),
                (movies, RootWalk::Finished, units),
            ],
        ),
        (
            run_state(&engine).await,
            pipeline.processed.load(Ordering::SeqCst),
            shown(&engine)
                .await
                .into_iter()
                .map(|root| (PathBuf::from(root.path), root.walk, root.done))
                .collect::<Vec<_>>(),
        ),
        "a root with no folder, or an empty one the library records files in, holds up \
             no other root and is not counted as scanned",
    );
}

#[test]
fn a_root_is_scanned_only_while_cider_may_list_and_enter_it() {
    let walk_of = |mode: u32| {
        as_plain_user(move || async move {
            let (engine, _dir) = engine().await;
            let library = TempDir::new().expect("tempdir");
            write_movie_files(library.path(), 3);
            add_root(&engine.storage, library.path(), MediaType::Movies).await;
            fs::set_permissions(library.path(), fs::Permissions::from_mode(mode))
                .expect("set the mode");
            start_scan(&engine.storage).await;
            engine.scan_tick(1_100).await.expect("tick");
            fs::set_permissions(library.path(), fs::Permissions::from_mode(0o755))
                .expect("unlock it");
            walks(&engine).await
        })
    };

    assert_eq!(
        [
            vec![RootWalk::Finished],
            vec![RootWalk::NoAccess],
            vec![RootWalk::NoAccess],
            vec![RootWalk::NoAccess],
        ],
        [0o555, 0o444, 0o311, 0o000].map(walk_of),
        "read-only, listed but not entered, entered but not listed, closed",
    );
}

#[test]
fn an_unmounted_root_is_not_found_whoever_owns_its_mount_point() {
    let seen = as_plain_user(|| async {
        let (engine, _dir) = engine().await;
        let mount_point = TempDir::new().expect("a mount point");
        add_root(&engine.storage, mount_point.path(), MediaType::Movies).await;
        record_movie_file(&engine, &mount_point.path().join("Heat (1995).mkv")).await;
        fs::set_permissions(mount_point.path(), fs::Permissions::from_mode(0o555))
            .expect("another user's folder");
        start_scan(&engine.storage).await;
        engine.scan_tick(1_100).await.expect("tick");
        (run_state(&engine).await, walks(&engine).await)
    });

    assert_eq!((ScanPhase::Completed, vec![RootWalk::NotFound]), seen);
}

#[tokio::test]
async fn a_root_that_disappears_partway_keeps_the_count_it_had() {
    for unmounted in [false, true] {
        let units = SCAN_MAX_UNITS_PER_TICK + 2;
        let staged = two_root_scan(FakePipeline::default(), units, 1).await;
        staged.engine.scan_tick(1_100).await.expect("first tick");
        fs::remove_dir_all(staged.movies.path()).expect("the movies disk goes away");
        if unmounted {
            fs::create_dir(staged.movies.path()).expect("its mount point stays");
        }

        staged.engine.scan_tick(1_200).await.expect("second tick");
        let resumed = restarted(&staged.engine, Arc::new(FakePipeline::default()));
        resumed.recall().await.expect("the last run");

        let movies = ScanRootView {
            path: staged.movies.path().to_string_lossy().into_owned(),
            media_type: LibraryMediaView::Movies,
            walk: RootWalk::NotFound,
            done: SCAN_MAX_UNITS_PER_TICK,
            total: Some(units),
        };
        assert_eq!(
            (ScanPhase::Completed, Some(movies.clone()), Some(movies)),
            (
                run_state(&resumed).await,
                shown(&staged.engine).await.into_iter().next(),
                shown(&resumed).await.into_iter().next(),
            ),
            "the run and a restart after it say how far it got, unmounted: {unmounted}",
        );
    }
}

#[tokio::test]
async fn a_root_added_after_the_run_is_never_named_in_place_of_a_removed_one() {
    let staged = gone_then_movies(FakePipeline::default(), 0).await;
    let gone = root_id(&staged.engine, MediaType::Movies).await;
    fs::remove_dir(staged.movies.path()).expect("the movies disk goes away");
    staged.engine.scan_tick(1_100).await.expect("the one tick");
    let before = shown(&staged.engine).await.len();
    staged
        .engine
        .storage
        .root_folders()
        .delete_unused(gone)
        .await
        .expect("the operator removes the root");
    let there = TempDir::new().expect("tempdir");
    add_root(&staged.engine.storage, there.path(), MediaType::Music).await;
    let resumed = restarted(&staged.engine, Arc::new(FakePipeline::default()));

    resumed.recall().await.expect("the last run");

    let series = vec![staged.tv.path().to_string_lossy().into_owned()];
    let paths = |roots: Vec<ScanRootView>| -> Vec<String> {
        roots.into_iter().map(|root| root.path).collect()
    };
    assert_eq!(
        (gone, 2, series.clone(), series),
        (
            root_id(&staged.engine, MediaType::Music).await,
            before,
            paths(shown(&staged.engine).await),
            paths(shown(&resumed).await),
        ),
        "the new root takes the removed one's id, not its result, with or without a restart",
    );
}

#[tokio::test]
async fn a_failed_run_lists_the_root_it_never_reached_and_none_added_since() {
    let pipeline = FakePipeline {
        defer_first: AtomicUsize::new(1),
        ..FakePipeline::default()
    };
    let staged = two_root_scan(pipeline, 1, 1).await;
    staged.engine.scan_tick(1_100).await.expect("the one tick");
    staged
        .engine
        .storage
        .scan_run()
        .finish(ScanEnd::Failed, 1_200, Some("TMDB did not answer"))
        .await
        .expect("the run fails");
    let before = shown(&staged.engine).await;
    let since = TempDir::new().expect("tempdir");
    add_root(&staged.engine.storage, since.path(), MediaType::Music).await;
    let resumed = restarted(&staged.engine, Arc::new(FakePipeline::default()));

    resumed.recall().await.expect("the last run");

    let walks_of =
        |roots: &[ScanRootView]| -> Vec<RootWalk> { roots.iter().map(|root| root.walk).collect() };
    assert_eq!(
        (
            vec![RootWalk::Waiting { waiting_for: None }, RootWalk::Queued],
            before.clone(),
        ),
        (walks_of(&before), shown(&resumed).await),
    );
}

#[tokio::test]
async fn a_run_saved_by_the_last_version_goes_on_where_it_was() {
    let staged = two_root_scan(FakePipeline::default(), 3, 3).await;
    let passed = walk(staged.movies.path(), MediaType::Movies).units[0]
        .key
        .clone();
    let saved = serde_json::json!({
        "root_folder_id": root_id(&staged.engine, MediaType::Tv).await,
        "after": "",
        "pending": [{
            "root_folder_id": root_id(&staged.engine, MediaType::Movies).await,
            "after": passed,
            "waiting_on": "no TMDB API key is set",
        }],
        "finished": [],
    });
    staged
        .engine
        .storage
        .scan_run()
        .save_cursor(&saved.to_string(), 1_050)
        .await
        .expect("the position v0.70.0 saved");

    staged.engine.scan_tick(1_100).await.expect("tick");

    assert_eq!(
        (ScanPhase::Completed, 2, 3, vec![(3, Some(3)), (3, Some(3))]),
        (
            run_state(&staged.engine).await,
            probes_under(&staged.pipeline, &staged.movies),
            probes_under(&staged.pipeline, &staged.tv),
            shown(&staged.engine)
                .await
                .into_iter()
                .map(|root| (root.done, root.total))
                .collect::<Vec<_>>(),
        ),
        "the waiting root goes on after its first film, which is not asked for again",
    );
}

#[tokio::test]
async fn a_root_the_last_version_finished_is_counted_and_not_scanned_again() {
    let staged = two_root_scan(FakePipeline::default(), 3, 1).await;
    let saved = serde_json::json!({
        "root_folder_id": root_id(&staged.engine, MediaType::Tv).await,
        "after": "",
        "pending": [],
        "finished": [root_id(&staged.engine, MediaType::Movies).await],
    });
    staged
        .engine
        .storage
        .scan_run()
        .save_cursor(&saved.to_string(), 1_050)
        .await
        .expect("the position v0.70.0 saved");

    staged.engine.scan_tick(1_100).await.expect("tick");

    assert_eq!(
        (
            0,
            Some((RootWalk::Finished, 3, Some(3))),
            ScanPhase::Completed
        ),
        (
            probes_under(&staged.pipeline, &staged.movies),
            shown(&staged.engine)
                .await
                .first()
                .map(|root| (root.walk, root.done, root.total)),
            run_state(&staged.engine).await,
        ),
    );
}

#[tokio::test]
async fn a_root_passed_over_is_scanned_once_it_comes_back_while_the_run_lasts() {
    for restart in [false, true] {
        let staged =
            gone_then_movies(FakePipeline::default(), 2 * SCAN_MAX_UNITS_PER_TICK + 1).await;
        staged.engine.scan_tick(1_100).await.expect("first tick");
        let passed = walks(&staged.engine).await;
        write_series_dirs(staged.tv.path(), 2);
        let engine = if restart {
            restarted(&staged.engine, Arc::clone(&staged.pipeline))
        } else {
            staged.engine.clone()
        };

        for tick in 1..=3 {
            engine
                .scan_tick(1_100 + tick * probe_interval())
                .await
                .expect("a later tick");
        }

        assert_eq!(
            (
                vec![RootWalk::NotFound, RootWalk::Scanning],
                2,
                vec![RootWalk::Finished, RootWalk::Finished],
                ScanPhase::Completed,
            ),
            (
                passed,
                probes_under(&staged.pipeline, &staged.tv),
                walks(&engine).await,
                run_state(&engine).await,
            ),
            "a disk mounted during the run is scanned by it, restart: {restart}",
        );
    }
}

#[tokio::test]
async fn a_root_that_came_back_owes_its_units_while_its_provider_is_silent() {
    let staged = gone_then_movies(FakePipeline::default(), SCAN_MAX_UNITS_PER_TICK + 1).await;
    staged.engine.scan_tick(1_100).await.expect("first tick");
    write_series_dirs(staged.tv.path(), 1);
    staged.pipeline.defer_first.store(1, Ordering::SeqCst);

    let back = 1_100 + probe_interval();
    for now in back..back + 3 {
        staged.engine.scan_tick(now).await.expect("a later tick");
    }

    assert_eq!(
        (
            vec![RootWalk::Finished, RootWalk::Finished],
            2,
            ScanPhase::Completed,
        ),
        (
            walks(&staged.engine).await,
            probes_under(&staged.pipeline, &staged.tv),
            run_state(&staged.engine).await,
        ),
        "the one episode is asked for again, not left behind",
    );
}

#[tokio::test]
async fn a_restart_reads_a_root_the_run_passed_over_as_not_found_whatever_is_there_now() {
    let staged = gone_then_movies(FakePipeline::default(), SCAN_MAX_UNITS_PER_TICK + 1).await;
    staged.engine.scan_tick(1_100).await.expect("first tick");
    let resumed = restarted(&staged.engine, Arc::new(FakePipeline::default()));
    resumed.mark_waiting_probe(1_200);
    write_series_dirs(staged.tv.path(), 2);

    resumed.scan_tick(1_200).await.expect("post-restart tick");

    assert_eq!(
        vec![RootWalk::NotFound, RootWalk::Finished],
        walks(&resumed).await,
    );
}

#[tokio::test]
async fn a_root_the_run_scanned_stays_finished_once_it_disappears() {
    let staged = two_root_scan(
        FakePipeline::unconfigured(&[MediaType::Tv]),
        SCAN_MAX_UNITS_PER_TICK - 1,
        1,
    )
    .await;
    staged.engine.scan_tick(1_100).await.expect("first tick");
    fs::remove_dir_all(staged.movies.path()).expect("the movies disk goes away");
    let waiting = RootWalk::Waiting {
        waiting_for: Some(MissingSetting::TmdbApiKey),
    };

    staged.engine.scan_tick(1_200).await.expect("second tick");
    let resumed = restarted(
        &staged.engine,
        Arc::new(FakePipeline::unconfigured(&[MediaType::Tv])),
    );
    resumed.scan_tick(1_300).await.expect("post-restart tick");

    assert_eq!(
        [
            vec![RootWalk::Finished, waiting],
            vec![RootWalk::Finished, waiting],
        ],
        [walks(&staged.engine).await, walks(&resumed).await],
        "every unit of the root was seen before it went",
    );
}

#[tokio::test]
async fn a_restart_after_the_run_still_names_the_roots_it_passed_over() {
    let staged = gone_then_movies(FakePipeline::default(), 1).await;
    staged.engine.scan_tick(1_100).await.expect("the one tick");
    write_series_dirs(staged.tv.path(), 1);
    let resumed = restarted(&staged.engine, Arc::new(FakePipeline::default()));

    resumed.recall().await.expect("the last run");

    assert_eq!(
        (
            ScanPhase::Completed,
            vec![
                ScanRootView {
                    path: staged.tv.path().to_string_lossy().into_owned(),
                    media_type: LibraryMediaView::Tv,
                    walk: RootWalk::NotFound,
                    done: 0,
                    total: None,
                },
                ScanRootView {
                    path: staged.movies.path().to_string_lossy().into_owned(),
                    media_type: LibraryMediaView::Movies,
                    walk: RootWalk::Finished,
                    done: 1,
                    total: Some(1),
                },
            ],
        ),
        (run_state(&resumed).await, shown(&resumed).await),
        "the result reads as it did before the restart, whatever is on the disk by then",
    );
}

#[tokio::test]
async fn a_root_waiting_for_a_setting_that_disappears_lets_the_run_end() {
    let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 1, 1).await;
    staged.engine.scan_tick(1_100).await.expect("first tick");
    fs::remove_dir_all(staged.movies.path()).expect("the movies disk goes away");

    staged
        .engine
        .scan_tick(1_100 + probe_interval())
        .await
        .expect("second tick");

    assert_eq!(
        (
            ScanPhase::Completed,
            vec![RootWalk::NotFound, RootWalk::Finished],
        ),
        (run_state(&staged.engine).await, walks(&staged.engine).await),
    );
}

#[tokio::test]
async fn a_vanished_unit_stops_being_reported_as_waiting() {
    // The watched unit can leave the walk without ever reaching a
    // verdict — deleted off disk between ticks. A tick that finishes with no
    // deferral at all is proof nothing is waiting, so the status clears.
    let pipeline = Arc::new(FakePipeline {
        defer_last: AtomicUsize::new(1),
        ..FakePipeline::default()
    });
    let (engine, _dir, _pipeline) = engine_with(pipeline).await;
    let lib = TempDir::new().expect("tempdir");
    // More units than one tick's cap, so the next tick ends mid-walk: the
    // clear has to come from "this tick deferred nothing", not from the
    // run-completed path.
    write_movie_files(lib.path(), SCAN_MAX_UNITS_PER_TICK + 2);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;
    engine.scan_tick(1_100).await.expect("deferring tick");
    assert_eq!(1, engine.live.deferral().deferred, "the wait is live");

    fs::remove_dir_all(lib.path().join("Film 02")).expect("remove wedged unit");
    engine
        .storage
        .scan_run()
        .save_cursor(
            r#"{"root_folder_id":null,"after":"","pending":[],"finished":[]}"#,
            1_150,
        )
        .await
        .expect("rewind cursor");

    let outcome = engine.scan_tick(1_200).await.expect("clean tick");

    assert!(
        outcome.more_remaining,
        "the tick must end mid-walk, or the completed path would do the clearing",
    );
    assert_eq!(
        cider_api::ScanDeferral::default(),
        engine.live.deferral(),
        "a tick that deferred nothing reports no wait",
    );
}

#[tokio::test]
async fn an_ended_scan_stops_reporting_a_deferral() {
    // The live wait ends with the run, or the status surface reports a
    // provider wait for a scan that is over. A second walk would defer again.
    let pipeline = Arc::new(FakePipeline {
        defer_first: AtomicUsize::new(2),
        ..FakePipeline::default()
    });
    let (engine, _dir, _pipeline) = engine_with(pipeline).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 2);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;
    engine.scan_tick(1_100).await.expect("deferring tick");
    assert_eq!(1, engine.live.deferral().deferred, "the wait is live");

    end_scan(&engine.storage).await;
    engine.scan_tick(1_600).await.expect("tick after the end");

    assert_eq!(
        cider_api::ScanDeferral::default(),
        engine.live.deferral(),
        "an ended scan is not waiting on anything",
    );
}

#[tokio::test]
async fn a_tick_that_exhausts_its_deferrals_still_commits_what_it_decided() {
    // The units decided earlier in the tick already wrote their rows.
    // Failing the run must not throw away their counters or leave the cursor
    // pointing back at them — a resumed run would re-search settled units.
    let pipeline = Arc::new(FakePipeline {
        defer_last: AtomicUsize::new(1),
        ..FakePipeline::default()
    });
    let (engine, _dir, _pipeline) = engine_with(pipeline).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 3);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;

    // First tick decides two units and defers the third; the ticks after it
    // resume AT the deferred unit, so they only feed the streak.
    for tick in 1..MAX_CONSECUTIVE_DEFERRALS {
        engine
            .scan_tick(1_100 + i64::try_from(tick).expect("small tick"))
            .await
            .expect("a tick under the cap keeps retrying");
    }
    let decided_before = engine
        .storage
        .scan_run()
        .get()
        .await
        .expect("run row")
        .no_match;
    // Rewind the cursor so the exhausting tick walks the two settled units
    // again before reaching the wedged one — it now has progress of its own
    // to commit.
    engine
        .storage
        .scan_run()
        .save_cursor(
            r#"{"root_folder_id":null,"after":"","pending":[],"finished":[]}"#,
            1_900,
        )
        .await
        .expect("rewind cursor");

    let err = engine
        .scan_tick(2_000)
        .await
        .expect_err("the cap ends the run");

    assert!(
        matches!(err, ScanError::DeferralExhausted { .. }),
        "the cap is what ended it, got {err:?}",
    );
    let run = engine.storage.scan_run().get().await.expect("run row");
    assert_eq!(
        decided_before + 2,
        run.no_match,
        "the two units the failing tick decided kept their counters",
    );
    let cursor = run.cursor.as_deref().expect("a cursor was saved");
    assert!(
        cursor.contains("Film 01 (2020) Bluray-1080p.mkv\""),
        "the cursor advanced past the decided units: {cursor}",
    );
}

#[tokio::test]
async fn a_unit_deferred_past_the_cap_fails_the_run_naming_the_unit() {
    // An outage that never clears must not leave a `running` scan with
    // frozen counters forever — past the cap the run fails, naming the unit
    // and the provider error so the failure is actionable.
    let pipeline = Arc::new(FakePipeline {
        defer_first: AtomicUsize::new(usize::MAX),
        ..FakePipeline::default()
    });
    let (engine, _dir, _pipeline) = engine_with(pipeline).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 1);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;

    let mut units = walk(lib.path(), MediaType::Movies).units;
    units.sort_by(|a, b| a.key_path().cmp(b.key_path()));
    let stuck = units[0].key.clone();

    for tick in 1..MAX_CONSECUTIVE_DEFERRALS {
        let outcome = engine
            .scan_tick(1_100 + i64::try_from(tick).expect("small tick"))
            .await
            .expect("a tick under the cap keeps retrying");
        assert_eq!(1, outcome.deferred, "each tick defers the same unit again");
    }
    let err = engine
        .scan_tick(2_000)
        .await
        .expect_err("past the cap the run fails instead of retrying forever");

    let message = err.to_string();
    assert!(
        message.contains(&stuck) && message.contains("rate limited"),
        "the failure names the stuck unit and what it waited on: {message}",
    );
    assert!(
        matches!(err, ScanError::DeferralExhausted { attempts, .. }
            if attempts == MAX_CONSECUTIVE_DEFERRALS),
        "the cap is what ended it, got {err:?}",
    );
}

#[tokio::test]
async fn an_unanswered_wait_counts_the_ticks_of_one_unit_alone() {
    let pipeline = Arc::new(FakePipeline {
        defer_first: AtomicUsize::new(3),
        ..FakePipeline::default()
    });
    let (engine, _dir, _pipeline) = engine_with(pipeline).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 2);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;

    engine.scan_tick(1_100).await.expect("the first film waits");
    engine.scan_tick(1_200).await.expect("it waits again");
    let first = engine.live.deferral().deferred;
    fs::remove_dir_all(lib.path().join("Film 00")).expect("the first film goes away");
    engine
        .scan_tick(1_300)
        .await
        .expect("the second film waits");

    assert_eq!(
        (2, 1),
        (first, engine.live.deferral().deferred),
        "the second film's wait takes over nothing of the first one's",
    );
}

#[tokio::test]
async fn a_wait_for_a_setting_counts_from_one_once_its_words_change() {
    let staged = two_root_scan(
        FakePipeline::unconfigured(&[MediaType::Movies]),
        2,
        2 * SCAN_MAX_UNITS_PER_TICK + 1,
    )
    .await;

    let mut counts = Vec::new();
    for now in 1_100..1_104 {
        staged.engine.scan_tick(now).await.expect("tick");
        counts.push(staged.engine.live.deferral().deferred);
    }

    assert_eq!(
        vec![1, 2, 1, 2],
        counts,
        "two ticks while the series are scanned, two after the last of them",
    );
}

#[tokio::test]
async fn an_unconfigured_provider_defers_past_the_cap_without_failing_the_run() {
    // The cap exists to end a wedged CONFIGURED provider. An operator
    // who has not supplied a key yet has nothing that could time out, so the
    // scan idles naming the missing provider instead of failing the run —
    // and the units stay decision-free, so finishing the wizard and
    // rescanning still adopts them.
    let pipeline = Arc::new(FakePipeline {
        defer_first: AtomicUsize::new(usize::MAX),
        defer_unconfigured: true,
        ..FakePipeline::default()
    });
    let (engine, _dir, _pipeline) = engine_with(pipeline).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 1);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;

    // The clock steps by the probe cadence: a root already stepped
    // over is re-probed at the idle interval, so a tick a fraction of a
    // second after the last one deliberately leaves it alone.
    for tick in 1..=(MAX_CONSECUTIVE_DEFERRALS + 5) {
        let outcome = engine
            .scan_tick(1_100 + probe_interval() * i64::try_from(tick).expect("small tick"))
            .await
            .expect("an unconfigured wait never exhausts the cap");
        assert_eq!(1, outcome.deferred, "each probe defers the same unit again");
    }

    let run = engine.storage.scan_run().get().await.expect("run");
    assert_eq!(
        ScanPhase::Running,
        run.state,
        "the run is still waiting, not failed",
    );
    assert_eq!(
        0,
        engine
            .storage
            .scan_review_items()
            .count_pending()
            .await
            .expect("review count"),
        "no unit was decided on a provider that was never configured",
    );
}

#[tokio::test]
async fn a_root_with_no_provider_does_not_starve_a_configured_one() {
    // The movie leg has no key; the tv leg is fully wired. The tick
    // probes the unconfigured root once and carries on to the configured
    // one, whose units are decided in THIS run.
    let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 2, 2).await;

    let tick = staged.engine.scan_tick(1_100).await.expect("tick");

    assert_eq!(
        2, tick.no_match,
        "the configured tv root's units are decided in the same run",
    );
    assert_eq!(
        1, tick.deferred,
        "the unconfigured root is probed once, not once per unit",
    );
    let run = staged
        .engine
        .storage
        .scan_run()
        .get()
        .await
        .expect("run row");
    assert_eq!(
        ScanPhase::Running,
        run.state,
        "a missing key leaves the run waiting, never failed",
    );
    assert_eq!(
        2, run.total_seen,
        "only the decided units count as seen; the waiting ones stay undecided",
    );
}

#[tokio::test]
async fn a_root_waiting_on_a_missing_key_is_scanned_by_the_same_run_once_it_arrives() {
    // The run that idled on the missing key
    // is the run that scans those units once it lands, not merely the next
    // one. So a waiting root must keep the run out of the completed arm.
    let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 2, 2).await;

    let waiting = staged.engine.scan_tick(1_100).await.expect("first tick");
    assert!(
        waiting.more_remaining,
        "a root still waiting on its provider keeps the run running",
    );
    assert_eq!(
        ScanPhase::Running,
        run_state(&staged.engine).await,
        "the run does not complete while a root has never been searched",
    );

    staged.pipeline.configure(MediaType::Movies);
    let healed = staged.engine.scan_tick(1_200).await.expect("second tick");

    assert_eq!(
        2, healed.no_match,
        "the same run picks the movie units up the moment the key lands",
    );
    assert!(!healed.more_remaining, "the walk is exhausted");
    assert_eq!(
        ScanPhase::Completed,
        run_state(&staged.engine).await,
        "the run completes only once every root has been searched",
    );
}

#[tokio::test]
async fn a_restart_resumes_the_waiting_root_without_re_scanning_the_finished_one() {
    // The durable cursor carries both frontiers: the anchor the
    // configured root reached AND the resume key the waiting root stopped at.
    // Nothing in the DB records a decided unit here, so a frontier lost
    // across the restart shows up as a re-scan of the finished root.
    let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 2, 2).await;
    staged.engine.scan_tick(1_100).await.expect("first tick");

    let resumed_pipeline = Arc::new(FakePipeline::default());
    let resumed = restarted(&staged.engine, Arc::clone(&resumed_pipeline));
    resumed.scan_tick(1_200).await.expect("post-restart tick");

    let keys = resumed_pipeline
        .processed_keys
        .lock()
        .expect("lock")
        .clone();
    let movies_root = staged.movies.path().to_string_lossy().into_owned();
    assert_eq!(
        2,
        keys.len(),
        "only the root that was waiting is searched again: {keys:?}",
    );
    assert!(
        keys.iter().all(|key| key.starts_with(&movies_root)),
        "the finished root resumes past its units instead of re-scanning them: {keys:?}",
    );
}

#[tokio::test]
async fn the_waiting_status_reports_whether_the_rest_of_the_scan_is_moving() {
    // `waiting_on` answers the operator's actual question — is the
    // whole scan stuck on the missing key, or is the rest still working?
    // Carried on the field the status payload already has, not a new one.
    let staged = two_root_scan(
        FakePipeline::unconfigured(&[MediaType::Movies]),
        2,
        SCAN_MAX_UNITS_PER_TICK + 2,
    )
    .await;

    staged.engine.scan_tick(1_100).await.expect("first tick");
    let mid_walk = staged
        .engine
        .live
        .deferral()
        .waiting_on
        .expect("a wait is reported");
    assert!(
        mid_walk.contains(&unconfigured_reason(MediaType::Movies))
            && mid_walk.contains("still being scanned"),
        "the wait names the missing provider and that the rest is moving: {mid_walk}",
    );

    staged.engine.scan_tick(1_200).await.expect("draining tick");
    let drained = staged
        .engine
        .live
        .deferral()
        .waiting_on
        .expect("the wait is still on");
    assert!(
        drained.contains("No other root folder is left to scan"),
        "once the rest is done the wait says so, so the key is the only thing left: {drained}",
    );
}

#[tokio::test]
async fn a_wired_provider_answering_does_not_reset_the_wait_on_a_missing_setting() {
    // The movie root waits on a missing key while the tv root's wired
    // provider goes silent for a tick and answers on the next. The unit that
    // answers ends ITS OWN streak; ending the missing-setting wait with it
    // would restart that wait's count — and re-log its transition — every
    // time an unrelated provider recovered.
    let staged = two_root_scan(
        FakePipeline {
            defer_first: AtomicUsize::new(1),
            ..FakePipeline::unconfigured(&[MediaType::Movies])
        },
        2,
        SCAN_MAX_UNITS_PER_TICK * 2,
    )
    .await;

    staged
        .engine
        .scan_tick(1_100)
        .await
        .expect("silent-provider tick");
    staged
        .engine
        .scan_tick(1_100 + probe_interval())
        .await
        .expect("answering tick");

    let waiting = staged.engine.live.deferral();
    assert_eq!(
        2, waiting.deferred,
        "the wait on the missing key kept its count across the answered deferral",
    );
    assert!(
        waiting
            .waiting_on
            .is_some_and(|reason| reason.contains(&unconfigured_reason(MediaType::Movies))),
        "and the missing key is still what the run reports waiting on",
    );
}

#[tokio::test]
async fn a_waiting_root_is_not_re_probed_on_every_drain_tick() {
    // A probe re-walks the waiting root's whole tree, and nothing it
    // can find changes until the operator supplies the setting — so it is
    // probed at the idle cadence while the configured roots keep draining at
    // the fast one. Probing per drain tick is ~40x the I/O for no news.
    let staged = two_root_scan(
        FakePipeline::unconfigured(&[MediaType::Movies]),
        2,
        SCAN_MAX_UNITS_PER_TICK * 3,
    )
    .await;

    staged.engine.scan_tick(1_100).await.expect("first tick");
    let drain = staged.engine.scan_tick(1_101).await.expect("drain tick");

    assert_eq!(
        1,
        probes_under(&staged.pipeline, &staged.movies),
        "a tick a fraction of the interval later leaves the waiting root alone",
    );
    assert_eq!(
        SCAN_MAX_UNITS_PER_TICK, drain.units_processed,
        "while the configured root drains a full page at the fast cadence",
    );
    assert!(
        staged.engine.live.deferral().waiting_on.is_some(),
        "and the status still names the wait, which a skipped probe does not end",
    );

    staged
        .engine
        .scan_tick(1_100 + probe_interval())
        .await
        .expect("probe tick");
    assert_eq!(
        2,
        probes_under(&staged.pipeline, &staged.movies),
        "once the idle interval has passed the waiting root is probed again",
    );
}

#[tokio::test]
async fn a_waiting_root_that_drained_is_not_walked_again_while_another_waits() {
    let staged = two_root_scan(
        FakePipeline::unconfigured(&[MediaType::Movies, MediaType::Tv]),
        2,
        1,
    )
    .await;
    staged.engine.scan_tick(1_100).await.expect("waiting tick");
    staged.pipeline.configure(MediaType::Movies);

    for look in 1..=2 {
        staged
            .engine
            .scan_tick(1_100 + look * probe_interval())
            .await
            .expect("a later look");
    }

    assert_eq!(
        (
            1 + 2,
            vec![
                RootWalk::Finished,
                RootWalk::Waiting {
                    waiting_for: Some(MissingSetting::TmdbApiKey),
                },
            ],
        ),
        (
            probes_under(&staged.pipeline, &staged.movies),
            walks(&staged.engine).await,
        ),
        "the refused look, then each film once",
    );
}

#[tokio::test]
async fn a_root_deleted_while_waiting_drops_its_resume_point() {
    // A stepped-over resume point names a root folder the operator can
    // remove between ticks. Nothing would ever visit it again to drop the
    // entry, so a run that kept it could never reach the completed arm.
    let staged = two_root_scan(FakePipeline::unconfigured(&[MediaType::Movies]), 2, 2).await;
    staged.engine.scan_tick(1_100).await.expect("waiting tick");
    let movies_root = root_id(&staged.engine, MediaType::Movies).await;

    staged
        .engine
        .storage
        .root_folders()
        .delete_unused(movies_root)
        .await
        .expect("the operator removes the waiting root");
    let outcome = staged
        .engine
        .scan_tick(1_100 + probe_interval())
        .await
        .expect("tick after the delete");

    assert!(
        !outcome.more_remaining,
        "nothing is left waiting once the root itself is gone",
    );
    assert_eq!(
        ScanPhase::Completed,
        run_state(&staged.engine).await,
        "so the run completes instead of idling on a root that no longer exists",
    );
    let run = staged.engine.storage.scan_run().get().await.expect("run");
    let cursor = run.cursor.as_deref().expect("a cursor was saved");
    assert!(
        !cursor.contains(&*staged.movies.path().to_string_lossy()),
        "and the resume point went with it: {cursor}",
    );
}

#[tokio::test]
async fn the_waiting_status_reports_every_root_waiting_when_none_can_be_scanned() {
    // The first-run shape: no key at all, so every root waits.
    // The status must not claim the others finished — nothing was scanned.
    let staged = two_root_scan(
        FakePipeline::unconfigured(&[MediaType::Movies, MediaType::Tv]),
        2,
        2,
    )
    .await;

    let tick = staged.engine.scan_tick(1_100).await.expect("tick");

    assert_eq!(
        2, tick.deferred,
        "each waiting root is probed once per tick, and only once",
    );
    let waiting = staged
        .engine
        .live
        .deferral()
        .waiting_on
        .expect("a wait is reported");
    assert!(
        waiting.contains(&unconfigured_reason(MediaType::Movies))
            && waiting.contains(&unconfigured_reason(MediaType::Tv))
            && waiting.contains("Every root folder is waiting"),
        "the wait names every missing provider and claims no progress: {waiting}",
    );
}

// The tempdirs are held because the run must outlive them.
struct StagedScan {
    engine: LibraryScanEngine,
    pipeline: Arc<FakePipeline>,
    movies: TempDir,
    tv: TempDir,
    _db: TempDir,
}

async fn two_root_scan(
    pipeline: FakePipeline,
    movie_units: usize,
    series_units: usize,
) -> StagedScan {
    let (engine, db, pipeline) = engine_with(Arc::new(pipeline)).await;
    let movies = TempDir::new().expect("tempdir");
    let tv = TempDir::new().expect("tempdir");
    write_movie_files(movies.path(), movie_units);
    write_series_dirs(tv.path(), series_units);
    add_root(&engine.storage, movies.path(), MediaType::Movies).await;
    add_root(&engine.storage, tv.path(), MediaType::Tv).await;
    start_scan(&engine.storage).await;
    StagedScan {
        engine,
        pipeline,
        movies,
        tv,
        _db: db,
    }
}

// A second engine over the same database with no live state and no waits: what a
// restart mid-run leaves behind, the durable cursor being all that survives.
fn restarted(engine: &LibraryScanEngine, pipeline: Arc<FakePipeline>) -> LibraryScanEngine {
    engine_over(engine.storage.clone(), pipeline)
}

// The engine's idle cadence, in whole seconds.
fn probe_interval() -> i64 {
    i64::try_from(POLL.as_secs()).expect("the idle interval fits an i64")
}

fn probes_under(pipeline: &FakePipeline, root: &TempDir) -> usize {
    let prefix = root.path().to_string_lossy().into_owned();
    pipeline
        .processed_keys
        .lock()
        .expect("lock")
        .iter()
        .filter(|key| key.starts_with(&prefix))
        .count()
}

async fn root_id(engine: &LibraryScanEngine, media: MediaType) -> i64 {
    engine
        .storage
        .root_folders()
        .list()
        .await
        .expect("root folders")
        .into_iter()
        .find(|root| root.media_type == media)
        .expect("a root folder of that media type")
        .id
}

async fn record_movie_file(engine: &LibraryScanEngine, path: &Path) {
    let storage = &engine.storage;
    let placement = Placement {
        root_folder_id: root_id(engine, MediaType::Movies).await,
        quality_profile_id: storage
            .quality_profiles()
            .default_for(MediaType::Movies)
            .await
            .expect("profiles")
            .expect("a seeded movies profile"),
    };
    let movie = storage
        .movies()
        .create(&new_movie(949, "Heat", placement))
        .await
        .expect("movie");
    storage
        .movie_files()
        .insert(&NewMovieFile {
            movie_id: movie.id,
            path: path.to_string_lossy().into_owned(),
            size_bytes: 1,
            quality: QualityTier::Unknown,
            added_at: Timestamp::now(),
            grab_id: None,
        })
        .await
        .expect("movie file");
}

async fn run_state(engine: &LibraryScanEngine) -> ScanPhase {
    engine
        .storage
        .scan_run()
        .get()
        .await
        .expect("run row")
        .state
}

fn write_series_dirs(root: &Path, count: usize) {
    for n in 0..count {
        let season = root.join(format!("Show {n:02} (2019)")).join("Season 01");
        fs::create_dir_all(&season).expect("mkdir");
        fs::write(season.join(format!("S01E{n:02} - Title.mkv")), b"x").expect("write");
    }
}

#[tokio::test]
async fn resume_guard_re_searches_a_pending_row_with_candidates() {
    // A pending row's candidates are the search's answer when the row was
    // written; every scan asks again, so a better search replaces them.
    let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 2);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    seed_review_row(&engine, lib.path(), r#"[{"id":"tmdb:1"}]"#).await;
    start_scan(&engine.storage).await;

    engine.scan_tick(1_100).await.expect("tick");
    assert_eq!(
        2,
        pipeline.processed.load(Ordering::SeqCst),
        "the pending unit with candidates is searched again alongside the fresh one"
    );
}

#[tokio::test]
async fn resume_guard_re_searches_a_pending_no_match_row() {
    // A pending row with no candidates records that nothing
    // answered — which is exactly what a scan wrote for a media type whose
    // provider was never wired. Re-searching it is what lets an install
    // already carrying such rows heal itself once the keys are in place,
    // without a migration.
    let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 2);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    seed_review_row(&engine, lib.path(), "[]").await;
    start_scan(&engine.storage).await;

    engine.scan_tick(1_100).await.expect("tick");
    assert_eq!(
        2,
        pipeline.processed.load(Ordering::SeqCst),
        "the stranded no-match unit is searched again alongside the fresh one"
    );
}

#[tokio::test]
async fn resume_guard_keeps_skipping_a_row_the_operator_resolved() {
    // The other half of the reclassify predicate: an adopted or skipped row
    // is a decision, not an absence of evidence, so a rescan must not
    // re-open it however empty its candidate list is.
    let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 2);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    let row = seed_review_row(&engine, lib.path(), "[]").await;
    engine
        .storage
        .scan_review_items()
        .resolve(row, ReviewStatus::Skipped, 950)
        .await
        .expect("operator skips the unit");
    start_scan(&engine.storage).await;

    engine.scan_tick(1_100).await.expect("tick");
    assert_eq!(
        1,
        pipeline.processed.load(Ordering::SeqCst),
        "the skipped unit stays terminal; only the undecided one is searched"
    );
}

async fn seed_review_row(engine: &LibraryScanEngine, lib: &Path, candidates: &str) -> i64 {
    let mut units = walk(lib, MediaType::Movies).units;
    units.sort_by(|a, b| a.key_path().cmp(b.key_path()));
    engine
        .storage
        .scan_review_items()
        .upsert(&NewScanReviewItem {
            media_type: ReviewMedia::Movie,
            path: units[0].key.clone(),
            parsed_guess: None,
            candidates: candidates.to_owned(),
            created_at: 900,
        })
        .await
        .expect("seed review row")
        .id
}

#[tokio::test]
async fn resume_guard_skips_an_already_adopted_unit() {
    // A unit the library records every file of is passed over without a
    // provider search, so a second run does zero searches for adopted units.
    let adopted = Arc::new(FakePipeline::default());
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 2);
    let mut units = walk(lib.path(), MediaType::Movies).units;
    units.sort_by(|a, b| a.key_path().cmp(b.key_path()));
    adopted
        .adopted_keys
        .lock()
        .expect("lock")
        .insert(units[0].key.clone());

    let (engine, _dir, pipeline) = engine_with(adopted).await;
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;

    engine.scan_tick(1_100).await.expect("tick");
    assert_eq!(
        1,
        pipeline.processed.load(Ordering::SeqCst),
        "the adopted unit is passed over; only the other one is processed"
    );
}

#[tokio::test]
async fn stale_cursor_naming_a_deleted_root_restarts_the_walk_not_skips_units() {
    // A persisted cursor whose root_folder_id
    // no longer resolves must NOT carry its resume key onto an unrelated
    // root — that silently skips the surviving root's units sorting before
    // it, which are then never scanned or reviewed. The walk restarts at the
    // first unit and the resume guard keeps the re-walk idempotent.
    let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 3);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;
    // Simulate a restart whose durable cursor names a since-deleted root with
    // a resume key past the surviving root's first two units.
    let stale = serde_json::json!({
        "root_folder_id": 9999,
        "after": lib.path().join("Film 01").join("Film 01 (2020) Bluray-1080p.mkv"),
        "pending": [],
        "finished": [],
    });
    engine
        .storage
        .scan_run()
        .save_cursor(&stale.to_string(), 1_050)
        .await
        .expect("seed stale cursor");

    let tick = engine.scan_tick(1_100).await.expect("tick");
    assert_eq!(
        3, tick.units_processed,
        "a stale cursor root restarts the walk at the first unit; no surviving-root units are skipped",
    );
    assert_eq!(3, pipeline.processed.load(Ordering::SeqCst));
}

fn write_named_movies(root: &Path, names: &[&str]) {
    for name in names {
        let film = root.join(name);
        fs::create_dir_all(&film).expect("mkdir");
        fs::write(film.join(format!("{name} (2020) Bluray-1080p.mkv")), b"x").expect("write");
    }
}

fn processed_movie_folders(pipeline: &FakePipeline, skip: usize) -> Vec<String> {
    pipeline
        .processed_keys
        .lock()
        .expect("lock")
        .iter()
        .skip(skip)
        .map(|key| {
            Path::new(key)
                .parent()
                .and_then(Path::file_name)
                .expect("a movie file sits in its folder")
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

#[tokio::test]
async fn a_unit_removed_behind_the_cursor_never_makes_the_run_skip_one() {
    // Every tick re-walks the root, so a folder removed before the resume
    // point must not move it past a unit the run has not reached yet.
    let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), SCAN_MAX_UNITS_PER_TICK + 2);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;
    engine.scan_tick(1_100).await.expect("first tick");
    fs::remove_dir_all(lib.path().join("Film 03")).expect("remove a unit the run passed");

    engine.scan_tick(1_200).await.expect("second tick");

    assert_eq!(
        vec!["Film 10".to_owned(), "Film 11".to_owned()],
        processed_movie_folders(&pipeline, SCAN_MAX_UNITS_PER_TICK),
        "the second tick resumes after the last unit the first one passed",
    );
}

#[tokio::test]
async fn a_positional_cursor_from_before_the_upgrade_restarts_the_walk() {
    // A run in flight across the upgrade carries the cursor the previous
    // release wrote, a unit position: it is unreadable, so the walk starts
    // over and the resume guard keeps the re-walk idempotent.
    let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let lib = TempDir::new().expect("tempdir");
    write_movie_files(lib.path(), 3);
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;
    let root = root_id(&engine, MediaType::Movies).await;
    engine
        .storage
        .scan_run()
        .save_cursor(
            &format!(r#"{{"root_folder_id":{root},"unit_offset":2,"pending":[]}}"#),
            1_050,
        )
        .await
        .expect("seed a positional cursor");

    engine.scan_tick(1_100).await.expect("tick");

    assert_eq!(
        vec![
            "Film 00".to_owned(),
            "Film 01".to_owned(),
            "Film 02".to_owned()
        ],
        processed_movie_folders(&pipeline, 0),
        "the walk starts over from the first unit",
    );
}

#[tokio::test]
async fn the_cursor_resumes_in_the_walks_order_where_a_space_sorts_before_a_slash() {
    // The walk orders paths by component, so `Film/` comes before `Film 2/`;
    // compared as strings the space sorts first. A resume point compared in
    // any order but the walk's own would skip `Film 2` for the run.
    let (engine, _dir, pipeline) = engine_with(Arc::new(FakePipeline::default())).await;
    let lib = TempDir::new().expect("tempdir");
    write_named_movies(
        lib.path(),
        &[
            "A00", "A01", "A02", "A03", "A04", "A05", "A06", "A07", "A08", "Film", "Film 2",
        ],
    );
    add_root(&engine.storage, lib.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;
    engine.scan_tick(1_100).await.expect("first tick");

    engine.scan_tick(1_200).await.expect("second tick");

    assert_eq!(
        vec!["Film".to_owned(), "Film 2".to_owned()],
        processed_movie_folders(&pipeline, SCAN_MAX_UNITS_PER_TICK - 1),
        "the first tick ends on `Film` and the second resumes at `Film 2`",
    );
}

// Installed with `set_default`, not through `LogCapture` in a test binary of
// its own: only the tests using it reach that warning, so no thread without
// it caches the callsite as uninteresting.
struct NonUtf8WarnCounter(Arc<AtomicUsize>);

impl tracing::Subscriber for NonUtf8WarnCounter {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        if *event.metadata().level() == tracing::Level::WARN {
            let mut message = Message(String::new());
            event.record(&mut message);
            if message.0.contains("not UTF-8") {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn a_skipped_non_utf8_file_is_warned_once_while_a_later_root_waits() {
    // Each non-UTF-8 file is named in one WARN the first time a run's walk
    // finishes its root. A drained anchor root is re-walked
    // on every 50 ms drain tick while a later root waits on a missing setting.
    let warns = Arc::new(AtomicUsize::new(0));
    let _guard = tracing::subscriber::set_default(NonUtf8WarnCounter(warns.clone()));
    let (engine, _db, _pipeline) =
        engine_with(Arc::new(FakePipeline::unconfigured(&[MediaType::Tv]))).await;
    let movies = TempDir::new().expect("tempdir");
    let tv = TempDir::new().expect("tempdir");
    write_movie_files(movies.path(), 1);
    let mut bad = movies.path().join("Film 00").into_os_string();
    bad.push(std::ffi::OsStr::from_bytes(b"/\xff\xfe.mkv"));
    fs::write(PathBuf::from(&bad), b"x").expect("write non-utf8");
    write_series_dirs(tv.path(), 1);
    add_root(&engine.storage, movies.path(), MediaType::Movies).await;
    add_root(&engine.storage, tv.path(), MediaType::Tv).await;
    start_scan(&engine.storage).await;

    for _ in 0..5 {
        let tick = engine.scan_tick(1_100).await.expect("tick");
        assert!(tick.more_remaining, "the TV root still waits on its key");
    }

    assert_eq!(
        1,
        warns.load(Ordering::SeqCst),
        "one WARN per skipped non-UTF-8 file, not one per tick",
    );
}

#[tokio::test]
async fn a_root_holding_only_non_utf8_files_names_each_once() {
    // A root whose only files are non-UTF-8 holds no unit, so the walk finishes
    // it on every tick while a later root waits; it names the file once.
    let warns = Arc::new(AtomicUsize::new(0));
    let _guard = tracing::subscriber::set_default(NonUtf8WarnCounter(warns.clone()));
    let (engine, _db, _pipeline) =
        engine_with(Arc::new(FakePipeline::unconfigured(&[MediaType::Tv]))).await;
    let movies = TempDir::new().expect("tempdir");
    let tv = TempDir::new().expect("tempdir");
    write_non_utf8_movie(movies.path());
    write_series_dirs(tv.path(), 1);
    add_root(&engine.storage, movies.path(), MediaType::Movies).await;
    add_root(&engine.storage, tv.path(), MediaType::Tv).await;
    start_scan(&engine.storage).await;

    for _ in 0..5 {
        let tick = engine.scan_tick(1_100).await.expect("tick");
        assert!(tick.more_remaining, "the TV root still waits on its key");
    }

    assert_eq!(
        1,
        warns.load(Ordering::SeqCst),
        "one WARN per skipped non-UTF-8 file of a root that holds no unit",
    );
}

fn write_non_utf8_movie(root: &Path) {
    let film = root.join("Film 00");
    fs::create_dir_all(&film).expect("mkdir");
    let mut bad = film.into_os_string();
    bad.push(std::ffi::OsStr::from_bytes(b"/\xff\xfe.mkv"));
    fs::write(PathBuf::from(&bad), b"x").expect("write non-utf8");
}

#[tokio::test]
async fn a_root_given_a_deleted_roots_id_names_its_own_non_utf8_files() {
    // SQLite hands the id of a deleted last root to the next one added, so a
    // finished mark left behind would silence the new root for the run.
    let warns = Arc::new(AtomicUsize::new(0));
    let _guard = tracing::subscriber::set_default(NonUtf8WarnCounter(warns.clone()));
    let (engine, _db, _pipeline) =
        engine_with(Arc::new(FakePipeline::unconfigured(&[MediaType::Tv]))).await;
    let tv = TempDir::new().expect("tempdir");
    let deleted = TempDir::new().expect("tempdir");
    let added = TempDir::new().expect("tempdir");
    write_series_dirs(tv.path(), 1);
    write_non_utf8_movie(deleted.path());
    write_non_utf8_movie(added.path());
    add_root(&engine.storage, tv.path(), MediaType::Tv).await;
    add_root(&engine.storage, deleted.path(), MediaType::Movies).await;
    let deleted_id = root_id(&engine, MediaType::Movies).await;
    start_scan(&engine.storage).await;
    engine
        .scan_tick(1_100)
        .await
        .expect("tick finishing the first root");
    engine
        .storage
        .root_folders()
        .delete_unused(deleted_id)
        .await
        .expect("the operator removes the root");
    engine
        .scan_tick(1_100)
        .await
        .expect("tick after the delete");
    add_root(&engine.storage, added.path(), MediaType::Movies).await;

    engine
        .scan_tick(1_100)
        .await
        .expect("tick over the new root");

    assert_eq!(
        (deleted_id, 2),
        (
            root_id(&engine, MediaType::Movies).await,
            warns.load(Ordering::SeqCst),
        ),
        "the new root takes the deleted root's id and names its own file",
    );
}

#[tokio::test]
async fn a_restart_keeps_a_root_the_run_already_finished_finished() {
    let staged = two_root_scan(FakePipeline::default(), 3, SCAN_MAX_UNITS_PER_TICK + 2).await;
    staged.engine.scan_tick(1_100).await.expect("first tick");
    let before = walks(&staged.engine).await;

    let resumed = restarted(&staged.engine, Arc::new(FakePipeline::default()));
    resumed.scan_tick(1_200).await.expect("post-restart tick");

    let tv_units = SCAN_MAX_UNITS_PER_TICK + 2;
    assert_eq!(
        (
            vec![RootWalk::Finished, RootWalk::Scanning],
            vec![
                ScanRootView {
                    path: staged.movies.path().to_string_lossy().into_owned(),
                    media_type: LibraryMediaView::Movies,
                    walk: RootWalk::Finished,
                    done: 3,
                    total: Some(3),
                },
                ScanRootView {
                    path: staged.tv.path().to_string_lossy().into_owned(),
                    media_type: LibraryMediaView::Tv,
                    walk: RootWalk::Finished,
                    done: tv_units,
                    total: Some(tv_units),
                },
            ],
        ),
        (before, shown(&resumed).await),
        "the movies root finished before the restart and still reads finished after it",
    );
}

#[tokio::test]
async fn a_restart_reads_a_root_stepped_over_for_a_setting_as_waiting_past_its_resume_key() {
    // After a restart, a tick that defers before it reaches a root stepped
    // over for a missing setting probes nothing more; the next tick, the
    // probe not yet due, skips that root.
    let (engine, _db, pipeline) = engine_with(Arc::new(FakePipeline::unconfigured(&[
        MediaType::Tv,
        MediaType::Movies,
    ])))
    .await;
    let tv = TempDir::new().expect("tempdir");
    let movies = TempDir::new().expect("tempdir");
    write_series_dirs(tv.path(), 2);
    write_movie_files(movies.path(), 3);
    let mut movie_units = walk(movies.path(), MediaType::Movies).units;
    movie_units.sort_by(|a, b| a.key_path().cmp(b.key_path()));
    pipeline
        .adopted_keys
        .lock()
        .expect("lock")
        .insert(movie_units[0].key.clone());
    add_root(&engine.storage, tv.path(), MediaType::Tv).await;
    add_root(&engine.storage, movies.path(), MediaType::Movies).await;
    start_scan(&engine.storage).await;
    engine
        .scan_tick(1_100)
        .await
        .expect("tick stepping over both roots");

    let answering_late = FakePipeline::default();
    answering_late.defer_first.store(1, Ordering::SeqCst);
    let resumed = restarted(&engine, Arc::new(answering_late));
    resumed
        .scan_tick(1_200)
        .await
        .expect("tick deferring on the tv root");
    resumed
        .scan_tick(1_201)
        .await
        .expect("tick skipping the movies root");

    assert_eq!(
        vec![
            ScanRootView {
                path: tv.path().to_string_lossy().into_owned(),
                media_type: LibraryMediaView::Tv,
                walk: RootWalk::Finished,
                done: 2,
                total: Some(2),
            },
            ScanRootView {
                path: movies.path().to_string_lossy().into_owned(),
                media_type: LibraryMediaView::Movies,
                walk: RootWalk::Waiting {
                    waiting_for: Some(MissingSetting::TmdbApiKey),
                },
                done: 1,
                total: Some(3),
            },
        ],
        shown(&resumed).await,
        "the stepped-over movies root reads waiting on its key, its adopted first unit done",
    );
}

// The law of a stop: whichever unit it falls in, that unit is finished and
// counted, no other starts, and the next start does each one left once.
#[tokio::test]
async fn a_scan_stopped_at_any_unit_finishes_it_and_goes_on_after_it_at_the_next_start() {
    let units = SCAN_MAX_UNITS_PER_TICK + 1;
    let every: Vec<String> = (0..units - 2)
        .map(|n| format!("Film {n:02} (2020) Bluray-1080p.mkv"))
        .chain((0..2).map(|n| format!("Show {n:02} (2019)")))
        .collect();
    for at in 1..=units {
        let staged = two_root_scan(FakePipeline::default(), units - 2, 2).await;
        let storage = staged.engine.storage.clone();
        staged.pipeline.stops(at, staged.engine.stop.clone());

        let ended = tokio::time::timeout(
            DEADLOCK_GUARD,
            run_library_scan_loop(Arc::new(staged.engine.clone())),
        )
        .await;

        let stopped = storage.scan_run().get().await.expect("run row");
        assert_eq!(
            (
                true,
                every[..at].to_vec(),
                i64::try_from(at).expect("a small count"),
                ScanPhase::Running,
                0,
            ),
            (
                ended.is_ok(),
                processed_units(&staged.pipeline),
                stopped.total_seen,
                stopped.state,
                staged.pipeline.finalized.load(Ordering::SeqCst),
            ),
            "stopped at unit {at}: the loop ends with that unit counted, and the run, its last \
             unit done or not, waits for the next start",
        );

        staged.pipeline.starts_anew();
        let resumed = restarted(&staged.engine, staged.pipeline.clone());
        let mut now = 1_100;
        while run_state(&resumed).await == ScanPhase::Running {
            now += probe_interval();
            resumed
                .scan_tick(now)
                .await
                .expect("a tick after the start");
        }
        assert_eq!(
            (
                every.clone(),
                i64::try_from(units).expect("a small count"),
                1,
                vec![(RootWalk::Finished, units - 2), (RootWalk::Finished, 2)],
            ),
            (
                processed_units(&staged.pipeline),
                storage.scan_run().get().await.expect("run row").total_seen,
                staged.pipeline.finalized.load(Ordering::SeqCst),
                shown(&resumed)
                    .await
                    .into_iter()
                    .map(|root| (root.walk, root.done))
                    .collect::<Vec<_>>(),
            ),
            "stopped at unit {at}: the next start does each unit left, none twice, and the \
             run reads as if nothing had stopped it",
        );
    }
}

#[tokio::test]
async fn a_run_ends_when_its_last_step_did() {
    let staged = two_root_scan(
        FakePipeline {
            unit_takes: Duration::from_secs(4),
            last_step_takes: Duration::from_secs(50),
            ..FakePipeline::default()
        },
        1,
        1,
    )
    .await;

    staged.engine.scan_tick(1_100).await.expect("tick");

    let run = staged
        .engine
        .storage
        .scan_run()
        .get()
        .await
        .expect("run row");
    assert_eq!(
        (ScanPhase::Completed, Some(1_158)),
        (run.state, run.finished_at),
        "the last tick's two units of 4 s and the 50 s of the last step count into how long the run took",
    );
}

#[tokio::test]
async fn a_last_step_that_fails_fails_the_run_with_its_reason() {
    let staged = two_root_scan(
        FakePipeline {
            last_step_fails: true,
            ..FakePipeline::default()
        },
        1,
        1,
    )
    .await;

    staged.engine.advance().await;

    let run = staged
        .engine
        .storage
        .scan_run()
        .get()
        .await
        .expect("run row");
    assert_eq!(
        (ScanPhase::Failed, Some("the last step failed"), 2),
        (run.state, run.error.as_deref(), run.total_seen),
        "the run ends failed, says why and keeps what it counted",
    );
}

// A walk lists every file of its root, which can take long.
#[tokio::test]
async fn a_scan_stopped_at_the_last_unit_of_a_root_walks_no_other_root() {
    let staged = two_root_scan(FakePipeline::default(), 1, 1).await;
    staged.pipeline.stops(1, staged.engine.stop.clone());

    staged.engine.scan_tick(1_100).await.expect("tick");

    assert_eq!(
        vec![RootWalk::Finished, RootWalk::Queued],
        walks(&staged.engine).await,
        "the root whose last unit was at hand is finished, the other one not looked at",
    );
}

#[tokio::test]
async fn a_scan_stopped_while_it_waits_ends_at_once() {
    for (waits_for, pipeline, units) in [
        (
            "its next units",
            FakePipeline::default(),
            SCAN_MAX_UNITS_PER_TICK + 1,
        ),
        (
            "a provider",
            FakePipeline {
                defer_first: AtomicUsize::new(usize::MAX),
                ..FakePipeline::default()
            },
            1,
        ),
        ("another scan", FakePipeline::default(), 1),
    ] {
        let staged = two_root_scan(pipeline, units, 0).await;
        let stop = staged.engine.stop.clone();
        let mut frames = staged.engine.hub.subscribe();
        let scan = tokio::spawn(run_library_scan_loop(Arc::new(staged.engine.clone())));
        // The frame is a tick's last act, so the loop waits once it is here.
        tokio::time::timeout(DEADLOCK_GUARD, frames.recv())
            .await
            .expect("the first tick ends")
            .expect("its frame");
        let looked_at = staged.pipeline.processed.load(Ordering::SeqCst);

        tokio::time::pause();
        let told = tokio::time::Instant::now();
        stop.give();
        let ended = tokio::time::timeout(DEADLOCK_GUARD, scan).await;
        let waited = told.elapsed();
        tokio::time::resume();

        assert_eq!(
            (true, Duration::ZERO, looked_at),
            (
                ended.is_ok(),
                waited,
                staged.pipeline.processed.load(Ordering::SeqCst),
            ),
            "waiting for {waits_for}, the loop ends without the rest of its wait",
        );
    }
}

fn processed_units(pipeline: &FakePipeline) -> Vec<String> {
    pipeline
        .processed_keys
        .lock()
        .expect("lock")
        .iter()
        .map(|key| {
            Path::new(key)
                .file_name()
                .expect("a unit has a name")
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

async fn shown(engine: &LibraryScanEngine) -> Vec<ScanRootView> {
    let folders = engine
        .storage
        .root_folders()
        .list()
        .await
        .expect("root folders");
    engine.live.roots(Some(RUN_START), &folders)
}

async fn walks(engine: &LibraryScanEngine) -> Vec<RootWalk> {
    shown(engine)
        .await
        .into_iter()
        .map(|root| root.walk)
        .collect()
}

async fn gone_then_movies(pipeline: FakePipeline, movie_units: usize) -> StagedScan {
    let staged = two_root_scan(pipeline, movie_units, 0).await;
    end_scan(&staged.engine.storage).await;
    let tv = root_id(&staged.engine, MediaType::Tv).await;
    let movies = root_id(&staged.engine, MediaType::Movies).await;
    for id in [tv, movies] {
        staged
            .engine
            .storage
            .root_folders()
            .delete_unused(id)
            .await
            .expect("a root no title uses");
    }
    add_root(&staged.engine.storage, staged.tv.path(), MediaType::Tv).await;
    add_root(
        &staged.engine.storage,
        staged.movies.path(),
        MediaType::Movies,
    )
    .await;
    fs::remove_dir(staged.tv.path()).expect("the series disk goes away");
    start_scan(&staged.engine.storage).await;
    staged
}
