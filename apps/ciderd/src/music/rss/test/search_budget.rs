use cider_core::{IndexerAuth, ReleaseType, TrackerKind};
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{NewAlbum, NewIndexer, NewTrack, Storage};
use cider_test_support::FakeDownloadClient;
use cider_test_support::mocks::{EMPTY_FEED, mount_search, tv_newznab_mock};
use wiremock::MockServer;

use crate::acquire::strategy::{PlanOutcome, TickMetrics};

use super::{
    ANIMALS_QUERY, MusicTorrent, PINK_FLOYD_QUERY, QUEEN_JAZZ_TRACKS, RELEASE_MAGNET,
    RELEASE_TITLE, SLSK_BATCH_ID, mount_slsk_search, no_clients, numbered_flacs, owned_titles,
    pink_floyd_discography, qbit_router, quiet_collaborators, seed_album_with_titles,
    seed_artist_album_tracks, seed_download_client, seed_indexer, seed_soulseek_indexer,
    serve_empty_searches, serve_music_answers, serve_music_torrents,
};

#[tokio::test]
async fn a_hanging_torrent_indexer_does_not_cost_search_missing_the_soulseek_folder() {
    use std::time::Duration;

    use crate::acquire::strategy::MediaAcquisition as _;

    // The healthy search must fit inside the budget on a loaded machine too:
    // it takes milliseconds on an idle one, but 2 s has proved too tight.
    const BUDGET: Duration = Duration::from_secs(5);
    const STALL: Duration = Duration::from_secs(10);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let hanging = serve_empty_searches(STALL, Duration::ZERO).await;
    seed_indexer(&storage, "hanging", &hanging).await;
    let search_server = MockServer::start().await;
    mount_slsk_search(&search_server).await;
    seed_soulseek_indexer(&storage, &search_server).await;
    let collaborators = quiet_collaborators(&storage);
    let strategy = super::super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("the seeded artist is readable")
        .expect("the seeded artist exists");
    let subs = strategy
        .plan(&artist, at(10_000))
        .await
        .expect("the artist plans");
    let sub = subs.first().expect("the seeded album is planned");

    let found = strategy
        .search(sub, Some(BUDGET), at(10_000))
        .await
        .expect("the album search succeeds");

    let PlanOutcome::Releases(releases) = found.value else {
        panic!("the album search ends in releases");
    };
    // A release is compared by its title, link and file count: its score
    // is the matcher's.
    assert_eq!(
        vec![(
            "Pink Floyd - Animals".to_owned(),
            SLSK_BATCH_ID.to_owned(),
            Some(2),
        )],
        releases
            .into_iter()
            .map(|release| (
                release.title,
                release.download_url,
                release.expected_audio_count,
            ))
            .collect::<Vec<_>>(),
        "the Soulseek folder found inside the budget is the album's one candidate",
    );
    storage.close().await;
}

// The picker's torrent fan-out can take most of the router's request window,
// so the file-list check gets only what the picker's budget has left:
// a tracker slow to serve its `.torrent` cannot hold the request past the
// budget. The picker is manual, so the release it could not check in time is
// still offered; only the one its file list proves too small is not.
#[tokio::test]
async fn a_slow_tracker_cannot_push_the_picker_past_its_budget() {
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    const BUDGET: Duration = Duration::from_secs(2);
    const STALL: Duration = Duration::from_secs(10);
    const VERIFIED: &str = "Queen - Jazz (1978) [FLAC]";
    const UNCHECKED: &str = "Queen - Jazz (2011 Remaster) [FLAC]";
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_album_with_titles(
        &storage,
        "Queen",
        "Jazz",
        &owned_titles(&QUEEN_JAZZ_TRACKS),
        Some(at(100)),
    )
    .await;
    let fixture = serve_music_torrents(&[
        MusicTorrent {
            slug: "queen-jazz",
            title: VERIFIED,
            seeders: 150,
            files: numbered_flacs(&QUEEN_JAZZ_TRACKS),
        },
        MusicTorrent {
            slug: "queen-jazz-singles",
            title: "Queen - Jazz (2011) [FLAC]",
            seeders: 40,
            files: numbered_flacs(&QUEEN_JAZZ_TRACKS[..4]),
        },
        MusicTorrent {
            slug: "queen-jazz-stalled",
            title: UNCHECKED,
            seeders: 5,
            files: numbered_flacs(&QUEEN_JAZZ_TRACKS),
        },
    ])
    .await;
    // The lowest-ranked release's tracker answers long after the budget: a
    // higher-priority mock over the same path holds its `.torrent` back.
    Mock::given(method("GET"))
        .and(path("/queen-jazz-stalled.torrent"))
        .respond_with(ResponseTemplate::new(200).set_delay(STALL))
        .with_priority(1)
        .mount(&fixture.tracker)
        .await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);

    let started = std::time::Instant::now();
    let offered: Vec<String> = collaborators
        .search_album_within(artist_id, album_id, BUDGET)
        .await
        .expect("the picker search succeeds")
        .releases
        .into_iter()
        .map(|release| release.title)
        .collect();
    let elapsed = started.elapsed();

    assert_eq!(
        vec![VERIFIED.to_owned(), UNCHECKED.to_owned()],
        offered,
        "the verified and the unchecked release are offered; the too-small one is not",
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "the picker answers within its {BUDGET:?} budget, not after the {STALL:?} stall: took {elapsed:?}",
    );
    storage.close().await;
}

