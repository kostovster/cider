use std::collections::BTreeMap;

use cider_core::{SearchTurn, SearchedItem, Sought, TitledSeries};
use cider_download::{FileSelection, WantedFiles};
use cider_storage::{NewEpisodeHistory, SearchCycle, SearchEnd};

use crate::acquire::shared::test::{Held, held_response};
use crate::acquire::strategy::Candidate;
use crate::tv::acquisition::{self, TvMatch, TvQueryForm};
use crate::tv::test_support::seed_span_series;
use crate::tv::{grab, rss};

use super::*;

struct PackTick {
    episodes: Vec<i64>,
    enqueued: usize,
}

// A partly missing season whose per-episode searches came back empty two
// cycles running is searched as a season pack on the next cycle.
#[tokio::test]
async fn a_partly_missing_season_falls_back_to_a_pack_after_two_empty_cycles() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
    let file = storage
        .episode_files()
        .create(&cider_storage::test_util::episode_file(
            "/data/tv-81189/Breaking Bad/Season 03/S03E01.mkv".to_owned(),
            900_000_000,
            Some(QualityTier::WebDl1080p),
            None,
            at(5_000),
        ))
        .await
        .expect("episode file");
    storage
        .episode_files()
        .attach(file.id, &[episodes[0]])
        .await
        .expect("attach");
    let indexer = season_pack_query_indexer(SERIES_TITLE, 3, SEASON_PACK_TITLE).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let mut grabbed = Vec::new();
    for cycle in 1..=3 {
        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            move || at(10_000 * cycle),
        )
        .await;
        grabbed.push(metrics.grabbed);
    }

    assert_eq!(
        (vec![0, 0, 1], 1),
        (grabbed, client.enqueued_count()),
        "two empty cycles of per-episode searches, then the season pack is grabbed",
    );
}

#[tokio::test]
async fn a_pack_grab_downloads_only_the_missing_episodes_files() {
    use wiremock::matchers::{method, path};
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
    let file = storage
        .episode_files()
        .create(&cider_storage::test_util::episode_file(
            "/data/tv-81189/Breaking Bad/Season 03/S03E01.mkv".to_owned(),
            900_000_000,
            Some(QualityTier::WebDl1080p),
            None,
            at(5_000),
        ))
        .await
        .expect("episode file");
    storage
        .episode_files()
        .attach(file.id, &[episodes[0]])
        .await
        .expect("attach");
    let season_id = storage
        .episodes()
        .by_id(episodes[0])
        .await
        .expect("episode read")
        .expect("episode")
        .season_id;
    for _ in 0..2 {
        storage
            .seasons()
            .note_search_cycle(&[season_id], SearchCycle::Empty)
            .await
            .expect("count an empty cycle");
    }
    let indexer = MockServer::start().await;
    let pack_query = acquisition::season_pack_query(SERIES_TITLE, 3, TvQueryForm::Loop);
    let torrent_url = format!("{}/dl/pack.torrent", indexer.uri());
    mount_search(
        &indexer,
        Some(pack_query.text.as_str()),
        &feed(&[torznab_item(SEASON_PACK_TITLE, &torrent_url, 5040)]),
        Some(1),
    )
    .await;
    mount_search(&indexer, None, EMPTY_FEED, None).await;
    let episode_file = |number: u16| format!("Breaking.Bad.S03E0{number}.1080p.WEB-DL.mkv");
    let files: Vec<String> = (1..=3).map(episode_file).collect();
    let names: Vec<&str> = files.iter().map(String::as_str).collect();
    Mock::given(method("GET"))
        .and(path("/dl/pack.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(crate::tv::test::pack_torrent(SEASON_PACK_TITLE, &names)),
        )
        .mount(&indexer)
        .await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let metrics = rss_sync_once(
        &storage,
        &dialling_cache(),
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        (
            1,
            WantedFiles::new(vec![episode_file(2), episode_file(3)]).map(FileSelection::Only),
        ),
        (metrics.grabbed, client.last_enqueued_files()),
        "the pack downloads the files of the two episodes it covers, never the held episode's",
    );
}

async fn span_query_indexer(releases: &[(&str, &str)]) -> MockServer {
    let span_query = crate::tv::acquisition::bare_query(SERIES_TITLE);
    let server = MockServer::start().await;
    let items: Vec<FeedItem<'_>> = releases
        .iter()
        .map(|&(title, magnet)| torznab_item(title, magnet, 5040))
        .collect();
    mount_search(
        &server,
        Some(span_query.text.as_str()),
        &feed(&items),
        Some(1),
    )
    .await;
    mount_search(&server, None, EMPTY_FEED, None).await;
    server
}

async fn span_tick(storage: &Storage, client: &FakeDownloadClient) -> TickMetrics {
    let (bus, _disp) = quiet_bus();
    rss_sync_once(
        storage,
        &dialling_cache(),
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
        no_throttle(),
        || at(10_000),
    )
    .await
}

#[tokio::test]
async fn a_season_whose_pack_search_stayed_empty_searches_the_series_spans() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_span_series(&storage, 3).await;
    let indexer = span_query_indexer(&[]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let cache = dialling_cache();
    let strategy = TvAcquisition::new(
        &storage,
        &cache,
        &bus,
        Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
    )
    .await
    .expect("the indexer list loads");
    let series = storage
        .series()
        .by_id(1)
        .await
        .expect("by_id")
        .expect("series");
    let kinds = |subs: &[TvSub]| -> Vec<&'static str> {
        subs.iter()
            .map(|sub| match sub {
                TvSub::Pack { .. } => "pack",
                TvSub::Span { .. } => "span",
                TvSub::Episode { .. } => "episode",
                TvSub::Upgrade { .. } => "better copy",
            })
            .collect()
    };

    let at_three = strategy
        .plan(&missing_visit(&series), at(10_000))
        .await
        .expect("plans");
    let season_id = storage
        .episodes()
        .by_series(1)
        .await
        .expect("episodes")
        .into_iter()
        .find(|episode| episode.number == 3)
        .expect("an episode of season 3")
        .season_id;
    storage
        .seasons()
        .note_search_cycle(&[season_id], SearchCycle::Empty)
        .await
        .expect("a fourth empty cycle");
    let at_four = strategy
        .plan(&missing_visit(&series), at(10_000))
        .await
        .expect("plans");

    assert_eq!(
        vec!["pack", "episode", "episode", "episode", "episode"],
        kinds(&at_three),
        "three empty passes plan no span search",
    );
    assert_eq!(
        vec!["pack", "span", "episode", "episode", "episode", "episode"],
        kinds(&at_four),
        "the fourth empty pass plans the span search after the pack and before the episodes",
    );
    let span = &at_four[1];
    let TvSub::Span {
        seasons, covered, ..
    } = span
    else {
        panic!("the second sub-scope is the span search");
    };
    assert_eq!(
        (vec![3], 3),
        (seasons.clone(), covered.len()),
        "the span search is for season 3, the season whose pack stayed empty, and its missing episodes",
    );
    assert_eq!(
        SERIES_TITLE,
        span.query().text,
        "the span search asks for the bare series title",
    );
}

