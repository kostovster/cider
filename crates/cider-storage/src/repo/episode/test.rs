#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use super::{
    CalendarEpisode, EpisodeUpdate, NewEpisode, NextAiring, SeriesEpisodeCounts,
    SeriesMonitoredCounts, StorageError,
};
use crate::repo::quality_profile::NewQualityProfile;
use crate::repo::root_folder::NewRootFolder;
use crate::repo::season::NewSeason;
use crate::repo::series::NewSeries;
use crate::storage::Storage;
use crate::test_util::{self, TestStorage, at, storage};
use cider_core::{MediaType, ProfileLanguage, QualityProfile, QualityTier, SeriesStatus, TvdbId};
use jiff::Timestamp;
use std::collections::{BTreeSet, HashMap, HashSet};

async fn season(storage: &Storage, tvdb: u32) -> (i64, i64) {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: format!("/data/tv-{tvdb}"),
            media_type: MediaType::Tv,
            created_at: at(1),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: format!("Test-{tvdb}"),
                media_type: MediaType::Tv,
                allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                preferred_order: vec![QualityTier::WebDl1080p],
                upgrade_allowed: true,
                cutoff: QualityTier::WebDl1080p,
                language: ProfileLanguage::Any,
            },
            created_at: at(1),
        })
        .await
        .expect("profile");
    let series = storage
        .series()
        .create(&NewSeries {
            tvdb_id: TvdbId::try_from(tvdb).expect("tvdb"),
            tmdb_id: None,
            imdb_id: None,
            title: format!("Series {tvdb}"),
            original_title: None,
            original_language: None,
            year: Some(2008),
            status: SeriesStatus::Continuing,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            quality_profile_id: profile.id,
            root_folder_id: root.id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("season");
    (series.id, season.id)
}

fn sample(series_id: i64, season_id: i64, number: u16) -> NewEpisode {
    NewEpisode {
        series_id,
        season_id,
        number,
        absolute_number: Some(number),
        title: Some(format!("Episode {number}")),
        aired_at: Some(at(1_000)),
        monitored: true,
    }
}

#[tokio::test]
async fn create_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let repo = storage.episodes();
    let created = repo
        .create(&sample(series_id, season_id, 1))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!(1, loaded.number);
    assert_eq!(Some(1), loaded.absolute_number);
    assert_eq!(Some(at(1_000)), loaded.aired_at);
}

#[tokio::test]
async fn mark_searched_stamps_only_the_episodes_it_names() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let repo = storage.episodes();
    let mut ids = Vec::new();
    for number in 1..=3 {
        ids.push(
            repo.create(&sample(series_id, season_id, number))
                .await
                .expect("create")
                .id,
        );
    }

    repo.mark_searched(&ids[..2], at(5_000))
        .await
        .expect("mark searched");

    assert_eq!(
        (
            [(ids[0], at(5_000)), (ids[1], at(5_000))]
                .into_iter()
                .collect::<HashMap<_, _>>(),
            Some(at(5_000)),
            None,
        ),
        (
            repo.last_searched(series_id).await.expect("last searched"),
            repo.last_search_at(ids[0]).await.expect("first episode"),
            repo.last_search_at(ids[2]).await.expect("third episode"),
        ),
    );
}

#[tokio::test]
async fn duplicate_season_number_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let repo = storage.episodes();
    repo.create(&sample(series_id, season_id, 1))
        .await
        .expect("first");
    let err = repo
        .create(&sample(series_id, season_id, 1))
        .await
        .expect_err("UNIQUE(season_id, number) must reject a duplicate");
    assert!(matches!(err, StorageError::AlreadyExists(_)), "got {err:?}");
}

#[tokio::test]
async fn create_with_unknown_season_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, _season_id) = season(&storage, 1).await;
    let err = storage
        .episodes()
        .create(&sample(series_id, 9_999, 1))
        .await;
    assert!(err.is_err(), "unknown season_id must violate the FK");
}

#[tokio::test]
async fn a_seasons_first_air_date_is_its_earliest_dated_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let (other_series, other_season) = season(&storage, 2).await;
    let (undated_series, undated_season) = season(&storage, 3).await;
    let repo = storage.episodes();
    for (series, season, number, aired_at) in [
        (series_id, season_id, 1, Some(at(2_000))),
        (series_id, season_id, 2, None),
        (series_id, season_id, 3, Some(at(1_500))),
        (other_series, other_season, 1, Some(at(500))),
        (undated_series, undated_season, 1, None),
    ] {
        repo.create(&NewEpisode {
            aired_at,
            ..sample(series, season, number)
        })
        .await
        .expect("episode");
    }

    assert_eq!(
        (Some(at(1_500)), None, None),
        (
            repo.season_first_aired(season_id)
                .await
                .expect("dated season"),
            repo.season_first_aired(undated_season)
                .await
                .expect("undated season"),
            repo.season_first_aired(9_999).await.expect("no season"),
        ),
        "the earliest dated episode of the season alone; none while nothing is dated",
    );
}

