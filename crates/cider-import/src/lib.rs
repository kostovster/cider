//! Movies orchestrator — the download-complete import pipeline and the
//! `MovieService` library operations.
//!
//! Two surfaces:
//!
//! - [`ImportPipeline`] turns a finished download into a library file.
//!   All filesystem mutation goes through the [`fs`]
//!   submodule; no `std::fs` write happens elsewhere in the crate. Its
//!   whole outward surface is async and runs the blocking `std::fs` work on
//!   tokio's blocking pool — the synchronous cores are
//!   private, so no caller outside this crate can block a worker thread.
//! - [`MovieService`] is the library orchestrator the API layer drives:
//!   add / grab / monitor / history / delete.

use std::path::Path;
use std::sync::Arc;

use cider_core::MediaType;
use tokio::sync::{Mutex, MutexGuard};

#[cfg(test)]
mod audio_fixtures;
pub mod error;
pub mod fs;
mod held;
mod landing;
// Public as a module: its items read under its name (`length::of`,
// `length::answer`, `length::SUBCOMMAND`).
pub mod length;
pub mod music;
pub mod naming;
pub mod pipeline;
pub mod place;
pub mod ports;
// Public as a module: its lookups read under their module path
// (`reference::quality_profile`) rather than re-exported.
pub mod reference;
pub mod service;
// Public as a module: its items (`judge`, `Claim`, `Judgement`) read only under
// their module path, so they are named `settle::judge` rather than re-exported.
pub mod settle;
// The scan's reader of a title's sidecar ids; its path is the scan's name for them.
pub mod sidecar;
// Public as a module: its items read under its name (`subtitles::Rows`,
// `subtitles::translate`).
pub mod subtitles;
pub mod tv;
mod weigh;

pub use error::{CopyRefusal, ImportError};
pub use fs::FileOpError;
pub use fs::orphans::{OrphanSweepReport, cleanup_orphan_tmps};
pub use fs::own_subtitles::{drop_orphaned_subtitles, drop_own_subtitles, write_own_subtitle};
pub use fs::probe::{HardlinkProbe, probe_hardlink};
pub use music::{
    AlbumIdentity, AlbumMatchHint, AlbumRescanSummary, LandedTrack, MATCHER_VERSION,
    MusicImportOutcome, MusicImportPipeline, RefusalReason, TrackRefusal, UnitFiles, rescan_album,
};
pub use naming::album_destination_dir;
pub use naming::destination_path;
pub use naming::episode_destination_path;
pub use pipeline::{ImportOutcome, ImportPipeline, MatchHint};
pub use place::{TitleLevel, delete_from_library};
pub use ports::{GrabRequest, MovieSearchPort, SearchResult};
pub use service::{AddMovie, MovieMetadataService, MoviePatch, MovieService};
pub use tv::{HeldFileKept, SeriesGrab, TvImportOutcome, TvImportPipeline};

/// The turn held while library files are judged or moved, whether by an import,
/// an adoption or a pass at start: one holder at a time, so no two judge or
/// move the same files at once.
#[derive(Debug, Clone, Default)]
pub struct AdoptionLock(Arc<Mutex<()>>);

impl AdoptionLock {
    /// Wait for the turn; it lasts until the guard drops.
    pub async fn turn(&self) -> MutexGuard<'_, ()> {
        self.0.lock().await
    }
}

/// Whether `path` is an importable leaf for `media`, reusing each media type's
/// own import leaf pre-filter (video for movies/TV, audio for music).
///
/// The scan claims no target — it is adopting media it never grabbed — so the
/// companion filter judges each name past its own title run rather than against
/// a library title.
#[must_use]
pub fn is_importable_leaf_blocking(path: &Path, media: MediaType) -> bool {
    match media {
        MediaType::Movies | MediaType::Tv => landing::is_video_file_blocking(path, None),
        MediaType::Music => music::is_importable_blocking(path),
    }
}