#[tokio::test]
async fn a_span_release_covering_the_season_is_grabbed_and_covers_every_wanted_episode() {
    const SPAN_TITLE: &str = "Breaking.Bad.S01-S03.1080p.BluRay.x264-GROUP";
    let TestStorage { storage, dir: _dir } = storage().await;
    let seeded = seed_span_series(&storage, 4).await;
    let indexer = span_query_indexer(&[(SPAN_TITLE, RELEASE_MAGNET)]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let metrics = span_tick(&storage, &client).await;

    assert_eq!(
        (1, 1, Some(SPAN_TITLE.to_owned())),
        (
            metrics.grabbed,
            client.enqueued_count(),
            client.last_enqueued_title()
        ),
        "the span release is grabbed once",
    );
    for episode_id in seeded
        .season_three
        .iter()
        .chain(std::iter::once(&seeded.season_two))
    {
        assert_eq!(
            1,
            grabbed_rows(&storage, *episode_id).await,
            "every wanted episode of the seasons the span holds is covered by the one grab",
        );
    }
    assert!(
        storage
            .seasons()
            .empty_search_cycles(1)
            .await
            .expect("cycles")
            .values()
            .all(|&cycles| cycles == 0),
        "the grab's coverage starts the empty-search count again",
    );
}

async fn seed_three_span_seasons(storage: &Storage, cycles: u32) -> HashMap<u16, Vec<i64>> {
    let mut seasons = HashMap::from([(3, seed_series(storage, 81189, &[1, 2, 3]).await)]);
    for number in [1, 2] {
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: 1,
                number,
                monitored: true,
            })
            .await
            .expect("season");
        let mut ids = Vec::new();
        for episode in [1, 2] {
            ids.push(
                storage
                    .episodes()
                    .create(&NewEpisode {
                        series_id: 1,
                        season_id: season.id,
                        number: episode,
                        absolute_number: None,
                        title: Some(format!("S{number}E{episode}")),
                        aired_at: Some(at(1_000)),
                        monitored: true,
                    })
                    .await
                    .expect("episode")
                    .id,
            );
        }
        seasons.insert(number, ids);
    }
    let season_ids: Vec<i64> = storage
        .seasons()
        .by_series(1)
        .await
        .expect("seasons")
        .into_iter()
        .map(|season| season.id)
        .collect();
    for _ in 0..cycles {
        storage
            .seasons()
            .note_search_cycle(&season_ids, SearchCycle::Empty)
            .await
            .expect("count an empty cycle");
    }
    seasons
}

