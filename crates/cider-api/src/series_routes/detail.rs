//! One series as its page shows it, put together from what storage holds.

use std::collections::HashMap;

use cider_common::error::CiderError;
use cider_core::{
    MonitoredChild, NewSeasons, SeasonAirDates, SeasonStart, SeriesStatus, episode_state, rollup,
};
use cider_storage::{ActivitySubjectKind, Storage};
use jiff::Timestamp;

use crate::library_state::InFlight;
use crate::series_routes::port::{SeasonWithCounts, SeriesDetail};
use crate::series_routes::view::{SeasonReads, SeriesDetailView, ToCome};

/// `detail` as the series page serves it.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub async fn series_detail(
    storage: &Storage,
    detail: SeriesDetail,
    in_flight: &InFlight,
    now: Timestamp,
) -> Result<SeriesDetailView, CiderError> {
    let id = detail.series.id;
    let episodes = storage.episodes().by_series_with_file_presence(id).await?;
    let downloading = in_flight.episodes_of(storage, id).await?;
    let air_dates = SeasonAirDates::from_episodes(episodes.iter().map(|row| &row.episode));
    let mut season_children: HashMap<i64, Vec<MonitoredChild>> = HashMap::new();
    for row in &episodes {
        let episode = &row.episode;
        let airing = air_dates.airing(episode.season_id, episode.aired_at);
        season_children
            .entry(episode.season_id)
            .or_default()
            .push(MonitoredChild {
                state: episode_state(row.has_file, downloading.contains(&episode.id), airing, now),
                monitored: episode.monitored,
            });
    }
    let missing_episodes = storage
        .episodes()
        .monitored_counts_for_series(&[id], &downloading, now.as_second())
        .await?
        .get(&id)
        .map_or(0, |counts| counts.aired_missing_count);
    let to_come = storage
        .episodes()
        .list_facets_for_series(&[id], now.as_second())
        .await?
        .get(&id)
        .map_or_else(ToCome::default, |facets| ToCome {
            next_airing: facets.next_airing,
            announced_season: facets.announced_season,
        });
    let reads = season_reads(storage, &detail, &season_children).await?;
    let new_seasons = new_seasons_of(&detail, &air_dates, now);
    Ok(SeriesDetailView::assemble(
        detail,
        rollup(season_children.into_values().flatten()).into(),
        missing_episodes,
        to_come,
        new_seasons,
        &reads,
    ))
}

async fn season_reads(
    storage: &Storage,
    detail: &SeriesDetail,
    children: &HashMap<i64, Vec<MonitoredChild>>,
) -> Result<SeasonReads, CiderError> {
    let empty_cycles = storage
        .seasons()
        .empty_search_cycles(detail.series.id)
        .await?;
    let unmonitored: Vec<i64> = detail
        .seasons
        .iter()
        .filter(|season| !season.season.monitored)
        .map(|season| season.season.id)
        .collect();
    Ok(SeasonReads {
        states: children
            .iter()
            .map(|(season_id, children)| (*season_id, rollup(children.iter().copied()).into()))
            .collect(),
        best_quality_reached: storage
            .cutoff()
            .best_quality_reached(ActivitySubjectKind::Season, &unmonitored)
            .await?,
        pack_fallbacks: children
            .iter()
            .filter(|(season_id, children)| {
                cider_core::takes_pack_fallback(
                    empty_cycles.get(*season_id).copied().unwrap_or_default(),
                    children
                        .iter()
                        .filter(|child| child.monitored)
                        .map(|child| child.state),
                )
            })
            .map(|(season_id, _children)| *season_id)
            .collect(),
    })
}

fn new_seasons_of(
    detail: &SeriesDetail,
    air_dates: &SeasonAirDates,
    now: Timestamp,
) -> Option<NewSeasons> {
    (!matches!(detail.series.status, SeriesStatus::Ended)).then(|| {
        NewSeasons::of(
            detail.monitors_new_seasons,
            detail
                .seasons
                .iter()
                .map(|SeasonWithCounts { season, .. }| SeasonStart {
                    number: season.number,
                    monitored: season.monitored,
                    started: air_dates.airing(season.id, None).has_aired(now),
                }),
        )
    })
}
