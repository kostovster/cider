use std::path::Path;

use cider_api::acquisition_routes::view::{AcquisitionGate, AcquisitionVerdict};
use cider_test_support::media_files::LengthAnswer;

use crate::tv::rss;

use super::*;

const UHD_EPISODE: &str = "Breaking.Bad.S03E07.2160p.WEB-DL.x265-FLUX";
const UHD_OTHER_EPISODE: &str = "Breaking.Bad.S03E07.2160p.WEB-DL.x265-NTB";
const UHD_OTHER_MAGNET: &str = "magnet:?xt=urn:btih:5c03e07deadbeefcafef00dba5eba11feedface1";
const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;

// S03E07 of a series on a 4K-cutoff profile, holding a WEB-DL 1080p file.
async fn held_episode_below_its_cutoff(storage: &Storage) -> Vec<i64> {
    let episodes = seed_series_in(storage, 81189, &[7], four_k_profile(), None).await;
    hold_file(
        storage,
        &episodes,
        "Breaking Bad - S03E07 - WEBDL-1080p.mkv",
        Some(QualityTier::WebDl1080p),
    )
    .await;
    episodes
}

async fn latest_outcome(storage: &Storage, episode_id: i64) -> Option<TargetSearchOutcome> {
    storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Episode(episode_id)])
        .await
        .expect("the episode's search outcome")
        .map(|stored| stored.outcome)
}

#[tokio::test]
async fn a_held_episode_below_its_cutoff_grabs_a_better_copy_covering_only_itself() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
    hold_file(
        &storage,
        &episodes[..1],
        "Breaking Bad - S03E07 - WEBDL-1080p.mkv",
        Some(QualityTier::WebDl1080p),
    )
    .await;
    hold_file(
        &storage,
        &episodes[1..],
        "Breaking Bad - S03E08 - WEBDL-2160p.mkv",
        Some(QualityTier::WebDl2160p),
    )
    .await;
    let indexer =
        ranked_tv_indexer(&[(RELEASE_TITLE, RELEASE_MAGNET), (UHD_EPISODE, UHD_MAGNET)]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let metrics = tick_at(&storage, &client, no_throttle(), 10_000).await;

    assert_eq!(
        (1, 1, Some(UHD_MAGNET.to_owned()), [1, 0]),
        (
            metrics.considered,
            metrics.grabbed,
            client.last_enqueued_url(),
            [
                grabbed_rows(&storage, episodes[0]).await,
                grabbed_rows(&storage, episodes[1]).await,
            ],
        ),
        "the episode below its 4K cutoff is searched, its 4K copy is grabbed over the 1080p \
             one, and the grab covers that episode alone; the episode at its cutoff is not sought",
    );
}

// `number` of the series holding a WEB-DL 1080p file on the disk that answers
// `length`.
async fn hold_on_disk(
    storage: &Storage,
    folder: &Path,
    (number, episode): (u16, i64),
    length: LengthAnswer,
    extension: &str,
) -> PathBuf {
    let name = format!("Breaking Bad - S03E{number:02} - WEBDL-1080p.{extension}");
    let path = folder.join(name);
    std::fs::write(&path, length.file_end()).expect("write the held file");
    let row = test_util::episode_file(
        path.display().to_string(),
        900_000_000,
        Some(QualityTier::WebDl1080p),
        None,
        at(5_000),
    );
    let file = storage.episode_files().create(&row).await.expect("the row");
    storage
        .episode_files()
        .attach(file.id, &[episode])
        .await
        .expect("the held file backs its episode");
    path
}

// What the stand-in leaves beside a file it hangs on or cannot read.
fn asked_beside(file: &Path) -> Vec<PathBuf> {
    ["hangs", "asked"]
        .map(|left| PathBuf::from(format!("{}.{left}", file.display())))
        .into_iter()
        .filter(|left| left.exists())
        .collect()
}