#[tokio::test]
async fn a_span_grab_covers_only_the_seasons_its_release_spans() {
    const TWO_SEASONS: &str = "Breaking.Bad.S01-S02.1080p.BluRay.x264-GROUP";
    let rows_by_season =
        async |storage: &Storage, seasons: &HashMap<u16, Vec<i64>>, kind: EpisodeHistoryKind| {
            let mut rows = BTreeMap::new();
            for (&number, ids) in seasons {
                let mut count = 0;
                for &id in ids {
                    count += history_rows(storage, id, kind).await;
                }
                rows.insert(number, count);
            }
            rows
        };

    let TestStorage { storage, dir: _dir } = storage().await;
    let seasons = seed_three_span_seasons(&storage, 4).await;
    let indexer = span_query_indexer(&[(TWO_SEASONS, RELEASE_MAGNET)]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();
    let metrics = span_tick(&storage, &client).await;
    assert_eq!(
        (1, BTreeMap::from([(1, 2), (2, 2), (3, 0)])),
        (
            metrics.grabbed,
            rows_by_season(&storage, &seasons, EpisodeHistoryKind::Grabbed).await
        ),
        "a release spanning S01-S02 covers the episodes of those two seasons, not season 3's",
    );

    let TestStorage {
        storage: failing,
        dir: _failing_dir,
    } = cider_storage::test_util::storage().await;
    let seasons = seed_three_span_seasons(&failing, 4).await;
    let indexer = span_query_indexer(&[]).await;
    seed_indexer(&failing, "primary", &indexer).await;
    let (bus, _disp) = quiet_bus();
    let cache = dialling_cache();
    let strategy = TvAcquisition::new(
        &failing,
        &cache,
        &bus,
        Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
    )
    .await
    .expect("the indexer list loads");
    let series = failing
        .series()
        .by_id(1)
        .await
        .expect("by_id")
        .expect("series");
    let subs = strategy
        .plan(&missing_visit(&series), at(10_000))
        .await
        .expect("plans");
    let span = subs
        .iter()
        .find(|sub| matches!(sub, TvSub::Span { .. }))
        .expect("the three empty seasons plan a span search");
    strategy
        .record_grab_failure(
            span,
            &pack_candidate("rid-two-seasons", TWO_SEASONS, false),
            at(10_000),
        )
        .await
        .expect("the failure is recorded");
    assert_eq!(
        BTreeMap::from([(1, 2), (2, 2), (3, 0)]),
        rows_by_season(&failing, &seasons, EpisodeHistoryKind::Failed).await,
        "a failed grab of the S01-S02 release backs off only the episodes it would have covered",
    );
}

#[tokio::test]
async fn a_span_naming_other_seasons_only_is_refused() {
    const OTHER_SEASONS: &str = "Breaking.Bad.S01-S02.1080p.BluRay.x264-GROUP";
    const ANOTHER_SHOW: &str = "Better.Call.Saul.S01-S06.1080p.BluRay.x264-GROUP";
    let TestStorage { storage, dir: _dir } = storage().await;
    let seeded = seed_span_series(&storage, 4).await;
    let indexer = span_query_indexer(&[
        (OTHER_SEASONS, RELEASE_MAGNET),
        (ANOTHER_SHOW, OTHER_MAGNET),
    ])
    .await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let metrics = span_tick(&storage, &client).await;

    assert_eq!(
        (0, 0),
        (metrics.grabbed, client.enqueued_count()),
        "a span of seasons 1-2 holds no wanted season 3 episode, and another show's span is not the series",
    );
    assert_eq!(
        0,
        grabbed_rows(&storage, seeded.season_three[0]).await,
        "nothing covers season 3",
    );
    let series = bare_series(SERIES_TITLE);
    let span_of_three = TvMatch::Span {
        series: series.titled(),
        seasons: &[3],
    };
    let title = "Breaking.Bad.S01-S04.1080p";
    let parsed = cider_parser::parse(title);
    let spanning = Candidate {
        title,
        parsed: &parsed,
        imdb_id: None,
    };
    assert!(
        acquisition::matches(&span_of_three, spanning),
        "a span holding season 3 qualifies though its first season is 1",
    );
    assert!(
        !acquisition::matches(
            &TvMatch::SeasonPack {
                series: series.titled(),
                season: 3,
            },
            spanning,
        ),
        "the season 3 pack search still refuses it as season 1",
    );
    for (title, qualifies) in [
        ("Breaking.Bad.The.Complete.Series.1080p.BluRay", true),
        ("Breaking.Bad.S03.Complete.1080p.BluRay", false),
        ("Better.Call.Saul.The.Complete.Series.1080p", false),
    ] {
        let parsed = cider_parser::parse(title);
        assert_eq!(
            qualifies,
            acquisition::matches(
                &span_of_three,
                Candidate {
                    title,
                    parsed: &parsed,
                    imdb_id: None,
                },
            ),
            "{title}: a complete series of the series spans season 3; one season beside Complete and another show's complete series do not",
        );
    }
}

// Acceptance (automated season packs): a fully-missing, fully-aired season is
// grabbed as ONE season pack (preferred over per-episode) and the single grab
// is mapped onto every covered episode's Grabbed row — no episode is
// double-grabbed across the pack + per-episode paths.
#[tokio::test]
async fn full_missing_season_prefers_a_pack_and_maps_grabbed_to_every_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
    // Only the season-pack query finds the pack, so the grab is the
    // season-pack pass's.
    let indexer = season_pack_query_indexer(SERIES_TITLE, 3, SEASON_PACK_TITLE).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let metrics = rss_sync_once(
        &storage,
        &dialling_cache(),
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        1, metrics.grabbed,
        "the whole-season pack is grabbed once, not once per episode",
    );
    assert_eq!(
        1,
        client.enqueued_count(),
        "exactly one enqueue for the pack"
    );
    assert_eq!(Some(RELEASE_MAGNET.to_owned()), client.last_enqueued_url());
    assert_eq!(
        Some(SEASON_PACK_TITLE.to_owned()),
        client.last_enqueued_title(),
        "the season-pack grab carries the pack's title to the client",
    );
    for episode_id in &episodes {
        assert_eq!(
            1,
            grabbed_rows(&storage, *episode_id).await,
            "every covered episode gets exactly one Grabbed row (no double-grab)",
        );
    }
}

