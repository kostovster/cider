use crate::tv::rss;

use super::*;

// Acceptance (Search missing): the on-demand per-series auto-grab
// grabs EVERY monitored, file-less episode now — not the picker — and records
// a Grabbed history row per episode, returning the run tally.
#[tokio::test]
async fn search_series_missing_now_grabs_every_missing_episode() {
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
    let series = storage
        .series()
        .list_monitored()
        .await
        .expect("list_monitored")
        .into_iter()
        .next()
        .expect("the seeded series is derived-monitored");

    let summary = rss::search_series_missing_now(
        &storage,
        &dialling_cache(),
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
        &series,
        at(10_000),
    )
    .await;

    assert_eq!(2, summary.grabbed, "both missing episodes grabbed");
    assert_eq!(0, summary.errored, "no errors");
    assert_eq!(2, client.enqueued_count(), "two enqueues");
    assert_eq!(1, grabbed_rows(&storage, episodes[0]).await);
    assert_eq!(1, grabbed_rows(&storage, episodes[1]).await);
}

#[tokio::test]
async fn search_series_missing_now_counts_one_error_when_its_indexers_cannot_be_listed() {
    const LOGGED: &str = "search-missing could not list indexers";
    let capture = crate::acquire::shared::test::capture();
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[7]).await;
    let series = storage
        .series()
        .list_monitored()
        .await
        .expect("list_monitored")
        .into_iter()
        .next()
        .expect("the seeded series is derived-monitored");
    cider_test_support::fault::drop_table(&storage, "indexers").await;
    let logged_before = capture.text().matches(LOGGED).count();

    let summary = rss::search_series_missing_now(
        &storage,
        &dialling_cache(),
        &bus,
        Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
        &series,
        at(10_000),
    )
    .await;

    assert_eq!(
        (
            cider_api::SearchMissingSummary {
                errored: 1,
                ..cider_api::SearchMissingSummary::default()
            },
            true,
        ),
        (
            summary,
            capture.text().matches(LOGGED).count() > logged_before
        ),
        "an unreadable indexer list is one error, logged",
    );
}

// Search-missing runs inline behind the router's request timeout, so a
// series' sub-scopes share ONE budget: the season pack and each episode get
// what the ones before them left, and those the budget never reaches are
// left for the automatic loop and counted, not searched.
#[tokio::test]
async fn search_missing_over_a_series_ends_at_its_aggregate_budget() {
    use std::time::Duration;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, ResponseTemplate};

    const BUDGET: Duration = Duration::from_secs(6);
    // Each search takes most of the budget, so at most the season pack and
    // one episode are searched.
    const SEARCH: Duration = Duration::from_secs(4);
    // Searching one sub-scope past the budget adds a whole SEARCH; this much
    // slack over the budget still catches the five serial searches (20s) on a
    // loaded runner.
    const SLACK: Duration = Duration::from_secs(5);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[1, 2, 3, 4]).await;
    let indexer = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<?xml version="1.0"?><caps><server title="mock"/></caps>"#),
        )
        .with_priority(1)
        .mount(&indexer)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(EMPTY_FEED)
                .set_delay(SEARCH),
        )
        .mount(&indexer)
        .await;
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
        .list_monitored()
        .await
        .expect("list_monitored")
        .into_iter()
        .next()
        .expect("the seeded series is derived-monitored");

    let started = std::time::Instant::now();
    let metrics = crate::acquire::engine::run_search_missing(
        &strategy,
        &missing_visit(&series),
        || at(10_000),
        BUDGET,
    )
    .await
    .expect("search-missing runs");
    let elapsed = started.elapsed();

    assert!(
        elapsed < BUDGET + SLACK,
        "the run ends near its {BUDGET:?} budget, not after every sub-scope's {SEARCH:?} search: took {elapsed:?}",
    );
    assert!(
        3 <= metrics.unreached,
        "the sub-scopes after the second are never reached: {metrics:?}",
    );
    // How many sub-scopes the budget reaches depends on the runner's real
    // clock, so `considered` and `unreached` are read back from the run. The
    // first sub-scope's indexer answers inside the budget; every later one's
    // is cut at what is left, so no indexer it asked answered.
    assert_eq!(
        TickMetrics {
            considered: metrics.considered,
            grabbed: 0,
            rejected: 1,
            errored: metrics.considered.saturating_sub(1),
            unmatched: 0,
            unreached: 5 - metrics.considered,
        },
        metrics,
        "the first sub-scope is searched and rejected, one cut short is a search error, and \
             the rest are reported unreached",
    );
    assert_eq!(0, client.enqueued_count(), "nothing is grabbed");
}

// One hanging indexer must not cost a search-missing sub-scope the release a
// healthy indexer already returned: each indexer is cut at what is left of
// the budget, and the answering one's release is still grabbed.
#[tokio::test]
async fn search_missing_keeps_the_answering_indexers_release_when_another_hangs() {
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    const BUDGET: Duration = Duration::from_secs(2);
    const STALL: Duration = Duration::from_secs(10);
    // Waiting out the hanging indexer adds most of its STALL; this much
    // slack over the budget still catches that on a loaded runner.
    const SLACK: Duration = Duration::from_secs(5);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[7]).await;
    let answering = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "answering", &answering).await;
    let hanging = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(EMPTY_FEED)
                .set_delay(STALL),
        )
        .mount(&hanging)
        .await;
    seed_indexer(&storage, "hanging", &hanging).await;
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
        .list_monitored()
        .await
        .expect("list_monitored")
        .into_iter()
        .next()
        .expect("the seeded series is derived-monitored");

    let started = std::time::Instant::now();
    let metrics = crate::acquire::engine::run_search_missing(
        &strategy,
        &missing_visit(&series),
        || at(10_000),
        BUDGET,
    )
    .await
    .expect("search-missing runs");
    let elapsed = started.elapsed();

    assert!(
        elapsed < BUDGET + SLACK,
        "the run ends near its {BUDGET:?} budget, not after the hanging indexer's {STALL:?}: took {elapsed:?}",
    );
    assert_eq!(
        TickMetrics {
            considered: 1,
            grabbed: 1,
            rejected: 0,
            errored: 0,
            unmatched: 0,
            unreached: 0,
        },
        metrics,
        "the answering indexer's release is grabbed",
    );
    assert_eq!(Some(RELEASE_MAGNET.to_owned()), client.last_enqueued_url());
}

