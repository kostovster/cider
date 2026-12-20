//! HTTP client builder with retry, rate-limit, and error mapping.

pub mod cache;
pub mod client;
pub mod egress;
pub mod error;
pub mod rate_limit;
pub mod retry;
// Public as a module: `cider_http::test_util` is the name tests cite, and its
// builders belong to no module of the production surface.
#[cfg(any(test, feature = "test-util"))]
pub mod test_util;
pub mod throttled;

/// Canonical name for this crate's error type.
pub use error::HttpError as Error;
