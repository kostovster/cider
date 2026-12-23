#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_common::error::CiderError;
use cider_common::rfc3339;
use cider_core::{
    EpisodeHistoryKind, GrabTargetKind, MediaType, QualityTier, SeriesStatus, TvdbId,
};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{
    ActivitySubject, GrabTarget, NewEpisode, NewEpisodeHistory, NewSeason, NewSeries, Storage,
    TargetSearchOutcome,
};

use super::episode_status;
use crate::acquisition_routes::fixtures::{HOUR, blocklist, dead_post, grab};
use crate::acquisition_routes::view::{
    AcquisitionGate, AcquisitionStatusView, AcquisitionVerdict, BlocklistedReleaseView,
    EpisodeSeasonView, FailedGrabView, LastSearchOutcomeView, SearchResultView, SearchTierView,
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
    episode_status(storage, &EventHub::new(), id, at(now))
        .await
        .expect("episode status")
}

// The episode holds a Blu-ray 1080p file, below the seeded TV profile's
// WEB-DL 1080p cutoff.
async fn hold_below_cutoff(storage: &Storage, episode_id: i64) {
    hold_below_cutoff_as(storage, episode_id, "mkv").await;
}

async fn hold_below_cutoff_as(storage: &Storage, episode_id: i64, extension: &str) {
    let file = storage
        .episode_files()
        .create(&test_util::episode_file(
            format!("/data/tv/Breaking Bad/Season 02/Breaking Bad - {episode_id}.{extension}"),
            900_000_000,
            Some(QualityTier::BluRay1080p),
            None,
            at(HOUR),
        ))
        .await
        .expect("the held file");
    storage
        .episode_files()
        .attach(file.id, &[episode_id])
        .await
        .expect("the file backs the episode");
}

async fn schedule_of(
    storage: &Storage,
    id: i64,
    now: i64,
) -> (
    AcquisitionVerdict,
    Vec<AcquisitionGate>,
    Option<String>,
    Option<SearchTierView>,
) {
    let status = status_of(storage, id, now).await;
    (
        status.verdict,
        status.gates,
        status.next_search_at,
        status.search_tier,
    )
}

#[tokio::test]
async fn a_held_episode_below_its_cutoff_reads_upgrading() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_series, _season, [episode, _sibling]) = series(&storage, HOUR).await;
    hold_below_cutoff(&storage, episode).await;
    storage
        .episodes()
        .mark_searched(&[episode], at(10 * HOUR))
        .await
        .expect("the better copy was searched at 10:00");

    assert_eq!(
        (
            AcquisitionVerdict::Upgrading,
            Vec::new(),
            Some(rfc3339::print(at(34 * HOUR))),
            Some(SearchTierView::Daily),
        ),
        schedule_of(&storage, episode, 13 * HOUR).await,
        "an aired, monitored episode below its cutoff is upgrading, searched again a day \
             after its last search",
    );
}

#[tokio::test]
async fn a_held_episode_whose_container_states_no_length_seeks_no_better_copy() {
    for (extension, seeks) in [
        ("avi", false),
        ("wmv", false),
        ("TS", false),
        ("m2ts", false),
        ("mov", false),
        ("mkv", true),
        ("mp4", true),
        ("m4v", true),
    ] {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, _season, [episode, _sibling]) = series(&storage, HOUR).await;
        hold_below_cutoff_as(&storage, episode, extension).await;
        let episodes = storage
            .episodes()
            .by_series_with_file_presence(series_id)
            .await
            .expect("the series' episodes");
        let now = at(13 * HOUR);

        let (verdict, _gates, next, _tier) = schedule_of(&storage, episode, 13 * HOUR).await;
        let seeking = super::seeking_better_copies(&storage, series_id, &episodes, now)
            .await
            .expect("the series page's note");
        let wants = super::wants_better_copy(&storage, series_id, &episodes, now)
            .await
            .expect("whether the series is still wanted");

        let expected = if seeks {
            AcquisitionVerdict::Upgrading
        } else {
            AcquisitionVerdict::Complete
        };
        assert_eq!(
            (expected, seeks, seeks, seeks),
            (verdict, next.is_some(), seeking.contains(&episode), wants),
            "{extension}",
        );
    }
}

#[tokio::test]
async fn a_held_episode_still_to_air_waits_for_its_air_date() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_series, _season, [episode, _sibling]) = series(&storage, 100 * HOUR).await;
    hold_below_cutoff(&storage, episode).await;

    assert_eq!(
        (
            AcquisitionVerdict::Waiting,
            vec![AcquisitionGate::NotAired {
                aired_at: rfc3339::print(at(100 * HOUR)),
            }],
            None,
            None,
        ),
        schedule_of(&storage, episode, 13 * HOUR).await,
        "a held episode a grab brought before it aired is not searched for a better copy \
             until it airs",
    );
}

#[tokio::test]
async fn a_held_episode_whose_better_copy_is_grabbed_waits_on_its_grab() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, _season, [episode, _sibling]) = series(&storage, HOUR).await;
    hold_below_cutoff(&storage, episode).await;
    let target = GrabTarget {
        kind: GrabTargetKind::Series,
        id: series_id,
    };
    let open = grab(&storage, "rid-better", target, 11 * HOUR, None).await;
    covers(&storage, episode, open, 11 * HOUR).await;

    assert_eq!(
        (
            AcquisitionVerdict::Waiting,
            vec![AcquisitionGate::OpenGrab],
            None,
            None,
        ),
        schedule_of(&storage, episode, 13 * HOUR).await,
        "an episode whose better copy is grabbed is not searched again while the grab is open",
    );
}

#[tokio::test]
async fn a_dead_post_on_a_held_episodes_better_copy_owes_no_search_at_once() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, _season, [episode, _sibling]) = series(&storage, HOUR).await;
    hold_below_cutoff(&storage, episode).await;
    storage
        .episodes()
        .mark_searched(&[episode], at(10 * HOUR))
        .await
        .expect("the better copy was searched at 10:00");
    dead_post(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Series,
            id: series_id,
        },
        12 * HOUR,
    )
    .await;
    covers(&storage, episode, 1, 10 * HOUR).await;

    assert_eq!(
        (
            AcquisitionVerdict::Upgrading,
            Vec::new(),
            Some(rfc3339::print(at(34 * HOUR))),
            Some(SearchTierView::Daily),
        ),
        schedule_of(&storage, episode, 13 * HOUR).await,
        "a dead post on a held episode's better copy leaves it to its daily turn",
    );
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
    let result = episode_status(&storage, &EventHub::new(), 999, at(HOUR)).await;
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