// The artist search cuts every indexer at its budget and waits a grace past
// it, so an indexer still running then is reported as timed out, never lost
// with the album query the budget would otherwise drop.
#[tokio::test]
async fn the_artist_search_reports_an_indexer_its_budget_cut_as_timed_out() {
    use std::time::Duration;

    use cider_search::IndexerFailureView;
    use wiremock::Mock;
    use wiremock::matchers::{method, path};

    use crate::search_budget::test::{freeze_clock, stalled_feed, step_once_asked};

    const BUDGET: Duration = Duration::from_secs(1);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let (feed, mut asks) = stalled_feed();
    let slow = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(feed)
        .mount(&slow)
        .await;
    seed_indexer(&storage, "slow", &slow).await;
    let collaborators = quiet_collaborators(&storage);

    let _frozen = freeze_clock();
    let found = step_once_asked(
        collaborators.search_artist_ranked(artist_id, BUDGET),
        &mut asks,
        1,
        BUDGET + Duration::from_millis(1),
    )
    .await
    .expect("the artist search succeeds");

    assert_eq!(
        vec![IndexerFailureView {
            indexer: "slow".to_owned(),
            reason: "deadline has elapsed".to_owned(),
        }],
        found.failures,
        "the indexer the budget cut is reported as timed out",
    );
    storage.close().await;
}

// The album picker's pack fallback cuts every indexer at what is left of the
// budget, so an indexer still running then is reported as timed out, never
// lost with the fallback the budget would otherwise abandon. The budget is
// counted on the real clock, so it stays below the grace: the one step past
// it reaches the cut and never the abandonment, however long the album's
// own search took.
#[tokio::test]
async fn the_pack_fallback_reports_an_indexer_its_budget_cut_as_timed_out() {
    use std::time::Duration;

    use cider_search::IndexerFailureView;
    use wiremock::Mock;
    use wiremock::matchers::{method, path, query_param};

    use crate::search_budget::BUDGET_GRACE;
    use crate::search_budget::test::{freeze_clock, stalled_feed, step_once_asked};

    const BUDGET: Duration = Duration::from_millis(500);
    assert!(
        BUDGET + Duration::from_millis(1) < BUDGET_GRACE,
        "the step past the budget stays inside the grace",
    );
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let fixture = serve_music_answers(&[(Some(ANIMALS_QUERY), &[])]).await;
    let (feed, mut asks) = stalled_feed();
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("q", PINK_FLOYD_QUERY))
        .respond_with(feed)
        .mount(&fixture.indexer)
        .await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);

    let _frozen = freeze_clock();
    let found = step_once_asked(
        collaborators.search_album_within(artist_id, album_id, BUDGET),
        &mut asks,
        1,
        BUDGET + Duration::from_millis(1),
    )
    .await
    .expect("the picker search succeeds");

    assert_eq!(
        (
            0,
            vec![IndexerFailureView {
                indexer: "primary".to_owned(),
                reason: "deadline has elapsed".to_owned(),
            }],
        ),
        (found.releases.len(), found.failures),
        "the album search found nothing, and the fallback's indexer cut at the budget is \
             reported as timed out",
    );
    storage.close().await;
}

