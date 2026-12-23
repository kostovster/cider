use cider_core::IndexerAuth;
use cider_storage::{Judge, NewIndexer, ProbeReport, ProbeVerdict, Prober, SourceCause};
use jiff::fmt::rfc2822;
use jiff::tz::TimeZone;

use super::*;

// Acceptance: per-indexer behaviour — two enabled indexers both produce a
// result, yet the episode is grabbed exactly once. Under the engine one
// episode is one sub-scope whose `search` fans the two indexers out
// concurrently and merges their (identical) release into one ranked list, so
// the sub-scope is considered once and grabbed once — the no-double-grab
// dedup is structural (one sub-scope, one grab), not a reservation race.
// Which indexer issued the HTTP request is intentionally
// nondeterministic, so this asserts the deterministic invariant — exactly one
// grab — not which mock received a request.
#[tokio::test]
async fn two_indexers_do_not_both_grab_the_same_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let indexer_a = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    let indexer_b = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "alpha", &indexer_a).await;
    seed_indexer(&storage, "beta", &indexer_b).await;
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

    assert_eq!(1, metrics.grabbed, "the episode is grabbed exactly once");
    assert_eq!(
        1, metrics.considered,
        "one episode sub-scope is considered once (its search fans both indexers out)",
    );
    assert_eq!(
        0, metrics.rejected,
        "the merged single sub-scope grabs — no per-indexer reserved-reject remains",
    );
    assert_eq!(0, metrics.errored, "no errors across the two indexers");
    assert_eq!(1, client.enqueued_count(), "exactly one enqueue");
    assert_eq!(
        1,
        grabbed_rows(&storage, episodes[0]).await,
        "one Grabbed history row across both indexers",
    );
}

async fn one_release_indexer(
    title: &str,
    link: &str,
    size: u64,
    published: Timestamp,
    seeders: Option<u32>,
) -> MockServer {
    let body = feed(&[FeedItem {
        length: size,
        kind: None,
        pub_date: rfc2822::to_string(&published.to_zoned(TimeZone::UTC)).expect("an rfc 2822 date"),
        seeders,
        ..torznab_item(title, link, 5040)
    }]);
    let server = MockServer::start().await;
    mount_search(&server, None, &body, None).await;
    server
}

// Two torrent indexers answering one episode with two releases of equal
// score: one search merges both indexers' answers, so the tie goes by the
// releases' titles, whichever indexer answered first.
#[tokio::test]
async fn an_episode_tie_across_indexers_goes_by_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[7]).await;
    let published = Timestamp::now();
    let alpha = one_release_indexer(
        "Breaking.Bad.S03E07.1080p.WEB-DL.x264-NTb",
        RELEASE_MAGNET,
        900_000_000,
        published,
        Some(150),
    )
    .await;
    let beta = one_release_indexer(
        RELEASE_TITLE,
        OTHER_MAGNET,
        900_000_000,
        published,
        Some(150),
    )
    .await;
    seed_indexer(&storage, "alpha", &alpha).await;
    seed_indexer(&storage, "beta", &beta).await;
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
        Some(OTHER_MAGNET.to_owned()),
        client.last_enqueued_url(),
        "on a tie `…x264-FLUX` (the second indexer's) sorts before `…x264-NTb`",
    );
}