#[tokio::test]
async fn a_season_unmonitored_while_its_pack_search_runs_gets_nothing_grabbed() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let PackTick { enqueued, .. } = tick_with_the_pack_search_held(&storage, async |episodes| {
        set_monitoring(
            &storage,
            &episodes.iter().map(|&id| (id, false)).collect::<Vec<_>>(),
        )
        .await;
    })
    .await;

    assert_eq!(
        0, enqueued,
        "the season stopped being wanted during its pack search, so neither its pack nor any of its episodes is grabbed",
    );
}

#[tokio::test]
async fn a_season_grabbed_while_its_pack_search_runs_is_not_grabbed_again() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let PackTick { enqueued, .. } = tick_with_the_pack_search_held(&storage, async |episodes| {
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-pack".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: 1,
                }),
                ..test_util::new_grab("rid-pack", SEASON_PACK_TITLE, at(9_000).as_second())
            })
            .await
            .expect("the grab row is stored");
        grab::record_series_grab_coverage(
            &storage,
            episodes,
            grab.id,
            SEASON_PACK_TITLE,
            at(9_000),
        )
        .await
        .expect("the grab covers every episode of the season");
    })
    .await;

    assert_eq!(
        0, enqueued,
        "a grab made during the pack search covers the season, so nothing is grabbed again",
    );
}

#[tokio::test]
async fn a_season_filed_while_its_pack_search_runs_is_left_to_its_missing_episodes() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let PackTick { episodes, enqueued } =
        tick_with_the_pack_search_held(&storage, async |episodes| {
            let file = storage
                .episode_files()
                .create(&cider_storage::test_util::episode_file(
                    "/data/tv-81189/Breaking Bad/Season 03/Breaking Bad - S03E01.mkv".to_owned(),
                    900_000_000,
                    Some(QualityTier::WebDl1080p),
                    None,
                    at(9_000),
                ))
                .await
                .expect("the episode file is stored");
            storage
                .episode_files()
                .attach(file.id, &episodes[..1])
                .await
                .expect("the file attaches to E01");
        })
        .await;

    let mut rows = Vec::new();
    for &episode in &episodes {
        rows.push(grabbed_rows(&storage, episode).await);
    }
    assert_eq!(
        (2, vec![0, 1, 1]),
        (enqueued, rows),
        "E01 landed during the pack search, so the pack is left and E02 and E03 are grabbed alone",
    );
}

