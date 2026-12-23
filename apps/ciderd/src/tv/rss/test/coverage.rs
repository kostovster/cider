use cider_search::ReleaseView;
use cider_test_support::fault;
use cider_test_support::file_grab_link::{FileTable, file_grab_links};

use crate::tv::rss;
use crate::tv::test_support::ROKU_PROMETHEUS;

use super::*;

#[tokio::test]
async fn a_named_episode_another_run_is_grabbing_is_left_to_that_run() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
    let indexer =
        ranked_tv_indexer(&[("Breaking.Bad.S03E07E08.2160p.WEB-DL.x265-FLUX", UHD_MAGNET)]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();
    let _other_run = storage
        .claim_grab("tv", &episodes[1..])
        .expect("another run holds E8");

    tick_at(&storage, &client, no_throttle(), 10_000).await;

    assert_eq!(
        (1, vec![1, 0]),
        (
            client.enqueued_count(),
            grabbed_rows_of(&storage, &episodes).await,
        ),
        "E7's grab leaves out E8, which another run is grabbing",
    );
}

fn uhd_release(release_id: &str, title: &str) -> ReleaseView {
    let mut release = pack_candidate(release_id, title, false);
    release.quality = "WebDl2160p".to_owned();
    release
}

async fn planned_subs(strategy: &TvAcquisition, seeking: Seeking) -> Vec<TvSub> {
    let series = strategy
        .storage()
        .series()
        .by_id(1)
        .await
        .expect("by_id")
        .expect("series");
    strategy
        .plan(&SeriesVisit { series, seeking }, at(10_000))
        .await
        .expect("plans")
}

#[tokio::test]
async fn a_named_episode_another_run_grabbed_since_the_plan_is_not_covered_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
    for (episode, name) in [
        (episodes[0], "Breaking Bad - S03E07 - WEBDL-1080p.mkv"),
        (episodes[1], "Breaking Bad - S03E08 - WEBDL-1080p.mkv"),
    ] {
        hold_file(&storage, &[episode], name, Some(QualityTier::WebDl1080p)).await;
    }
    let indexer = ranked_tv_indexer(&[]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let (bus, _disp) = quiet_bus();
    let strategy = TvAcquisition::new(series_grabs(
        &storage,
        &bus,
        Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
    ))
    .await
    .expect("the strategy");
    let subs = planned_subs(&strategy, Seeking::BetterCopies).await;
    let other_run = storage
        .claim_grab("tv", &episodes[1..])
        .expect("another run claims E8");
    strategy
        .record_grab(
            &subs[1],
            &uhd_release("rid-single", "Breaking.Bad.S03E08.2160p.WEB-DL.x265-NTB"),
            at(10_000),
        )
        .await
        .expect("the other run grabs E8");
    drop(other_run);

    strategy
        .record_grab(
            &subs[0],
            &uhd_release(
                "rid-double",
                "Breaking.Bad.S03E07E08.2160p.WEB-DL.x265-FLUX",
            ),
            at(10_000),
        )
        .await
        .expect("E7's grab");

    assert_eq!(
        vec![1, 1],
        grabbed_rows_of(&storage, &episodes).await,
        "E8 stays covered by the other run's grab alone",
    );
}

#[tokio::test]
async fn a_failed_span_grab_backs_off_no_episode_it_left_to_another_run() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
    let indexer = ranked_tv_indexer(&[]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let (bus, _disp) = quiet_bus();
    let strategy = TvAcquisition::new(series_grabs(
        &storage,
        &bus,
        Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
    ))
    .await
    .expect("the strategy");
    let subs = planned_subs(&strategy, Seeking::Missing).await;
    let sub = subs
        .iter()
        .find(|sub| matches!(sub, TvSub::Episode { episode, .. } if episode.id == episodes[0]))
        .expect("E7's search");
    let mut span = uhd_release("rid-span", "Breaking.Bad.S03-S04.2160p.WEB-DL.x265-FLUX");
    span.download_url = format!("{}/gone.torrent", indexer.uri());
    let other_run = storage
        .claim_grab("tv", &episodes[1..])
        .expect("another run claims E8");

    let failure = strategy
        .record_grab(sub, &span, at(10_000))
        .await
        .expect_err("the release's file is gone");
    drop(other_run);
    strategy
        .record_grab_failure(sub, &span, failure.left_to_others, at(10_000))
        .await
        .expect("the failure is recorded");

    let mut failed = Vec::new();
    for &episode in &episodes {
        failed.push(history_rows(&storage, episode, EpisodeHistoryKind::Failed).await);
    }
    assert_eq!(
        vec![1, 0],
        failed,
        "E8 was left to the other run, so this run's failed grab holds it back from nothing",
    );
}

