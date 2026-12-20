//! The library-change publish port.
//!
//! `cider-events` is the one crate `cider-api` and `cider-requests` both
//! depend on unconditionally, so the seam that lets the request approval
//! path push a `/ws` `library.update` frame lives here rather
//! than in `cider-api`.

use cider_core::MediaType;

/// Whether a library row appeared, disappeared or gained a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryChangeAction {
    /// A row was created (movie / series / artist add).
    Added,
    /// A row was deleted.
    Removed,
    /// A file was recorded under the row.
    Changed,
}

/// A library add, remove or change notification.
///
/// Carries which library changed, what happened, and the affected row id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibraryChange {
    /// The changed library.
    pub media_type: MediaType,
    /// What happened to the row.
    pub action: LibraryChangeAction,
    /// The affected library row id.
    pub id: i64,
}

impl LibraryChange {
    /// Build a change notice for `media_type`, keyed by the row `id`.
    #[must_use]
    pub const fn new(media_type: MediaType, action: LibraryChangeAction, id: i64) -> Self {
        Self {
            media_type,
            action,
            id,
        }
    }
}

/// Broadcasts a [`LibraryChange`] to any live library viewers.
pub trait LibraryPublisher: Send + Sync {
    /// Broadcast `change` to every current library viewer. Fire-and-forget: a
    /// broadcast with no live receivers is a no-op, never an error.
    fn publish_library(&self, change: LibraryChange);
}

/// The default [`LibraryPublisher`] for tests and any construction the
/// composition root has not wired the real hub into: it drops every change.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopLibraryPublisher;

impl LibraryPublisher for NoopLibraryPublisher {
    fn publish_library(&self, _change: LibraryChange) {}
}