#[tokio::test]
async fn by_series_orders_by_season_then_number() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let repo = storage.episodes();
    repo.create(&sample(series_id, season_id, 2))
        .await
        .expect("e2");
    repo.create(&sample(series_id, season_id, 1))
        .await
        .expect("e1");
    let listed = repo.by_series(series_id).await.expect("by_series");
    assert_eq!(vec![1, 2], vec![listed[0].number, listed[1].number]);
}

#[tokio::test]
async fn by_season_and_number_finds_the_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let repo = storage.episodes();
    let created = repo
        .create(&sample(series_id, season_id, 7))
        .await
        .expect("create");
    let found = repo
        .by_season_and_number(season_id, 7)
        .await
        .expect("by_season_and_number")
        .expect("some");
    assert_eq!(created.id, found.id);
    assert_eq!(
        None,
        repo.by_season_and_number(season_id, 99)
            .await
            .expect("absent number"),
    );
    assert_eq!(
        None,
        repo.by_season_and_number(9_999, 7)
            .await
            .expect("absent season"),
    );
}

#[tokio::test]
async fn for_calendar_returns_half_open_window_sorted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let repo = storage.episodes();
    // aired at 100, 200, 300; window [200, 300) must yield only the 200 one.
    for (number, secs) in [(1_u16, 100_i64), (2, 200), (3, 300)] {
        let mut ep = sample(series_id, season_id, number);
        ep.aired_at = Some(at(secs));
        repo.create(&ep).await.expect("create");
    }
    // An episode with NULL aired_at is never in any window.
    let mut undated = sample(series_id, season_id, 4);
    undated.aired_at = None;
    repo.create(&undated).await.expect("undated");

    let window = repo
        .for_calendar(at(200), at(300), false)
        .await
        .expect("for_calendar");
    assert_eq!(1, window.len(), "[start, end) excludes the end boundary");
    assert_eq!(2, window[0].episode.number);
    // The season join and file-presence subqueries enrich each row: the sole
    // season is number 1 and no files are attached in this fixture.
    assert_eq!(1, window[0].season_number);
    assert!(!window[0].has_file);
    assert_eq!(None, window[0].size_bytes);

    // A wider window returns the 100 and 200 episodes, sorted by air date.
    let wider = repo
        .for_calendar(at(100), at(300), false)
        .await
        .expect("wider");
    assert_eq!(
        vec![1, 2],
        vec![wider[0].episode.number, wider[1].episode.number]
    );
}

#[tokio::test]
async fn for_calendar_respects_monitored_filter() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let repo = storage.episodes();
    let mut monitored = sample(series_id, season_id, 1);
    monitored.aired_at = Some(at(150));
    monitored.monitored = true;
    repo.create(&monitored).await.expect("monitored");
    let mut unmonitored = sample(series_id, season_id, 2);
    unmonitored.aired_at = Some(at(160));
    unmonitored.monitored = false;
    repo.create(&unmonitored).await.expect("unmonitored");

    let all = repo
        .for_calendar(at(100), at(200), false)
        .await
        .expect("all");
    assert_eq!(2, all.len(), "monitored_only=false returns both");

    let only = repo
        .for_calendar(at(100), at(200), true)
        .await
        .expect("only");
    assert_eq!(
        1,
        only.len(),
        "monitored_only=true excludes the unmonitored"
    );
    assert!(only[0].episode.monitored);
}

