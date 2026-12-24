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

use axum::routing::{delete, get, patch, post, put};

use crate::acquisition_routes::episode::episode_acquisition;
use crate::operator_routes::OperatorRoutes;

pub use port::{
    AddSeries, CalendarEntry, SearchScope, SeasonMonitor, SeasonWithCounts, SeriesDetail,
    SeriesLibrary, SeriesPatch, SeriesSource,
};

const ROUTE_SERIES: &str = "/api/series";
const ROUTE_SERIES_LOOKUP: &str = "/api/series/lookup";
const ROUTE_SERIES_BY_ID: &str = "/api/series/{id}";
const ROUTE_SERIES_SEASON: &str = "/api/series/{id}/seasons/{number}";
const ROUTE_SERIES_EPISODES: &str = "/api/series/{id}/episodes";
const ROUTE_SERIES_EPISODE: &str = "/api/series/{id}/episodes/{episode_id}";
const ROUTE_SERIES_EPISODE_FILES: &str = "/api/series/{id}/episodes/{episode_id}/files";
const ROUTE_SERIES_OWNED_FILES: &str = "/api/series/{id}/owned-files";
const ROUTE_EPISODE_ACQUISITION: &str = "/api/episodes/{id}/acquisition";
const ROUTE_SERIES_EPISODE_FILE_BY_ID: &str =
    "/api/series/{id}/episodes/{episode_id}/files/{file_id}";
const ROUTE_SERIES_SEARCH: &str = "/api/series/{id}/search";
const ROUTE_SERIES_SEARCH_MISSING: &str = "/api/series/{id}/search-missing";
const ROUTE_SERIES_SEASON_SEARCH: &str = "/api/series/{id}/seasons/{number}/search";
const ROUTE_SERIES_EPISODE_SEARCH: &str = "/api/series/{id}/episodes/{episode_id}/search";
const ROUTE_SERIES_GRAB: &str = "/api/series/{id}/grab";
const ROUTE_SERIES_SEASON_GRAB: &str = "/api/series/{id}/seasons/{number}/grab";
const ROUTE_SERIES_EPISODE_GRAB: &str = "/api/series/{id}/episodes/{episode_id}/grab";
const ROUTE_SERIES_HISTORY: &str = "/api/series/{id}/history";
const ROUTE_SERIES_REFRESH: &str = "/api/series/{id}/refresh";
const ROUTE_SERIES_ALIASES: &str = "/api/series/{id}/aliases";
const ROUTE_CALENDAR: &str = "/api/calendar";

pub(crate) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(
            ROUTE_SERIES,
            get(handlers::list_series).post(handlers::add_series),
        )
        .route(ROUTE_SERIES_LOOKUP, get(handlers::lookup_series))
        .route(
            ROUTE_SERIES_BY_ID,
            get(handlers::get_series)
                .patch(handlers::update_series)
                .delete(handlers::delete_series),
        )
        .route(ROUTE_SERIES_SEASON, patch(handlers::set_season_monitored))
        .route(ROUTE_SERIES_EPISODES, get(handlers::list_episodes))
        .route(ROUTE_SERIES_EPISODE, patch(handlers::set_episode_monitored))
        .route(ROUTE_SERIES_EPISODE_FILES, get(files::list_episode_files))
        .route(ROUTE_SERIES_OWNED_FILES, get(files::series_owned_files))
        .route(ROUTE_EPISODE_ACQUISITION, get(episode_acquisition))
        .route(
            ROUTE_SERIES_EPISODE_FILE_BY_ID,
            delete(files::delete_episode_file),
        )
        .route(ROUTE_SERIES_SEARCH, post(handlers::search_series))
        .route(
            ROUTE_SERIES_SEARCH_MISSING,
            post(handlers::search_series_missing),
        )
        .route(ROUTE_SERIES_SEASON_SEARCH, post(handlers::search_season))
        .route(ROUTE_SERIES_EPISODE_SEARCH, post(handlers::search_episode))
        .route(ROUTE_SERIES_GRAB, post(handlers::grab_series))
        .route(ROUTE_SERIES_SEASON_GRAB, post(handlers::grab_season))
        .route(ROUTE_SERIES_EPISODE_GRAB, post(handlers::grab_episode))
        .route(ROUTE_SERIES_HISTORY, get(handlers::series_history))
        .route(ROUTE_SERIES_REFRESH, post(handlers::refresh_series))
        .route(ROUTE_SERIES_ALIASES, put(handlers::set_series_aliases))
        .route(ROUTE_CALENDAR, get(handlers::calendar))
}
