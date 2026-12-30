//! The background loops, each started once per process at boot.

use std::sync::Arc;

use cider_api::{EventHub, Hardlinks, ScanLive};
use cider_core::GrabTargetKind;
use cider_events::LibraryPublisher;

use crate::acquire::SearchWakes;
use crate::cleanup::{self, CleanupEngine};
use crate::library_scan::{self, LibraryScanEngine, ScanPipeline};
use crate::library_scan_pipeline::{CiderScanPipeline, rejudge};
use crate::movies::MovieCollaborators;
use crate::music::MusicCollaborators;
use crate::requests::{self, RequestCollaborators};
use crate::shared_parts::SharedParts;
use crate::stopping::AwaitedTasks;
use crate::subtitles::{self, SubtitleMaker};
use crate::tv::TvCollaborators;
use crate::{
    file_reconcile, hardlink_probe, indexer_health, orphan_sweep, queue_poll, reconcile,
    soulseek_reconnect,
};

/// Start the loops that belong to no one library, whatever is configured: the
/// hard-link check, the queue poll, the failed-download reconciler, the orphan
/// sweep, the file reconcile, the removed-request reconcile, the indexer
/// re-probe, the Soulseek reconnect and the cleanup.
pub fn start_shared(
    shared: &SharedParts,
    hub: &EventHub,
    hardlinks: Hardlinks,
    library: &Arc<dyn LibraryPublisher>,
    wakes: &SearchWakes,
    requests: Arc<RequestCollaborators>,
    cleanup: CleanupEngine,
) {
    tokio::spawn(hardlink_probe::run(
        shared.storage.clone(),
        shared.adapter_cache.clone(),
        hardlinks,
    ));
    tokio::spawn(queue_poll::run(
        shared.storage.clone(),
        shared.adapter_cache.clone(),
        hub.clone(),
    ));
    tokio::spawn(reconcile::run(
        shared.storage.clone(),
        shared.adapter_cache.clone(),
        wakes.clone(),
    ));
    tokio::spawn(orphan_sweep::run(shared.storage.clone()));
    tokio::spawn(file_reconcile::run_file_reconcile_loop(
        shared.storage.clone(),
        Arc::clone(library),
    ));
    tokio::spawn(requests::run_removal_reconcile_loop(requests));
    tokio::spawn(indexer_health::run_health_reprobe_loop(
        shared.storage.clone(),
        shared.adapter_cache.clone(),
    ));
    tokio::spawn(soulseek_reconnect::run(
        shared.storage.clone(),
        shared.adapter_cache.clone(),
    ));
    tokio::spawn(cleanup::run_cleanup_loop(cleanup));
}

/// Start the library scan on a task of `awaited`, whatever is configured, and
/// its review pass, which a shutdown cuts. The scan says in `live` where it
/// stands and sends its progress through `hub`.
pub fn start_scan(
    awaited: &mut AwaitedTasks,
    shared: &SharedParts,
    hub: &EventHub,
    live: ScanLive,
    scan: Arc<CiderScanPipeline>,
) {
    let scan_seam: Arc<dyn ScanPipeline> = scan.clone();
    let engine = LibraryScanEngine::new(
        shared.storage.clone(),
        hub.clone(),
        live,
        shared.folder_judge.clone(),
        scan_seam,
        awaited.stop_signal(),
    );
    awaited.spawn(
        "library scan",
        library_scan::run_library_scan_loop(Arc::new(engine)),
    );
    tokio::spawn(rejudge::run_review_rejudge(scan, shared.plex.clone()));
}

/// Start the making of subtitles on a task of `awaited`, whatever is configured.
pub fn start_subtitles(awaited: &mut AwaitedTasks, maker: SubtitleMaker) {
    awaited.spawn("subtitles", subtitles::run(maker));
}

/// Start the movie leg's loops: import, art / metadata backfill, and the
/// search / grab loop, which also runs when `wakes` wakes movies. The first two
/// tell `library` about each title they changed.
pub fn start_movie(
    bundle: &Arc<MovieCollaborators>,
    library: &Arc<dyn LibraryPublisher>,
    wakes: &SearchWakes,
) {
    tokio::spawn(crate::acquire::import_loop::run(
        Arc::clone(bundle),
        Arc::clone(library),
    ));
    tokio::spawn(crate::art_backfill::run_art_backfill_loop(
        Arc::clone(bundle),
        Arc::clone(library),
    ));
    tokio::spawn(crate::movies::run_search_loop(
        Arc::clone(bundle),
        Arc::clone(wakes.of(GrabTargetKind::Movie)),
    ));
}

/// Start the TV leg's loops: import, series art backfill, scheduled episode
/// sync, and the RSS sync / grab loop, which also runs when `wakes` wakes
/// series.
pub fn start_tv(
    bundle: &Arc<TvCollaborators>,
    library: &Arc<dyn LibraryPublisher>,
    wakes: &SearchWakes,
) {
    tokio::spawn(crate::acquire::import_loop::run(
        Arc::clone(bundle),
        Arc::clone(library),
    ));
    tokio::spawn(crate::art_backfill::run_series_art_backfill_loop(
        Arc::clone(bundle),
        Arc::clone(library),
    ));
    tokio::spawn(crate::episode_sync::run_episode_sync_loop(
        Arc::clone(bundle),
        Arc::clone(library),
    ));
    tokio::spawn(crate::tv::run_rss_sync_loop(
        Arc::clone(bundle),
        Arc::clone(wakes.of(GrabTargetKind::Series)),
    ));
}

/// Start the music leg's loops: import, track population, and the search /
/// grab loop, which also runs when `wakes` wakes albums.
pub fn start_music(
    bundle: &Arc<MusicCollaborators>,
    library: &Arc<dyn LibraryPublisher>,
    wakes: &SearchWakes,
) {
    tokio::spawn(crate::acquire::import_loop::run(
        Arc::clone(bundle),
        Arc::clone(library),
    ));
    tokio::spawn(crate::music::run_track_refresh_loop(
        Arc::clone(bundle),
        Arc::clone(library),
    ));
    tokio::spawn(crate::music::run_music_search_loop(
        Arc::clone(bundle),
        Arc::clone(wakes.of(GrabTargetKind::Album)),
    ));
}

#[cfg(test)]
mod test;
