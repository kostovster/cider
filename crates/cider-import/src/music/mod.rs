//! The music import pipeline, the library-scan adopt and the album rescan.
//!
//! [`MusicImportPipeline`] lands a download's files on an album's tracks and
//! emits one event per album, never per file; a track never takes a second
//! file, and a file that matches no track is reported, never landed.

mod adopt;
#[cfg(test)]
mod album_fixture;
mod arrival;
mod duplicates;
mod edition;
mod folder;
// A module, not re-exported items: its path names the boot pass apart from the import (`music::folder_split::run`).
pub mod folder_split;
mod import;
mod item;
mod manual;
mod matching;
mod merging;
mod octets;
mod outcome;
mod own_length;
pub mod parse;
mod partial;
pub(crate) mod payload;
// A module for the same reason as `folder_split`.
pub mod rejudge;
mod relocation;
mod rescan;
mod settling;
// A module for the same reason as `folder_split`.
pub mod tagging;
pub mod tags;
// A module for the same reason as `folder_split`.
pub mod tidy;
// A module for the same reason as `folder_split`.
pub mod unrecorded;

pub use duplicates::{HeldFiles, LibraryCopies, Listening, TrackMove};
pub use edition::UnitFiles;
pub(crate) use import::is_importable_blocking;
pub use import::{AlbumMatchHint, MusicImportPipeline};
pub use item::{CopyNames, CoveredTrack, ItemHint, NameRule};
pub use manual::{
    DownloadFile, DownloadSummary, FileMapping, MappedFile, MappedImport, MappedOutcome, Placement,
    download_summary,
};
pub use matching::{AlbumIdentity, FoundBy, MATCHER_VERSION};
pub use merging::{WorkMerge, merge_one_work};
pub use outcome::{LandedTrack, MusicImportOutcome, RefusalReason, TrackRefusal};
pub use own_length::{Listings, StatedLengths};
pub use partial::{TookTrack, drop_partials};
pub use rescan::{AlbumRescanSummary, rescan_album};
pub use settling::{SettledCopy, settle_library_copies};
