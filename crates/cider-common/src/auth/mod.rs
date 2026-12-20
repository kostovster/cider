//! Admin authentication primitives.
//!
//! Pure, storage-agnostic building blocks for the single-operator admin
//! surface: argon2id password hashing, opaque session minting, constant-time
//! CSRF comparison, a bounded in-memory login rate-limiter, trusted-proxy
//! client-IP extraction, and HMAC-keyed API-key generation/verification.
//!
//! The persistence contract lives here as the [`session::SessionStore`] trait;
//! its SQLite implementation lives in `cider-storage`. Everything in this module
//! is gated behind the crate's `auth` feature so a plain build pulls none of
//! the crypto dependencies.

pub mod api_key;
pub mod calendar_token;
pub mod csrf;
pub mod password;
pub mod pepper;
pub mod proxy;
pub mod ratelimit;
pub mod session;

/// Minimum gap, in seconds, between two recorded uses of one session, api key
/// or calendar token.
pub const LAST_USE_RESOLUTION_SECS: i64 = 60;