#[tokio::test]
async fn for_calendar_counts_its_whole_season_and_reads_its_own_last_search() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let (other_series_id, other_season_id) = season(&storage, 2).await;
    let repo = storage.episodes();
    let mut aired = sample(series_id, season_id, 1);
    aired.aired_at = Some(at(150));
    let aired = repo.create(&aired).await.expect("aired");
    let mut unaired = sample(series_id, season_id, 2);
    unaired.aired_at = Some(at(900));
    repo.create(&unaired).await.expect("unaired");
    let mut unmonitored = sample(series_id, season_id, 3);
    unmonitored.aired_at = Some(at(160));
    unmonitored.monitored = false;
    repo.create(&unmonitored).await.expect("unmonitored");
    let mut elsewhere = sample(other_series_id, other_season_id, 1);
    elsewhere.aired_at = Some(at(170));
    let elsewhere = repo.create(&elsewhere).await.expect("elsewhere");
    repo.mark_searched(&[aired.id], at(5_000))
        .await
        .expect("mark searched");

    let rows = repo
        .for_calendar(at(100), at(200), true)
        .await
        .expect("for_calendar");

    assert_eq!(
        vec![
            CalendarEpisode {
                episode: aired,
                season_number: 1,
                has_file: false,
                size_bytes: None,
                season_episode_count: 3,
                last_search_at: Some(at(5_000)),
            },
            CalendarEpisode {
                episode: elsewhere,
                season_number: 1,
                has_file: false,
                size_bytes: None,
                season_episode_count: 1,
                last_search_at: None,
            },
        ],
        rows,
        "each row counts its own season, the unaired and unmonitored episodes too",
    );
}

#[tokio::test]
async fn for_calendar_keeps_an_unmonitored_episode_that_holds_a_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let repo = storage.episodes();
    let mut arrived = sample(series_id, season_id, 1);
    arrived.aired_at = Some(at(150));
    arrived.monitored = false;
    let arrived = repo.create(&arrived).await.expect("arrived");
    let mut dropped = sample(series_id, season_id, 2);
    dropped.aired_at = Some(at(160));
    dropped.monitored = false;
    repo.create(&dropped).await.expect("dropped");
    let file = storage
        .episode_files()
        .create(&test_util::episode_file(
            "/data/tv/s01e01.mkv".to_owned(),
            1_024,
            Some(QualityTier::WebDl1080p),
            None,
            at(170),
        ))
        .await
        .expect("file");
    storage
        .episode_files()
        .attach(file.id, &[arrived.id])
        .await
        .expect("attach");

    let only = repo
        .for_calendar(at(100), at(200), true)
        .await
        .expect("only");

    assert_eq!(
        vec![CalendarEpisode {
            episode: arrived,
            season_number: 1,
            has_file: true,
            size_bytes: Some(1_024),
            season_episode_count: 2,
            last_search_at: None,
        }],
        only,
        "monitored_only=true keeps the episode that holds a file",
    );
}

#[tokio::test]
async fn season_counts_reports_total_and_downloaded_per_season() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let repo = storage.episodes();
    // Three episodes in season 1; attach a file to one of them.
    let e1 = repo
        .create(&sample(series_id, season_id, 1))
        .await
        .expect("e1");
    repo.create(&sample(series_id, season_id, 2))
        .await
        .expect("e2");
    repo.create(&sample(series_id, season_id, 3))
        .await
        .expect("e3");
    let file = storage
        .episode_files()
        .create(&test_util::episode_file(
            "/data/tv/s01e01.mkv".to_owned(),
            1_024,
            Some(QualityTier::WebDl1080p),
            None,
            at(2_000),
        ))
        .await
        .expect("file");
    storage
        .episode_files()
        .attach(file.id, &[e1.id])
        .await
        .expect("attach");

    let counts = repo.season_counts(series_id).await.expect("season_counts");
    assert_eq!(1, counts.len(), "one season with episodes");
    assert_eq!(season_id, counts[0].season_id);
    assert_eq!(3, counts[0].total);
    assert_eq!(1, counts[0].downloaded);
}

// `now` is `at(5_000)`: past `at(1_000)`, future `at(9_000)`.
async fn series_with_gap_shape(
    storage: &Storage,
    tvdb: u32,
    filed: u16,
    aired_missing: u16,
    future: u16,
) -> i64 {
    let (series_id, season_id) = season(storage, tvdb).await;
    let repo = storage.episodes();
    let mut number: u16 = 0;
    for _ in 0..filed {
        number += 1;
        let mut ep = sample(series_id, season_id, number);
        ep.aired_at = Some(at(1_000));
        let created = repo.create(&ep).await.expect("filed episode");
        let file = storage
            .episode_files()
            .create(&test_util::episode_file(
                format!("/data/tv/{tvdb}-e{number}.mkv"),
                1_024,
                Some(QualityTier::WebDl1080p),
                None,
                at(2_000),
            ))
            .await
            .expect("file");
        storage
            .episode_files()
            .attach(file.id, &[created.id])
            .await
            .expect("attach");
    }
    for _ in 0..aired_missing {
        number += 1;
        let mut ep = sample(series_id, season_id, number);
        ep.aired_at = Some(at(1_000));
        repo.create(&ep).await.expect("aired-missing episode");
    }
    for _ in 0..future {
        number += 1;
        let mut ep = sample(series_id, season_id, number);
        ep.aired_at = Some(at(9_000));
        repo.create(&ep).await.expect("future episode");
    }
    series_id
}

