#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle as ThreadHandle;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tokio::task::JoinHandle;

use cider_core::{MediaType, Movie, ProfileLanguage, QualityProfile, QualityTier, TmdbId};
use cider_events::{BusConfig, EventBus};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{NewMovie, NewQualityProfile, NewRootFolder, Storage};

use super::{ImportOutcome, ImportPipeline, MatchHint};
use crate::fs::FileOpError;
use crate::naming::destination_path;

// Created **sparse** (`set_len`), so setup writes no bytes and costs no disk, while the pipeline's end-to-end byte compare still has to stream this much through `read(2)`.
const FIXTURE_BYTES: u64 = 3 * 1024 * 1024 * 1024;

// Raise it again if the floor fires; never lower the floor to meet the fixture.
// The EXDEV path *copies*: every byte is written for real at the destination — and that destination is `/dev/shm`, i.e. RAM. Sizing is therefore a trade between blocking long enough to measure and not thrashing the machine running the suite.
const EXDEV_FIXTURE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

// A run below this means the fixture stopped being heavy enough and the starvation assertion has gone vacuous — fail loudly and raise the fixture size rather than pass for the wrong reason.
const MIN_IMPORT_WORK: Duration = Duration::from_millis(250);

// **Maintenance: raise the fixture, never relax the floor.** This bound and `MIN_TICK_FRACTION` *are* the assertion; loosening either to quiet a red is how a starvation regression ships.
// 150 ms sits 30x above the cadence and comfortably below the ~250 ms floor of a real regression, so neither a jittery wakeup nor a slow-but-correct machine reaches it, and no broken code stays under it.
const MAX_STARVATION: Duration = Duration::from_millis(150);

const TICK: Duration = Duration::from_millis(5);

// **Maintenance: raise the fixture, never relax the floor** — same rule as `MAX_STARVATION` and `MIN_IMPORT_WORK`.
const MIN_TICK_FRACTION: u32 = 2;

#[tokio::test(flavor = "current_thread")]
#[ignore = "real-clock executor-denial measurement: runs serialized via `cargo xtask test:serial`, never in the parallel default run"]
async fn import_fs_work_does_not_starve_the_runtime() {
    let fx = Fixture::new().await;
    let source = fx
        .dir
        .path()
        .join("downloads/Fight.Club.1999.1080p.WEB-DL.x264.mkv");
    sparse_file(&source, FIXTURE_BYTES);
    // Land a byte-identical file at the destination the pipeline will build,
    // with no `movie_files` row: the import takes the collision path and has
    // to stream BOTH files end to end to tell an idempotent re-import from a
    // real conflict. That compare is the pipeline's heaviest request-path
    // blocking call.
    let destination = fx.destination_for(&source);
    sparse_file(&destination, FIXTURE_BYTES);
    let planted = inode_of(&destination);

    let hint = MatchHint {
        movie_id: Some(fx.movie.id),
        grab_id: None,
    };
    let Measured { output, run } =
        measure(fx.pipeline().import_file(&source, &hint, &[], at(10))).await;
    let outcome = output.expect("the import completes");
    let elapsed = run.elapsed;

    let ImportOutcome::Imported { file } = &outcome else {
        panic!("the byte-identical orphan destination is adopted, got {outcome:?}");
    };
    // The fixture is only heavy because it forces the COLLISION path. Assert
    // the import actually took it, so a `destination_for` that drifts from the
    // pipeline's naming fails with its real cause instead of the misleading
    // "raise FIXTURE_BYTES" below: a drifted destination is un-collided, the
    // import stages a fresh hardlink somewhere else, and no byte compare runs.
    assert_eq!(
        destination.display().to_string(),
        file.path,
        "the import landed somewhere other than the planted destination: \
             `destination_for` has drifted from the pipeline's naming, so the \
             collision path this test exists to exercise never ran",
    );
    assert_eq!(
        planted,
        inode_of(&destination),
        "the planted destination was replaced rather than adopted: the import \
             staged a new file, so it never reached the whole-file byte compare",
    );
    assert!(
        MIN_IMPORT_WORK <= elapsed,
        "the fixture no longer blocks long enough to measure starvation \
             (import took {elapsed:?}); raise FIXTURE_BYTES",
    );
    assert!(
        run.starvation <= MAX_STARVATION,
        "the import starved the runtime for {:?} (import took {elapsed:?}, worst \
             raw gap {:?}): its filesystem work is running on a tokio worker thread, \
             not the blocking pool",
        run.starvation,
        run.worst_gap,
    );
    run.assert_measured();
}

