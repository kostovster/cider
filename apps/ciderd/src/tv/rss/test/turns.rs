use crate::reconcile::dead_post;

use super::*;

// Acceptance (air-date gate): an episode whose air date is still in the future
// is not auto-searched — it is not even a candidate, so nothing is grabbed.
#[tokio::test]
async fn unaired_episode_is_not_auto_searched() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    // Push the episode's air date past the tick.
    storage
        .episodes()
        .update(
            episodes[0],
            &cider_storage::EpisodeUpdate {
                title: None,
                aired_at: Some(at(20_000)),
                monitored: None,
            },
        )
        .await
        .expect("update aired_at");
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let metrics = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        0, metrics.considered,
        "an unaired episode is not a search candidate",
    );
    assert_eq!(0, metrics.grabbed, "nothing grabbed");
    assert_eq!(0, client.enqueued_count(), "no enqueue");
}

// An episode missing for 30 days or more is searched once a day: the loop
// stamps the episode it searched, and five hours on leaves it while its
// series is due again.
#[tokio::test]
async fn an_episode_missing_for_over_thirty_days_is_searched_once_a_day() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[1]).await;
    let indexer = ranked_tv_indexer(&[]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();
    let grabs = series_grabs(
        &storage,
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
    );
    let day = 86_400;
    let tick = |secs: i64| {
        rss_sync_once(grabs.clone(), SignedDuration::from_hours(4), move || {
            at(secs)
        })
    };

    let first = tick(40 * day).await;
    let second = tick(40 * day + 5 * 3_600).await;

    assert_eq!(
        ((1, 0), Some(at(40 * day))),
        (
            (first.considered, second.considered),
            storage
                .episodes()
                .last_search_at(episodes[0])
                .await
                .expect("the episode's stamp"),
        ),
        "the episode is searched and stamped on day 40, then not again five hours on",
    );
}

#[tokio::test]
async fn a_season_pack_search_stamps_every_episode_it_covers() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let ids = seed_series(&storage, 81189, &[1, 2]).await;
    let strategy = TvAcquisition {
        grabs: series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
        ),
        indexers: Vec::new(),
        season_searches: Mutex::new(HashMap::new()),
        left_to_other_runs: Arc::default(),
    };
    let series = storage
        .series()
        .by_id(1)
        .await
        .expect("by_id")
        .expect("series");
    let covered = storage.episodes().by_series(1).await.expect("episodes");
    let pack = TvSub::Pack {
        series: Arc::new(series),
        season: 3,
        covered,
        profile: hd_profile(),
        searched: Vec::new(),
    };

    strategy
        .mark_sub_searched(&pack, at(10_000))
        .await
        .expect("the pack's episodes are stamped");

    let stamps = storage
        .episodes()
        .last_searched(1)
        .await
        .expect("the episodes' stamps");
    assert_eq!(
        vec![Some(at(10_000)); 2],
        ids.iter()
            .map(|id| stamps.get(id).copied())
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn an_undated_episode_of_a_season_with_no_aired_episode_is_not_auto_searched() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[1]).await;
    storage
        .episodes()
        .update(
            episodes[0],
            &EpisodeUpdate {
                title: None,
                aired_at: Some(at(20_000)),
                monitored: None,
            },
        )
        .await
        .expect("push the first episode's air date past the tick");
    let first = storage
        .episodes()
        .by_id(episodes[0])
        .await
        .expect("read the first episode")
        .expect("the first episode exists");
    storage
        .episodes()
        .create(&NewEpisode {
            series_id: first.series_id,
            season_id: first.season_id,
            number: 7,
            absolute_number: Some(7),
            title: Some("Episode 7".to_owned()),
            aired_at: None,
            monitored: true,
        })
        .await
        .expect("an undated episode in the same season");
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let metrics = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        (0, 0, 0),
        (metrics.considered, metrics.grabbed, client.enqueued_count()),
        "an undated episode of a season with no aired episode is not a search candidate",
    );
}