// The album picker's pack fallback never starts once the budget is spent:
// its artist search would dial every indexer only to report each one as
// timed out, the ones that answered the album search included.
#[tokio::test]
async fn the_album_picker_starts_no_pack_fallback_once_its_budget_is_spent() {
    use std::time::Duration;

    use crate::search_budget::test::freeze_clock;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let fixture = serve_music_answers(&[(Some(ANIMALS_QUERY), &[])]).await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);

    // A frozen clock never fires a zero deadline, so a fallback that starts
    // is seen asking its indexer for the artist.
    let _frozen = freeze_clock();
    let found = collaborators
        .search_album_within(artist_id, album_id, Duration::ZERO)
        .await
        .expect("the picker search succeeds");
    let artist_searches = fixture
        .indexer
        .received_requests()
        .await
        .expect("the indexer records its requests")
        .iter()
        .filter(|request| {
            request
                .url
                .query_pairs()
                .any(|(name, value)| name == "q" && value == PINK_FLOYD_QUERY)
        })
        .count();

    assert_eq!(
        (0, Vec::new(), 0),
        (found.releases.len(), found.failures, artist_searches),
        "a spent budget finds nothing, names no indexer and never asks for the artist",
    );
    storage.close().await;
}

// The picker's artist-pack fallback is another torrent fan-out, which
// alone can take most of the router's request window: it runs only in
// what the picker's budget has left and is abandoned when that runs out.
#[tokio::test]
async fn the_picker_abandons_the_artist_pack_fallback_at_its_budget() {
    use std::time::Duration;
    const BUDGET: Duration = Duration::from_secs(2);
    const STALL: Duration = Duration::from_secs(10);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let indexer = serve_empty_searches(Duration::ZERO, STALL).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);

    let started = std::time::Instant::now();
    let offered = collaborators
        .search_album_within(artist_id, album_id, BUDGET)
        .await
        .expect("the picker search succeeds")
        .releases;
    let elapsed = started.elapsed();

    assert!(
        offered.is_empty(),
        "nothing is offered once the fallback is abandoned: {offered:?}"
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "the picker answers at its {BUDGET:?} budget, not after the fallback's {STALL:?} search: took {elapsed:?}",
    );
    storage.close().await;
}

struct PackBehindLogin {
    _indexer: MockServer,
    tracker: MockServer,
    tracker_id: i64,
}

impl PackBehindLogin {
    async fn served_the_pack_download(&self) -> bool {
        self.tracker
            .received_requests()
            .await
            .expect("the tracker records its requests")
            .iter()
            .any(|request| request.url.path() == "/forum/dl.php")
    }
}

// The tracker is addressed as `localhost`, a host no other seeded indexer shares, so the pack check fetches through the tracker's session.
async fn serve_a_pack_behind_a_stalling_login(
    storage: &Storage,
    stall: std::time::Duration,
) -> PackBehindLogin {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, ResponseTemplate};

    let tracker = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/forum/login.php"))
        .respond_with(
            ResponseTemplate::new(302)
                .append_header("location", "/forum/index.php")
                .append_header("set-cookie", "bb_session=fresh; Path=/; HttpOnly")
                .append_header("set-cookie", "bb_ssl=1; Path=/"),
        )
        .mount(&tracker)
        .await;
    Mock::given(method("GET"))
        .and(path("/forum/dl.php"))
        .respond_with(ResponseTemplate::new(200).set_delay(stall))
        .mount(&tracker)
        .await;
    let tracker_url = format!("http://localhost:{}", tracker.address().port());
    let tracker_id = storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::FormLogin(cider_core::FormLoginCredential::new(
                "alice".to_owned(),
                "hunter2".to_owned(),
            )),
            ..test_util::new_indexer(
                "rut",
                TrackerKind::Rutracker,
                &format!("{tracker_url}/"),
                &[2040],
            )
        })
        .await
        .expect("create the form-login tracker")
        .id;
    let pack = format!(
        r#"<item>
                <title>{title}</title>
                <enclosure url="{tracker_url}/forum/dl.php?t=1" length="400000000" type="application/x-bittorrent"/>
                <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
                <torznab:attr name="seeders" value="80"/>
                <torznab:attr name="category" value="3040"/>
            </item>"#,
        title = pink_floyd_discography().title,
    );
    let indexer = MockServer::start().await;
    for (query, items) in [(ANIMALS_QUERY, ""), (PINK_FLOYD_QUERY, pack.as_str())] {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .and(query_param("q", query))
            .respond_with(ResponseTemplate::new(200).set_body_string(format!(
                r#"<?xml version="1.0"?><rss><channel>{items}</channel></rss>"#
            )))
            .mount(&indexer)
            .await;
    }
    seed_indexer(storage, "primary", &indexer).await;
    PackBehindLogin {
        _indexer: indexer,
        tracker,
        tracker_id,
    }
}

