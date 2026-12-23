//! The `/api/library/scan` admin surface.
//!
//! Starts a library scan, reads its live status + counters, pages the pending
//! review queue, and applies a review decision (adopt a picked candidate in
//! place, or skip a unit).
//!
//! The walk is confined to the configured root folders server-side, so **no
//! request DTO carries a filesystem path**.
//!
//! A review `adopt` needs the metadata providers, which the API may not name,
//! so that one action routes through the
//! [`ScanReviewExecutor`](port::ScanReviewExecutor) port the composition root
//! implements. `skip` is storage-only and never touches the port.

pub(crate) mod decision;
pub(crate) mod handlers;
pub(crate) mod port;
pub(crate) mod view;

pub use decision::{ReviewDecisionLock, adopt_review_item, relist};
pub use port::ReviewQuery;
