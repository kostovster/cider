#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use super::{
    ConsecutiveFailures, EpisodeFailure, EpisodeGrabCoverage, EpisodeHistoryRepo, EpisodeRemoval,
    NewEpisodeHistory,
};
use crate::repo::episode::NewEpisode;
use crate::repo::grab_history::{GrabTarget, GrabbedBy, NewGrab};
use crate::repo::quality_profile::NewQualityProfile;
use crate::repo::root_folder::NewRootFolder;
use crate::repo::season::NewSeason;
use crate::repo::series::NewSeries;
use crate::storage::Storage;
use crate::test_util::{TestStorage, at, storage};
use cider_core::{
    EpisodeHistoryKind, FailureReason, GrabStatus, GrabTargetKind, MediaType, ProfileLanguage,
    QualityProfile, QualityTier, Series, SeriesStatus, TvdbId,
};
use std::collections::{BTreeSet, HashMap};

async fn episode(storage: &Storage) -> i64 {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/data/tv".to_owned(),
            media_type: MediaType::Tv,
            created_at: at(1),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: "Test".to_owned(),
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
            tvdb_id: TvdbId::try_from(1_u32).expect("tvdb"),
            tmdb_id: None,
            imdb_id: None,
            title: "Series".to_owned(),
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
    let ep = storage
        .episodes()
        .create(&NewEpisode {
            series_id: series.id,
            season_id: season.id,
            number: 1,
            absolute_number: Some(1),
            title: None,
            aired_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("episode");
    ep.id
}

#[tokio::test]
async fn the_newest_removal_since_the_last_import_says_whether_it_was_watched() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = episode(&storage).await;
    let repo = storage.episode_history();
    let record = |kind, release_title: Option<&str>, created_at| NewEpisodeHistory {
        episode_id: id,
        kind,
        release_title: release_title.map(str::to_owned),
        quality: Some(QualityTier::WebDl1080p),
        error: None,
        grab_id: None,
        created_at: at(created_at),
    };
    let read = || async { repo.last_removals(&[id]).await.expect("read") };
    let removal = |secs, after_watching| {
        HashMap::from([(
            id,
            EpisodeRemoval {
                at: at(secs),
                quality: Some(QualityTier::WebDl1080p),
                after_watching,
            },
        )])
    };

    repo.record(&record(EpisodeHistoryKind::Deleted, None, 100))
        .await
        .expect("operator delete");
    let after_operator = read().await;
    repo.record(&record(
        EpisodeHistoryKind::Deleted,
        Some(super::REMOVED_AFTER_WATCHING),
        200,
    ))
    .await
    .expect("cleanup delete");
    let after_cleanup = read().await;
    repo.record(&record(
        EpisodeHistoryKind::Imported,
        Some("Show.S01E01"),
        300,
    ))
    .await
    .expect("import");
    let after_import = read().await;

    assert_eq!(
        (
            removal(100, false),
            removal(200, true),
            HashMap::new(),
            HashMap::new(),
        ),
        (
            after_operator,
            after_cleanup,
            after_import,
            repo.last_removals(&[]).await.expect("none"),
        ),
        "only cleanup's own note says the episode was watched, and an import ends it",
    );
    storage.close().await;
}

#[tokio::test]
async fn record_round_trips_each_kind() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;
    let repo = storage.episode_history();
    for (idx, kind) in EpisodeHistoryKind::ALL.into_iter().enumerate() {
        let created_at = at(100 + i64::try_from(idx).expect("small index"));
        let created = repo
            .record(&NewEpisodeHistory {
                episode_id,
                kind,
                release_title: Some(format!("release {kind}")),
                quality: Some(QualityTier::WebDl1080p),
                error: None,
                grab_id: None,
                created_at,
            })
            .await
            .expect("record");
        assert_eq!(kind, created.kind);
    }
    let listed = repo.by_episode(episode_id).await.expect("by_episode");
    assert_eq!(EpisodeHistoryKind::ALL.len(), listed.len());
}

#[tokio::test]
async fn record_carries_error_for_a_failure() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;
    let repo = storage.episode_history();
    let created = repo
        .record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Failed,
            release_title: Some("bad.release".to_owned()),
            quality: None,
            error: Some("hardlink failed".to_owned()),
            grab_id: None,
            created_at: at(100),
        })
        .await
        .expect("record");
    assert_eq!(Some("hardlink failed".to_owned()), created.error);
    assert_eq!(None, created.quality);
}