#[tokio::test]
async fn monitored_counts_split_missing_from_upcoming_at_the_same_fraction() {
    // Both series read 10/12 downloaded; the plain fraction cannot tell them
    // apart. The monitored-scoped aggregate must: series A's remaining two are
    // one aired-missing + one future (→ missing), series B's are both future
    // (→ upcoming).
    let TestStorage { storage, dir: _dir } = storage().await;
    let series_a = series_with_gap_shape(&storage, 1, 10, 1, 1).await;
    let series_b = series_with_gap_shape(&storage, 2, 10, 0, 2).await;

    let counts = storage
        .episodes()
        .monitored_counts_for_series(&[series_a, series_b], &HashSet::new(), 5_000)
        .await
        .expect("monitored counts");

    assert_eq!(
        Some(&SeriesMonitoredCounts {
            monitored_total: 12,
            monitored_with_file: 10,
            aired_missing_count: 1,
            future_monitored_count: 1,
        }),
        counts.get(&series_a),
        "one aired gap + one future gap reads as a missing 10/12 series",
    );
    assert_eq!(
        Some(&SeriesMonitoredCounts {
            monitored_total: 12,
            monitored_with_file: 10,
            aired_missing_count: 0,
            future_monitored_count: 2,
        }),
        counts.get(&series_b),
        "two future gaps read as an upcoming 10/12 series",
    );
}

#[tokio::test]
async fn monitored_counts_count_an_undated_episode_aired_once_its_season_has_aired() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let aired_season = series_with_gap_shape(&storage, 1, 0, 1, 0).await;
    let future_season = series_with_gap_shape(&storage, 2, 0, 0, 1).await;
    let repo = storage.episodes();
    for series_id in [aired_season, future_season] {
        let season_id = repo.by_series(series_id).await.expect("episodes")[0].season_id;
        let mut undated = sample(series_id, season_id, 9);
        undated.aired_at = None;
        repo.create(&undated).await.expect("undated episode");
    }

    let counts = repo
        .monitored_counts_for_series(&[aired_season, future_season], &HashSet::new(), 5_000)
        .await
        .expect("monitored counts");

    assert_eq!(
        (Some((2, 0)), Some((0, 2))),
        (
            counts
                .get(&aired_season)
                .map(|c| (c.aired_missing_count, c.future_monitored_count)),
            counts
                .get(&future_season)
                .map(|c| (c.aired_missing_count, c.future_monitored_count)),
        ),
        "an undated episode is aired beside an aired one, upcoming beside a future one",
    );
}

#[tokio::test]
async fn monitored_counts_exclude_unmonitored_episodes() {
    // An unmonitored, aired, file-less episode must not inflate the
    // aired-missing count or the monitored total (derived-monitored rollup).
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let repo = storage.episodes();
    let mut monitored = sample(series_id, season_id, 1);
    monitored.aired_at = Some(at(1_000));
    monitored.monitored = true;
    repo.create(&monitored).await.expect("monitored");
    let mut unmonitored = sample(series_id, season_id, 2);
    unmonitored.aired_at = Some(at(1_000));
    unmonitored.monitored = false;
    repo.create(&unmonitored).await.expect("unmonitored");

    let counts = storage
        .episodes()
        .monitored_counts_for_series(&[series_id], &HashSet::new(), 5_000)
        .await
        .expect("monitored counts");

    assert_eq!(
        Some(&SeriesMonitoredCounts {
            monitored_total: 1,
            monitored_with_file: 0,
            aired_missing_count: 1,
            future_monitored_count: 0,
        }),
        counts.get(&series_id),
        "only the one monitored episode is counted",
    );
}

#[tokio::test]
async fn monitored_counts_leave_out_the_episodes_downloading_now() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let series_id = series_with_gap_shape(&storage, 1, 0, 2, 1).await;
    let repo = storage.episodes();
    let episodes = repo.by_series(series_id).await.expect("episodes");
    let downloading: HashSet<i64> = [episodes[0].id, episodes[2].id].into();

    let counts = repo
        .monitored_counts_for_series(&[series_id], &downloading, 5_000)
        .await
        .expect("monitored counts");

    assert_eq!(
        Some((1, 0)),
        counts
            .get(&series_id)
            .map(|c| (c.aired_missing_count, c.future_monitored_count)),
        "an aired and a future episode under a download in flight are neither missing nor future",
    );
}

