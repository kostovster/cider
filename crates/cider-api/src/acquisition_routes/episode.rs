//! `GET /api/episodes/{id}/acquisition` — why an episode is or is not
//! downloading, with its season.

use std::collections::HashSet;

use axum::Json;
use axum::extract::{Path, State};
use cider_common::error::CiderError;
use cider_core::{
    BetterCopy, Episode, EpisodeAiring, GrabTargetKind, QualityProfile, SearchCadence,
    SearchedItem, SeasonAirDates, Series, Sought,
};
use cider_import::settle;
use cider_storage::{
    ActivitySubject, BlocklistEntry, ConsecutiveFailures, EpisodeWithFile, RetryScope, Storage,
};
use jiff::Timestamp;

use crate::acquisition_routes::shared::{self, ItemRows};
use crate::acquisition_routes::view::{
    AcquisitionFacts, AcquisitionGate, AcquisitionStatusView, EpisodeSeasonView,
};
use crate::config_routes::time;
use crate::library_state::in_flight_handles;
use crate::ws::EventHub;

/// `GET /api/episodes/{id}/acquisition` — why an episode is or is not
/// downloading, with its season.
#[utoipa::path(
    get,
    path = "/api/episodes/{id}/acquisition",
    tag = "series",
    params(("id" = i64, Path, description = "Episode id")),
    responses(
        (status = 200, description = "The episode's acquisition status", body = AcquisitionStatusView),
        (status = 404, description = "No such episode")
    ),
    security(("api_key" = []))
)]
pub async fn episode_acquisition(
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
) -> Result<Json<AcquisitionStatusView>, CiderError> {
    episode_status(&storage, &hub, id, time::now_whole_second())
        .await
        .map(Json)
}

// Its grabs are the ones its history links to — a season pack included — and its blocklisted releases are its series' entries for those grabs.
async fn episode_status(
    storage: &Storage,
    hub: &EventHub,
    id: i64,
    now: Timestamp,
) -> Result<AcquisitionStatusView, CiderError> {
    let Some(episode) = storage.episodes().by_id(id).await? else {
        return Err(CiderError::NotFound);
    };
    let series_id = episode.series_id;
    let Some(series) = storage.series().by_id(series_id).await? else {
        return Err(CiderError::NotFound);
    };
    let held = storage.episode_files().held_by_episodes(&[id]).await?;
    let open = storage
        .episode_history()
        .open_grabbed_episode_ids(series_id)
        .await?
        .contains(&id);
    let season_first_aired = match episode.aired_at {
        Some(_) => None,
        None => {
            storage
                .episodes()
                .season_first_aired(episode.season_id)
                .await?
        }
    };
    let airing = EpisodeAiring::new(episode.aired_at, season_first_aired);
    let holding = if held.is_empty() {
        Holding::Nothing {
            owes_retry: storage
                .grab_history()
                .retries_owed(RetryScope::Series(series_id), now)
                .await?
                .contains(&id),
        }
    } else {
        Holding::Files {
            better_copy: settle::episode_better_copy(
                &series_profile(storage, &series).await?,
                &held,
                id,
            ),
        }
    };
    let facts = episode_facts(
        &episode,
        &series,
        EpisodeRecords {
            airing,
            holding,
            open,
            in_flight: open && episode_in_flight(storage, hub, series_id, id).await?,
            failures: storage.episode_history().consecutive_failures(id).await?,
            last_search_at: storage.episodes().last_search_at(id).await?,
        },
        shared::cadence(storage).await?,
        now,
    );
    let grabs = storage.grab_history().for_episode(id).await?;
    let covering: HashSet<&str> = grabs.iter().map(|grab| grab.release_id.as_str()).collect();
    let blocklisted: Vec<BlocklistEntry> = storage
        .blocklist()
        .for_target(GrabTargetKind::Series, series_id)
        .await?
        .into_iter()
        .filter(|entry| covering.contains(entry.release_id.as_str()))
        .collect();
    let season = storage
        .seasons()
        .by_id(episode.season_id)
        .await?
        .map(|season| EpisodeSeasonView {
            id: season.id,
            number: season.number,
            monitored: season.monitored,
        });
    let records = shared::records(
        storage,
        GrabTargetKind::Series,
        ItemRows {
            grabs,
            blocklisted,
            judged: Vec::new(),
            outcome_subjects: vec![
                ActivitySubject::Episode(id),
                ActivitySubject::Season(episode.season_id),
            ],
        },
        now,
    )
    .await?;
    Ok(AcquisitionStatusView::assemble(
        &facts, records, season, now,
    ))
}

async fn episode_in_flight(
    storage: &Storage,
    hub: &EventHub,
    series_id: i64,
    episode_id: i64,
) -> Result<bool, CiderError> {
    let handles = in_flight_handles(storage, hub).await?;
    Ok(
        crate::library_state::downloading_episode_ids(storage, &handles, series_id)
            .await?
            .contains(&episode_id),
    )
}