async fn has_saved_session(storage: &Storage, tracker_id: i64) -> bool {
    storage
        .tracker_sessions()
        .get(tracker_id)
        .await
        .expect("the session read succeeds")
        .is_some()
}

// The picker's pack check runs in what its budget has left and stops
// its own fetches there instead of being cut off from outside, so a tracker
// session it logged in with is saved even when the budget runs out — the
// next fetch reuses it rather than logging in again.
#[tokio::test]
async fn the_picker_saves_the_session_its_pack_check_logged_in_with_at_its_budget() {
    use std::time::Duration;
    const BUDGET: Duration = Duration::from_secs(5);
    const STALL: Duration = Duration::from_secs(30);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let fixture = serve_a_pack_behind_a_stalling_login(&storage, STALL).await;
    let collaborators = quiet_collaborators(&storage);

    let started = std::time::Instant::now();
    let offered = collaborators
        .search_album_within(artist_id, album_id, BUDGET)
        .await
        .expect("the picker search succeeds")
        .releases;
    let elapsed = started.elapsed();

    assert!(
        offered.is_empty(),
        "a pack whose file list never arrived is not offered: {offered:?}"
    );
    assert!(
        elapsed < Duration::from_secs(9),
        "the picker answers at its {BUDGET:?} budget, not after the {STALL:?} stall: took {elapsed:?}",
    );
    assert!(
        fixture.served_the_pack_download().await,
        "the pack check logged in and was fetching the pack when the {BUDGET:?} budget ran out; \
             a host too loaded to reach the login inside the budget fails here",
    );
    assert!(
        has_saved_session(&storage, fixture.tracker_id).await,
        "the session the pack check logged in with is saved",
    );
    storage.close().await;
}

