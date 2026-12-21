//! `GET /api/episodes/{id}/acquisition` — why an episode is or is not
//! downloading, with its season.

use std::collections::HashSet;

use axum::Json;
use axum::extract::{Path, State};
use cider_common::error::CiderError;
use cider_core::{EpisodeAiring, GrabTargetKind, SearchedItem, Sought};
use cider_search::AdapterCache;
use cider_storage::{ActivitySubject, BlocklistEntry, RetryScope, Storage};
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
    State(clients): State<AdapterCache>,
    Path(id): Path<i64>,
) -> Result<Json<AcquisitionStatusView>, CiderError> {
    episode_status(&storage, &clients, &hub, id, time::now_whole_second())
        .await
        .map(Json)
}

// Its grabs are the ones its history links to — a season pack included — and its blocklisted releases are its series' entries for those grabs.
async fn episode_status(
    storage: &Storage,
    clients: &AdapterCache,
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
    let has_file = !storage.episode_files().for_episode(id).await?.is_empty();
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
    let retries = storage
        .grab_history()
        .retries_owed(RetryScope::Series(series_id), now)
        .await?;
    let facts = AcquisitionFacts {
        monitored: episode.monitored,
        state: cider_core::episode_state(has_file, open, airing, now),
        upcoming: AcquisitionGate::episode_airing(airing, now)
            .into_iter()
            .collect(),
        open_grab: open,
        in_flight: open && episode_in_flight(storage, clients, hub, series_id, id).await?,
        better_copy: None,
        optional_missing: 0,
        failures: storage.episode_history().consecutive_failures(id).await?,
        searched: SearchedItem {
            last_search_at: storage.episodes().last_search_at(id).await?,
            sought: Sought::Missing {
                since: airing.missing_since(series.added_at),
            },
            owes_retry: retries.contains(&id),
        },
        scope_last_search_at: series.last_search_at,
        cadence: shared::cadence(storage).await?,
    };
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
    clients: &AdapterCache,
    hub: &EventHub,
    series_id: i64,
    episode_id: i64,
) -> Result<bool, CiderError> {
    let handles = in_flight_handles(storage, clients, hub).await;
    Ok(
        crate::library_state::downloading_episode_ids(storage, &handles, series_id)
            .await?
            .contains(&episode_id),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_common::error::CiderError;
    use cider_common::rfc3339;
    use cider_core::{EpisodeHistoryKind, GrabTargetKind, MediaType, SeriesStatus, TvdbId};
    use cider_search::AdapterCache;
    use cider_storage::test_util::{Placement, TestStorage, at, storage};
    use cider_storage::{
        ActivitySubject, GrabTarget, NewEpisode, NewEpisodeHistory, NewSeason, NewSeries, Storage,
        TargetSearchOutcome,
    };

    use super::episode_status;
    use crate::acquisition_routes::fixtures::{HOUR, blocklist, grab};
    use crate::acquisition_routes::view::{
        AcquisitionGate, AcquisitionStatusView, AcquisitionVerdict, BlocklistedReleaseView,
        EpisodeSeasonView, FailedGrabView, LastSearchOutcomeView, SearchResultView,
    };
    use crate::ws::EventHub;

    async fn series(storage: &Storage, aired_at: i64) -> (i64, i64, [i64; 2]) {
        let Placement {
            root_folder_id,
            quality_profile_id,
        } = Placement::on_seeded_profile(storage, MediaType::Tv, "/data/tv").await;
        let series = storage
            .series()
            .create(&NewSeries {
                tvdb_id: TvdbId::try_from(81_189_u32).expect("tvdb"),
                tmdb_id: None,
                imdb_id: None,
                title: "Breaking Bad".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(2008),
                status: SeriesStatus::Ended,
                overview: None,
                network: None,
                poster_url: None,
                backdrop_url: None,
                quality_profile_id,
                root_folder_id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("series")
            .id;
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: series,
                number: 2,
                monitored: true,
            })
            .await
            .expect("season")
            .id;
        let mut episodes = [0; 2];
        for (number, slot) in (1_u16..).zip(episodes.iter_mut()) {
            *slot = storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series,
                    season_id: season,
                    number,
                    absolute_number: None,
                    title: None,
                    aired_at: Some(at(aired_at)),
                    monitored: true,
                })
                .await
                .expect("episode")
                .id;
        }
        (series, season, episodes)
    }

    async fn covers(storage: &Storage, episode_id: i64, grab_id: i64, created_at: i64) {
        storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: None,
                quality: None,
                error: None,
                grab_id: Some(grab_id),
                created_at: at(created_at),
            })
            .await
            .expect("grabbed history");
    }

    async fn status_of(storage: &Storage, id: i64, now: i64) -> AcquisitionStatusView {
        episode_status(
            storage,
            &AdapterCache::default(),
            &EventHub::new(),
            id,
            at(now),
        )
        .await
        .expect("episode status")
    }

    // A season pack's outcome is stored on the season, so an episode shows
    // whichever of its own and its season's outcomes was recorded last.
    #[tokio::test]
    async fn an_episode_shows_the_newer_of_its_own_and_its_seasons_outcomes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_series, season, [episode, sibling]) = series(&storage, HOUR).await;
        record(
            &storage,
            ActivitySubject::Episode(episode),
            TargetSearchOutcome::NoResults,
            10,
        )
        .await;
        let own = status_of(&storage, episode, 13 * HOUR).await.last_outcome;
        record(
            &storage,
            ActivitySubject::Season(season),
            TargetSearchOutcome::AllBlocklisted { candidates: 2 },
            11,
        )
        .await;

        assert_eq!(
            (
                Some(LastSearchOutcomeView {
                    since: rfc3339::print(at(10 * HOUR)),
                    season_pack: false,
                    result: SearchResultView::NoResults {
                        missed_sources: Vec::new(),
                    },
                }),
                Some(LastSearchOutcomeView {
                    since: rfc3339::print(at(11 * HOUR)),
                    season_pack: true,
                    result: SearchResultView::AllBlocklisted {
                        candidates: 2,
                        missed_sources: Vec::new(),
                    },
                }),
                Some(LastSearchOutcomeView {
                    since: rfc3339::print(at(11 * HOUR)),
                    season_pack: true,
                    result: SearchResultView::AllBlocklisted {
                        candidates: 2,
                        missed_sources: Vec::new(),
                    },
                }),
            ),
            (
                own,
                status_of(&storage, episode, 13 * HOUR).await.last_outcome,
                status_of(&storage, sibling, 13 * HOUR).await.last_outcome,
            ),
            "the season-pack outcome is newer, and every episode of the season shows it",
        );
    }

    async fn record(
        storage: &Storage,
        subject: ActivitySubject,
        outcome: TargetSearchOutcome,
        hour: i64,
    ) {
        storage
            .activity_events()
            .record_search_outcome(subject, &outcome.into(), at(hour * HOUR))
            .await
            .expect("record the outcome");
    }

    #[tokio::test]
    async fn an_unknown_episode_is_not_found() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let result = episode_status(
            &storage,
            &AdapterCache::default(),
            &EventHub::new(),
            999,
            at(HOUR),
        )
        .await;
        assert!(matches!(result, Err(CiderError::NotFound)), "{result:?}");
    }

    #[tokio::test]
    async fn an_unaired_episode_names_its_air_date_and_its_season() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_series, season, [episode, _]) = series(&storage, 30 * HOUR).await;

        let view = status_of(&storage, episode, 13 * HOUR).await;
        assert_eq!(
            (
                AcquisitionVerdict::Waiting,
                vec![AcquisitionGate::NotAired {
                    aired_at: rfc3339::print(at(30 * HOUR)),
                }],
                Some(EpisodeSeasonView {
                    id: season,
                    number: 2,
                    monitored: true,
                }),
            ),
            (view.verdict, view.gates, view.season),
        );
    }

    #[tokio::test]
    async fn an_episode_is_scheduled_from_its_own_last_search() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series, _season, [episode, _]) = series(&storage, HOUR).await;
        storage
            .series()
            .mark_searched(series, at(11 * HOUR))
            .await
            .expect("stamp the series");
        storage
            .episodes()
            .mark_searched(&[episode], at(12 * HOUR))
            .await
            .expect("stamp the episode");

        let view = status_of(&storage, episode, 13 * HOUR).await;
        assert_eq!(
            (
                Some(rfc3339::print(at(12 * HOUR))),
                Some(rfc3339::print(at(16 * HOUR))),
            ),
            (view.last_search_at, view.next_search_at),
        );
    }

    // An undated episode airs with its season: before any of the season's
    // episodes has aired it waits for the season, after that it is searched.
    #[tokio::test]
    async fn an_undated_episode_waits_until_its_season_has_an_aired_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series, season, _episodes) = series(&storage, 30 * HOUR).await;
        let undated = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series,
                season_id: season,
                number: 3,
                absolute_number: None,
                title: None,
                aired_at: None,
                monitored: true,
            })
            .await
            .expect("undated episode")
            .id;

        let before = status_of(&storage, undated, 13 * HOUR).await;
        let after = status_of(&storage, undated, 31 * HOUR).await;

        assert_eq!(
            (
                (
                    AcquisitionVerdict::Waiting,
                    vec![AcquisitionGate::SeasonNotAired]
                ),
                (AcquisitionVerdict::Searching, Vec::new()),
            ),
            ((before.verdict, before.gates), (after.verdict, after.gates),),
        );
    }

    #[tokio::test]
    async fn an_episode_lists_only_the_grabs_that_covered_it_and_their_blocklist() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series, _season, [first, second]) = series(&storage, HOUR).await;
        let target = GrabTarget {
            kind: GrabTargetKind::Series,
            id: series,
        };
        let pack = grab(&storage, "rid-pack", target, 2 * HOUR, Some("unusable")).await;
        let single = grab(&storage, "rid-single", target, 3 * HOUR, Some("stalled")).await;
        covers(&storage, first, pack, 2 * HOUR).await;
        covers(&storage, second, pack, 2 * HOUR).await;
        covers(&storage, second, single, 3 * HOUR).await;
        let blocked = blocklist(&storage, "rid-pack", target, 4 * HOUR).await;
        blocklist(&storage, "rid-single", target, 5 * HOUR).await;

        let view = status_of(&storage, first, 13 * HOUR).await;
        assert_eq!(
            (
                vec![FailedGrabView {
                    id: pack,
                    release_title: "rid-pack.1080p".to_owned(),
                    indexer: Some("tracker".to_owned()),
                    grabbed_at: 2 * HOUR,
                    failure_reason: Some("unusable".to_owned()),
                }],
                vec![BlocklistedReleaseView {
                    id: blocked,
                    release_id: "rid-pack".to_owned(),
                    release_title: Some("rid-pack.1080p".to_owned()),
                    reason: "stalled".to_owned(),
                    indexer: Some("tracker".to_owned()),
                    blocklisted_at: 4 * HOUR,
                }],
            ),
            (view.recent_failures, view.blocklisted),
            "the season pack covered episode 1; the single grab covered only episode 2",
        );
        assert_eq!(AcquisitionVerdict::Searching, view.verdict);
    }
}
