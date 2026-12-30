use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cider_api::config_routes::library_scan::ReviewDecisionLock;
use cider_api::{EventHub, ScanLive, SubtitlesLive};
use cider_common::settings_validation::EgressPolicy;
use cider_events::NoopLibraryPublisher;
use cider_storage::test_util::{TestStorage, storage};
use futures_util::FutureExt as _;

use crate::acquire::test_support::quiet_bus;
use crate::library_scan_pipeline::{CiderScanPipeline, ScanCollaborators};
use crate::model_turn::ModelTurn;
use crate::shared_parts::SharedParts;
use crate::stopping::AwaitedTasks;
use crate::subtitles::SubtitleMaker;

const BOUND: Duration = Duration::from_mins(1);

#[tokio::test]
async fn the_shutdown_tells_the_library_scan_to_stop_and_waits_for_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let mut awaited = AwaitedTasks::default();
    let shared = SharedParts {
        stop: awaited.stop_signal(),
        ..SharedParts::for_tests(storage, Arc::new(quiet_bus().0))
    };
    let scan = Arc::new(CiderScanPipeline::new(
        &shared,
        Arc::new(NoopLibraryPublisher),
        ScanCollaborators {
            movie: None,
            tv: None,
            music: None,
            fingerprints: None,
        },
        ReviewDecisionLock::default(),
    ));
    super::start_scan(
        &mut awaited,
        &shared,
        &EventHub::new(),
        ScanLive::default(),
        scan,
    );

    assert_waited_for_until_told(awaited).await;
    shared.storage.close().await;
}

#[tokio::test]
async fn the_shutdown_tells_the_work_on_the_subtitles_to_stop_and_waits_for_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let mut awaited = AwaitedTasks::default();
    let maker = SubtitleMaker {
        storage: storage.clone(),
        hub: EventHub::new(),
        live: SubtitlesLive::default(),
        turn: ModelTurn::default(),
        egress: EgressPolicy::default(),
        adoptions: cider_import::AdoptionLock::default(),
        notifiers: Vec::new(),
        tmdb: None,
        stop: awaited.stop_signal(),
        program_folders: Vec::new(),
    };
    super::start_subtitles(&mut awaited, maker);

    assert_waited_for_until_told(awaited).await;
    storage.close().await;
}

async fn assert_waited_for_until_told(awaited: AwaitedTasks) {
    let stop = awaited.stop_signal();
    let deadline = Instant::now() + BOUND;
    let mut finish = pin!(awaited.finish(deadline));

    assert!(
        finish.as_mut().now_or_never().is_none(),
        "the shutdown waits while the task runs",
    );
    stop.give();
    finish.await;

    assert!(
        Instant::now() < deadline,
        "the task hears the word and ends, so the shutdown goes on before its deadline",
    );
}