#[tokio::test]
async fn season_delivery_reads_each_season_by_number_from_its_aired_episodes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_one) = season(&storage, 1).await;
    storage
        .seasons()
        .create(&NewSeason {
            series_id,
            number: 2,
            monitored: true,
        })
        .await
        .expect("season two");
    let repo = storage.episodes();
    let filed = repo
        .create(&sample(series_id, season_one, 1))
        .await
        .expect("filed");
    repo.create(&NewEpisode {
        aired_at: None,
        ..sample(series_id, season_one, 2)
    })
    .await
    .expect("undated");
    let file = storage
        .episode_files()
        .create(&test_util::episode_file(
            "/data/tv/s01e01.mkv".to_owned(),
            1_024,
            Some(QualityTier::WebDl1080p),
            None,
            at(2_000),
        ))
        .await
        .expect("file");
    storage
        .episode_files()
        .attach(file.id, &[filed.id])
        .await
        .expect("attach");

    let delivery = repo
        .season_delivery(series_id, at(5_000))
        .await
        .expect("season delivery");

    assert_eq!(
        vec![(1, (true, true, false)), (2, (false, false, false))],
        delivery
            .iter()
            .map(|(number, season)| (
                *number,
                (
                    season.has_aired(),
                    season.is_partial(),
                    season.is_complete()
                ),
            ))
            .collect::<Vec<_>>(),
        "season 1's undated episode airs with its season and still lacks a file; season 2 \
             has no episode",
    );
}

#[tokio::test]
async fn seasons_wanting_an_episode_are_those_holding_a_monitored_episode_with_no_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_one) = season(&storage, 1).await;
    let mut seasons = vec![season_one];
    for number in 2..=4 {
        seasons.push(
            storage
                .seasons()
                .create(&NewSeason {
                    series_id,
                    number,
                    monitored: true,
                })
                .await
                .expect("season")
                .id,
        );
    }
    let repo = storage.episodes();
    repo.create(&sample(series_id, seasons[0], 1))
        .await
        .expect("s1 monitored, no file");
    let filed = repo
        .create(&sample(series_id, seasons[1], 1))
        .await
        .expect("s2 monitored");
    repo.create(&NewEpisode {
        monitored: false,
        ..sample(series_id, seasons[1], 2)
    })
    .await
    .expect("s2 unmonitored, no file");
    repo.create(&NewEpisode {
        monitored: false,
        ..sample(series_id, seasons[2], 1)
    })
    .await
    .expect("s3 unmonitored");
    repo.create(&NewEpisode {
        aired_at: Some(Timestamp::now() + jiff::SignedDuration::from_hours(24 * 7)),
        ..sample(series_id, seasons[3], 1)
    })
    .await
    .expect("s4 monitored, not aired");
    let file = storage
        .episode_files()
        .create(&test_util::episode_file(
            "/data/tv/s02e01.mkv".to_owned(),
            1_024,
            Some(QualityTier::WebDl1080p),
            None,
            at(2_000),
        ))
        .await
        .expect("file");
    storage
        .episode_files()
        .attach(file.id, &[filed.id])
        .await
        .expect("attach");
    let (empty_series, _) = season(&storage, 2).await;

    assert_eq!(
        (BTreeSet::from([1, 4]), BTreeSet::new()),
        (
            repo.seasons_wanting_an_episode(series_id)
                .await
                .expect("wanted seasons"),
            repo.seasons_wanting_an_episode(empty_series)
                .await
                .expect("wanted seasons of a series with no episode"),
        ),
        "season 1 and the unaired season 4 want an episode; season 2's monitored episode \
             holds a file and season 3's are unmonitored; a series with no episode wants none",
    );
}

