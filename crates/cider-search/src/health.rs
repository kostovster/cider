//! The webhook an indexer's run of failures announces, and the blocked run the
//! egress policy starts.

use cider_events::{Event, IndexerFailed};
use cider_storage::{IndexerRecord, SitOutChange, SitOutDetail, Storage, StorageError};
use jiff::Timestamp;

use crate::AdapterCache;

/// Record that the egress policy refuses `record`'s stored URL for `reason`,
/// and publish the run it begins on `cache`'s bus; a row already blocked is
/// not written again.
///
/// # Errors
/// The [`StorageError`] of a failed write; nothing is published then.
pub async fn note_blocked_indexer(
    storage: &Storage,
    cache: &AdapterCache,
    record: &IndexerRecord,
    reason: &str,
) -> Result<SitOutChange, StorageError> {
    let change = storage
        .sit_outs()
        .note_blocked(record.id, Timestamp::now().as_second(), reason)
        .await?;
    announce(cache, &record.name, change, reason);
    Ok(change)
}

// After the write that moved the run committed: `cider.indexer.failed.v1` for a run begun under, or turned to, a cause other than a rate limit, with the reason the run stores.
pub fn announce(cache: &AdapterCache, indexer: &str, change: SitOutChange, reason: &str) {
    let Some(events) = cache.events().filter(|_bus| change.announces_failure()) else {
        return;
    };
    let event = Event::IndexerFailed(IndexerFailed {
        indexer: indexer.to_owned(),
        reason: SitOutDetail::new(reason).as_str().to_owned(),
    });
    if let Err(err) = events.publish(event) {
        tracing::warn!(indexer, error = ?err, "could not publish an indexer's failure");
    }
}