// The grab before it left E8 to another run; this one failed before it learned
// whether another run was grabbing any episode, so it answers for both.
#[tokio::test]
async fn a_grab_that_fails_before_its_claims_backs_off_every_episode_it_would_have_covered() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
    let indexer = ranked_tv_indexer(&[]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let (bus, _disp) = quiet_bus();
    let strategy = TvAcquisition::new(series_grabs(
        &storage,
        &bus,
        Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
    ))
    .await
    .expect("the strategy");
    let subs = planned_subs(&strategy, Seeking::Missing).await;
    let sub = subs
        .iter()
        .find(|sub| matches!(sub, TvSub::Episode { episode, .. } if episode.id == episodes[0]))
        .expect("E7's search");
    let mut span = uhd_release("rid-span", "Breaking.Bad.S03-S04.2160p.WEB-DL.x265-FLUX");
    span.download_url = format!("{}/gone.torrent", indexer.uri());
    let other_run = storage
        .claim_grab("tv", &episodes[1..])
        .expect("another run claims E8");
    strategy
        .record_grab(sub, &span, at(10_000))
        .await
        .expect_err("the release's file is gone");
    drop(other_run);

    fault::rename_column(&storage, "seasons", "number", "unread").await;
    let failure = strategy
        .record_grab(sub, &span, at(20_000))
        .await
        .expect_err("the series' seasons cannot be read");
    fault::rename_column(&storage, "seasons", "unread", "number").await;
    strategy
        .record_grab_failure(sub, &span, failure.left_to_others, at(20_000))
        .await
        .expect("the failure is recorded");

    let mut failed = Vec::new();
    for &episode in &episodes {
        failed.push(history_rows(&storage, episode, EpisodeHistoryKind::Failed).await);
    }
    assert_eq!(
        vec![1, 1],
        failed,
        "E8 was the earlier grab's to leave out, not this one's",
    );
}

#[derive(Debug, PartialEq, Eq)]
struct MultiEpisodeTake {
    release: String,
    // Enqueues after the first tick, then after the second.
    enqueued: [usize; 2],
    // Open `grab_history` rows after both ticks.
    grabs: usize,
    // Each seeded episode's `Grabbed` row count after both ticks.
    grabbed_rows: Vec<usize>,
}

async fn multi_episode_take(release: &str) -> MultiEpisodeTake {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_library_for(&storage, release).await;
    let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let mut enqueued = [0; 2];
    for (tick, secs) in [10_000, 20_000].into_iter().enumerate() {
        rss_sync_once(
            series_grabs(
                &storage,
                &bus,
                Arc::new(ClientList::qbittorrent(1, client.clone())),
            ),
            no_throttle(),
            || at(secs),
        )
        .await;
        enqueued[tick] = client.enqueued_count();
    }
    MultiEpisodeTake {
        release: release.to_owned(),
        enqueued,
        grabs: storage
            .grab_history()
            .open_grabs()
            .await
            .expect("the open grabs read")
            .len(),
        grabbed_rows: grabbed_rows_of(&storage, &episodes).await,
    }
}

// The per-episode pass plans a sub-scope per missing episode, and each
// one's search finds the release naming them all. The release is grabbed once
// per tick, its coverage lands on every episode it names, and the next tick
// leaves it alone while that grab is open.
#[tokio::test]
async fn a_multi_episode_release_is_grabbed_once_for_every_episode_it_names() {
    let releases = [
        ("South.Park.S23E01E02.1080p.WEB.h264-GRP", 2),
        ("South Park S23E01-E03 1080p WEB h264-GRP", 3),
        (
            "Rick and Morty / S3E1-10 of 10 [2017, BDRip 1080p] VO + Original + Sub (Rus, Eng)",
            10,
        ),
        (
            "Stranger.Things.S04. (E01-09) COMPLETE.1080p.WEBRip.x265-RARBM",
            9,
        ),
    ];
    let mut takes = Vec::with_capacity(releases.len());
    for (release, _) in releases {
        takes.push(multi_episode_take(release).await);
    }

    let once: Vec<MultiEpisodeTake> = releases
        .iter()
        .map(|&(release, episodes)| MultiEpisodeTake {
            release: release.to_owned(),
            enqueued: [1, 1],
            grabs: 1,
            grabbed_rows: vec![1; episodes],
        })
        .collect();
    assert_eq!(
        once, takes,
        "each release is grabbed once, with one Grabbed row per episode it names",
    );
}