// The search goes by the held file's name, so a disk that does not answer
// holds it up neither for a better copy nor for a missing episode.
#[tokio::test]
async fn the_search_asks_no_held_episode_file() {
    const DOUBLE: &str = "Breaking.Bad.S03E07E08.2160p.WEB-DL.x265-FLUX";
    for (extension, answer, grabbed) in [
        ("mkv", LengthAnswer::Hangs, 1),
        ("mkv", LengthAnswer::Fails, 1),
        ("avi", LengthAnswer::Fails, 0),
    ] {
        let TestStorage { storage, dir: _dir } = storage().await;
        let folder = TempDir::new().expect("the library");
        let ids = seed_series_in(&storage, 81189, &[7], four_k_profile(), None).await;
        let held = hold_on_disk(&storage, folder.path(), (7, ids[0]), answer, extension).await;
        let indexer = ranked_tv_indexer(&[(UHD_EPISODE, UHD_MAGNET)]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let tick = tick_at(&storage, &client, no_throttle(), 10_000).await;

        assert_eq!(
            (grabbed, grabbed, Vec::<PathBuf>::new()),
            (
                tick.considered,
                client.enqueued_count(),
                asked_beside(&held)
            ),
            "a better copy over {extension}, {answer:?}",
        );
    }
    for by_hand in [false, true] {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let folder = TempDir::new().expect("the library");
        let ids = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
        let hangs = LengthAnswer::Hangs;
        let held = hold_on_disk(&storage, folder.path(), (8, ids[1]), hangs, "mkv").await;
        let indexer = ranked_tv_indexer(&[(DOUBLE, UHD_MAGNET)]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        if by_hand {
            let series = storage.series().by_id(1).await.expect("a read");
            rss::search_series_missing_now(
                series_grabs(
                    &storage,
                    &bus,
                    Arc::new(ClientList::qbittorrent(1, client.clone())),
                ),
                &series.expect("the series"),
                at(10_000),
            )
            .await;
        } else {
            tick_at(&storage, &client, no_throttle(), 10_000).await;
        }

        assert_eq!(
            (1, Vec::<PathBuf>::new()),
            (client.enqueued_count(), asked_beside(&held)),
            "a missing episode whose release names the held one, by hand: {by_hand}",
        );
    }
}

#[tokio::test]
async fn a_held_episode_whose_releases_rank_no_higher_is_searched_again_after_a_day_not_four_hours()
{
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = held_episode_below_its_cutoff(&storage).await;
    let indexer = ranked_tv_indexer(&[(RELEASE_TITLE, RELEASE_MAGNET)]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let mut considered = Vec::new();
    for second in [10_000, 10_000 + 5 * HOUR, 10_000 + DAY] {
        let tick = tick_at(&storage, &client, SignedDuration::from_hours(4), second).await;
        considered.push(tick.considered);
    }

    assert_eq!(
        (
            vec![1, 0, 1],
            0,
            Some(TargetSearchOutcome::AllRefused { candidates: 1 }),
        ),
        (
            considered,
            client.enqueued_count(),
            latest_outcome(&storage, episodes[0]).await,
        ),
        "a held episode is searched for a better copy at once, not five hours on, then a day \
             after its search, and a search finding nothing ranked above its file refuses all",
    );
}

#[tokio::test]
async fn a_better_copy_search_counts_no_empty_cycle_for_its_season() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = held_episode_below_its_cutoff(&storage).await;
    let Episode {
        series_id,
        season_id,
        ..
    } = episode_of(&storage, episodes[0]).await;
    let indexer = ranked_tv_indexer(&[]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let mut considered = 0;
    for second in [10_000, 10_000 + DAY] {
        considered += tick_at(&storage, &client, no_throttle(), second)
            .await
            .considered;
    }

    let cycles = storage
        .seasons()
        .empty_search_cycles(series_id)
        .await
        .expect("the season counts");
    assert_eq!(
        (2, 0, Some(TargetSearchOutcome::NoResults)),
        (
            considered,
            cycles.get(&season_id).copied().unwrap_or_default(),
            latest_outcome(&storage, episodes[0]).await,
        ),
        "two empty better-copy searches record the episode's outcome and count no empty \
             cycle for its season",
    );
}

#[tokio::test]
async fn a_better_copy_only_visit_stamps_no_series_and_a_new_episode_is_searched_on_its_own_turn() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = held_episode_below_its_cutoff(&storage).await;
    let Episode {
        series_id,
        season_id,
        ..
    } = episode_of(&storage, episodes[0]).await;
    let aired_later = storage
        .episodes()
        .create(&NewEpisode {
            series_id,
            season_id,
            number: 8,
            absolute_number: Some(8),
            title: Some("Episode 8".to_owned()),
            aired_at: Some(at(20_000)),
            monitored: true,
        })
        .await
        .expect("episode")
        .id;
    let indexer = ranked_tv_indexer(&[]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();
    let recheck = SignedDuration::from_hours(4);

    tick_at(&storage, &client, recheck, 10_000).await;
    let series_stamp = storage
        .series()
        .by_id(series_id)
        .await
        .expect("series lookup")
        .expect("the series")
        .last_search_at;
    tick_at(&storage, &client, recheck, 20_100).await;

    assert_eq!(
        (
            None,
            HashMap::from([(episodes[0], at(10_000)), (aired_later, at(20_100))]),
        ),
        (
            series_stamp,
            storage
                .episodes()
                .last_searched(series_id)
                .await
                .expect("the episodes' stamps"),
        ),
        "the better-copy search stamps its episode and not the series, so the episode that \
             airs within the series' recheck window is searched at the next tick",
    );
}

#[tokio::test]
async fn a_held_episode_of_a_tier_the_profile_does_not_rank_is_never_searched_for_a_better_copy() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_series_in(&storage, 81189, &[7], four_k_profile(), None).await;
    hold_file(&storage, &episodes, "Breaking Bad - S03E07.mkv", None).await;
    let indexer = ranked_tv_indexer(&[(UHD_EPISODE, UHD_MAGNET)]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let metrics = tick_at(&storage, &client, no_throttle(), 10_000).await;

    assert_eq!(
        (0, 0),
        (metrics.considered, client.enqueued_count()),
        "a held file whose quality the profile does not rank is not searched for a better copy",
    );
}

// An episode a picker grab brought before it aired holds a file below its
// cutoff; TV never searches an episode that has not aired.
#[tokio::test]
async fn a_held_episode_that_has_not_aired_is_not_searched_for_a_better_copy() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = held_episode_below_its_cutoff(&storage).await;
    storage
        .episodes()
        .update(
            episodes[0],
            &EpisodeUpdate {
                title: None,
                aired_at: Some(at(50_000)),
                monitored: None,
            },
        )
        .await
        .expect("the episode airs later");
    let indexer = ranked_tv_indexer(&[(UHD_EPISODE, UHD_MAGNET)]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let before = tick_at(&storage, &client, no_throttle(), 10_000).await;
    let aired = tick_at(&storage, &client, no_throttle(), 50_100).await;

    assert_eq!(
        (0, 1),
        (before.considered, aired.considered),
        "the held episode is searched for a better copy only once it has aired",
    );
}

#[tokio::test]
async fn a_dead_post_on_a_better_copy_grab_owes_no_search_at_once() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = held_episode_below_its_cutoff(&storage).await;
    let series_id = episode_of(&storage, episodes[0]).await.series_id;
    let indexer = ranked_tv_indexer(&[]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let posts = DeadPosts::serve(&storage).await;
    let client = FakeDownloadClient::new();
    let started = Timestamp::now().as_second();
    storage
        .episodes()
        .mark_searched(&episodes, at(started - 60))
        .await
        .expect("stamp the search that grabbed the dead post");

    posts
        .retire(
            &storage,
            0,
            GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            },
            &episodes,
        )
        .await;
    let recheck = SignedDuration::from_hours(4);
    let next = tick_at(&storage, &client, recheck, started + 5 * 60).await;
    let its_turn = tick_at(&storage, &client, recheck, started + DAY).await;

    assert_eq!(
        (0, 1),
        (next.considered, its_turn.considered),
        "a dead post on a better copy's grab is not searched again at once; the episode \
             waits for its daily turn",
    );
}

#[tokio::test]
async fn missing_episodes_are_searched_before_better_copies() {
    let TestStorage { storage, dir: _dir } = storage().await;
    held_episode_below_its_cutoff(&storage).await;
    let placement = Placement::seed(&storage, "/data/tv-273181", four_k_profile()).await;
    let missing = storage
        .series()
        .create(&test_util::new_series(
            273_181,
            "Better Call Saul",
            placement,
        ))
        .await
        .expect("series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: missing.id,
            number: 3,
            monitored: true,
        })
        .await
        .expect("season");
    storage
        .episodes()
        .create(&NewEpisode {
            series_id: missing.id,
            season_id: season.id,
            number: 7,
            absolute_number: Some(7),
            title: Some("Expenses".to_owned()),
            aired_at: Some(at(1_000)),
            monitored: true,
        })
        .await
        .expect("episode");
    let indexer = ranked_tv_indexer(&[]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    tick_at(&storage, &client, no_throttle(), 10_000).await;

    let asked: Vec<String> = indexer
        .received_requests()
        .await
        .expect("the indexer records its requests")
        .iter()
        .filter_map(|request| {
            request
                .url
                .query_pairs()
                .find(|(key, _)| key == "q")
                .map(|(_, text)| text.into_owned())
        })
        .collect();
    assert_eq!(
        vec!["Better Call Saul S03E07", "Breaking Bad S03E07"],
        asked,
        "the other series' missing episode is searched before the held episode's better \
             copy, though the held one's series comes first in the walk",
    );
}

#[tokio::test]
async fn search_missing_never_searches_a_held_episode_for_a_better_copy() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = held_episode_below_its_cutoff(&storage).await;
    let series_id = episode_of(&storage, episodes[0]).await.series_id;
    let indexer = ranked_tv_indexer(&[(UHD_EPISODE, UHD_MAGNET)]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();
    let series = storage
        .series()
        .by_id(series_id)
        .await
        .expect("series lookup")
        .expect("the series");

    let summary = rss::search_series_missing_now(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        &series,
        at(10_000),
    )
    .await;

    assert_eq!(
        (0, 0),
        (summary.considered, client.enqueued_count()),
        "search-missing searches missing episodes only",
    );
}

#[tokio::test]
async fn a_held_episode_whose_better_copy_downloads_is_not_searched_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    held_episode_below_its_cutoff(&storage).await;
    let indexer = ranked_tv_indexer(&[(UHD_EPISODE, UHD_MAGNET)]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let first = tick_at(&storage, &client, no_throttle(), 10_000).await;
    let a_day_on = tick_at(&storage, &client, no_throttle(), 10_000 + DAY).await;

    assert_eq!(
        (1, 0, 1),
        (first.grabbed, a_day_on.considered, client.enqueued_count()),
        "an episode whose better copy is downloading is not sought again",
    );
}

#[tokio::test]
async fn a_better_copy_naming_two_held_episodes_is_grabbed_once_for_both() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
    hold_file(
        &storage,
        &episodes,
        "Breaking Bad - S03E07-E08 - WEBDL-1080p.mkv",
        Some(QualityTier::WebDl1080p),
    )
    .await;
    let indexer =
        ranked_tv_indexer(&[("Breaking.Bad.S03E07E08.2160p.WEB-DL.x265-FLUX", UHD_MAGNET)]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let metrics = tick_at(&storage, &client, no_throttle(), 10_000).await;

    assert_eq!(
        (1, 1, 1, vec![1, 1]),
        (
            metrics.considered,
            metrics.grabbed,
            client.enqueued_count(),
            grabbed_rows_of(&storage, &episodes).await,
        ),
        "one double-episode better copy is grabbed once, covering both episodes it names",
    );
}

#[tokio::test]
async fn a_missing_episodes_grab_covers_the_held_episode_its_release_improves() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_series_in(&storage, 81189, &[8, 9], four_k_profile(), None).await;
    hold_file(
        &storage,
        &episodes[..1],
        "Breaking Bad - S03E08 - WEBDL-1080p.mkv",
        Some(QualityTier::WebDl1080p),
    )
    .await;
    let indexer =
        ranked_tv_indexer(&[("Breaking.Bad.S03E08E09.2160p.WEB-DL.x265-FLUX", UHD_MAGNET)]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let metrics = tick_at(&storage, &client, no_throttle(), 10_000).await;

    let held = status_of_episode(&storage, episodes[0]).await;
    assert_eq!(
        (
            1,
            1,
            vec![1, 1],
            AcquisitionVerdict::Waiting,
            vec![AcquisitionGate::OpenGrab],
        ),
        (
            metrics.grabbed,
            client.enqueued_count(),
            grabbed_rows_of(&storage, &episodes).await,
            held.verdict,
            held.gates,
        ),
        "the missing E9's grab covers the held E8 its release improves, so the release is \
             pushed once and E8 waits on it",
    );
}

// E8's Blu-ray 1080p ranks above the WEB-DL 1080p release that improves
// E7's 720p.
#[tokio::test]
async fn a_grab_leaves_out_the_named_episode_its_release_would_not_improve() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
    for (episode, name, tier) in [
        (
            episodes[0],
            "Breaking Bad - S03E07 - WEBDL-720p.mkv",
            QualityTier::WebDl720p,
        ),
        (
            episodes[1],
            "Breaking Bad - S03E08 - Bluray-1080p.mkv",
            QualityTier::BluRay1080p,
        ),
    ] {
        hold_file(&storage, &[episode], name, Some(tier)).await;
    }
    let indexer = ranked_tv_indexer(&[(
        "Breaking.Bad.S03E07E08.1080p.WEB-DL.x264-FLUX",
        RELEASE_MAGNET,
    )])
    .await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let metrics = tick_at(&storage, &client, no_throttle(), 10_000).await;

    assert_eq!(
        (
            2,
            1,
            vec![1, 0],
            Some(TargetSearchOutcome::AllRefused { candidates: 1 }),
            AcquisitionVerdict::Upgrading,
        ),
        (
            metrics.considered,
            client.enqueued_count(),
            grabbed_rows_of(&storage, &episodes).await,
            latest_outcome(&storage, episodes[1]).await,
            status_of_episode(&storage, episodes[1]).await.verdict,
        ),
        "the release improves E7 alone, so its grab covers E7 and E8 is still sought",
    );
}

#[tokio::test]
async fn the_better_copy_search_never_grabs_a_release_the_episode_was_grabbed_with_before() {
    let TestStorage { storage, dir: _dir } = storage().await;
    held_episode_below_its_cutoff(&storage).await;
    let server = MockServer::start().await;
    let items = [
        torznab_item(UHD_EPISODE, UHD_MAGNET, 5040),
        FeedItem {
            seeders: Some(5),
            ..torznab_item(UHD_OTHER_EPISODE, UHD_OTHER_MAGNET, 5040)
        },
    ];
    mount_search(&server, None, &feed(&items), None).await;
    seed_indexer(&storage, "primary", &server).await;
    let client = FakeDownloadClient::new();

    let first = tick_at(&storage, &client, no_throttle(), 10_000).await;
    let grab = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs")
        .into_iter()
        .next()
        .expect("the better copy's grab");
    storage
        .grab_history()
        .mark_status(grab.id, GrabStatus::Failed, 20_000)
        .await
        .expect("the grab fails");
    let a_day_on = tick_at(&storage, &client, no_throttle(), 10_000 + DAY).await;

    assert_eq!(
        (1, 1, Some(UHD_OTHER_MAGNET.to_owned())),
        (first.grabbed, a_day_on.grabbed, client.last_enqueued_url()),
        "after the better copy's grab failed, the next search passes over that release and \
             takes the other 4K copy",
    );
}