// Acceptance (per-child grab_id link): a season-pack grab writes ONE
// grab_history row and back-links every covered episode's Grabbed row to it.
// Asserted through the open-grab freeze gate: `open_grabbed_episode_ids`
// joins each episode's Grabbed row through `grab_id` to the grab's status, so
// every covered episode coming back proves the link was written (a NULL
// `grab_id` would drop the episode from the JOIN).
#[tokio::test]
async fn season_pack_grab_links_grab_id_on_every_covered_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
    // Only the season-pack query finds the pack, so the grab is the
    // season-pack pass's.
    let indexer = season_pack_query_indexer(SERIES_TITLE, 3, SEASON_PACK_TITLE).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let metrics = rss_sync_once(
        &storage,
        &dialling_cache(),
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
        no_throttle(),
        || at(10_000),
    )
    .await;
    assert_eq!(1, metrics.grabbed, "the season is grabbed once as a pack");

    let open: BTreeSet<i64> = storage
        .episode_history()
        .open_grabbed_episode_ids(1)
        .await
        .expect("open grabbed")
        .into_iter()
        .collect();
    assert_eq!(
        episodes.iter().copied().collect::<BTreeSet<i64>>(),
        open,
        "every covered episode's Grabbed row links to the pack's open grab",
    );
}

// The Pack arm of `TvAcquisition::failure_history` aggregates the
// WORST streak across its covered episodes — the max count paired with the
// latest failure time, even when they come from different episodes.
#[tokio::test]
async fn pack_failure_backoff_aggregates_worst_across_covered_episodes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[1, 2]).await;
    // Episode 1: three failures, latest at t=500. Episode 2: one at t=900.
    for (episode_id, secs) in [
        (episodes[0], 300),
        (episodes[0], 400),
        (episodes[0], 500),
        (episodes[1], 900),
    ] {
        storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Failed,
                release_title: None,
                quality: None,
                error: None,
                grab_id: None,
                created_at: at(secs),
            })
            .await
            .expect("failed row");
    }
    let client = FakeDownloadClient::new();
    let cache = dialling_cache();
    let strategy = TvAcquisition {
        storage: &storage,
        adapter_cache: &cache,
        events: &bus,
        router: Arc::new(ClientList::qbittorrent(1, client.clone())),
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
    let sub = TvSub::Pack {
        series: std::sync::Arc::new(series),
        season: 3,
        covered,
        profile: hd_profile(),
        searched: Vec::new(),
    };
    let streak = strategy.failure_history(&sub).await.expect("backoff");
    assert_eq!(
        ConsecutiveFailures::since(3, at(900)),
        streak,
        "max count (episode 1) with the latest failure time (episode 2)",
    );
}