// The same release from two indexers is one candidate naming both, grabbed
// once; which of the two served its link is pinned by
// `a_merged_episode_release_is_grabbed_under_the_indexer_serving_its_link`.
#[tokio::test]
async fn one_release_two_indexers_answer_is_one_candidate_of_both() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[7]).await;
    let published = Timestamp::now();
    let alpha = one_release_indexer(
        RELEASE_TITLE,
        RELEASE_MAGNET,
        900_000_000,
        published,
        Some(150),
    )
    .await;
    let beta = one_release_indexer(
        RELEASE_TITLE,
        RELEASE_MAGNET,
        900_000_000,
        published,
        Some(150),
    )
    .await;
    seed_indexer(&storage, "alpha", &alpha).await;
    seed_indexer(&storage, "beta", &beta).await;
    let client = FakeDownloadClient::new();
    let grabs = series_grabs(
        &storage,
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
    );
    let strategy = TvAcquisition::new(grabs.clone())
        .await
        .expect("the indexer list loads");
    let series = storage
        .series()
        .list_monitored()
        .await
        .expect("list_monitored")
        .into_iter()
        .next()
        .expect("the seeded series is derived-monitored");
    let subs = strategy
        .plan(&missing_visit(&series), at(10_000))
        .await
        .expect("plan");
    let episode = subs
        .iter()
        .find(|sub| matches!(sub, TvSub::Episode { .. }))
        .expect("an episode sub-scope");

    let found = strategy
        .search(episode, None, at(10_000))
        .await
        .expect("the search runs");
    let PlanOutcome::Releases(releases) = found.value else {
        panic!("the episode search returns releases");
    };
    assert_eq!(
        vec![vec!["alpha".to_owned(), "beta".to_owned()]],
        releases
            .iter()
            .map(|release| release.indexers.clone())
            .collect::<Vec<_>>(),
    );

    rss_sync_once(grabs, no_throttle(), || at(10_000)).await;
    let grabs = storage.grab_history().list().await.expect("grab rows");
    let labels: Vec<Option<String>> = grabs.into_iter().map(|grab| grab.indexer).collect();
    assert_eq!(1, client.enqueued_count());
    assert!(
        matches!(labels.as_slice(), [Some(label)] if label == "alpha" || label == "beta"),
        "one grab, labelled with one of the two indexers: {labels:?}",
    );
}

// A stored session that no longer reads leaves its indexer out of the
// episode search; the other indexer still grabs.
#[tokio::test]
async fn an_indexer_whose_session_cannot_be_read_is_left_out_of_the_episode_search() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let broken = tv_newznab_mock(RELEASE_TITLE, OTHER_MAGNET).await;
    seed_indexer(&storage, "broken", &broken).await;
    let broken_id = storage
        .indexers()
        .list()
        .await
        .expect("list indexers")
        .into_iter()
        .find(|record| record.name == "broken")
        .expect("the broken indexer is stored")
        .id;
    storage
        .tracker_sessions()
        .upsert(broken_id, b"not a session", None, 100)
        .await
        .expect("store an unreadable session");
    let healthy = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "healthy", &healthy).await;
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
        (0, 1, Some(RELEASE_MAGNET.to_owned())),
        (metrics.errored, metrics.grabbed, client.last_enqueued_url()),
    );
    assert_eq!(1, grabbed_rows(&storage, episodes[0]).await);
}

// A torrent indexer and a Usenet indexer answering one episode at an equal
// score: the Usenet copy is grabbed.
#[tokio::test]
async fn the_episode_merge_prefers_usenet_on_a_tie() {
    use wiremock::matchers::{method, path};

    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[7]).await;
    let torrents = one_release_indexer(
        RELEASE_TITLE,
        RELEASE_MAGNET,
        900_000_000,
        Timestamp::now(),
        Some(150),
    )
    .await;
    let usenet = MockServer::start().await;
    let nzb = format!("{}/getnzb/1.nzb", usenet.uri());
    Mock::given(method("GET"))
        .and(path("/getnzb/1.nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            br#"<?xml version="1.0" encoding="UTF-8"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"></nzb>"#
                .as_slice(),
            "application/x-nzb",
        ))
        .mount(&usenet)
        .await;
    let usenet_feed =
        one_release_indexer(RELEASE_TITLE, &nzb, 950_000_000, at(1_700_000_000), None).await;
    seed_indexer(&storage, "torrents", &torrents).await;
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "usenet",
            TrackerKind::Newznab,
            &format!("{}/api", usenet_feed.uri()),
            &[5040],
        ))
        .await
        .expect("indexer");
    let qbit = FakeDownloadClient::new();
    let sab = FakeDownloadClient::new();

    rss_sync_once(
        series_grabs(&storage, &bus, torrent_and_usenet_clients(&qbit, &sab)),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        (0, Some(nzb)),
        (qbit.enqueued_count(), sab.last_enqueued_url()),
        "the Usenet copy is grabbed on a tie, the torrent copy is not",
    );
}