// An episode the release names but the library already holds is not
// wanted; the release is still grabbed once for the others, and the imported
// episode gets no `Grabbed` row.
#[tokio::test]
async fn a_multi_episode_release_with_an_imported_episode_is_grabbed_once_for_the_rest() {
    let release = "South Park S23E01-E03 1080p WEB h264-GRP";
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_library_for(&storage, release).await;
    let file = storage
        .episode_files()
        .create(&cider_storage::test_util::episode_file(
            "/data/tv/South Park/Season 23/South Park - S23E01.mkv".to_owned(),
            900_000_000,
            Some(QualityTier::WebDl1080p),
            None,
            at(5_000),
        ))
        .await
        .expect("the E01 file row is created");
    storage
        .episode_files()
        .attach(file.id, &[episodes[0]])
        .await
        .expect("the E01 file attaches to E01");
    let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(1, client.enqueued_count(), "one enqueue for E02 + E03");
    assert_eq!(
        vec![0, 1, 1],
        grabbed_rows_of(&storage, &episodes).await,
        "coverage skips the imported E01",
    );
}

// An episode the release names but an open grab already covers is not
// wanted; the release is grabbed once for the others, and that episode keeps
// its open grab's one `Grabbed` row rather than gaining a second.
#[tokio::test]
async fn a_multi_episode_release_adds_no_row_to_an_episode_already_in_flight() {
    let release = "South Park S23E01-E03 1080p WEB h264-GRP";
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_library_for(&storage, release).await;
    let in_flight = "South.Park.S23E02.1080p.WEB.h264-GRP";
    record_open_grab(&storage, &episodes[1..2], in_flight, at(5_000)).await;
    let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(1, client.enqueued_count(), "one enqueue for E01 + E03");
    assert_eq!(
        vec![1, 1, 1],
        grabbed_rows_of(&storage, &episodes).await,
        "E02 keeps only its open grab's row",
    );
}

// An episode the release names but the library has switched off is not
// wanted, so the one grab records no row on it.
#[tokio::test]
async fn a_multi_episode_release_records_no_row_on_an_unmonitored_episode() {
    let release = "South Park S23E01-E03 1080p WEB h264-GRP";
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_library_for(&storage, release).await;
    storage
        .episodes()
        .set_monitored(episodes[1], false)
        .await
        .expect("E02 switched off");
    let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(1, client.enqueued_count(), "one enqueue for E01 + E03");
    assert_eq!(
        vec![1, 0, 1],
        grabbed_rows_of(&storage, &episodes).await,
        "coverage skips the unmonitored E02",
    );
}

// Coverage never marks an episode the release does not name, so a
// missing E03 next to an `S23E01E02` grab gets no row from it.
#[tokio::test]
async fn a_multi_episode_release_does_not_cover_a_missing_episode_it_does_not_name() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_library_for(&storage, "South Park S23E01-E03 1080p WEB h264-GRP").await;
    let named = "South.Park.S23E01E02.1080p.WEB.h264-GRP";
    let indexer = per_episode_tv_indexer(&[
        ("S23E01", named, RELEASE_MAGNET),
        ("S23E02", named, RELEASE_MAGNET),
    ])
    .await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(1, client.enqueued_count(), "one enqueue for E01 + E02");
    assert_eq!(
        vec![1, 1, 0],
        grabbed_rows_of(&storage, &episodes).await,
        "the unnamed E03 gets no Grabbed row",
    );
}

// A single-episode release still covers only the episode it
// names, so neighbouring episodes each get their own grab.
#[tokio::test]
async fn single_episode_releases_each_cover_only_their_own_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7, 8]).await;
    let indexer = per_episode_tv_indexer(&[
        ("S03E07", RELEASE_TITLE, RELEASE_MAGNET),
        (
            "S03E08",
            "Breaking.Bad.S03E08.1080p.WEB-DL.x264-FLUX",
            OTHER_MAGNET,
        ),
    ])
    .await;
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

    assert_eq!(2, metrics.grabbed, "one grab per episode");
    assert_eq!(2, client.enqueued_count(), "one enqueue per episode");
    assert_eq!(
        vec![vec![episodes[0]], vec![episodes[1]]],
        coverage_by_grab(&storage).await,
        "each grab covers only the episode its release names",
    );
}

// A title spelling out its episode names that one episode, so its
// grab covers E05 alone rather than every wanted episode of the season.
#[tokio::test]
async fn a_spelled_season_and_episode_release_covers_only_its_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[4, 5, 6]).await;
    let indexer = per_episode_tv_indexer(&[(
        "S03E05",
        "Breaking Bad (Season 3, Episode 5) 1080p WEB-DL x264-FLUX",
        RELEASE_MAGNET,
    )])
    .await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    rss_sync_once(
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
        vec![vec![episodes[1]]],
        coverage_by_grab(&storage).await,
        "the grab covers only the E05 its title names",
    );
}