// A season pack's outcome lands on its season and an episode's on the
// episode, so the episode's panel reads the newer of the two.
#[tokio::test]
async fn a_pack_outcome_is_recorded_on_the_season_and_an_episode_outcome_on_the_episode() {
    use cider_storage::{ActivitySubject, TargetSearchOutcome};

    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[1, 2]).await;
    let cache = dialling_cache();
    let strategy = TvAcquisition {
        storage: &storage,
        adapter_cache: &cache,
        events: &bus,
        router: Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
        indexers: Vec::new(),
        season_searches: Mutex::new(HashMap::new()),
        left_to_other_runs: Arc::default(),
    };
    let series = Arc::new(
        storage
            .series()
            .by_id(1)
            .await
            .expect("by_id")
            .expect("series"),
    );
    let covered = storage.episodes().by_series(1).await.expect("episodes");
    let season_id = covered.first().expect("a seeded episode").season_id;
    let episode = covered.get(1).expect("the second seeded episode").clone();
    let episode_id = episode.id;
    let pack = TvSub::Pack {
        series: Arc::clone(&series),
        season: 3,
        covered,
        profile: hd_profile(),
        searched: Vec::new(),
    };
    let single = TvSub::Episode {
        series,
        index: Arc::new(std::iter::empty::<(u16, &Episode)>().collect()),
        episode,
        season: 3,
        profile: hd_profile(),
        searched: SearchedItem {
            last_search_at: None,
            sought: Sought::Missing { since: at(0) },
            owes_retry: false,
        },
    };
    let pack_outcome = TargetSearchOutcome::NoResults;
    let episode_outcome = TargetSearchOutcome::AllBlocklisted { candidates: 2 };

    strategy
        .record_search_outcome(&pack, &pack_outcome.clone().into(), at(10_000))
        .await
        .expect("the pack outcome is recorded");
    strategy
        .record_search_outcome(&single, &episode_outcome.clone().into(), at(10_001))
        .await
        .expect("the episode outcome is recorded");

    let events = storage.activity_events();
    let on_season = events
        .latest_search_outcome(&[ActivitySubject::Season(season_id)])
        .await
        .expect("the season outcome reads back")
        .expect("the season has an outcome");
    let on_episode = events
        .latest_search_outcome(&[ActivitySubject::Episode(episode_id)])
        .await
        .expect("the episode outcome reads back")
        .expect("the episode has an outcome");
    assert_eq!(
        (
            (ActivitySubject::Season(season_id), pack_outcome),
            (ActivitySubject::Episode(episode_id), episode_outcome),
        ),
        (
            (on_season.subject, on_season.outcome),
            (on_episode.subject, on_episode.outcome),
        ),
        "the pack's outcome is the season's and the episode's its own",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_season_whose_searches_missed_a_source_counts_its_cycle_after_two_such_passes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[1, 2]).await;
    let cache = dialling_cache();
    let strategy = TvAcquisition {
        storage: &storage,
        adapter_cache: &cache,
        events: &bus,
        router: Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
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
    let season_id = covered.first().expect("a seeded episode").season_id;
    let episode = covered.get(1).expect("the second seeded episode").clone();
    let pack = TvSub::Pack {
        series: Arc::new(series.clone()),
        season: 3,
        covered,
        profile: hd_profile(),
        searched: Vec::new(),
    };
    let single = TvSub::Episode {
        series: Arc::new(series.clone()),
        index: Arc::new(std::iter::empty::<(u16, &Episode)>().collect()),
        episode,
        season: 3,
        profile: hd_profile(),
        searched: SearchedItem {
            last_search_at: None,
            sought: Sought::Missing { since: at(0) },
            owes_retry: false,
        },
    };
    let missed = || SourceNames::new(["The Pirate Bay"]);
    let empty = |missed: SourceNames| SearchEnd::new(TargetSearchOutcome::NoResults, missed);
    let unavailable =
        SearchEnd::from(TargetSearchOutcome::SourcesUnavailable { sources: missed() });
    let passes = [
        vec![
            (&pack, empty(missed())),
            (&single, empty(SourceNames::default())),
        ],
        vec![(&pack, unavailable)],
        vec![(&pack, empty(missed()))],
        vec![
            (&pack, empty(SourceNames::default())),
            (&single, SearchEnd::from(TargetSearchOutcome::SearchError)),
        ],
        vec![(&pack, empty(SourceNames::default()))],
    ];
    let mut counts = Vec::new();
    for pass in passes {
        for (sub, end) in pass {
            strategy
                .record_search_outcome(sub, &end, at(10_000))
                .await
                .expect("the outcome is recorded");
        }
        strategy
            .mark_searched(&missing_visit(&series), SearchTurn::Scheduled, at(10_000))
            .await
            .expect("the series is stamped");
        counts.push(
            storage
                .seasons()
                .empty_search_cycles(1)
                .await
                .expect("the counts read")
                .get(&season_id)
                .copied()
                .expect("the season's count"),
        );
    }

    assert_eq!(
        vec![0, 0, 1, 1, 2],
        counts,
        "a pass that missed a source counts once the two passes before it missed one too, a \
             pass no source could answer counts nothing, and a pass with an errored search \
             weighs nothing",
    );
    storage.close().await;
}

const fn season_three_pack() -> TvMatch<'static> {
    TvMatch::SeasonPack {
        series: TitledSeries {
            title: SERIES_TITLE,
            original_title: None,
            year: None,
            aliases: &[],
        },
        season: 3,
    }
}

#[test]
fn the_season_pack_scan_skips_a_flagged_pack_for_the_next_one() {
    let candidates = vec![
        pack_candidate("blocked", SEASON_PACK_TITLE, true),
        pack_candidate("single", RELEASE_TITLE, false),
        pack_candidate("clean", SEASON_PACK_TITLE, false),
    ];
    let pack = crate::acquire::query::pick(&candidates, |release| {
        season_three_pack().accepts_release(release)
    })
    .expect("a non-blocklisted whole-season pack remains");
    assert_eq!(
        "clean", pack.release_id,
        "a flagged pack is skipped, and a single episode never satisfies the pack predicate",
    );
}

#[test]
fn an_all_flagged_pack_set_leaves_the_season_open() {
    let candidates = vec![pack_candidate("blocked", SEASON_PACK_TITLE, true)];
    let pack = crate::acquire::query::pick(&candidates, |release| {
        season_three_pack().accepts_release(release)
    });
    assert!(
        pack.is_none(),
        "every whole-season candidate flagged yields no pack to grab",
    );
}

