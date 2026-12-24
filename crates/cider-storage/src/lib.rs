//! Persistence layer — SQLite via sqlx.
//!
//! [`Storage`] is the public entry point: it opens the pool with the
//! PRAGMAs, runs the embedded migrations, and hands out repos.
//! The [`pool`] module is retained as public API only because the HTTP
//! layer uses [`Pool`] as its Axum state type; new persistence consumers
//! go through [`Storage`] and the [`repo`] types, never the pool directly.

#[cfg(feature = "auth")]
pub mod auth;
pub mod config;
#[cfg(feature = "auth")]
mod credential;
pub mod error;
mod grab_gate;
pub mod migrate;
pub mod pool;
mod redact;
pub mod repo;
pub mod storage;
// Public as a module: `cider_storage::test_util` is the name tests cite, and a
// flat `storage` re-export would sit beside `pub mod storage`.
#[cfg(any(test, feature = "test-util"))]
pub mod test_util;
pub mod where_builder;

pub use config::{DB_FILE_NAME, StorageConfig};
pub use error::StorageError;
pub use grab_gate::{GrabClaim, GrabRegistration, SettledGrabs};
pub use migrate::{MIGRATOR, run as run_migrations};
pub use pool::Pool;
pub use redact::ClientReportedError;
pub use repo::*;
pub use storage::Storage;
pub use where_builder::{MovieFilter, SeriesFilter};

#[cfg(feature = "auth")]
pub use auth::SqliteSessionStore;
