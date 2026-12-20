//! The pieces every acquisition-status read shares: the clock, the re-search
//! interval, the in-flight check, and the item's listed rows.

use cider_common::error::CiderError;
use cider_core::{GrabTargetKind, SearchCadence};
use cider_search::{AdapterCache, searched_for};
use cider_storage::{ActivitySubject, BlocklistEntry, GrabRecord, Storage};
use jiff::{SignedDuration, Timestamp};

use crate::acquisition_routes::view::{
    AcquisitionRecords, LastSearchOutcomeView, SkippedIndexerView,
};
use crate::library_state::{downloading_targets, in_flight_handles};
use crate::ws::EventHub;

const RECENT_FAILURES_SHOWN: usize = 5;
const BLOCKLISTED_SHOWN: usize = 10;
const JUDGED_SHOWN: usize = 10;

/// Whether the open grab of library target `(kind, id)` is in flight in the
/// download client.
pub async fn target_in_flight(
    storage: &Storage,
    clients: &AdapterCache,
    hub: &EventHub,
    kind: GrabTargetKind,
    id: i64,
) -> Result<bool, CiderError> {
    let handles = in_flight_handles(storage, clients, hub).await;
    Ok(downloading_targets(storage, &handles)
        .await?
        .contains(&(kind, id)))
}

/// The loops' re-search cadence, over the re-search interval they read each
/// cycle.
pub async fn cadence(storage: &Storage) -> Result<SearchCadence, CiderError> {
    Ok(SearchCadence::new(SignedDuration::from_secs(
        storage
            .webhooks_settings()
            .get()
            .await?
            .rss_min_recheck_secs,
    )))
}

/// The rows an item's view lists, as its route loaded them.
pub struct ItemRows {
    pub grabs: Vec<GrabRecord>,
    pub blocklisted: Vec<BlocklistEntry>,
    /// The album's judged grabs; empty for a movie or an episode.
    pub judged: Vec<GrabRecord>,
    /// The subjects whose newest search outcome is the item's: the item, and
    /// for an episode also its season.
    pub outcome_subjects: Vec<ActivitySubject>,
}

/// The view's lists: the item's newest failed grabs, blocklisted releases and
/// judged releases, each with its full count, every enabled indexer the search
/// of a `target` item fans out to and skips, sitting out for a failure or
/// slowed down by its site, and how the item's last search ended.
pub async fn records(
    storage: &Storage,
    target: GrabTargetKind,
    rows: ItemRows,
    now: Timestamp,
) -> Result<AcquisitionRecords, CiderError> {
    let ItemRows {
        grabs,
        blocklisted,
        judged,
        outcome_subjects,
    } = rows;
    let last_outcome = storage
        .activity_events()
        .latest_search_outcome(&outcome_subjects)
        .await?
        .map(LastSearchOutcomeView::from);
    let now = now.as_second();
    let skipped_sources = storage
        .indexers()
        .list()
        .await?
        .into_iter()
        .filter(|indexer| indexer.enabled && searched_for(target.media_type(), indexer.kind))
        .filter_map(|indexer| SkippedIndexerView::at(indexer, now))
        .collect();
    let (recent_failures, failures_total) = shown(
        grabs.into_iter().filter(GrabRecord::is_failed),
        RECENT_FAILURES_SHOWN,
    );
    let (blocklisted, blocklisted_total) = shown(blocklisted, BLOCKLISTED_SHOWN);
    let (judged, judged_total) = shown(judged, JUDGED_SHOWN);
    Ok(AcquisitionRecords {
        recent_failures,
        failures_total,
        blocklisted,
        blocklisted_total,
        judged,
        judged_total,
        skipped_sources,
        last_outcome,
    })
}

fn shown<T, V: From<T>>(rows: impl IntoIterator<Item = T>, limit: usize) -> (Vec<V>, u32) {
    let mut views = Vec::new();
    let mut total: u32 = 0;
    for row in rows {
        if views.len() < limit {
            views.push(V::from(row));
        }
        total = total.saturating_add(1);
    }
    (views, total)
}

#[cfg(test)]
mod tests {
    use cider_core::{GrabTargetKind, TrackerKind};

    use super::{searched_for, shown};

    #[test]
    fn only_an_album_search_reaches_a_soulseek_indexer() {
        let searches = |target: GrabTargetKind, kind| searched_for(target.media_type(), kind);
        assert!(searches(GrabTargetKind::Album, TrackerKind::Soulseek));
        assert!(searches(GrabTargetKind::Album, TrackerKind::Torznab));
        assert!(!searches(GrabTargetKind::Movie, TrackerKind::Soulseek));
        assert!(!searches(GrabTargetKind::Series, TrackerKind::Soulseek));
        assert!(searches(GrabTargetKind::Movie, TrackerKind::Torznab));
        assert!(searches(GrabTargetKind::Series, TrackerKind::Rutracker));
    }

    #[test]
    fn a_list_keeps_its_first_rows_and_counts_them_all() {
        assert_eq!((vec![1, 2, 3], 7), shown::<i32, i32>(1..=7, 3));
        assert_eq!((vec![1, 2], 2), shown::<i32, i32>(1..=2, 3));
        assert_eq!((Vec::new(), 0), shown::<i32, i32>(Vec::new(), 3));
    }
}