// The season-pack pass hands each indexer, in order, what the ones before
// it left: an indexer that spends the whole budget ends the pass, and the
// next indexer is never dialled.
#[tokio::test]
async fn the_season_pack_pass_stops_at_a_spent_budget() {
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    const BUDGET: Duration = Duration::from_secs(1);
    const STALL: Duration = Duration::from_secs(10);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[1, 2]).await;
    let spending = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(EMPTY_FEED)
                .set_delay(STALL),
        )
        .mount(&spending)
        .await;
    seed_indexer(&storage, "spending", &spending).await;
    let next = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "next", &next).await;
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
        .list_monitored()
        .await
        .expect("list_monitored")
        .into_iter()
        .next()
        .expect("the seeded series is derived-monitored");
    let subs = strategy
        .plan(&missing_visit(&series), at(10_000))
        .await
        .expect("the series plans");
    let pack = subs.first().expect("the missing season is planned");
    assert!(
        matches!(pack, TvSub::Pack { .. }),
        "the fully-missing season is searched as a pack first",
    );

    let found = strategy
        .search(pack, Some(BUDGET), at(10_000))
        .await
        .expect("the pack search succeeds");

    assert!(
        matches!(&found.value, PlanOutcome::Releases(releases) if releases.is_empty()),
        "the spending indexer returns nothing inside the budget",
    );
    assert_eq!(
        Some(0),
        next.received_requests()
            .await
            .map(|requests| requests.len()),
        "the indexer after the spent budget is never dialled",
    );
}

// Acceptance (fail-visibly): an indexer-list failure during search-missing must
// surface as errored>=1, never a clean considered=0 tally the UI would toast as
// "nothing missing to grab" (mirrors the movie search-missing errored path).
#[tokio::test]
async fn search_series_missing_now_reports_an_indexer_list_failure_as_errored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let _episodes = seed_series(&storage, 81189, &[7]).await;
    let series = storage
        .series()
        .list_monitored()
        .await
        .expect("list_monitored")
        .into_iter()
        .next()
        .expect("the seeded series is derived-monitored");
    let client = FakeDownloadClient::new();
    // Close the pool so listing indexers fails inside the run — the failure
    // must not be masked as a clean zero tally.
    storage.close().await;

    let summary = rss::search_series_missing_now(
        &storage,
        &dialling_cache(),
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
        &series,
        at(10_000),
    )
    .await;

    assert!(
        summary.errored >= 1,
        "an indexer-list failure must be surfaced as errored, not a clean zero tally",
    );
    assert_eq!(0, summary.grabbed, "nothing is grabbed on the failure path");
}

// Acceptance (fail-closed attribution): the blocklist read happens INSIDE the
// search, so a blocklist read failure on the TV leg must error the sub-scope —
// exactly like the movie and music legs — never be isolated as a per-indexer fault
// into an empty candidate set the engine would count as a rejection. Dropping the
// table (rather than closing the pool) fails that read alone: the indexer list
// still reads, the fan-out still runs, and the mock still serves a grabbable
// release, so an isolated failure would be indistinguishable from "found nothing".
#[tokio::test]
async fn search_series_missing_now_reports_a_blocklist_read_failure_as_errored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let _episodes = seed_series(&storage, 81189, &[7]).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let series = storage
        .series()
        .list_monitored()
        .await
        .expect("list_monitored")
        .into_iter()
        .next()
        .expect("the seeded series is derived-monitored");
    let client = FakeDownloadClient::new();
    cider_test_support::drop_table(&storage, "download_blocklist").await;

    let summary = rss::search_series_missing_now(
        &storage,
        &dialling_cache(),
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
        &series,
        at(10_000),
    )
    .await;

    assert!(
        summary.errored >= 1,
        "a blocklist read failure must be surfaced as errored, not isolated as an indexer fault",
    );
    assert_eq!(0, summary.grabbed, "nothing is grabbed on the failure path");
    assert_eq!(
        0, summary.rejected,
        "a persistence fault is an error, not an empty-candidate-set rejection",
    );
    assert_eq!(
        0,
        client.enqueued_count(),
        "no enqueue fired on the failure path",
    );
}

// Acceptance: the on-demand auto-grab grabs nothing when the series is already
// satisfied (every episode has a file) — `missing` is empty, so considered=0.
#[tokio::test]
async fn search_series_missing_now_is_a_noop_when_nothing_is_missing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    // Attach a file so the only episode drops out of `missing`.
    let file = storage
        .episode_files()
        .create(&cider_storage::test_util::episode_file(
            "/data/tv-81189/Breaking Bad/Season 03/S03E07.mkv".to_owned(),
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
    let client = FakeDownloadClient::new();
    let series = storage
        .series()
        .by_id(1)
        .await
        .expect("by_id")
        .expect("series");

    let summary = rss::search_series_missing_now(
        &storage,
        &dialling_cache(),
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
        &series,
        at(10_000),
    )
    .await;

    assert_eq!(0, summary.grabbed, "a satisfied series grabs nothing");
    assert_eq!(0, client.enqueued_count(), "no enqueue");
}