#[tokio::test]
async fn by_episode_orders_newest_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;
    let repo = storage.episode_history();
    let older = repo
        .record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: None,
            created_at: at(100),
        })
        .await
        .expect("older");
    let newer = repo
        .record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Imported,
            release_title: None,
            quality: None,
            error: None,
            grab_id: None,
            created_at: at(200),
        })
        .await
        .expect("newer");
    let listed = repo.by_episode(episode_id).await.expect("by_episode");
    assert_eq!(vec![newer.id, older.id], vec![listed[0].id, listed[1].id]);
}

async fn episode_of_another_series(storage: &Storage, series: &Series) -> i64 {
    let other_series = storage
        .series()
        .create(&NewSeries {
            tvdb_id: TvdbId::try_from(2_u32).expect("tvdb"),
            tmdb_id: None,
            imdb_id: None,
            title: "Other".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(2010),
            status: SeriesStatus::Continuing,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            quality_profile_id: series.quality_profile_id,
            root_folder_id: series.root_folder_id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("other series");
    let other_season = storage
        .seasons()
        .create(&NewSeason {
            series_id: other_series.id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("other season");
    storage
        .episodes()
        .create(&NewEpisode {
            series_id: other_series.id,
            season_id: other_season.id,
            number: 1,
            absolute_number: Some(1),
            title: None,
            aired_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("other series' episode")
        .id
}

#[tokio::test]
async fn by_series_lists_its_episodes_rows_newest_first_and_no_other_series() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let first = episode(&storage).await;
    let first_row = storage
        .episodes()
        .by_id(first)
        .await
        .expect("by_id")
        .expect("episode");
    let series = storage
        .series()
        .by_id(first_row.series_id)
        .await
        .expect("by_id")
        .expect("series");
    let second = storage
        .episodes()
        .create(&NewEpisode {
            series_id: series.id,
            season_id: first_row.season_id,
            number: 2,
            absolute_number: Some(2),
            title: None,
            aired_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("second episode")
        .id;
    let elsewhere = episode_of_another_series(&storage, &series).await;
    let repo = storage.episode_history();
    let record = |episode_id, created_at| {
        let repo = &repo;
        async move {
            repo.record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: None,
                quality: None,
                error: None,
                grab_id: None,
                created_at: at(created_at),
            })
            .await
            .expect("history row")
            .id
        }
    };
    let oldest = record(first, 100).await;
    let tied_earlier_id = record(second, 200).await;
    let tied_later_id = record(first, 200).await;
    record(elsewhere, 300).await;

    assert_eq!(
        vec![tied_later_id, tied_earlier_id, oldest],
        repo.by_series(series.id)
            .await
            .expect("by_series")
            .into_iter()
            .map(|row| row.id)
            .collect::<Vec<_>>(),
        "every episode's rows of the series, newest first then by id, none of another series",
    );
}

#[derive(Debug, PartialEq, Eq)]
struct StoredFailure {
    release_title: Option<String>,
    error: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct Recorded {
    written: Vec<bool>,
    oldest_first: Vec<StoredFailure>,
}

async fn record_each(
    storage: &Storage,
    episode_id: i64,
    failures: &[EpisodeFailure<'_>],
) -> Recorded {
    let repo = storage.episode_history();
    let mut written = Vec::new();
    for (secs, failure) in (100..).step_by(100).zip(failures) {
        written.push(
            repo.record_failed_once(episode_id, *failure, at(secs))
                .await
                .expect("the failure is judged"),
        );
    }
    let mut oldest_first: Vec<_> = repo
        .by_episode(episode_id)
        .await
        .expect("the history reads")
        .into_iter()
        .map(|row| StoredFailure {
            release_title: row.release_title,
            error: row.error,
        })
        .collect();
    oldest_first.reverse();
    Recorded {
        written,
        oldest_first,
    }
}

fn release(release_title: &str) -> EpisodeFailure<'_> {
    EpisodeFailure::Release {
        release_title,
        reason: &FailureReason::Stalled,
        grab_id: None,
    }
}

fn conflict(source: &str) -> EpisodeFailure<'_> {
    EpisodeFailure::ImportConflict {
        source,
        destination: "/tv/Show/Season 1/Show  - S01E01.mkv",
    }
}

#[tokio::test]
async fn a_failure_recorded_again_writes_no_second_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;

    let recorded = record_each(
        &storage,
        episode_id,
        &[
            release("Show.S01E01"),
            release("Show.S01E01"),
            conflict("/dl/a.mkv"),
            conflict("/dl/a.mkv"),
        ],
    )
    .await;

    assert_eq!(
        Recorded {
            written: vec![true, false, true, false],
            oldest_first: vec![
                StoredFailure {
                    release_title: Some("Show.S01E01".to_owned()),
                    error: Some(FailureReason::Stalled.to_string()),
                },
                StoredFailure {
                    release_title: Some("/dl/a.mkv".to_owned()),
                    error: Some(
                        "import conflict: /tv/Show/Season 1/Show - S01E01.mkv already exists"
                            .to_owned()
                    ),
                },
            ],
        },
        recorded,
        "a failure the newest row already is, its folded error included, writes nothing",
    );
}

#[tokio::test]
async fn a_conflict_of_another_download_at_the_same_destination_writes_no_second_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;

    let recorded = record_each(
        &storage,
        episode_id,
        &[conflict("/dl/a.mkv"), conflict("/dl/b.mkv")],
    )
    .await;

    assert_eq!(
        (vec![true, false], 1),
        (recorded.written, recorded.oldest_first.len()),
        "a conflict keys on its destination alone, never the download's path",
    );
}

#[tokio::test]
async fn a_failure_lands_again_after_a_newer_row_of_another_release() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;

    let recorded = record_each(
        &storage,
        episode_id,
        &[
            release("Show.S01E01.A"),
            release("Show.S01E01.B"),
            release("Show.S01E01.A"),
        ],
    )
    .await;

    assert_eq!(
        (vec![true, true, true], 3),
        (recorded.written, recorded.oldest_first.len()),
        "only the newest row decides, so another release's failure in between lets the \
             first land again",
    );
}

#[tokio::test]
async fn by_episode_empty_when_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;
    let listed = storage
        .episode_history()
        .by_episode(episode_id)
        .await
        .expect("by_episode");
    assert!(listed.is_empty());
}

async fn grab_for(storage: &Storage, release_id: &str, series_id: i64, status: GrabStatus) -> i64 {
    storage
        .grab_history()
        .insert(&NewGrab {
            release_id: release_id.to_owned(),
            title: format!("{release_id} title"),
            indexer: None,
            download_client: 1,
            external_id: Some(release_id.to_owned()),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            }),
            by: GrabbedBy::Cider,
            status,
            grabbed_at: 100,
        })
        .await
        .expect("grab")
        .id
}