// The season-pack pass picks inside its indexer scan, so a season whose only
// packs belong to other shows must still hand them to the engine: its pick
// then reports the target as rejected-every-candidate instead of the search
// reading as empty — the silence that hides a too-strict predicate.
#[tokio::test]
async fn the_season_pack_search_hands_another_shows_pack_to_the_engine() {
    const OTHER_SHOW_PACK: &str = "Breaking.Bad.Insider.S03.1080p.WEB-DL.x264-FLUX";
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[1, 2]).await;
    let indexer = tv_newznab_mock(OTHER_SHOW_PACK, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();
    let cache = dialling_cache();
    let strategy = TvAcquisition::new(
        &storage,
        &cache,
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
    )
    .await
    .expect("the indexer list loads");
    let series = storage
        .series()
        .by_id(1)
        .await
        .expect("by_id")
        .expect("series");
    let covered = storage.episodes().by_series(1).await.expect("episodes");
    let sub = TvSub::Pack {
        series: Arc::new(series),
        season: 3,
        covered,
        profile: hd_profile(),
        searched: Vec::new(),
    };

    let found = strategy
        .search(&sub, None, at(10_000))
        .await
        .expect("pack search");
    let PlanOutcome::Releases(releases) = found.value else {
        panic!("a season-pack search is never availability-gated");
    };
    let parsed = cider_parser::parse(OTHER_SHOW_PACK);
    assert_eq!(
        (vec![OTHER_SHOW_PACK], false),
        (
            releases
                .iter()
                .map(|release| release.title.as_str())
                .collect::<Vec<_>>(),
            strategy.matches(
                &sub,
                Candidate {
                    title: OTHER_SHOW_PACK,
                    parsed: &parsed,
                    imdb_id: None,
                },
            ),
        ),
        "the other show's pack reaches the engine, whose match then rejects it",
    );
    storage.close().await;
}

