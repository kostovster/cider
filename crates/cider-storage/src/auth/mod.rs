//! Storage-side admin-auth wiring.
//!
//! Hosts [`SqliteSessionStore`], the SQLite implementation of
//! `cider_common::auth::session::SessionStore`. The trait lives in
//! `cider-common`; the implementation belongs here, next to the
//! [`crate::repo::session::SessionRepo`] it persists through. Gated behind the
//! crate's `auth` feature so a plain build pulls none of the crypto graph.

pub mod session_store;

pub use session_store::SqliteSessionStore;