// Search-missing's pack check likewise stops at the album's budget and
// still saves the session it logged in with.
#[tokio::test]
async fn the_search_missing_fallback_saves_the_session_its_pack_check_logged_in_with() {
    use std::time::Duration;

    use crate::acquire::strategy::MediaAcquisition as _;

    const BUDGET: Duration = Duration::from_secs(5);
    const STALL: Duration = Duration::from_secs(30);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let fixture = serve_a_pack_behind_a_stalling_login(&storage, STALL).await;
    let collaborators = quiet_collaborators(&storage);
    let strategy = super::super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("the seeded artist is readable")
        .expect("the seeded artist exists");
    let subs = strategy
        .plan(&artist, at(10_000))
        .await
        .expect("the artist plans");
    let sub = subs.first().expect("the seeded album is planned");

    let started = std::time::Instant::now();
    let found = strategy
        .search(sub, Some(BUDGET), at(10_000))
        .await
        .expect("the album search succeeds");
    let elapsed = started.elapsed();

    assert!(
        matches!(&found.value, PlanOutcome::Releases(releases) if releases.is_empty()),
        "a pack whose file list never arrived is not a candidate",
    );
    assert!(
        elapsed < Duration::from_secs(9),
        "the album's search ends at its {BUDGET:?} budget, not after the {STALL:?} stall: took {elapsed:?}",
    );
    assert!(
        fixture.served_the_pack_download().await,
        "the pack check logged in and was fetching the pack when the {BUDGET:?} budget ran out; \
             a host too loaded to reach the login inside the budget fails here",
    );
    assert!(
        has_saved_session(&storage, fixture.tracker_id).await,
        "the session the pack check logged in with is saved",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_search_missing_budget_bounds_every_leg_after_the_torrent_search() {
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    use crate::acquire::strategy::MediaAcquisition as _;

    const BUDGET: Duration = Duration::from_secs(3);
    const TORRENT_SEARCH: Duration = Duration::from_millis(2500);
    const STALL: Duration = Duration::from_secs(10);
    // A leg escaping the budget adds its whole STALL past TORRENT_SEARCH;
    // this much slack over the budget still catches that on a loaded runner.
    const SLACK: Duration = Duration::from_secs(5);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let indexer = serve_empty_searches(TORRENT_SEARCH, STALL).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let slskd = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201).set_delay(STALL))
        .mount(&slskd)
        .await;
    seed_soulseek_indexer(&storage, &slskd).await;
    let collaborators = quiet_collaborators(&storage);
    let strategy = super::super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("the seeded artist is readable")
        .expect("the seeded artist exists");
    let subs = strategy
        .plan(&artist, at(10_000))
        .await
        .expect("the artist plans");
    let sub = subs.first().expect("the seeded album is planned");

    let started = std::time::Instant::now();
    let found = strategy
        .search(sub, Some(BUDGET), at(10_000))
        .await
        .expect("the album search succeeds");
    let elapsed = started.elapsed();

    assert!(
        matches!(&found.value, PlanOutcome::Releases(releases) if releases.is_empty()),
        "nothing is found inside the budget",
    );
    assert!(
        elapsed < BUDGET + SLACK,
        "the album's search ends near its {BUDGET:?} budget, not after a {STALL:?} leg: took {elapsed:?}",
    );
    storage.close().await;
}

// Search-missing hands a late album only what the albums before it left, so
// the torrent search itself — otherwise bounded only by the per-indexer
// clamp — runs in that, each indexer cut when it runs out.
#[tokio::test]
async fn the_search_missing_budget_bounds_the_torrent_search() {
    use std::time::Duration;

    use crate::acquire::strategy::MediaAcquisition as _;

    const BUDGET: Duration = Duration::from_secs(1);
    const STALL: Duration = Duration::from_secs(10);
    // A torrent search escaping the budget adds its whole STALL; this much
    // slack over the budget still catches that on a loaded runner.
    const SLACK: Duration = Duration::from_secs(5);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let indexer = serve_empty_searches(STALL, Duration::ZERO).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let strategy = super::super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("the seeded artist is readable")
        .expect("the seeded artist exists");
    let subs = strategy
        .plan(&artist, at(10_000))
        .await
        .expect("the artist plans");
    let sub = subs.first().expect("the seeded album is planned");

    let started = std::time::Instant::now();
    let found = strategy
        .search(sub, Some(BUDGET), at(10_000))
        .await
        .expect("the album search succeeds");
    let elapsed = started.elapsed();

    assert!(
        matches!(&found.value, PlanOutcome::Releases(releases) if releases.is_empty()),
        "nothing is found inside the budget",
    );
    assert!(
        elapsed < BUDGET + SLACK,
        "the album's search ends near its {BUDGET:?} budget, not after the {STALL:?} torrent search: took {elapsed:?}",
    );
    storage.close().await;
}

async fn seed_another_album(storage: &Storage, artist_id: i64, title: &str, track_count: u16) {
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: None,
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("album");
    for number in 1..=track_count {
        storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: number,
                title: format!("Track {number}"),
                duration_ms: Some(200_000),
            })
            .await
            .expect("track");
    }
}

async fn serve_stalled_album_searches(feed: crate::search_budget::test::StalledFeed) -> MockServer {
    use wiremock::Mock;
    use wiremock::matchers::{method, path, query_param};

    let indexer = MockServer::start().await;
    mount_search(&indexer, Some(PINK_FLOYD_QUERY), EMPTY_FEED, Some(1)).await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .respond_with(feed)
        .mount(&indexer)
        .await;
    indexer
}

