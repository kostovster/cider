use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cider_api::config_routes::library_scan::ReviewDecisionLock;
use cider_api::folder::FolderJudge;
use cider_api::{EventHub, ScanLive};
use cider_events::NoopLibraryPublisher;
use cider_storage::test_util::{TestStorage, storage};
use futures_util::FutureExt as _;

use crate::acquire::test_support::quiet_bus;
use crate::library_scan_pipeline::{CiderScanPipeline, ScanCollaborators};
use crate::shared_parts::SharedParts;
use crate::stopping::AwaitedTasks;

const BOUND: Duration = Duration::from_mins(1);

#[tokio::test]
async fn the_shutdown_tells_the_library_scan_to_stop_and_waits_for_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let shared = SharedParts::for_tests(storage, Arc::new(quiet_bus().0));
    let scan = Arc::new(CiderScanPipeline::new(
        shared.storage.clone(),
        Arc::clone(&shared.events),
        Arc::new(NoopLibraryPublisher),
        ScanCollaborators {
            movie: None,
            tv: None,
            music: None,
            fingerprints: None,
        },
        shared.adoptions.clone(),
        ReviewDecisionLock::default(),
    ));
    let mut awaited = AwaitedTasks::default();
    super::start_scan(
        &mut awaited,
        &shared,
        &EventHub::new(),
        ScanLive::default(),
        FolderJudge::default(),
        scan,
    );
    let stop = awaited.stop_signal();
    let deadline = Instant::now() + BOUND;
    let mut finish = pin!(awaited.finish(deadline));

    assert!(
        finish.as_mut().now_or_never().is_none(),
        "the shutdown waits while the scan runs",
    );
    stop.give();
    finish.await;

    assert!(
        Instant::now() < deadline,
        "the scan hears the word and ends, so the shutdown goes on before its deadline",
    );
    shared.storage.close().await;
}