// Acceptance (wanted predicate re-opens on failure): an episode frozen by an
// open grab re-opens for search once that grab flips to `failed` while the
// episode is still file-less — the freeze is the grab's *live* status, not a
// permanent "was ever grabbed" mark.
#[tokio::test]
async fn episode_reopens_after_its_grab_flips_to_failed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let first = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;
    assert_eq!(1, first.grabbed, "first tick grabs the missing episode");
    assert_eq!(
        vec![episodes[0]],
        storage
            .episode_history()
            .open_grabbed_episode_ids(1)
            .await
            .expect("open grabbed"),
        "the episode is frozen while its grab is open",
    );

    // The reconciler retires the grab as failed (its download errored out).
    let grab = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs")
        .into_iter()
        .next()
        .expect("one open grab");
    storage
        .grab_history()
        .mark_status(grab.id, GrabStatus::Failed, 1_000)
        .await
        .expect("flip grab to failed");
    assert!(
        storage
            .episode_history()
            .open_grabbed_episode_ids(1)
            .await
            .expect("open grabbed")
            .is_empty(),
        "the episode is no longer frozen once its grab failed",
    );

    let second = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(20_000),
    )
    .await;
    assert_eq!(
        1, second.grabbed,
        "the still file-less episode re-opens and is grabbed again",
    );
    assert_eq!(2, client.enqueued_count(), "a second enqueue fired");
}

// Acceptance (X-MEN regression): a stale series grab still in `grabbed`
// status keeps its episodes frozen across ticks even with no live queue item
// backing it — a repeated tick must NOT re-grab. Only once the reconciler
// flips that stale grab to `failed` do the episodes become re-searchable.
// (The bug this guards: freezing on "was ever grabbed" would strand the
// episodes forever; freezing on the grab's live status re-opens them once the
// stale grab is retired.)
#[tokio::test]
async fn xmen_stale_open_grab_freezes_episodes_until_flipped_failed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let first = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;
    assert_eq!(1, first.grabbed, "the episode is grabbed once");

    // Second tick: the grab is stale (open, but nothing is progressing it) —
    // the episode must stay frozen, not be re-grabbed.
    let second = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(20_000),
    )
    .await;
    assert_eq!(
        0, second.grabbed,
        "a stale-but-open grab keeps the episode frozen — no double-grab",
    );
    assert_eq!(
        0, second.considered,
        "the frozen episode is not a wanted candidate (open-grab gate = wanted predicate)",
    );
    assert_eq!(1, client.enqueued_count(), "still exactly one enqueue");

    // The reconciler retires the stale grab.
    let grab = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs")
        .into_iter()
        .next()
        .expect("one open grab");
    storage
        .grab_history()
        .mark_status(grab.id, GrabStatus::Failed, 1_000)
        .await
        .expect("flip grab to failed");

    // Third tick: the episodes are re-searchable now the stale grab is gone.
    let third = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(30_000),
    )
    .await;
    assert_eq!(
        1, third.grabbed,
        "once the stale grab is failed the episode is re-searchable",
    );
    assert_eq!(2, client.enqueued_count(), "a second enqueue fired");
    assert_eq!(
        1,
        episodes.len(),
        "regression fixture is the single stranded episode",
    );
}

// Acceptance (throttle): a second tick inside the recheck window does no
// search and does not even examine the series — `last_search_at` gates the
// re-search instead of being a cosmetic ordering key. With no result yet (the
// indexer returns nothing), the first tick stamps the series; the second tick,
// one second later and well inside the hour-long window, skips it entirely.
#[tokio::test]
async fn tick_within_recheck_window_skips_the_series() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let _episodes = seed_series(&storage, 81189, &[7]).await;
    let failing = failing_newznab_mock().await;
    seed_indexer(&storage, "empty", &failing).await;
    let client = FakeDownloadClient::new();
    let recheck = SignedDuration::from_hours(1);

    let first = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        recheck,
        || at(10_000),
    )
    .await;
    assert_eq!(
        1, first.considered,
        "first tick examines the missing episode"
    );

    let second = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        recheck,
        || at(10_001),
    )
    .await;
    assert_eq!(
        TickMetrics::default(),
        second,
        "a tick inside the recheck window does not re-examine the series",
    );
}

