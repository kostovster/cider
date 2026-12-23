use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use cider_events::{LibraryPublisher, NoopLibraryPublisher};
use cider_storage::test_util::{TestStorage, storage};
use cider_test_support::FakeMusicMetadataProvider;
use cider_test_support::fake_series_metadata::FakeSeriesMetadataProvider;
use futures_util::FutureExt as _;

use super::{BootPass, BootPasses};
use crate::acquire::test_support::quiet_bus;
use crate::music::MusicCollaborators;
use crate::shared_parts::SharedParts;
use crate::tv::TvCollaborators;

const BOUND: Duration = Duration::from_mins(1);

fn over(running: Vec<BootPass>) -> BootPasses {
    BootPasses {
        stopping: Arc::default(),
        running,
    }
}

fn labels(passes: &BootPasses) -> Vec<&'static str> {
    passes.running.iter().map(|pass| pass.label).collect()
}

#[tokio::test(start_paused = true)]
async fn the_shutdown_waits_for_every_boot_pass_that_still_runs() {
    let ended = Arc::new(AtomicUsize::new(0));
    let running = [BOUND / 2, BOUND / 4, BOUND / 3]
        .into_iter()
        .map(|lasts| {
            let ended = Arc::clone(&ended);
            BootPass::spawn("a pass", async move {
                tokio::time::sleep(lasts).await;
                ended.fetch_add(1, Ordering::AcqRel);
            })
        })
        .collect();

    over(running).finish(Instant::now() + BOUND).await;

    assert_eq!(
        3,
        ended.load(Ordering::Acquire),
        "every pass ran to its end before the shutdown went on",
    );
}

#[tokio::test(start_paused = true)]
async fn the_shutdown_leaves_a_boot_pass_at_the_deadline() {
    let pass = BootPass::spawn("a pass", std::future::pending());
    let running = pass.task.abort_handle();

    over(vec![pass]).finish(Instant::now() + BOUND).await;

    assert!(
        !running.is_finished(),
        "the shutdown went on while the pass still ran",
    );
}

// The re-file and the split start on the adoption lock's turn and the re-judge
// waits for the split, so a turn that is taken holds every pass, and with them
// the shutdown.
#[tokio::test]
async fn the_shutdown_waits_for_the_passes_of_every_configured_library() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let shared = SharedParts::for_tests(storage, Arc::new(quiet_bus().0));
    let tv = Arc::new(TvCollaborators::build(
        &shared,
        Arc::new(FakeSeriesMetadataProvider::new()),
    ));
    let music = Arc::new(MusicCollaborators::new(
        &shared,
        Box::new(FakeMusicMetadataProvider::new()),
    ));
    let library: Arc<dyn LibraryPublisher> = Arc::new(NoopLibraryPublisher);

    let turn = shared.adoptions.turn().await;
    let passes = BootPasses::start(Some(&tv), Some(&music), None, &library);
    assert_eq!(
        vec![
            "episode re-file",
            "album folder split",
            "re-judge of recorded and recording of unrecorded album files",
        ],
        labels(&passes),
        "the shutdown waits for each pass that was started, in this order",
    );
    let running: Vec<_> = passes
        .running
        .iter()
        .map(|pass| pass.task.abort_handle())
        .collect();
    let mut finish = pin!(passes.finish(Instant::now() + BOUND));
    assert!(
        finish.as_mut().now_or_never().is_none(),
        "the shutdown waits while the passes wait for their turn",
    );
    drop(turn);
    finish.await;

    assert!(
        running.iter().all(tokio::task::AbortHandle::is_finished),
        "every pass ran to its end before the shutdown went on",
    );
    shared.storage.close().await;
}

#[tokio::test]
async fn a_library_that_is_not_configured_starts_no_boot_pass() {
    let library: Arc<dyn LibraryPublisher> = Arc::new(NoopLibraryPublisher);

    let passes = BootPasses::start(None, None, None, &library);

    assert_eq!(Vec::<&str>::new(), labels(&passes));
}