#[tokio::test]
async fn by_series_with_file_presence_flags_each_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let repo = storage.episodes();
    // Three episodes ordered out of insertion order to assert the sort.
    let e2 = repo
        .create(&sample(series_id, season_id, 2))
        .await
        .expect("e2");
    let e1 = repo
        .create(&sample(series_id, season_id, 1))
        .await
        .expect("e1");
    let e3 = repo
        .create(&sample(series_id, season_id, 3))
        .await
        .expect("e3");
    // One file backs both e1 and e3 (multi-episode file); e2 has none.
    let file = storage
        .episode_files()
        .create(&test_util::episode_file(
            "/data/tv/s01e01-e03.mkv".to_owned(),
            1_024,
            Some(QualityTier::WebDl1080p),
            None,
            at(2_000),
        ))
        .await
        .expect("file");
    storage
        .episode_files()
        .attach(file.id, &[e1.id, e3.id])
        .await
        .expect("attach");

    let rows = repo
        .by_series_with_file_presence(series_id)
        .await
        .expect("by_series_with_file_presence");
    assert_eq!(3, rows.len(), "every episode is returned");
    // Ordered by season then episode number then id.
    assert_eq!(
        vec![1, 2, 3],
        rows.iter().map(|r| r.episode.number).collect::<Vec<_>>()
    );
    // The multi-episode file marks both e1 and e3; e2 stays file-less.
    assert!(rows[0].has_file, "e1 has the attached file");
    assert!(!rows[1].has_file, "e2 has no file");
    assert!(rows[2].has_file, "e3 also has the multi-episode file");
    // The size is the SUM over each episode's joined files; the shared file's
    // 1_024 bytes counts for both e1 and e3, and e2 (file-less) is None.
    assert_eq!(Some(1_024), rows[0].size_bytes, "e1 sums its file's size");
    assert_eq!(None, rows[1].size_bytes, "e2 has no file, so no size");
    assert_eq!(
        Some(1_024),
        rows[2].size_bytes,
        "e3 shares the multi-episode file's size",
    );
    assert_eq!(e2.id, rows[1].episode.id);
    assert_eq!(
        Some(QualityTier::WebDl1080p),
        rows[0].quality,
        "e1 carries its file's quality",
    );
    assert_eq!(None, rows[1].quality, "e2 has no file, so no quality");
}

#[tokio::test]
async fn by_series_with_file_presence_reads_the_newest_files_quality() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let e1 = storage
        .episodes()
        .create(&sample(series_id, season_id, 1))
        .await
        .expect("e1");
    for (path, quality) in [
        ("/data/tv/old.mkv", QualityTier::WebDl720p),
        ("/data/tv/new.mkv", QualityTier::BluRay1080p),
    ] {
        let file = storage
            .episode_files()
            .create(&test_util::episode_file(
                path.to_owned(),
                1_024,
                Some(quality),
                None,
                at(2_000),
            ))
            .await
            .expect("file");
        storage
            .episode_files()
            .attach(file.id, &[e1.id])
            .await
            .expect("attach");
    }
    let rows = storage
        .episodes()
        .by_series_with_file_presence(series_id)
        .await
        .expect("by_series_with_file_presence");
    assert_eq!(
        Some(QualityTier::BluRay1080p),
        rows[0].quality,
        "the episode names the quality of its newest file",
    );
}

#[tokio::test]
async fn by_series_with_file_presence_empty_for_seriesless_series() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, _season_id) = season(&storage, 1).await;
    let rows = storage
        .episodes()
        .by_series_with_file_presence(series_id)
        .await
        .expect("by_series_with_file_presence");
    assert!(rows.is_empty(), "a series with no episodes yields no rows");
}

#[tokio::test]
async fn season_counts_empty_for_seriesless_series() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, _season_id) = season(&storage, 1).await;
    // No episodes created → no count rows.
    let counts = storage
        .episodes()
        .season_counts(series_id)
        .await
        .expect("season_counts");
    assert!(counts.is_empty());
}

#[tokio::test]
async fn counts_for_series_aggregates_each_series_in_one_pass() {
    let TestStorage { storage, dir: _dir } = storage().await;
    // Series A: three episodes; a multi-episode file backs two of them, so
    // two count as downloaded.
    let (series_a, season_a) = season(&storage, 1).await;
    let repo = storage.episodes();
    let a1 = repo
        .create(&sample(series_a, season_a, 1))
        .await
        .expect("a1");
    repo.create(&sample(series_a, season_a, 2))
        .await
        .expect("a2");
    let a3 = repo
        .create(&sample(series_a, season_a, 3))
        .await
        .expect("a3");
    let multi = storage
        .episode_files()
        .create(&test_util::episode_file(
            "/data/tv/a-s01e01-e03.mkv".to_owned(),
            2_048,
            Some(QualityTier::WebDl1080p),
            None,
            at(2_000),
        ))
        .await
        .expect("multi file");
    storage
        .episode_files()
        .attach(multi.id, &[a1.id, a3.id])
        .await
        .expect("attach multi");

    // Series B: one episode, no file → 0 downloaded of 1.
    let (series_b, season_b) = season(&storage, 2).await;
    storage
        .episodes()
        .create(&sample(series_b, season_b, 1))
        .await
        .expect("b1");

    // Series C: no episodes at all → no map entry (caller defaults 0/0).
    let (series_c, _season_c) = season(&storage, 3).await;

    let counts = storage
        .episodes()
        .counts_for_series(&[series_a, series_b, series_c])
        .await
        .expect("counts_for_series");
    let a = counts.get(&series_a).copied().expect("series A counted");
    assert_eq!(3, a.total, "series A spans three episodes");
    assert_eq!(
        2, a.downloaded,
        "the multi-episode file marks both e1 and e3"
    );
    let b = counts.get(&series_b).copied().expect("series B counted");
    assert_eq!(1, b.total);
    assert_eq!(0, b.downloaded);
    assert!(
        !counts.contains_key(&series_c),
        "an episode-less series has no entry; the caller defaults it to 0/0",
    );
}