// Search-missing runs inline behind the router's request timeout — an
// artist's run that handed every album a fresh budget answered a bodyless
// 503 at 30s — so an artist's albums share ONE budget, and the albums the
// budget never reaches are left for the automatic loop and counted, not
// searched. The album the budget cuts short is a search error: once nothing
// is left its artist fallback never starts, so the fallback's prompt answer
// can never turn it into "no results".
#[tokio::test]
async fn search_missing_over_many_albums_ends_at_its_aggregate_budget() {
    use std::time::Duration;

    use crate::search_budget::test::{freeze_clock, stalled_feed, step_once_asked};

    const BUDGET: Duration = Duration::from_secs(6);
    const STEP: Duration = Duration::from_millis(1);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    for title in ["Meddle", "Wish You Were Here", "The Wall"] {
        seed_another_album(&storage, artist_id, title, 2).await;
    }
    let (feed, mut asks) = stalled_feed();
    let indexer = serve_stalled_album_searches(feed).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let strategy = super::super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("the seeded artist is readable")
        .expect("the seeded artist exists");

    let _frozen = freeze_clock();
    let started = tokio::time::Instant::now();
    let metrics = step_once_asked(
        crate::acquire::engine::run_search_missing(&strategy, &artist, || at(10_000), BUDGET),
        &mut asks,
        1,
        BUDGET + STEP,
    )
    .await
    .expect("search-missing runs");

    assert_eq!(
        (
            BUDGET + STEP,
            TickMetrics {
                considered: 1,
                errored: 1,
                unreached: 3,
                ..TickMetrics::default()
            },
        ),
        (started.elapsed(), metrics),
        "the run ends at its budget: the album it cut short is a search error, and the three \
             after it are left unreached",
    );
    storage.close().await;
}

// One hanging indexer must not cost a search-missing album the release a
// healthy indexer already returned: each indexer is cut at what is left of
// the budget, and the answering one's release is still grabbed.
#[tokio::test]
async fn search_missing_keeps_the_answering_indexers_release_when_another_hangs() {
    use std::time::Duration;

    const BUDGET: Duration = Duration::from_secs(2);
    const STALL: Duration = Duration::from_secs(10);
    // Waiting out the hanging indexer adds most of its STALL; this much
    // slack over the budget still catches that on a loaded runner.
    const SLACK: Duration = Duration::from_secs(5);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let answering = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "answering", &answering).await;
    let hanging = serve_empty_searches(STALL, Duration::ZERO).await;
    seed_indexer(&storage, "hanging", &hanging).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let routed = qbit_router(&client);
    let strategy = super::super::MusicAcquisition::new(collaborators.as_ref(), &routed);
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("the seeded artist is readable")
        .expect("the seeded artist exists");

    let started = std::time::Instant::now();
    let metrics =
        crate::acquire::engine::run_search_missing(&strategy, &artist, || at(10_000), BUDGET)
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
    storage.close().await;
}

// The album query answers with nothing, the Soulseek leg runs to the picker's budget
// without answering, and the
// artist-pack fallback's search would stall long past it. The fallback may
// only spend what the Soulseek leg left — none — so the picker answers at its
// budget, inside the router's request timeout.
#[tokio::test]
async fn the_picker_answers_at_its_budget_when_soulseek_spends_it_before_the_fallback() {
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    const BUDGET: Duration = Duration::from_secs(3);
    const STALL: Duration = Duration::from_secs(10);
    // A fallback started on a fresh budget adds its whole STALL; this much
    // slack over the budget still catches that on a loaded runner.
    const SLACK: Duration = Duration::from_secs(5);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let indexer = serve_empty_searches(Duration::ZERO, STALL).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let slskd = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201).set_delay(STALL))
        .mount(&slskd)
        .await;
    seed_soulseek_indexer(&storage, &slskd).await;
    let collaborators = quiet_collaborators(&storage);

    let started = std::time::Instant::now();
    let offered = collaborators
        .search_album_within(artist_id, album_id, BUDGET)
        .await
        .expect("the picker search succeeds")
        .releases;
    let elapsed = started.elapsed();

    assert!(offered.is_empty(), "nothing is offered: {offered:?}");
    assert!(
        elapsed < BUDGET + SLACK,
        "the picker answers at its {BUDGET:?} budget, not after the fallback's {STALL:?} search: took {elapsed:?}",
    );
    storage.close().await;
}