// Acceptance: an unbuildable indexer row (a stored URL that does not parse)
// is skipped inside the search fan-out — it neither errors the per-series
// search nor aborts the tick, and a second healthy indexer still grabs the
// episode.
#[tokio::test]
async fn an_unbuildable_indexer_is_skipped_and_the_tick_still_grabs() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::None,
            ..test_util::new_indexer("broken", TrackerKind::Torznab, "not a url", &[5040])
        })
        .await
        .expect("broken indexer");
    let healthy = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "healthy", &healthy).await;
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
        0, metrics.errored,
        "the unbuildable indexer is skipped by the search layer, not errored",
    );
    assert_eq!(
        1, metrics.grabbed,
        "the healthy indexer still grabs despite the broken one",
    );
    assert_eq!(1, client.enqueued_count(), "exactly one enqueue");
    assert_eq!(
        1,
        grabbed_rows(&storage, episodes[0]).await,
        "the episode has a Grabbed row from the healthy indexer",
    );
}

// An indexer row listing no category serves no TV category code: the
// episode search, which carries the TV codes, never dials it, and the
// indexer that lists one still grabs.
#[tokio::test]
async fn an_indexer_listing_no_category_is_not_dialled_for_an_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let uncategorised = tv_newznab_mock(RELEASE_TITLE, OTHER_MAGNET).await;
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "uncategorised",
            TrackerKind::Torznab,
            &format!("{}/api", uncategorised.uri()),
            &[],
        ))
        .await
        .expect("indexer");
    let healthy = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "healthy", &healthy).await;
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
        (0, 1, Some(RELEASE_MAGNET.to_owned())),
        (
            uncategorised
                .received_requests()
                .await
                .expect("recorded requests")
                .len(),
            metrics.grabbed,
            client.last_enqueued_url(),
        ),
        "the uncategorised indexer is never asked; the categorised one grabs",
    );
    assert_eq!(1, grabbed_rows(&storage, episodes[0]).await);
}

// The sync names each indexer to the search explicitly, which bypasses the
// default fan-out's sit-out skip; a tracker whose run holds (here a failed
// run its probe began) must still sit the tick out rather than be dialled.
#[tokio::test]
async fn a_sitting_out_indexer_is_not_dialled_by_the_tick() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let benched = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "benched", &benched).await;
    let benched_id = storage
        .indexers()
        .list()
        .await
        .expect("list indexers")
        .into_iter()
        .find(|record| record.name == "benched")
        .expect("the benched indexer is stored")
        .id;
    storage
        .sit_outs()
        .note_probe(&ProbeReport {
            indexer_id: benched_id,
            probed_at: 1,
            by: Prober::Loop,
            judge: Judge::Probe,
            duration: Duration::from_secs(1),
            verdict: ProbeVerdict::Failed {
                cause: SourceCause::Failed,
                reason: "indexer refused the probe".to_owned(),
            },
        })
        .await
        .expect("store the failed probe");
    let healthy = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "healthy", &healthy).await;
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
        0,
        benched
            .received_requests()
            .await
            .expect("request recording is on")
            .len(),
        "the sitting-out indexer is never dialled",
    );
    assert_eq!(1, metrics.grabbed, "the healthy indexer still grabs");
    assert_eq!(
        1,
        grabbed_rows(&storage, episodes[0]).await,
        "the episode has a Grabbed row from the healthy indexer",
    );
}