#[tokio::test]
async fn counts_for_series_empty_input_returns_empty_map() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let counts = storage
        .episodes()
        .counts_for_series(&[])
        .await
        .expect("counts_for_series");
    assert!(counts.is_empty());
}

#[tokio::test]
async fn list_facets_for_series_reports_season_count_and_next_airing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let now = 1_000_000_i64;
    let repo = storage.episodes();

    // Series A: two seasons with episodes. Season 1 is all past; season 2 has
    // a past episode plus two future ones. season_count = 2 (both seasons have
    // episodes); next airing = the earliest future air date.
    let (series_a, season_a1) = season(&storage, 1).await;
    let season_a2 = storage
        .seasons()
        .create(&NewSeason {
            series_id: series_a,
            number: 2,
            monitored: true,
        })
        .await
        .expect("season a2")
        .id;
    for (season_id, number, secs) in [
        (season_a1, 1_u16, 100_i64),
        (season_a1, 2, 200),
        (season_a2, 1, 300),
        (season_a2, 2, now + 900),
        (season_a2, 3, now + 500),
    ] {
        let mut ep = sample(series_a, season_id, number);
        ep.aired_at = Some(at(secs));
        repo.create(&ep).await.expect("episode a");
    }

    // Series B: one season, every episode already aired → next airing None.
    let (series_b, season_b) = season(&storage, 2).await;
    let mut b1 = sample(series_b, season_b, 1);
    b1.aired_at = Some(at(300));
    repo.create(&b1).await.expect("b1");

    // Series C: a season row but no episodes → no facet entry at all.
    let (series_c, _season_c) = season(&storage, 3).await;

    let facets = repo
        .list_facets_for_series(&[series_a, series_b, series_c, 9_999], now)
        .await
        .expect("list_facets_for_series");

    let a = facets.get(&series_a).copied().expect("series A faceted");
    assert_eq!(2, a.season_count, "both seasons carry episodes");
    assert_eq!(
        Some(NextAiring {
            at: at(now + 500),
            season_number: 2,
            episode_number: 3,
        }),
        a.next_airing,
        "next airing is the episode with the earliest future air date",
    );
    let b = facets.get(&series_b).copied().expect("series B faceted");
    assert_eq!(1, b.season_count);
    assert_eq!(None, b.next_airing, "no future episode → no next airing");
    assert!(
        !facets.contains_key(&series_c),
        "an episode-less series has no entry; the caller defaults it to 0/None",
    );
    assert!(
        !facets.contains_key(&9_999),
        "an unknown series id has no entry",
    );
}

#[tokio::test]
async fn a_season_with_no_date_is_announced() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.episodes();
    let (series_id, aired) = season(&storage, 1).await;
    repo.create(&sample(series_id, aired, 1))
        .await
        .expect("an aired episode");
    let undated = |season_id, number| NewEpisode {
        aired_at: None,
        ..sample(series_id, season_id, number)
    };
    repo.create(&undated(aired, 2))
        .await
        .expect("an undated episode of a season that aired");
    let announced = || async {
        repo.list_facets_for_series(&[series_id], 1_000_000)
            .await
            .expect("list_facets_for_series")[&series_id]
            .announced_season
    };

    let mut read = vec![announced().await];
    for number in [0, 4, 3, 2] {
        let season_id = storage
            .seasons()
            .create(&NewSeason {
                series_id,
                number,
                monitored: false,
            })
            .await
            .expect("season")
            .id;
        if number == 0 || 2 < number {
            repo.create(&undated(season_id, 1))
                .await
                .expect("an undated episode");
        }
        read.push(announced().await);
    }

    assert_eq!(
        vec![None, None, Some(4), Some(3), Some(3)],
        read,
        "neither a season with one date, the specials nor a season listing no episode \
             is announced; of two that are, the first",
    );
}