// Acceptance (throttle): once the recheck window has elapsed, the series
// is examined again — the throttle delays the re-search, it does not disable
// it.
#[tokio::test]
async fn tick_after_recheck_window_re_examines_the_series() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let _episodes = seed_series(&storage, 81189, &[7]).await;
    let failing = failing_newznab_mock().await;
    seed_indexer(&storage, "empty", &failing).await;
    let client = FakeDownloadClient::new();
    let recheck = SignedDuration::from_hours(1);

    let first = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        recheck,
        || at(10_000),
    )
    .await;
    assert_eq!(
        1, first.considered,
        "first tick examines the missing episode"
    );

    // One hour and a second later — past the window.
    let later = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        recheck,
        || at(13_601),
    )
    .await;
    assert_eq!(
        1, later.considered,
        "a tick past the recheck window re-examines the series",
    );
}

async fn next_search_of_episode(storage: &Storage, id: i64) -> Timestamp {
    status_of_episode(storage, id)
        .await
        .next_search_at
        .expect("a missing episode has a next search")
        .parse()
        .expect("the next search is a timestamp")
}

// The series' run stamps the series at its end, so a post that died while
// the run went on leaves the series stamped after it.
#[tokio::test]
async fn an_episode_whose_usenet_post_died_mid_run_is_searched_again_at_the_next_tick() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7, 8]).await;
    let series_id = storage
        .episodes()
        .by_id(episodes[0])
        .await
        .expect("episode lookup")
        .expect("the seeded episode")
        .series_id;
    let indexer = ranked_tv_indexer(&[]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let posts = DeadPosts::serve(&storage).await;
    let client = FakeDownloadClient::new();
    let grabs = series_grabs(
        &storage,
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
    );
    let started = Timestamp::now();
    let minutes = |count| started + SignedDuration::from_mins(count);
    storage
        .episodes()
        .mark_searched(&episodes, minutes(-1))
        .await
        .expect("stamp the search that grabbed the dead post");
    let tick = |count| {
        rss_sync_once(grabs.clone(), SignedDuration::from_hours(4), move || {
            minutes(count)
        })
    };

    posts
        .retire(
            &storage,
            0,
            GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            },
            &episodes[..1],
        )
        .await;
    storage
        .series()
        .mark_searched(series_id, minutes(1))
        .await
        .expect("the run stamps its series at its end");
    let due_now = next_search_of_episode(&storage, episodes[0]).await <= Timestamp::now();
    let next = tick(5).await;
    let after = tick(10).await;

    assert_eq!(
        (true, 1, 0, true, ConsecutiveFailures::none()),
        (
            due_now,
            next.considered,
            after.considered,
            storage
                .blocklist()
                .release_ids()
                .await
                .expect("the blocklist")
                .contains(&dead_post::release_id(0)),
            storage
                .episode_history()
                .consecutive_failures(episodes[0])
                .await
                .expect("the failure streak"),
        ),
        "the dead post is blocklisted, backs nothing off, and the next tick searches its \
             episode alone, never the season's pack",
    );
}

