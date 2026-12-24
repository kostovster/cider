//! The `/api/library/scan` admin surface: start a scan, read its status, page
//! the review queue and decide its rows.
//!
//! No request carries a filesystem path. What needs a metadata provider, an
//! `adopt` or a search for another title, and each read of a row's folder go
//! through the [`ScanReviewExecutor`](port::ScanReviewExecutor) port; `skip` is
//! storage-only.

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