#[tokio::test]
async fn open_grabbed_episode_ids_returns_only_episodes_with_a_live_grab() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let live_ep = episode(&storage).await;
    let series_id = storage
        .episodes()
        .by_id(live_ep)
        .await
        .expect("by_id")
        .expect("episode")
        .series_id;
    let season_id = storage
        .episodes()
        .by_id(live_ep)
        .await
        .expect("by_id")
        .expect("episode")
        .season_id;
    let new_episode = |number: u16| NewEpisode {
        series_id,
        season_id,
        number,
        absolute_number: Some(number),
        title: None,
        aired_at: Some(at(100)),
        monitored: true,
    };
    let failed_ep = storage
        .episodes()
        .create(&new_episode(2))
        .await
        .expect("failed episode")
        .id;
    let unlinked_ep = storage
        .episodes()
        .create(&new_episode(3))
        .await
        .expect("unlinked episode")
        .id;

    let live_grab = grab_for(&storage, "rid-live", series_id, GrabStatus::Grabbed).await;
    let failed_grab = grab_for(&storage, "rid-failed", series_id, GrabStatus::Failed).await;
    let repo = storage.episode_history();
    // A live grab keeps its episode frozen.
    repo.record(&NewEpisodeHistory {
        episode_id: live_ep,
        kind: EpisodeHistoryKind::Grabbed,
        release_title: None,
        quality: None,
        error: None,
        grab_id: Some(live_grab),
        created_at: at(100),
    })
    .await
    .expect("live grabbed row");
    // A grab that has since failed re-opens its episode.
    repo.record(&NewEpisodeHistory {
        episode_id: failed_ep,
        kind: EpisodeHistoryKind::Grabbed,
        release_title: None,
        quality: None,
        error: None,
        grab_id: Some(failed_grab),
        created_at: at(101),
    })
    .await
    .expect("failed grabbed row");
    // A legacy grabbed row with no linked grab also re-opens.
    repo.record(&NewEpisodeHistory {
        episode_id: unlinked_ep,
        kind: EpisodeHistoryKind::Grabbed,
        release_title: None,
        quality: None,
        error: None,
        grab_id: None,
        created_at: at(102),
    })
    .await
    .expect("unlinked grabbed row");

    let open = repo
        .open_grabbed_episode_ids(series_id)
        .await
        .expect("open_grabbed_episode_ids");
    assert_eq!(
        vec![live_ep],
        open,
        "only the episode whose grab is still open is returned",
    );
}

