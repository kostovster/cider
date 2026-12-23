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

use axum::routing::{delete, get, post};

use crate::acquisition_routes::movie::movie_acquisition;
use crate::operator_routes::OperatorRoutes;

pub use port::MovieLibrary;

const ROUTE_MOVIES: &str = "/api/movies";
const ROUTE_MOVIE_LOOKUP: &str = "/api/movies/lookup";
const ROUTE_MOVIE_LOOKUP_TMDB: &str = "/api/movies/lookup/{tmdb_id}";
const ROUTE_MOVIE_LOOKUP_IMDB: &str = "/api/movies/lookup/imdb/{imdb_id}";
const ROUTE_MOVIE_BY_ID: &str = "/api/movies/{id}";
const ROUTE_MOVIE_HISTORY: &str = "/api/movies/{id}/history";
const ROUTE_MOVIE_ACQUISITION: &str = "/api/movies/{id}/acquisition";
const ROUTE_MOVIE_REFRESH: &str = "/api/movies/{id}/refresh";
const ROUTE_MOVIE_SEARCH: &str = "/api/movies/{id}/search";
const ROUTE_MOVIE_SEARCH_MISSING: &str = "/api/movies/{id}/search-missing";
const ROUTE_MOVIE_GRAB: &str = "/api/movies/{id}/grab";
const ROUTE_MOVIE_FILES: &str = "/api/movies/{id}/files";
const ROUTE_MOVIE_FILE_BY_ID: &str = "/api/movies/{id}/files/{file_id}";

pub(crate) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(
            ROUTE_MOVIES,
            get(handlers::list_movies).post(handlers::add_movie),
        )
        .route(ROUTE_MOVIE_LOOKUP, get(handlers::lookup_movies))
        .route(ROUTE_MOVIE_LOOKUP_TMDB, get(handlers::lookup_movie_detail))
        .route(ROUTE_MOVIE_LOOKUP_IMDB, get(handlers::lookup_movie_by_imdb))
        .route(
            ROUTE_MOVIE_BY_ID,
            get(handlers::get_movie)
                .patch(handlers::update_movie)
                .delete(handlers::delete_movie),
        )
        .route(ROUTE_MOVIE_HISTORY, get(handlers::movie_history))
        .route(ROUTE_MOVIE_ACQUISITION, get(movie_acquisition))
        .route(ROUTE_MOVIE_REFRESH, post(handlers::refresh_movie))
        .route(ROUTE_MOVIE_SEARCH, post(handlers::search_movie))
        .route(
            ROUTE_MOVIE_SEARCH_MISSING,
            post(handlers::search_movie_missing),
        )
        .route(ROUTE_MOVIE_GRAB, post(handlers::grab_release))
        .route(ROUTE_MOVIE_FILES, get(files::list_movie_files))
        .route(ROUTE_MOVIE_FILE_BY_ID, delete(files::delete_movie_file))
}