// A 429 answer mid-tick throttles the indexer for the rest of the tick: the
// fully-missing season's pack sub-scope meets the rate limit, and the
// per-episode sub-scopes that follow must not dial it again through the
// per-indexer filter, which bypasses the search's own skip.
#[tokio::test]
async fn an_indexer_rate_limited_mid_tick_is_not_dialled_again_that_tick() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, ResponseTemplate};

    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[7, 8]).await;
    let limited = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&limited)
        .await;
    seed_indexer(&storage, "limited", &limited).await;
    let healthy = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "healthy", &healthy).await;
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

    let searches = |requests: Vec<wiremock::Request>| -> BTreeSet<String> {
        requests
            .into_iter()
            .filter(|request| request.url.path() == "/api")
            .map(|request| request.url.to_string())
            .collect()
    };
    let healthy_searches = searches(healthy.received_requests().await.expect("recording"));
    let limited_searches = searches(limited.received_requests().await.expect("recording"));
    assert_eq!(
        3,
        healthy_searches.len(),
        "the tick ran the pack and both episode sub-scopes: {healthy_searches:?}",
    );
    assert_eq!(
        1,
        limited_searches.len(),
        "only the first sub-scope dials the rate-limited indexer: {limited_searches:?}",
    );
    let record = storage
        .indexers()
        .list()
        .await
        .expect("list indexers")
        .into_iter()
        .find(|record| record.name == "limited")
        .expect("the limited indexer is stored");
    assert_eq!(
        Some(SourceCause::RateLimited),
        record.sit_out.map(|run| run.cause()),
        "the rate limit sits the indexer out as a rate limit",
    );
}

// A TV source sitting out for a probe-cleared cause is treated like a disabled row: with it the
// only TV source, the tick searches nothing, records no outcome and counts no empty cycle.
#[tokio::test]
async fn a_tick_whose_only_tv_source_sits_out_for_a_probe_cleared_cause_counts_no_empty_cycle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7, 8]).await;
    let parked = MockServer::start().await;
    seed_indexer(&storage, "parked", &parked).await;
    let parked_id = storage
        .indexers()
        .list()
        .await
        .expect("list indexers")
        .into_iter()
        .find(|record| record.name == "parked")
        .expect("the parked indexer")
        .id;
    storage
        .sit_outs()
        .note_probe(&ProbeReport {
            indexer_id: parked_id,
            probed_at: 1,
            by: Prober::Loop,
            judge: Judge::Probe,
            duration: std::time::Duration::from_secs(1),
            verdict: ProbeVerdict::Failed {
                cause: SourceCause::Failed,
                reason: "indexer refused the probe".to_owned(),
            },
        })
        .await
        .expect("store the failed probe");

    let metrics = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    let recorded = storage
        .activity_events()
        .latest_search_outcome(&[cider_storage::ActivitySubject::Episode(episodes[0])])
        .await
        .expect("the outcome reads back")
        .map(|stored| stored.outcome);
    let cycles: Vec<u32> = storage
        .seasons()
        .empty_search_cycles(1)
        .await
        .expect("cycles")
        .into_values()
        .collect();
    assert_eq!(
        (0, None, vec![0]),
        (metrics.considered, recorded, cycles),
        "a source parked for a probe-cleared cause changes nothing, as a disabled row does",
    );
}

#[tokio::test]
async fn an_episode_whose_only_source_sits_out_rate_limited_records_no_source_available() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let unasked = MockServer::start().await;
    seed_indexer(&storage, "limited", &unasked).await;
    let limited = storage
        .indexers()
        .list()
        .await
        .expect("list indexers")
        .into_iter()
        .find(|record| record.name == "limited")
        .expect("the limited indexer")
        .id;
    storage
        .sit_outs()
        .note_search(
            Timestamp::now().as_second(),
            &[cider_storage::SearchDial {
                outcome: cider_storage::IndexerSearchOutcome {
                    indexer_id: limited,
                    kind: cider_storage::SearchOutcomeKind::RateLimited,
                    cache: None,
                    duration: std::time::Duration::from_secs(1),
                },
                reason: "indexer rate limited".to_owned(),
                retry_after: Some(std::time::Duration::from_hours(1)),
            }],
        )
        .await
        .expect("a rate limit");

    let metrics = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    let outcome = storage
        .activity_events()
        .latest_search_outcome(&[cider_storage::ActivitySubject::Episode(episodes[0])])
        .await
        .expect("the outcome reads back")
        .map(|stored| stored.outcome);
    assert_eq!(
        (
            (1, 0),
            Some(TargetSearchOutcome::SourcesUnavailable {
                sources: SourceNames::new(["limited"]),
            }),
            0,
        ),
        (
            (metrics.rejected, metrics.errored),
            outcome,
            unasked.received_requests().await.expect("recording").len(),
        ),
        "the tick dials nothing and records that no source was available, naming the one \
             that sat out",
    );
}

