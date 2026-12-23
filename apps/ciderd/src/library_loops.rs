//! The background loops of each media type, started once per process at boot.

use std::sync::Arc;

use cider_core::GrabTargetKind;
use cider_events::LibraryPublisher;

use crate::acquire::SearchWakes;
use crate::movies::MovieCollaborators;
use crate::music::MusicCollaborators;
use crate::tv::TvCollaborators;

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