#[tokio::test]
async fn open_grab_coverage_carries_each_covered_episodes_handle() {
    // The `downloading` rollup needs the open grab's handle per covered
    // episode: an episode under a live grab is covered (with its external_id);
    // one under a terminal grab, or with no grab, is not.
    let TestStorage { storage, dir: _dir } = storage().await;
    let live_ep = episode(&storage).await;
    let series_id = storage
        .episodes()
        .by_id(live_ep)
        .await
        .expect("by_id")
        .expect("episode")
        .series_id;
    let season_id = storage
        .episodes()
        .by_id(live_ep)
        .await
        .expect("by_id")
        .expect("episode")
        .season_id;
    let new_episode = |number: u16| NewEpisode {
        series_id,
        season_id,
        number,
        absolute_number: Some(number),
        title: None,
        aired_at: Some(at(100)),
        monitored: true,
    };
    let terminal_ep = storage
        .episodes()
        .create(&new_episode(2))
        .await
        .expect("terminal episode")
        .id;

    let live_grab = grab_for(&storage, "rid-live", series_id, GrabStatus::Grabbed).await;
    let failed_grab = grab_for(&storage, "rid-failed", series_id, GrabStatus::Failed).await;
    let repo = storage.episode_history();
    repo.record(&NewEpisodeHistory {
        episode_id: live_ep,
        kind: EpisodeHistoryKind::Grabbed,
        release_title: None,
        quality: None,
        error: None,
        grab_id: Some(live_grab),
        created_at: at(100),
    })
    .await
    .expect("live grabbed row");
    repo.record(&NewEpisodeHistory {
        episode_id: terminal_ep,
        kind: EpisodeHistoryKind::Grabbed,
        release_title: None,
        quality: None,
        error: None,
        grab_id: Some(failed_grab),
        created_at: at(101),
    })
    .await
    .expect("terminal grabbed row");

    let coverage = repo
        .open_grab_coverage_for_series(series_id)
        .await
        .expect("open grab coverage");
    assert_eq!(
        vec![EpisodeGrabCoverage {
            episode_id: live_ep,
            season_number: 1,
            external_id: Some("rid-live".to_owned()),
        }],
        coverage,
        "only the episode under a live grab is covered, with the grab's handle",
    );
}

async fn record_grabbed(
    repo: &EpisodeHistoryRepo<'_>,
    episode_id: i64,
    grab_id: i64,
    created_at: i64,
) {
    repo.record(&NewEpisodeHistory {
        episode_id,
        kind: EpisodeHistoryKind::Grabbed,
        release_title: None,
        quality: None,
        error: None,
        grab_id: Some(grab_id),
        created_at: at(created_at),
    })
    .await
    .expect("history");
}

