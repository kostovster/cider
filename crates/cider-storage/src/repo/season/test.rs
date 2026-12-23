#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use super::{NewSeason, SearchCycle, StorageError};
use crate::repo::episode::NewEpisode;
use crate::repo::series::NewSeries;
use crate::storage::Storage;
use crate::test_util::{self, Placement, TestStorage, storage};
use cider_core::{MediaType, QualityTier};
use std::collections::HashMap;

async fn series(storage: &Storage, tvdb: u32) -> i64 {
    let placement = Placement::seed(
        storage,
        &format!("/data/tv-{tvdb}"),
        test_util::quality_profile(
            &format!("Test-{tvdb}"),
            MediaType::Tv,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    let created = storage
        .series()
        .create(&NewSeries {
            year: Some(2008),
            ..test_util::new_series(tvdb, &format!("Series {tvdb}"), placement)
        })
        .await
        .expect("series");
    created.id
}

#[tokio::test]
async fn create_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series_id = series(&storage, 1).await;
    let repo = storage.seasons();
    let created = repo
        .create(&NewSeason {
            series_id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!(1, loaded.number);
    assert!(loaded.monitored);
}

#[tokio::test]
async fn duplicate_series_number_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series_id = series(&storage, 1).await;
    let repo = storage.seasons();
    repo.create(&NewSeason {
        series_id,
        number: 1,
        monitored: true,
    })
    .await
    .expect("first");
    let err = repo
        .create(&NewSeason {
            series_id,
            number: 1,
            monitored: false,
        })
        .await
        .expect_err("UNIQUE(series_id, number) must reject a duplicate");
    assert!(matches!(err, StorageError::AlreadyExists(_)), "got {err:?}");
}

#[tokio::test]
async fn create_with_unknown_series_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let err = storage
        .seasons()
        .create(&NewSeason {
            series_id: 9_999,
            number: 1,
            monitored: true,
        })
        .await;
    assert!(err.is_err(), "unknown series_id must violate the FK");
}

#[tokio::test]
async fn by_series_orders_by_number() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series_id = series(&storage, 1).await;
    let repo = storage.seasons();
    repo.create(&NewSeason {
        series_id,
        number: 2,
        monitored: true,
    })
    .await
    .expect("s2");
    repo.create(&NewSeason {
        series_id,
        number: 1,
        monitored: true,
    })
    .await
    .expect("s1");
    let listed = repo.by_series(series_id).await.expect("by_series");
    assert_eq!(vec![1, 2], vec![listed[0].number, listed[1].number]);
}

#[tokio::test]
async fn numbers_are_the_seasons_of_that_series_only() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, other_id) = (series(&storage, 1).await, series(&storage, 2).await);
    let repo = storage.seasons();
    let mut ids = Vec::new();
    for (series_id, number) in [(series_id, 0), (series_id, 3), (other_id, 1)] {
        let season = repo
            .create(&NewSeason {
                series_id,
                number,
                monitored: true,
            })
            .await
            .expect("season");
        ids.push(season.id);
    }

    let numbers = repo.numbers(series_id).await.expect("numbers");

    assert_eq!(
        vec![Some(0), Some(3), None],
        ids.iter()
            .map(|&id| numbers.number_of(id))
            .collect::<Vec<_>>(),
        "the series' own seasons read their numbers; another series' season reads none",
    );
}

#[tokio::test]
async fn by_series_and_number_finds_only_that_series_season() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, other_id) = (series(&storage, 1).await, series(&storage, 2).await);
    let repo = storage.seasons();
    let season = |series_id, number| NewSeason {
        series_id,
        number,
        monitored: true,
    };
    let held = repo.create(&season(series_id, 2)).await.expect("season 2");
    repo.create(&season(other_id, 5)).await.expect("season 5");

    let found = (
        repo.by_series_and_number(series_id, 2).await.expect("read"),
        repo.by_series_and_number(series_id, 3).await.expect("read"),
        repo.by_series_and_number(series_id, 5).await.expect("read"),
    );

    assert_eq!(
        (Some(held), None, None),
        found,
        "the series' own season is found; a number it lacks, and another series' season, are not",
    );
}

#[tokio::test]
async fn by_series_empty_when_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series_id = series(&storage, 1).await;
    let listed = storage
        .seasons()
        .by_series(series_id)
        .await
        .expect("by_series");
    assert!(listed.is_empty());
}