#[tokio::test]
async fn series_totals_leave_the_specials_season_out() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let now = 1_000_000_i64;
    let repo = storage.episodes();
    // Season 1 holds two aired episodes; the specials season (0) holds a filed
    // special plus the next episode to air.
    let (series_id, season_1) = season(&storage, 1).await;
    let specials = storage
        .seasons()
        .create(&NewSeason {
            series_id,
            number: 0,
            monitored: false,
        })
        .await
        .expect("specials season")
        .id;
    for number in [1_u16, 2] {
        repo.create(&sample(series_id, season_1, number))
            .await
            .expect("regular episode");
    }
    let filed_special = repo
        .create(&sample(series_id, specials, 1))
        .await
        .expect("filed special");
    let mut upcoming_special = sample(series_id, specials, 2);
    upcoming_special.aired_at = Some(at(now + 60));
    repo.create(&upcoming_special)
        .await
        .expect("upcoming special");
    let file = storage
        .episode_files()
        .create(&test_util::episode_file(
            "/data/tv/s00e01.mkv".to_owned(),
            1_024,
            None,
            None,
            at(2_000),
        ))
        .await
        .expect("file");
    storage
        .episode_files()
        .attach(file.id, &[filed_special.id])
        .await
        .expect("attach");

    let counts = repo
        .counts_for_series(&[series_id])
        .await
        .expect("counts_for_series");
    assert_eq!(
        Some(SeriesEpisodeCounts {
            total: 2,
            downloaded: 0,
        }),
        counts.get(&series_id).copied(),
        "only season 1's episodes count toward the series totals",
    );
    let facets = repo
        .list_facets_for_series(&[series_id], now)
        .await
        .expect("list_facets_for_series");
    let facet = facets.get(&series_id).copied().expect("series faceted");
    assert_eq!(
        1, facet.season_count,
        "specials are not counted as a season"
    );
    assert_eq!(
        Some(NextAiring {
            at: at(now + 60),
            season_number: 0,
            episode_number: 2,
        }),
        facet.next_airing,
        "a special airing next is still the next airing",
    );
}

#[tokio::test]
async fn a_series_with_only_a_special_on_disk_holds_no_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.episodes();
    let (series_id, regular) = season(&storage, 1).await;
    let specials = storage
        .seasons()
        .create(&NewSeason {
            series_id,
            number: 0,
            monitored: false,
        })
        .await
        .expect("specials season")
        .id;
    let mut counted = Vec::new();
    for season_id in [specials, regular] {
        let episode = repo
            .create(&sample(series_id, season_id, 1))
            .await
            .expect("episode");
        let file = storage
            .episode_files()
            .create(&test_util::episode_file(
                format!("/data/tv/{season_id}.mkv"),
                1_024,
                None,
                None,
                at(2_000),
            ))
            .await
            .expect("file");
        storage
            .episode_files()
            .attach(file.id, &[episode.id])
            .await
            .expect("attach");
        counted.push(repo.series_holding_files().await.expect("count"));
    }

    assert_eq!(vec![0, 1], counted, "a special's file, then a regular one");
}

#[tokio::test]
async fn list_facets_for_series_empty_input_returns_empty_map() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let facets = storage
        .episodes()
        .list_facets_for_series(&[], 0)
        .await
        .expect("list_facets_for_series");
    assert!(facets.is_empty());
}

#[tokio::test]
async fn update_patches_and_set_monitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, season_id) = season(&storage, 1).await;
    let repo = storage.episodes();
    let created = repo
        .create(&sample(series_id, season_id, 1))
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &EpisodeUpdate {
                title: Some("Renamed".to_owned()),
                aired_at: Some(at(9_999)),
                monitored: Some(false),
            },
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!(Some("Renamed".to_owned()), updated.title);
    assert_eq!(Some(at(9_999)), updated.aired_at);
    assert!(!updated.monitored);

    repo.set_monitored(created.id, true)
        .await
        .expect("set_monitored");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert!(loaded.monitored);
}

#[tokio::test]
async fn update_missing_row_returns_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let result = storage
        .episodes()
        .update(9_999, &EpisodeUpdate::default())
        .await
        .expect("update");
    assert_eq!(None, result);
}