#[tokio::test]
async fn episode_ids_for_grab_returns_only_this_grabs_episodes() {
    // Two concurrently-open grabs on the same series, each covering a
    // distinct episode. Failing one grab must resolve only its own covered
    // episodes, never the other grab's — the fix for the series-wide overlap.
    let TestStorage { storage, dir: _dir } = storage().await;
    let ep_a = episode(&storage).await;
    let series_id = storage
        .episodes()
        .by_id(ep_a)
        .await
        .expect("by_id")
        .expect("episode")
        .series_id;
    let season_id = storage
        .episodes()
        .by_id(ep_a)
        .await
        .expect("by_id")
        .expect("episode")
        .season_id;
    let ep_b = storage
        .episodes()
        .create(&NewEpisode {
            series_id,
            season_id,
            number: 2,
            absolute_number: Some(2),
            title: None,
            aired_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("second episode")
        .id;

    let grab_a = grab_for(&storage, "rid-a", series_id, GrabStatus::Grabbed).await;
    let grab_b = grab_for(&storage, "rid-b", series_id, GrabStatus::Grabbed).await;
    let repo = storage.episode_history();
    repo.record(&NewEpisodeHistory {
        episode_id: ep_a,
        kind: EpisodeHistoryKind::Grabbed,
        release_title: None,
        quality: None,
        error: None,
        grab_id: Some(grab_a),
        created_at: at(100),
    })
    .await
    .expect("grab-a grabbed row");
    repo.record(&NewEpisodeHistory {
        episode_id: ep_b,
        kind: EpisodeHistoryKind::Grabbed,
        release_title: None,
        quality: None,
        error: None,
        grab_id: Some(grab_b),
        created_at: at(101),
    })
    .await
    .expect("grab-b grabbed row");

    let covered = repo
        .episode_ids_for_grab(grab_a)
        .await
        .expect("episode_ids_for_grab");
    assert_eq!(
        vec![ep_a],
        covered,
        "only the episode grab A covered is returned, never grab B's",
    );
}

#[tokio::test]
async fn episode_ids_for_grab_empty_when_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let covered = storage
        .episode_history()
        .episode_ids_for_grab(9_999)
        .await
        .expect("episode_ids_for_grab");
    assert!(covered.is_empty());
}

// Tests `GrabHistoryRepo::for_episode` here, beside the series, episode and history fixtures it needs: the read follows `episode_history.grab_id`.
#[tokio::test]
async fn an_episodes_grabs_are_each_covering_grab_newest_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;
    let episode = storage
        .episodes()
        .by_id(episode_id)
        .await
        .expect("by_id")
        .expect("episode");
    let other_episode = storage
        .episodes()
        .create(&NewEpisode {
            series_id: episode.series_id,
            season_id: episode.season_id,
            number: 2,
            absolute_number: Some(2),
            title: None,
            aired_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("second episode")
        .id;
    let older = grab_for(&storage, "rid-older", episode.series_id, GrabStatus::Failed).await;
    let newer = grab_for(
        &storage,
        "rid-newer",
        episode.series_id,
        GrabStatus::Grabbed,
    )
    .await;
    let elsewhere = grab_for(
        &storage,
        "rid-elsewhere",
        episode.series_id,
        GrabStatus::Failed,
    )
    .await;
    let repo = storage.episode_history();
    record_grabbed(&repo, episode_id, older, 100).await;
    record_grabbed(&repo, episode_id, newer, 200).await;
    record_grabbed(&repo, other_episode, elsewhere, 300).await;
    repo.record(&NewEpisodeHistory {
        episode_id,
        kind: EpisodeHistoryKind::Failed,
        release_title: None,
        quality: None,
        error: Some("stalled".to_owned()),
        grab_id: Some(older),
        created_at: at(150),
    })
    .await
    .expect("failed row on the older grab");

    let grabs = storage.grab_history();
    assert_eq!(
        vec![newer, older],
        grabs
            .for_episode(episode_id)
            .await
            .expect("for_episode")
            .into_iter()
            .map(|grab| grab.id)
            .collect::<Vec<_>>(),
        "each covering grab once, newest first, never another episode's grab",
    );
    assert!(
        grabs
            .for_episode(9_999)
            .await
            .expect("for_episode")
            .is_empty(),
        "an episode with no history has no grabs",
    );
}

#[tokio::test]
async fn open_grabbed_episode_ids_empty_when_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;
    let series_id = storage
        .episodes()
        .by_id(episode_id)
        .await
        .expect("by_id")
        .expect("episode")
        .series_id;
    let open = storage
        .episode_history()
        .open_grabbed_episode_ids(series_id)
        .await
        .expect("open_grabbed_episode_ids");
    assert!(open.is_empty());
}

#[tokio::test]
async fn consecutive_failures_counts_only_failures_since_the_last_import() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;
    let repo = storage.episode_history();
    let push = |kind: EpisodeHistoryKind, secs: i64| {
        let repo = &repo;
        async move {
            repo.record(&NewEpisodeHistory {
                episode_id,
                kind,
                release_title: None,
                quality: None,
                error: None,
                grab_id: None,
                created_at: at(secs),
            })
            .await
            .expect("record");
        }
    };
    // A pre-import failure, an import that resets the streak, then three
    // post-import failures. Only the post-import failures count.
    push(EpisodeHistoryKind::Failed, 100).await;
    push(EpisodeHistoryKind::Imported, 200).await;
    push(EpisodeHistoryKind::Failed, 300).await;
    push(EpisodeHistoryKind::Grabbed, 350).await;
    push(EpisodeHistoryKind::Failed, 400).await;
    push(EpisodeHistoryKind::Failed, 500).await;

    let streak = repo
        .consecutive_failures(episode_id)
        .await
        .expect("consecutive_failures");
    assert_eq!(
        ConsecutiveFailures::since(3, at(500)),
        streak,
        "only the three post-import failures count",
    );
}