#[tokio::test]
async fn set_monitored_with_episodes_flips_the_season_and_only_its_episodes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series_id = series(&storage, 1).await;
    let mut seasons = Vec::new();
    for number in [1, 2] {
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id,
                number,
                monitored: false,
            })
            .await
            .expect("season");
        for episode in [1, 2] {
            storage
                .episodes()
                .create(&NewEpisode {
                    series_id,
                    season_id: season.id,
                    number: episode,
                    absolute_number: None,
                    title: None,
                    aired_at: None,
                    monitored: false,
                })
                .await
                .expect("episode");
        }
        seasons.push(season.id);
    }

    storage
        .seasons()
        .set_monitored_with_episodes(seasons[0], true)
        .await
        .expect("toggle");

    let mut flags = Vec::new();
    for season_id in &seasons {
        let season = storage
            .seasons()
            .by_id(*season_id)
            .await
            .expect("season read")
            .expect("season row");
        let episodes: Vec<bool> = storage
            .episodes()
            .by_series(series_id)
            .await
            .expect("episodes")
            .into_iter()
            .filter(|episode| episode.season_id == *season_id)
            .map(|episode| episode.monitored)
            .collect();
        flags.push((season.monitored, episodes));
    }
    assert_eq!(
        vec![(true, vec![true, true]), (false, vec![false, false])],
        flags,
        "the toggled season and its episodes flip; the other season stays as it was",
    );
}

#[tokio::test]
async fn an_empty_search_cycle_counts_up_and_a_grab_of_an_episode_resets_its_season() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series_id = series(&storage, 1).await;
    let repo = storage.seasons();
    let mut seasons = Vec::new();
    for number in 1..=2 {
        seasons.push(
            repo.create(&NewSeason {
                series_id,
                number,
                monitored: true,
            })
            .await
            .expect("season")
            .id,
        );
    }
    let episode = storage
        .episodes()
        .create(&NewEpisode {
            series_id,
            season_id: seasons[0],
            number: 1,
            absolute_number: None,
            title: None,
            aired_at: None,
            monitored: true,
        })
        .await
        .expect("episode")
        .id;

    repo.note_search_cycle(&seasons, SearchCycle::Empty)
        .await
        .expect("first cycle");
    repo.note_search_cycle(&seasons, SearchCycle::Empty)
        .await
        .expect("second cycle");
    let counted = repo.empty_search_cycles(series_id).await.expect("counts");
    repo.reset_empty_search_cycles(&[episode])
        .await
        .expect("reset");
    let reset = repo.empty_search_cycles(series_id).await.expect("counts");

    assert_eq!(
        (
            HashMap::from([(seasons[0], 2), (seasons[1], 2)]),
            HashMap::from([(seasons[0], 0), (seasons[1], 2)]),
        ),
        (counted, reset),
        "both seasons count two empty cycles; the grabbed episode's season starts again",
    );
}

#[tokio::test]
async fn a_pass_that_missed_sources_counts_its_cycle_once_the_two_before_it_missed_too() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series_id = series(&storage, 1).await;
    let repo = storage.seasons();
    let season = repo
        .create(&NewSeason {
            series_id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("season")
        .id;
    let passes = [
        SearchCycle::EmptyMissingSources,
        SearchCycle::EmptyMissingSources,
        SearchCycle::EmptyMissingSources,
        SearchCycle::EmptyMissingSources,
        SearchCycle::Empty,
        SearchCycle::EmptyMissingSources,
        SearchCycle::SourcesUnavailable,
        SearchCycle::EmptyMissingSources,
    ];
    let mut counts = Vec::new();
    for pass in passes {
        repo.note_search_cycle(&[season], pass)
            .await
            .expect("the pass is weighed");
        counts.push(
            repo.empty_search_cycles(series_id)
                .await
                .expect("counts")
                .get(&season)
                .copied()
                .expect("the season's count"),
        );
    }

    assert_eq!(
        vec![0, 0, 1, 2, 3, 3, 3, 4],
        counts,
        "a pass that missed sources counts only after two passes that missed them; a pass \
             that missed none counts and starts the run again, and one no source could answer \
             counts nothing but lengthens the run",
    );
}
