//! Scheduled episode-list sync for continuing and upcoming series.

use std::collections::BTreeSet;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};

use cider_core::MediaType;
use cider_events::LibraryPublisher;
use cider_import::ImportError;
use cider_metadata::{Freshness, MetadataError};
use cider_storage::WebhooksSettings;

use crate::library_publisher;
use crate::tv::TvCollaborators;

// Bounds the per-tick provider load (each refresh is a detail + episodes fetch); the horizon gate bounds the per-series cadence.
const EPISODE_SYNC_MAX_PER_TICK: i64 = 10;

/// What one episode-sync tick observed, logged at tick end.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncMetrics {
    /// The series that gained a season or an episode.
    pub grown: BTreeSet<i64>,
    /// Due candidates examined this tick (already capped).
    pub considered: usize,
    /// Series successfully refreshed (metadata + children reconciled).
    pub refreshed: usize,
    /// New season rows the refreshes inserted, summed across the tick.
    pub new_seasons: usize,
    /// New episode rows the refreshes inserted, summed across the tick.
    pub new_episodes: usize,
    /// Series the provider terminally did not know → stamped only.
    pub stamped_not_found: usize,
    /// Series hit by a transport/storage error → left due, to retry.
    pub errored: usize,
}

/// Run the episode-sync loop forever. Each cycle re-reads its cadence and the
/// per-series horizon, so a change applies without
/// a restart. It tells `library` about each series that gained an episode.
pub async fn run_episode_sync_loop(
    collaborators: Arc<TvCollaborators>,
    library: Arc<dyn LibraryPublisher>,
) {
    let (collaborators, library) = (&collaborators, library.as_ref());
    crate::reload::every(
        || crate::reload::webhooks(collaborators.storage()),
        |settings: &WebhooksSettings| settings.rss_sync_secs.duration(),
        (),
        move |settings: WebhooksSettings, ()| async move {
            let horizon = crate::reload::window(settings.episode_sync_horizon_secs);
            let metrics = episode_sync_once(collaborators, horizon, Timestamp::now()).await;
            library_publisher::publish_changed(library, MediaType::Tv, &metrics.grown);
        },
    )
    .await;
}

/// One episode-sync tick at `now`: refresh every due candidate, taking the
/// provider's cached record when there is one, returning the per-tick metrics
/// (also logged).
pub async fn episode_sync_once(
    collaborators: &TvCollaborators,
    horizon: SignedDuration,
    now: Timestamp,
) -> SyncMetrics {
    let mut metrics = SyncMetrics::default();
    let cutoff = now - horizon;
    let candidates = match collaborators
        .storage()
        .series()
        .list_episode_sync_candidates(cutoff, EPISODE_SYNC_MAX_PER_TICK)
        .await
    {
        Ok(candidates) => candidates,
        Err(err) => {
            tracing::warn!(error = %err, "episode sync: could not list candidates; skipping tick");
            return metrics;
        }
    };
    metrics.considered = candidates.len();
    for series in candidates {
        match collaborators
            .refresh_series_from(series.id, now, Freshness::Cached)
            .await
        {
            Ok(refresh) => {
                metrics.refreshed += 1;
                metrics.new_seasons += refresh.new_seasons;
                metrics.new_episodes += refresh.new_episodes;
                if refresh.new_seasons != 0 || refresh.new_episodes != 0 {
                    metrics.grown.insert(series.id);
                    tracing::info!(
                        series_id = series.id,
                        title = %series.title,
                        new_seasons = refresh.new_seasons,
                        new_episodes = refresh.new_episodes,
                        "episode sync discovered new children",
                    );
                }
            }
            // The provider terminally does not know the id → stamp only, so the
            // series stops being retried until the next horizon window.
            Err(ImportError::Metadata(MetadataError::NotFound)) => {
                match collaborators
                    .storage()
                    .series()
                    .mark_metadata_refreshed(series.id, now)
                    .await
                {
                    Ok(()) => metrics.stamped_not_found += 1,
                    Err(err) => {
                        tracing::warn!(series_id = series.id, error = %err, "episode sync: stamp failed");
                        metrics.errored += 1;
                    }
                }
            }
            // A transport / storage error → no stamp; the series stays due and
            // leads the next tick's candidate list.
            Err(err) => {
                tracing::debug!(series_id = series.id, error = %err, "episode sync: refresh failed; leaving candidate to retry");
                metrics.errored += 1;
            }
        }
    }
    tracing::debug!(?metrics, "episode-sync tick");
    metrics
}

#[cfg(test)]
mod test;
