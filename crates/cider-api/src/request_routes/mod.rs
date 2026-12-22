//! `/api/request/*` — the public request portal (Seerr replacement).
//!
//! ## Auth boundary
//!
//! The portal authenticates with the same `cider_session` cookie the operator
//! surface accepts: [`require_session`] reads it, and the state-changing routes
//! additionally carry [`require_csrf`] (the session-bound double-check). Any
//! signed-in account reaches the portal, a `role=user` one included; the
//! operator surface takes only an admin api key or an admin session.

pub mod admin;
pub mod browse;
pub mod handlers;
pub mod ops;
mod progress;
pub mod requests;
mod take_back;

#[cfg(test)]
pub mod test_fake;
#[cfg(test)]
pub(crate) mod test_harness;

use axum::Router;
use axum::middleware::from_fn_with_state;
use axum::routing::{delete, get, post};

use crate::auth_routes::{require_csrf, require_session};
use crate::plex_links;
use crate::state::ApiState;

pub use browse::{BrowseError, BrowseProvider};
pub use ops::{RequestOps, require_request_ops};
pub use progress::{
    AvailableLine, DownloadingLine, EpisodesLine, EpisodesReadyView, InCinemasLine,
    OperatorEpisodesLine, PortalProgressView, RequestProgressView, SearchEndView,
    WaitingForReleaseLine, WaitingToAirLine,
};

const ROUTE_LOGOUT: &str = "/api/request/logout";
const ROUTE_ME: &str = "/api/request/me";
const ROUTE_REQUEST_MOVIES: &str = "/api/request/movies";
const ROUTE_REQUEST_SERIES: &str = "/api/request/series";
const ROUTE_ME_REQUESTS: &str = "/api/request/me/requests";
const ROUTE_ME_REQUEST_BY_ID: &str = "/api/request/me/requests/{id}";
const ROUTE_BROWSE_MOVIES: &str = "/api/request/browse/movies";
const ROUTE_BROWSE_SERIES: &str = "/api/request/browse/series";
const ROUTE_BROWSE_MOVIE_DETAIL: &str = "/api/request/browse/movies/{tmdb_id}";
const ROUTE_BROWSE_SERIES_DETAIL: &str = "/api/request/browse/series/{tvdb_id}";
const ROUTE_BROWSE_MOVIE_PLEX_LINK: &str = "/api/request/browse/movies/{tmdb_id}/plex-link";
const ROUTE_BROWSE_SERIES_PLEX_LINK: &str = "/api/request/browse/series/{tvdb_id}/plex-link";

/// Build the request-portal sub-router, merged onto the outer (public) router by
/// [`build_router`](crate::router::build_router).
///
/// Every route is session-authenticated ([`require_session`], outermost). The
/// state-changing routes (`/logout`, the create / cancel mutations) additionally
/// carry [`require_csrf`] as an inner layer, so by the time CSRF runs the request
/// is already session-authenticated; the safe GETs are not CSRF-gated.
pub fn build_request_router(state: &ApiState) -> Router<ApiState> {
    // State-changing routes: CSRF guard on top of the shared session auth. The
    // CSRF layer is innermost (runs after `require_session` has resolved the
    // session).
    let mutating = Router::new()
        .route(ROUTE_LOGOUT, post(handlers::logout))
        .route(ROUTE_REQUEST_MOVIES, post(requests::create_movie_request))
        .route(ROUTE_REQUEST_SERIES, post(requests::create_series_request))
        .route(ROUTE_ME_REQUEST_BY_ID, delete(requests::cancel_my_request))
        .layer(from_fn_with_state(state.clone(), require_csrf));

    // Safe GETs: session auth only, no CSRF (CSRF guards state changes).
    let reading = Router::new()
        .route(ROUTE_ME, get(handlers::me))
        .route(ROUTE_ME_REQUESTS, get(requests::my_requests))
        .route(ROUTE_BROWSE_MOVIES, get(browse::browse_movies))
        .route(ROUTE_BROWSE_SERIES, get(browse::browse_series))
        .route(ROUTE_BROWSE_MOVIE_DETAIL, get(browse::browse_movie_detail))
        .route(
            ROUTE_BROWSE_SERIES_DETAIL,
            get(browse::browse_series_detail),
        )
        .route(
            ROUTE_BROWSE_MOVIE_PLEX_LINK,
            get(plex_links::browse_movie_plex_link),
        )
        .route(
            ROUTE_BROWSE_SERIES_PLEX_LINK,
            get(plex_links::browse_series_plex_link),
        );

    mutating
        .merge(reading)
        .layer(from_fn_with_state(state.clone(), require_session))
}
