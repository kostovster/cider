use std::sync::Arc;

use cider_core::GrabTargetKind;
use tokio::sync::Notify;

/// One wake per media's search loop, so a search owed at once runs without
/// waiting out the loop's period.
#[derive(Debug, Clone, Default)]
pub struct SearchWakes {
    movies: Arc<Notify>,
    series: Arc<Notify>,
    albums: Arc<Notify>,
}

impl SearchWakes {
    /// Wake the search loop of `kind`'s media; wakes before it next waits
    /// coalesce into one.
    pub fn wake(&self, kind: GrabTargetKind) {
        self.of(kind).notify_one();
    }

    /// The wake of the search loop of `kind`'s media.
    #[must_use]
    pub const fn of(&self, kind: GrabTargetKind) -> &Arc<Notify> {
        match kind {
            GrabTargetKind::Movie => &self.movies,
            GrabTargetKind::Series => &self.series,
            GrabTargetKind::Album => &self.albums,
        }
    }
}
