//! Series as the series list shows them, put together from what storage holds.

use cider_common::error::CiderError;
use cider_core::{GrabTargetKind, LibraryState};
use cider_storage::{SeriesMonitoredCounts, Storage};
use jiff::Timestamp;

use crate::library_state::{InFlight, LibraryStateView};
use crate::series_routes::port::SeriesWithCounts;
use crate::series_routes::view::{SeriesCounts, SeriesView, ToCome};

/// Each of `series` as the series list serves it, in their order.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub async fn series_views(
    storage: &Storage,
    series: Vec<SeriesWithCounts>,
    in_flight: &InFlight,
    now: Timestamp,
) -> Result<Vec<SeriesView>, CiderError> {
    let ids: Vec<i64> = series.iter().map(|row| row.series.id).collect();
    let downloading_episodes = in_flight.episodes_among(storage, &ids).await?;
    let counts = storage
        .episodes()
        .monitored_counts_for_series(&ids, &downloading_episodes, now.as_second())
        .await?;
    Ok(series
        .into_iter()
        .map(|row| {
            let is_downloading = in_flight.has(GrabTargetKind::Series, row.series.id);
            let state = series_list_state(counts.get(&row.series.id), is_downloading);
            let missing_episodes = counts
                .get(&row.series.id)
                .map_or(0, |c| c.aired_missing_count);
            SeriesView::with_counts(
                row.series,
                SeriesCounts {
                    downloaded_episodes: row.downloaded_episodes,
                    total_episodes: row.total_episodes,
                    season_count: row.season_count,
                    missing_episodes,
                },
                ToCome {
                    next_airing: row.next_airing,
                    announced_season: row.announced_season,
                },
                state,
            )
        })
        .collect())
}

// Equivalent to `rollup`ing the series' monitored episodes, computed from the one aggregate pass instead of per-episode.
fn series_list_state(
    counts: Option<&SeriesMonitoredCounts>,
    is_downloading: bool,
) -> LibraryStateView {
    let state = if is_downloading {
        LibraryState::Downloading
    } else if counts.is_some_and(|c| c.aired_missing_count > 0) {
        LibraryState::Missing
    } else if counts.is_some_and(|c| c.future_monitored_count > 0) {
        LibraryState::Upcoming
    } else {
        LibraryState::Available
    };
    state.into()
}
