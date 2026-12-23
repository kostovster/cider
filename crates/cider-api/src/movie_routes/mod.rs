//! `/api/movies` — the movie-library REST surface.
//!
//! CRUD + search/grab/import/history go through the [`MovieLibrary`] port, the
//! object-safe seam the composition root wires a `cider-import` `MovieService`
//! behind (the API may not name the metadata / download / plex adapter crates,
//! so it depends on this trait).

pub mod error;
pub mod files;
pub mod handlers;
pub(crate) mod lists;
pub mod port;
pub mod request;
pub mod view;

#[cfg(any(test, feature = "test-util"))]
pub mod test_fake;

pub use port::MovieLibrary;
