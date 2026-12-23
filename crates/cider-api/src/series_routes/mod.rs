//! `/api/series` + `/api/calendar` — the TV-library REST surface.
//!
//! The TV twin of [`movie_routes`](crate::movie_routes). CRUD + lookup +
//! season/episode monitor toggles + scoped manual search + history + the
//! calendar window all go through the [`SeriesLibrary`] port.

pub(crate) mod detail;
pub mod files;
pub mod handlers;
pub(crate) mod lists;
pub mod port;
pub mod request;
pub mod view;

#[cfg(any(test, feature = "test-util"))]
pub mod test_fake;

pub use port::{
    AddSeries, CalendarEntry, SearchScope, SeasonMonitor, SeasonWithCounts, SeriesDetail,
    SeriesLibrary, SeriesPatch, SeriesSource,
};
