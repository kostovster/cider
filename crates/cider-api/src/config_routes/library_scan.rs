//! The `/api/library/scan` admin surface.
//!
//! Starts a library scan, reads its live status + counters, pages the pending
//! review queue, and applies a review decision (adopt a picked candidate in
//! place, or skip a unit).
//!
//! The walk is confined to the configured root folders server-side, so **no
//! request DTO carries a filesystem path**.
//!
//! A review `adopt` and a search for another title need the metadata providers,
//! which the API may not name, so they go through the
//! [`ScanReviewExecutor`](port::ScanReviewExecutor) port the composition root
//! implements, and so does each read of a row's folder. `skip` is storage-only
//! and never touches the port.

pub(crate) mod decision;
pub(crate) mod handlers;
pub(crate) mod port;
pub(crate) mod view;

use axum::routing::{get, post};

use crate::operator_routes::OperatorRoutes;

pub use decision::{ReviewDecisionLock, adopt_review_item, relist};
pub use port::ReviewQuery;

const ROUTE_LIBRARY_SCAN: &str = "/api/library/scan";
const ROUTE_LIBRARY_SCAN_REVIEW: &str = "/api/library/scan/review";
const ROUTE_LIBRARY_SCAN_REVIEW_ITEM: &str = "/api/library/scan/review/{id}";
const ROUTE_LIBRARY_SCAN_REVIEW_FILES: &str = "/api/library/scan/review/{id}/files";
const ROUTE_LIBRARY_SCAN_REVIEW_SEARCH: &str = "/api/library/scan/review/{id}/search";

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(
            ROUTE_LIBRARY_SCAN,
            get(handlers::scan_status).post(handlers::start_scan),
        )
        .route(
            ROUTE_LIBRARY_SCAN_REVIEW,
            get(handlers::list_scan_review).post(handlers::apply_scan_review),
        )
        .route(
            ROUTE_LIBRARY_SCAN_REVIEW_ITEM,
            get(handlers::get_scan_review_item),
        )
        .route(
            ROUTE_LIBRARY_SCAN_REVIEW_FILES,
            get(handlers::list_scan_review_files),
        )
        .route(
            ROUTE_LIBRARY_SCAN_REVIEW_SEARCH,
            post(handlers::search_scan_review),
        )
}
