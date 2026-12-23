//! `/api/artists` + `/api/metadata-profiles` — the music-library REST surface.
//!
//! Artist CRUD + lookup + album monitor / search / history go through the
//! [`ArtistLibrary`] port, the object-safe seam the composition root wires a
//! `MusicCollaborators` behind (the API may not name the metadata / download
//! adapter crates).

// Each module path is the canonical name of its handlers and views: openapi.rs and
// router.rs list them by it, and ciderd and the tests reach `port`, `handlers` and
// `view` the same way.
pub mod files;
pub mod handlers;
pub(crate) mod lists;
pub mod manual_import;
pub mod port;
pub mod request;
pub mod search_all;
pub(crate) mod shelf;
pub mod view;

#[cfg(any(test, feature = "test-util"))]
pub mod test_fake;

pub use port::ArtistLibrary;