/// The monitored episodes of `episodes`, all of series `series_id`, whose
/// search for a better copy the automatic search takes up when its daily turn
/// comes: the ones whose acquisition read answers `upgrading`.
///
/// # Errors
/// [`CiderError::NotFound`] when the series is gone while it holds files,
/// [`CiderError::Internal`] when its quality profile is; a storage error
/// otherwise.
pub(crate) async fn seeking_better_copies(
    storage: &Storage,
    series_id: i64,
    episodes: &[EpisodeWithFile],
    now: Timestamp,
) -> Result<HashSet<i64>, CiderError> {
    Ok(held_facts(storage, series_id, episodes, now)
        .await?
        .into_iter()
        .filter(|(_id, facts)| facts.upgrading(now))
        .map(|(id, _facts)| id)
        .collect())
}

/// Whether the automatic search seeks a better copy of any of `episodes`, all
/// of series `series_id`, also while a grab of one is open or its failures hold
/// the search back.
///
/// # Errors
/// [`CiderError::NotFound`] when the series is gone while it holds files,
/// [`CiderError::Internal`] when its quality profile is; a storage error
/// otherwise.
pub(crate) async fn wants_better_copy(
    storage: &Storage,
    series_id: i64,
    episodes: &[EpisodeWithFile],
    now: Timestamp,
) -> Result<bool, CiderError> {
    Ok(held_facts(storage, series_id, episodes, now)
        .await?
        .iter()
        .any(|(_id, facts)| facts.seeks_better_copy()))
}

// Each monitored episode of `episodes` holding a file, with its facts.
async fn held_facts(
    storage: &Storage,
    series_id: i64,
    episodes: &[EpisodeWithFile],
    now: Timestamp,
) -> Result<Vec<(i64, AcquisitionFacts)>, CiderError> {
    let held_rows: Vec<&EpisodeWithFile> = episodes
        .iter()
        .filter(|row| row.episode.monitored && row.has_file)
        .collect();
    let held_ids: Vec<i64> = held_rows.iter().map(|row| row.episode.id).collect();
    let held = storage.episode_files().held_by_episodes(&held_ids).await?;
    if held.is_empty() {
        return Ok(Vec::new());
    }
    let series = storage
        .series()
        .by_id(series_id)
        .await?
        .ok_or(CiderError::NotFound)?;
    let profile = series_profile(storage, &series).await?;
    let open: HashSet<i64> = storage
        .episode_history()
        .open_grabbed_episode_ids(series_id)
        .await?
        .into_iter()
        .collect();
    let stamps = storage.episodes().last_searched(series_id).await?;
    let cadence = shared::cadence(storage).await?;
    let air_dates = SeasonAirDates::from_episodes(episodes.iter().map(|row| &row.episode));
    let mut held_episodes = Vec::with_capacity(held_rows.len());
    for row in held_rows {
        let id = row.episode.id;
        let facts = episode_facts(
            &row.episode,
            &series,
            EpisodeRecords {
                airing: air_dates.airing(row.episode.season_id, row.episode.aired_at),
                holding: Holding::Files {
                    better_copy: settle::episode_better_copy(&profile, &held, id),
                },
                open: open.contains(&id),
                in_flight: false,
                failures: storage.episode_history().consecutive_failures(id).await?,
                last_search_at: stamps.get(&id).copied(),
            },
            cadence,
            now,
        );
        held_episodes.push((id, facts));
    }
    Ok(held_episodes)
}

// What the read knows of one episode beside its row and its series.
struct EpisodeRecords {
    airing: EpisodeAiring,
    holding: Holding,
    open: bool,
    in_flight: bool,
    failures: ConsecutiveFailures,
    last_search_at: Option<Timestamp>,
}

// Files, with the better copy they may take, or none, owed a search at once
// after a dead post or not.
enum Holding {
    Files { better_copy: Option<BetterCopy> },
    Nothing { owes_retry: bool },
}

// An episode holding a file is sought only for a better copy, on the TV loop's
// visit for better copies, which no series stamp holds back and no dead post
// hurries.
fn episode_facts(
    episode: &Episode,
    series: &Series,
    records: EpisodeRecords,
    cadence: SearchCadence,
    now: Timestamp,
) -> AcquisitionFacts {
    let airing = records.airing;
    let (has_file, better_copy, sought, owes_retry, scope_last_search_at) = match records.holding {
        Holding::Files { better_copy } => (true, better_copy, Sought::BetterCopy, false, None),
        Holding::Nothing { owes_retry } => (
            false,
            None,
            Sought::Missing {
                since: airing.missing_since(series.added_at),
            },
            owes_retry,
            series.last_search_at,
        ),
    };
    AcquisitionFacts {
        monitored: episode.monitored,
        state: cider_core::episode_state(has_file, records.open, airing, now),
        upcoming: AcquisitionGate::episode_airing(airing, now)
            .into_iter()
            .collect(),
        open_grab: records.open,
        in_flight: records.in_flight,
        better_copy,
        optional_missing: 0,
        failures: records.failures,
        searched: SearchedItem {
            last_search_at: records.last_search_at,
            sought,
            owes_retry,
        },
        scope_last_search_at,
        cadence,
    }
}

async fn series_profile(storage: &Storage, series: &Series) -> Result<QualityProfile, CiderError> {
    storage
        .quality_profiles()
        .by_id(series.quality_profile_id)
        .await?
        .map(|record| record.profile)
        .ok_or_else(|| {
            CiderError::Internal(format!(
                "series {} names quality profile {}, which does not exist",
                series.id, series.quality_profile_id
            ))
        })
}

#[cfg(test)]
mod tests;