// A 500-returning indexer, the only one, answers nothing: the tick completes
// with nothing grabbed and no abort, and the episode's search is a search
// error, not "no results".
#[tokio::test]
async fn an_episode_search_no_indexer_answered_is_a_search_error() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let failing = failing_newznab_mock().await;
    seed_indexer(&storage, "broken", &failing).await;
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

    let outcome = storage
        .activity_events()
        .latest_search_outcome(&[cider_storage::ActivitySubject::Episode(episodes[0])])
        .await
        .expect("the outcome reads back")
        .map(|stored| stored.outcome);
    assert_eq!(
        (
            TickMetrics {
                considered: 1,
                errored: 1,
                ..TickMetrics::default()
            },
            Some(cider_storage::TargetSearchOutcome::SearchError),
            0,
        ),
        (metrics, outcome, client.enqueued_count()),
        "nothing is grabbed, and the search no indexer answered is errored as a search error",
    );
}

// A tick with no enabled indexers grabs nothing and records no error.
#[tokio::test]
async fn tick_with_no_indexers_is_a_noop() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let _episodes = seed_series(&storage, 81189, &[7]).await;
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

    assert_eq!(TickMetrics::default(), metrics, "no indexers, nothing done");
    assert_eq!(0, client.enqueued_count());
}

// slskd answers only the album search, so it is no TV source.
#[tokio::test]
async fn tick_with_only_a_soulseek_indexer_is_a_noop() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let _episodes = seed_series(&storage, 81189, &[7]).await;
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "slskd",
            TrackerKind::Soulseek,
            "http://127.0.0.1:1",
            &[],
        ))
        .await
        .expect("the soulseek indexer");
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
        TickMetrics::default(),
        metrics,
        "a Soulseek row is no TV source: nothing is searched, stamped or recorded",
    );
    storage.close().await;
}

// Two indexers list one release; the merged candidate keeps the link of the
// copy that answered first, and its grab must go by that copy's indexer: the
// label classifies the link, picks the cookie tracker the `.torrent` fetch
// goes through, and is recorded on the grab.
#[tokio::test]
async fn a_merged_episode_release_is_grabbed_under_the_indexer_serving_its_link() {
    use std::time::Duration;

    use wiremock::matchers::{method, path, query_param};

    const ALPHA_MAGNET: &str = "magnet:?xt=urn:btih:a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
    const BETA_MAGNET: &str = "magnet:?xt=urn:btih:b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";

    async fn serving(link: &str, delay: Duration, published: Timestamp) -> MockServer {
        let body = feed(&[FeedItem {
            kind: None,
            pub_date: rfc2822::to_string(&published.to_zoned(TimeZone::UTC))
                .expect("an rfc 2822 date"),
            seeders: Some(150),
            ..torznab_item(RELEASE_TITLE, link, 5040)
        }]);
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(body)
                    .set_delay(delay),
            )
            .mount(&server)
            .await;
        server
    }

    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[7]).await;
    let published = Timestamp::now();
    // `alpha` is stored first (the lower id) and answers last, so the kept
    // link is `beta`'s.
    let alpha = serving(ALPHA_MAGNET, Duration::from_secs(2), published).await;
    let beta = serving(BETA_MAGNET, Duration::ZERO, published).await;
    seed_indexer(&storage, "alpha", &alpha).await;
    seed_indexer(&storage, "beta", &beta).await;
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

    let pushed = client.last_enqueued_url().expect("the episode is grabbed");
    let served_by = match pushed.as_str() {
        ALPHA_MAGNET => "alpha",
        BETA_MAGNET => "beta",
        other => panic!("unexpected link pushed: {other}"),
    };
    let grabs = storage.grab_history().list().await.expect("grab rows");
    assert_eq!(
        vec![Some(served_by.to_owned())],
        grabs
            .into_iter()
            .map(|grab| grab.indexer)
            .collect::<Vec<_>>(),
        "the grab pushed {served_by}'s link, so it must go by {served_by}'s label",
    );
}
