use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cider_common::log_capture::LogCapture;
use cider_events::{LibraryPublisher, NoopLibraryPublisher};
use cider_storage::test_util::{TestStorage, storage};
use cider_test_support::FakeMusicMetadataProvider;
use cider_test_support::fake_series_metadata::FakeSeriesMetadataProvider;
use futures_util::FutureExt as _;

use crate::acquire::test_support::quiet_bus;
use crate::music::MusicCollaborators;
use crate::shared_parts::SharedParts;
use crate::stopping::AwaitedTasks;
use crate::tv::TvCollaborators;

const BOUND: Duration = Duration::from_mins(1);

// The re-file and the split start on the adoption lock's turn and the re-judge
// waits for the split, so a turn that is taken holds every pass, and with them
// the shutdown.
#[tokio::test]
async fn the_shutdown_waits_for_the_passes_of_every_configured_library() {
    let capture = crate::acquire::shared::test::capture();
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
    let started = || {
        let mut awaited = AwaitedTasks::default();
        super::start(&mut awaited, Some(&tv), Some(&music), None, &library);
        awaited
    };

    let turn = shared.adoptions.turn().await;
    started().finish(Instant::now()).await;
    let held = left_behind(capture);
    let mut finish = pin!(started().finish(Instant::now() + BOUND));
    assert!(
        finish.as_mut().now_or_never().is_none(),
        "the shutdown waits while the passes wait for their turn",
    );
    drop(turn);
    finish.await;

    let passes = [
        "\"episode re-file\"",
        "\"album folder split\"",
        "\"re-judge of recorded and recording of unrecorded album files\"",
    ]
    .map(str::to_owned)
    .to_vec();
    assert_eq!(
        (passes.clone(), passes),
        (held, left_behind(capture)),
        "the shutdown names each pass that still ran at its deadline, in the order they were \
         started, and none more once they got their turn",
    );
    shared.storage.close().await;
}

// Each pass a shutdown named as still running at its deadline, in the log's order.
fn left_behind(capture: &LogCapture) -> Vec<String> {
    capture
        .text()
        .lines()
        .filter(|line| line.contains("still running at the shutdown deadline"))
        .filter_map(|line| line.split_once("task="))
        .map(|(_, pass)| pass.to_owned())
        .filter(|pass| pass.contains("episode") || pass.contains("album"))
        .collect()
}

#[tokio::test]
async fn a_library_that_is_not_configured_starts_no_boot_pass() {
    let library: Arc<dyn LibraryPublisher> = Arc::new(NoopLibraryPublisher);
    let mut awaited = AwaitedTasks::default();

    super::start(&mut awaited, None, None, None, &library);

    assert!(
        awaited
            .finish(Instant::now() + BOUND)
            .now_or_never()
            .is_some(),
        "the shutdown has nothing to wait for",
    );
}