// **The test's job is to fail on STARVATION, never on a runner that cannot host its fixture:** an ENOSPC red here would blame the seam for a property of the box.
#[tokio::test(flavor = "current_thread")]
#[ignore = "real-clock executor-denial measurement: runs serialized via `cargo xtask test:serial`, never in the parallel default run"]
async fn cross_device_copy_does_not_starve_the_runtime() {
    let shm = PathBuf::from("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    // Source on the local filesystem, destination on the separate tmpfs — the
    // same two-mount pairing `fs.rs`'s EXDEV tests use. The source is sparse,
    // so it allocates nothing; the destination is written for real, and that
    // write is the blocking work being measured.
    let src_dir = TempDir::new()
        .or_else(|_| TempDir::new_in("."))
        .expect("src tempdir on a disk-backed mount");
    let dst_dir = TempDir::new_in(&shm).expect("shm tempdir");
    let source = src_dir.path().join("Fight.Club.1999.1080p.WEB-DL.x264.mkv");
    sparse_file(&source, EXDEV_FIXTURE_BYTES);
    if std::fs::hard_link(&source, dst_dir.path().join("probe")).is_ok() {
        // The two dirs share a filesystem here, so no EXDEV fallback fires and
        // the copy this test exists to measure never runs.
        return;
    }
    let destination = dst_dir.path().join("Fight Club (1999)/Fight Club.mkv");

    let Measured {
        output: staged,
        run,
    } = measure(crate::fs::stage_and_commit(vec![(
        source.clone(),
        destination.clone(),
    )]))
    .await;
    let elapsed = run.elapsed;

    if matches!(&staged, Err(FileOpError::NoSpace { .. })) {
        // The tmpfs cannot hold the fixture. Skipping is the honest outcome:
        // the copy never ran long enough to measure, and asserting on the
        // ticker now would report a starvation verdict about nothing.
        eprintln!(
            "cross_device_copy_does_not_starve_the_runtime: SKIPPED — {} has no room for \
                 the {EXDEV_FIXTURE_BYTES}-byte fixture (ENOSPC). This measures starvation, not \
                 the runner's tmpfs size.",
            shm.display(),
        );
        return;
    }
    staged.expect("the cross-device copy stages and commits");

    assert!(destination.is_file(), "the copy fallback landed the file");
    assert!(
        MIN_IMPORT_WORK <= elapsed,
        "the cross-device copy no longer blocks long enough to measure \
             starvation (it took {elapsed:?}); raise EXDEV_FIXTURE_BYTES",
    );
    assert!(
        run.starvation <= MAX_STARVATION,
        "the cross-device copy starved the runtime for {:?} (it took {elapsed:?}, \
             worst raw gap {:?}): `stage_and_commit`'s `std::fs::copy` is running on a \
             tokio worker thread, not the blocking pool",
        run.starvation,
        run.worst_gap,
    );
    run.assert_measured();
}

struct Run {
    elapsed: Duration,
    starvation: Duration,
    worst_gap: Duration,
    runtime_ticks: u64,
    control_ticks: u64,
}

impl Run {
    // The tick COUNTS are the vacuity net: a runtime ticker never polled has no gaps, so its zero starvation would pass arbitrarily broken code, and a control thread that barely ran would excuse every runtime gap as a host stall.
    fn assert_measured(&self) {
        let ideal = self.elapsed.as_micros() / TICK.as_micros();
        let floor = u64::try_from(ideal).unwrap_or(u64::MAX) / u64::from(MIN_TICK_FRACTION);
        for (ticker, ticks) in [
            ("runtime ticker", self.runtime_ticks),
            ("control thread", self.control_ticks),
        ] {
            assert!(
                floor <= ticks,
                "the {ticker} woke {ticks} times in {:?}, below the floor of {floor}: \
                     it was not running, so the starvation measured over it proves nothing",
                self.elapsed,
            );
        }
    }
}

struct Measured<T> {
    output: T,
    run: Run,
}

// The control thread starts first and stops last, so its ticks bracket the runtime ticker's.
async fn measure<T, F>(work: F) -> Measured<T>
where
    F: Future<Output = T>,
{
    let control = Control::start();
    let ticker = Ticker::start().await;
    let began = Instant::now();
    let output = work.await;
    let elapsed = began.elapsed();
    let runtime = ticker.stop().await;
    let control = control.stop();
    let run = Run {
        elapsed,
        starvation: starvation(&runtime, &control),
        worst_gap: gaps(&runtime)
            .map(|gap| gap.span())
            .max()
            .unwrap_or_default(),
        runtime_ticks: tick_count(&runtime),
        control_ticks: tick_count(&control),
    };
    Measured { output, run }
}

// A control stretch overdue past two TICKs is a host stall, not executor denial, so it comes off the runtime gaps it overlaps; the second TICK is grace ordinary sleep overshoot never reaches.
fn starvation(runtime: &[Instant], control: &[Instant]) -> Duration {
    let overdue: Vec<Gap> = gaps(control)
        .map(|gap| Gap {
            from: gap.from + 2 * TICK,
            to: gap.to,
        })
        .filter(|gap| gap.from < gap.to)
        .collect();
    gaps(runtime)
        .map(|gap| {
            let stalled: Duration = overdue.iter().map(|stall| gap.overlap(stall)).sum();
            gap.span().checked_sub(stalled).expect(
                "invariant: the overdue stretches are disjoint, so their overlaps fit inside one gap",
            )
        })
        .max()
        .unwrap_or_default()
}

struct Gap {
    from: Instant,
    to: Instant,
}

impl Gap {
    fn span(&self) -> Duration {
        self.to.duration_since(self.from)
    }

    fn overlap(&self, other: &Self) -> Duration {
        self.to
            .min(other.to)
            .saturating_duration_since(self.from.max(other.from))
    }
}

fn gaps(ticks: &[Instant]) -> impl Iterator<Item = Gap> + use<'_> {
    ticks
        .iter()
        .zip(ticks.iter().skip(1))
        .map(|(&from, &to)| Gap { from, to })
}

