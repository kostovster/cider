//! Shared infrastructure — errors, tracing, request extractors, config, auth.
//!
//! It depends on no other workspace crate; HTTP-client primitives live in the
//! sibling `cider-http` crate.

pub mod api;
#[cfg(feature = "auth")]
pub mod auth;
pub mod base_url;
pub mod cadence;
pub mod config;
#[cfg(feature = "crypto")]
pub mod crypto;
pub mod detached;
pub mod egress;
pub mod error;
pub mod health;
pub mod hex;
#[cfg(feature = "test-util")]
pub mod log_capture;
pub mod middleware;
pub mod path;
pub mod redact;
pub mod rfc3339;
#[cfg(any(feature = "auth", feature = "crypto"))]
mod secret_file;
pub mod settings_validation;
pub mod signal;
pub mod slsk;
pub mod tracing;