// Search-missing asks the same wanted gate, so a
// multi-episode release is grabbed once there too.
#[tokio::test]
async fn search_missing_grabs_a_multi_episode_release_once() {
    let release = "South.Park.S23E01E02.1080p.WEB.h264-GRP";
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_library_for(&storage, release).await;
    let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();
    let series = storage
        .series()
        .list_monitored()
        .await
        .expect("the monitored series list reads back")
        .into_iter()
        .next()
        .expect("the seeded series is monitored");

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

    assert_eq!(1, summary.grabbed, "one grab for both episodes");
    assert_eq!(1, client.enqueued_count(), "one enqueue for both episodes");
    assert_eq!(
        vec![1, 1],
        grabbed_rows_of(&storage, &episodes).await,
        "the one grab records a Grabbed row on each episode it names",
    );
}

#[tokio::test]
async fn an_episode_download_completing_before_its_grab_is_recorded_still_lands_linked_to_it() {
    let indexer = tv_newznab_mock("Series.S01E01.1080p.WEB-DL", RELEASE_MAGNET).await;

    let landed = grab_completing_before_it_is_recorded(1, &indexer).await;

    assert_eq!(
        (vec![Some(landed.grab_id)], GrabStatus::Imported),
        (landed.links, landed.status),
    );
}

#[tokio::test]
async fn a_season_pack_completing_before_its_grab_is_recorded_still_lands_linked_to_it() {
    let indexer = season_pack_query_indexer("Series", 1, "Series.S01.1080p.WEB-DL").await;

    let landed = grab_completing_before_it_is_recorded(2, &indexer).await;

    assert_eq!(
        (vec![Some(landed.grab_id); 2], GrabStatus::Imported),
        (landed.links, landed.status),
    );
}

struct Landed {
    grab_id: i64,
    links: Vec<Option<i64>>,
    status: GrabStatus,
}

// A TV import tick lands after that hand-over and before the grab records its row.
async fn grab_completing_before_it_is_recorded(count: u16, indexer: &MockServer) -> Landed {
    let (storage, _series_id, _episodes, _dirs) = crate::tv::test::seeded_tv(count).await;
    let (bus, _disp) = quiet_bus();
    seed_indexer(&storage, "primary", indexer).await;
    let dl = TempDir::new().expect("download dir");
    let release = dl.path().join("Series.S01.1080p.WEB-DL");
    std::fs::create_dir_all(&release).expect("mkdir release");
    for number in 1..=count {
        std::fs::write(
            release.join(format!("Series.S01E{number:02}.1080p.WEB-DL.mkv")),
            b"fake mkv bytes",
        )
        .expect("write episode");
    }
    // The fake hands its first enqueue the handle `hash-1`.
    let client = FakeDownloadClient::new();
    client.add_completed("hash-1", "Series.S01.1080p.WEB-DL", release);
    let collaborators = crate::tv::test::tv_collaborators(&storage);
    let (tick_collaborators, tick_client) = (Arc::clone(&collaborators), client.clone());
    client.after_enqueue(move || {
        let (collaborators, client) = (Arc::clone(&tick_collaborators), tick_client.clone());
        async move {
            crate::tv::import_completed_with_client(&collaborators, 1, &client)
                .await
                .expect("import tick inside the grab");
        }
    });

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
    assert_eq!(1, metrics.grabbed, "the tick grabs the release once");
    crate::tv::import_completed_with_client(&collaborators, 1, &client)
        .await
        .expect("the next import tick");

    let grab = storage
        .grab_history()
        .by_external_id("hash-1")
        .await
        .expect("grab lookup")
        .expect("grab row");
    let links = file_grab_links(&storage, FileTable::Episode)
        .await
        .into_iter()
        .map(|link| link.grab_id)
        .collect();
    storage.close().await;
    Landed {
        grab_id: grab.id,
        links,
        status: grab.status,
    }
}

#[tokio::test]
async fn a_grab_of_the_episode_a_title_names_covers_that_episode_alone() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_great_greek_myths(&storage, &[(1, 3), (1, 6)]).await;

    let metrics = great_greek_myths_tick(&storage, ROKU_PROMETHEUS).await;

    assert_eq!(
        (1, 1, 0),
        (
            metrics.grabbed,
            grabbed_rows(&storage, episodes[&(1, 3)]).await,
            grabbed_rows(&storage, episodes[&(1, 6)]).await,
        ),
        "ROKU's S01E06 is Prometheus, cider's E03: E03 grabs it and E06, which it numbers, is not covered",
    );
    storage.close().await;
}