// The first instant is the ticker's start, not a wakeup.
fn tick_count(ticks: &[Instant]) -> u64 {
    debug_assert!(!ticks.is_empty(), "every ticker records its start");
    u64::try_from(ticks.len() - 1).expect("a tick count fits in u64")
}

struct Ticker {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<Vec<Instant>>,
}

impl Ticker {
    // Spawning alone guarantees nothing: on a `current_thread` runtime nothing polls it until the spawner yields — so without this the ticker could first run *after* the work under test, and measure none of it.
    async fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let handle = tokio::spawn(async move {
            let mut ticks = vec![Instant::now()];
            while !stopped.load(Ordering::Relaxed) {
                tokio::time::sleep(TICK).await;
                ticks.push(Instant::now());
            }
            ticks
        });
        tokio::time::sleep(2 * TICK).await;
        Self { stop, handle }
    }

    // A starvation stretch is only recorded on the NEXT wakeup after it, and on a `current_thread` runtime nothing polls the ticker between the work under test returning and this call.
    async fn stop(self) -> Vec<Instant> {
        tokio::time::sleep(2 * TICK).await;
        self.stop.store(true, Ordering::Relaxed);
        self.handle
            .await
            .expect("the runtime ticker runs to its stop")
    }
}

// The same 5 ms ticker on an OS thread of its own: nothing the runtime runs can hold it up, so a stretch it sits through overdue is the host's doing.
struct Control {
    stop: Arc<AtomicBool>,
    handle: ThreadHandle<Vec<Instant>>,
}

impl Control {
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut ticks = vec![Instant::now()];
            while !stopped.load(Ordering::Relaxed) {
                std::thread::sleep(TICK);
                ticks.push(Instant::now());
            }
            ticks
        });
        Self { stop, handle }
    }

    fn stop(self) -> Vec<Instant> {
        self.stop.store(true, Ordering::Relaxed);
        self.handle
            .join()
            .expect("the control thread runs to its stop")
    }
}

// A collision the pipeline ADOPTS keeps the planted destination's inode; one it stages over lands a new file with a new inode.
fn inode_of(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(path).expect("stat the fixture").ino()
}

fn sparse_file(path: &Path, bytes: u64) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir fixture parent");
    }
    let file = std::fs::File::create(path).expect("create sparse fixture");
    file.set_len(bytes).expect("size sparse fixture");
}

struct Fixture {
    storage: Storage,
    events: EventBus,
    movie: Movie,
    dir: TempDir,
    _dispatcher: JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        let TestStorage { storage, dir } = storage().await;
        let (events, dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: dir.path().join("library").display().to_string(),
                media_type: MediaType::Movies,
                created_at: at(1),
            })
            .await
            .expect("root folder");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: "HD".to_owned(),
                    media_type: MediaType::Movies,
                    allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                    preferred_order: vec![QualityTier::WebDl1080p],
                    upgrade_allowed: true,
                    cutoff: QualityTier::WebDl1080p,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("quality profile");
        let movie = storage
            .movies()
            .create(&NewMovie {
                tmdb_id: TmdbId::try_from(550_u32).expect("tmdb id"),
                imdb_id: None,
                title: "Fight Club".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(1999),
                runtime_minutes: None,
                overview: None,
                genres: Vec::new(),
                poster_url: None,
                backdrop_url: None,
                monitored: true,
                root_folder_id: root.id,
                quality_profile_id: profile.id,
                in_cinemas_at: None,
                digital_release_at: None,
                physical_release_at: None,
                added_at: at(2),
            })
            .await
            .expect("movie");
        Self {
            storage,
            events,
            movie,
            dir,
            _dispatcher: dispatcher,
        }
    }

    fn pipeline(&self) -> ImportPipeline<'_> {
        ImportPipeline::new(
            &self.storage,
            &self.events,
            &[],
            crate::AdoptionLock::default(),
        )
    }

    // The same naming call the pipeline makes, so the fixture lands its collision file exactly where the pipeline looks for it.
    fn destination_for(&self, source: &Path) -> PathBuf {
        destination_path(
            &self.dir.path().join("library"),
            &self.movie.title,
            self.movie.year,
            crate::settle::effective_tier(None, source),
            "mkv",
        )
    }
}