async fn slow_pack_torrent_indexer(fetch_delay: std::time::Duration) -> MockServer {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    let server = MockServer::start().await;
    let link = format!("{}/dl/pack.torrent", server.uri());
    let body = feed(&[torznab_item(SEASON_PACK_TITLE, &link, 5040)]);
    mount_search(&server, None, &body, None).await;
    Mock::given(method("GET"))
        .and(path("/dl/pack.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(b"d8:announce4:test4:infod4:name4:packee".to_vec())
                .set_delay(fetch_delay),
        )
        .mount(&server)
        .await;
    server
}

// Search-missing runs inline behind the router timeout, which drops the
// request wherever it is. A season-pack grab it already started must still
// end recorded — its grab row and every covered episode's `Grabbed` row — or
// the freeze gate cannot see the live download and the season is grabbed
// again.
#[tokio::test]
async fn a_pack_grab_the_request_timeout_cuts_off_still_records_its_coverage() {
    use std::time::Duration;

    const TORRENT_FETCH: Duration = Duration::from_secs(3);
    // Past the instant search, while the grab's `.torrent` fetch still waits.
    const REQUEST_CUT: Duration = Duration::from_secs(1);
    const RECORD_WAIT: Duration = Duration::from_secs(10);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
    let indexer = slow_pack_torrent_indexer(TORRENT_FETCH).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();
    let cache = dialling_cache();
    let series = storage
        .series()
        .list_monitored()
        .await
        .expect("list_monitored")
        .into_iter()
        .next()
        .expect("the seeded series is derived-monitored");

    let request = rss::search_series_missing_now(
        &storage,
        &cache,
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
        &series,
        at(10_000),
    );
    let cut = tokio::time::timeout(REQUEST_CUT, request).await;
    assert!(
        cut.is_err(),
        "the request is dropped while its pack grab fetches the .torrent",
    );
    let covered = tokio::time::timeout(RECORD_WAIT, async {
        loop {
            let open = storage
                .episode_history()
                .open_grabbed_episode_ids(series.id)
                .await
                .expect("open grabbed");
            if open.len() == episodes.len() {
                return open;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the cut-off pack grab still records its coverage");

    assert_eq!(1, client.enqueued_count(), "the pack is enqueued once");
    assert_eq!(
        episodes.iter().copied().collect::<BTreeSet<i64>>(),
        covered.into_iter().collect::<BTreeSet<i64>>(),
        "every covered episode's Grabbed row links the pack's grab row, so the freeze gate sees the download",
    );
}

async fn tick_with_the_pack_search_held<F>(storage: &Storage, meanwhile: F) -> PackTick
where
    F: AsyncFnOnce(&[i64]),
{
    use wiremock::matchers::{method, path, query_param, query_param_contains};

    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(storage, 81189, &[1, 2, 3]).await;
    let pack_query = acquisition::season_pack_query(SERIES_TITLE, 3, TvQueryForm::Loop);
    let Held {
        response,
        arrived,
        release,
    } = held_response(
        ResponseTemplate::new(200).set_body_string(feed(&[torznab_item(
            SEASON_PACK_TITLE,
            RELEASE_MAGNET,
            5040,
        )])),
    );
    let indexer = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", pack_query.text.clone()))
        .respond_with(response)
        .with_priority(1)
        .mount(&indexer)
        .await;
    for (needle, title, magnet) in [
        (
            "S03E01",
            "Breaking.Bad.S03E01.1080p.WEB-DL.x264-FLUX",
            "magnet:?xt=urn:btih:aa03e01deadbeefcafef00dba5eba11feedfaced",
        ),
        (
            "S03E02",
            "Breaking.Bad.S03E02.1080p.WEB-DL.x264-FLUX",
            "magnet:?xt=urn:btih:aa03e02deadbeefcafef00dba5eba11feedfaced",
        ),
        (
            "S03E03",
            "Breaking.Bad.S03E03.1080p.WEB-DL.x264-FLUX",
            "magnet:?xt=urn:btih:aa03e03deadbeefcafef00dba5eba11feedfaced",
        ),
    ] {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .and(query_param_contains("q", needle))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(feed(&[torznab_item(title, magnet, 5040)])),
            )
            .with_priority(2)
            .mount(&indexer)
            .await;
    }
    mount_search(&indexer, None, EMPTY_FEED, None).await;
    seed_indexer(storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();
    let cache = dialling_cache();

    let interrupt = async {
        arrived.await.expect("the pack search reaches the indexer");
        meanwhile(&episodes).await;
        release
            .send(())
            .expect("the pack search is still held at the indexer");
    };
    tokio::join!(
        rss_sync_once(
            storage,
            &cache,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        ),
        interrupt,
    );
    PackTick {
        enqueued: client.enqueued_count(),
        episodes,
    }
}

#[tokio::test]
async fn a_span_release_taken_as_a_pack_is_not_grabbed_again_by_the_span_pass() {
    const SPAN_TITLE: &str = "Breaking.Bad.S03-S04.1080p.BluRay.x264-GROUP";
    let TestStorage { storage, dir: _dir } = storage().await;
    let season_three = seed_series(&storage, 81189, &[1, 2, 3]).await;
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: 1,
            number: 4,
            monitored: true,
        })
        .await
        .expect("season 4");
    let mut season_four = Vec::new();
    for number in [1, 2] {
        season_four.push(
            storage
                .episodes()
                .create(&NewEpisode {
                    series_id: 1,
                    season_id: season.id,
                    number,
                    absolute_number: None,
                    title: Some(format!("Four {number}")),
                    aired_at: Some(at(1_000)),
                    monitored: true,
                })
                .await
                .expect("season 4 episode")
                .id,
        );
    }
    for _ in 0..4 {
        storage
            .seasons()
            .note_search_cycle(&[season.id], SearchCycle::Empty)
            .await
            .expect("count an empty cycle");
    }
    let server = MockServer::start().await;
    let body = feed(&[torznab_item(SPAN_TITLE, RELEASE_MAGNET, 5040)]);
    mount_search(&server, None, &body, None).await;
    seed_indexer(&storage, "primary", &server).await;
    let client = FakeDownloadClient::new();

    let metrics = span_tick(&storage, &client).await;

    let mut rows = Vec::new();
    for id in season_three.iter().chain(&season_four) {
        rows.push(grabbed_rows(&storage, *id).await);
    }
    assert_eq!(
        (1, 1, vec![1, 1, 1, 1, 1]),
        (metrics.grabbed, client.enqueued_count(), rows),
        "the S03-S04 release is grabbed once and its one grab covers seasons 3 and 4",
    );
}

#[tokio::test]
async fn a_span_release_grabbed_by_the_pack_pass_covers_every_season_it_spans() {
    const SPAN_TITLE: &str = "Breaking.Bad.S03-S04.1080p.BluRay.x264-GROUP";
    let TestStorage { storage, dir: _dir } = storage().await;
    let season_three = seed_series(&storage, 81189, &[1, 2, 3]).await;
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: 1,
            number: 4,
            monitored: true,
        })
        .await
        .expect("season 4");
    let season_four = storage
        .episodes()
        .create(&NewEpisode {
            series_id: 1,
            season_id: season.id,
            number: 1,
            absolute_number: None,
            title: Some("Four 1".to_owned()),
            aired_at: Some(at(1_000)),
            monitored: true,
        })
        .await
        .expect("season 4 episode")
        .id;
    let indexer = season_pack_query_indexer(SERIES_TITLE, 3, SPAN_TITLE).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    let metrics = span_tick(&storage, &client).await;

    let mut rows = Vec::new();
    for id in season_three.iter().chain(std::iter::once(&season_four)) {
        rows.push(grabbed_rows(&storage, *id).await);
    }
    assert_eq!(
        (1, 1, vec![1, 1, 1, 1]),
        (metrics.grabbed, client.enqueued_count(), rows),
        "the season 3 pack search takes the S03-S04 release, and its grab covers the season 4 episode too",
    );
}