// Two missing episodes of one old season, both last searched 23 hours ago
// on the daily tier: the second is due in an hour.
#[tokio::test]
async fn the_search_after_a_dead_post_stamps_neither_the_sibling_episode_nor_the_series() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7, 8]).await;
    let series_id = episode_of(&storage, episodes[0]).await.series_id;
    let indexer = ranked_tv_indexer(&[]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let posts = DeadPosts::serve(&storage).await;
    let client = FakeDownloadClient::new();
    let last = Timestamp::now() - SignedDuration::from_hours(23);
    storage
        .episodes()
        .mark_searched(&episodes, last)
        .await
        .expect("stamp the episodes");
    storage
        .series()
        .mark_searched(series_id, last)
        .await
        .expect("stamp the series");
    let before = next_search_of_episode(&storage, episodes[1]).await;

    posts
        .retire(
            &storage,
            0,
            GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            },
            &episodes[..1],
        )
        .await;
    let after_the_post = next_search_of_episode(&storage, episodes[1]).await;
    rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        SignedDuration::from_hours(4),
        Timestamp::now,
    )
    .await;

    assert_eq!(
        [before; 2],
        [
            after_the_post,
            next_search_of_episode(&storage, episodes[1]).await,
        ],
        "neither the dead post nor the search it is owed stamps the sibling or the series",
    );
}

#[tokio::test]
async fn a_dead_season_pack_is_searched_again_out_of_turn_and_stamps_only_what_it_covered() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let pack = seed_series(&storage, 81189, &[7, 8]).await;
    let Episode {
        series_id,
        season_id: pack_season,
        ..
    } = episode_of(&storage, pack[0]).await;
    let other_season = storage
        .seasons()
        .create(&NewSeason {
            series_id,
            number: 4,
            monitored: true,
        })
        .await
        .expect("season");
    let other = storage
        .episodes()
        .create(&NewEpisode {
            series_id,
            season_id: other_season.id,
            number: 1,
            absolute_number: None,
            title: None,
            aired_at: Some(at(1_000)),
            monitored: true,
        })
        .await
        .expect("episode")
        .id;
    let indexer = ranked_tv_indexer(&[]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let posts = DeadPosts::serve(&storage).await;
    let client = FakeDownloadClient::new();
    let started = Timestamp::now();
    let last = at(started.as_second() - 3_600);
    let visited = at(started.as_second() + 300);
    storage
        .episodes()
        .mark_searched(&[pack[0], pack[1], other], last)
        .await
        .expect("stamp the episodes");
    storage
        .series()
        .mark_searched(series_id, last)
        .await
        .expect("stamp the series");

    posts
        .retire(
            &storage,
            0,
            GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            },
            &pack,
        )
        .await;
    let tick = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        SignedDuration::from_hours(4),
        move || visited,
    )
    .await;

    let series_stamp = storage
        .series()
        .by_id(series_id)
        .await
        .expect("series lookup")
        .expect("the series")
        .last_search_at;
    let cycles = storage
        .seasons()
        .empty_search_cycles(series_id)
        .await
        .expect("the season counts");
    assert_eq!(
        (
            3,
            HashMap::from([(pack[0], visited), (pack[1], visited), (other, last)]),
            Some(last),
            HashMap::from([(pack_season, 1), (other_season.id, 0)]),
        ),
        (
            tick.considered,
            storage
                .episodes()
                .last_searched(series_id)
                .await
                .expect("the episodes' stamps"),
            series_stamp,
            cycles,
        ),
        "the pack and its two episodes are searched and stamped, the series is not, and \
             the empty search counts for the pack's season alone",
    );
}

#[tokio::test]
async fn a_dead_post_past_the_bound_of_one_covered_episode_backs_every_covered_one_off() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_series(&storage, 81189, &[7, 8]).await;
    let series_id = storage
        .episodes()
        .by_id(episodes[0])
        .await
        .expect("episode lookup")
        .expect("the seeded episode")
        .series_id;
    let target = GrabTarget {
        kind: GrabTargetKind::Series,
        id: series_id,
    };
    let posts = DeadPosts::serve(&storage).await;
    for job in 0..7 {
        posts.retire(&storage, job, target, &episodes[..1]).await;
    }
    let within = failed_rows(&storage, episodes[0]).await;

    posts.retire(&storage, 7, target, &episodes).await;

    assert_eq!(
        (0, 1, 1),
        (
            within,
            failed_rows(&storage, episodes[0]).await,
            failed_rows(&storage, episodes[1]).await,
        ),
        "seven dead posts of one episode write no failure, and a pack covering it then writes one per episode",
    );
}