#[tokio::test]
async fn an_upgrade_ends_the_failure_streak_like_an_import() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;
    let repo = storage.episode_history();
    for (kind, secs) in [
        (EpisodeHistoryKind::Imported, 100),
        (EpisodeHistoryKind::Failed, 200),
        (EpisodeHistoryKind::Failed, 300),
        (EpisodeHistoryKind::Upgraded, 400),
        (EpisodeHistoryKind::Failed, 500),
    ] {
        repo.record(&NewEpisodeHistory {
            episode_id,
            kind,
            release_title: None,
            quality: None,
            error: None,
            grab_id: None,
            created_at: at(secs),
        })
        .await
        .expect("record");
    }

    let streak = repo
        .consecutive_failures(episode_id)
        .await
        .expect("consecutive_failures");
    assert_eq!(
        ConsecutiveFailures::since(1, at(500)),
        streak,
        "only the failure after the upgrade counts",
    );
}

#[tokio::test]
async fn consecutive_failures_is_none_without_any_failure() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;
    let repo = storage.episode_history();
    repo.record(&NewEpisodeHistory {
        episode_id,
        kind: EpisodeHistoryKind::Imported,
        release_title: None,
        quality: None,
        error: None,
        grab_id: None,
        created_at: at(100),
    })
    .await
    .expect("record");
    let streak = repo
        .consecutive_failures(episode_id)
        .await
        .expect("consecutive_failures");
    assert_eq!(ConsecutiveFailures::none(), streak);
}

#[tokio::test]
async fn consecutive_failures_counts_all_failures_when_never_imported() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;
    let repo = storage.episode_history();
    for secs in [100, 200] {
        repo.record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Failed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: None,
            created_at: at(secs),
        })
        .await
        .expect("record");
    }
    let streak = repo
        .consecutive_failures(episode_id)
        .await
        .expect("consecutive_failures");
    assert_eq!(ConsecutiveFailures::since(2, at(200)), streak);
}

#[tokio::test]
async fn record_sanitises_a_failed_error() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode_id = episode(&storage).await;

    let stored = storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Failed,
            release_title: Some("Show.S01E01.1080p".to_owned()),
            quality: None,
            error: Some(
                "tracker refused https://t.example/s3cr3t/announce?passkey=s3cr3t".to_owned(),
            ),
            grab_id: None,
            created_at: at(2),
        })
        .await
        .expect("record")
        .error
        .expect("an error");

    assert!(!stored.contains("s3cr3t"), "passkey persisted: {stored}");
    assert!(
        stored.contains("https://t.example/<redacted>"),
        "the host survives: {stored}"
    );
}

#[tokio::test]
async fn record_with_unknown_episode_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let err = storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id: 9_999,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: None,
            created_at: at(100),
        })
        .await;
    assert!(err.is_err(), "unknown episode_id must violate the FK");
}
