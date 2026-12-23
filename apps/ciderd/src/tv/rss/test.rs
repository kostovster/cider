use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cider_api::acquisition_routes::view::AcquisitionStatusView;
use cider_core::{
    Episode, EpisodeHistoryKind, GrabStatus, GrabTargetKind, Language, LanguageCode, MediaType,
    ProfileLanguage, QualityProfile, QualityTier, Series, SeriesStatus, TrackerKind, TvdbId,
};
use cider_download::DownloadClientKind;
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{
    ActivitySubject, ConsecutiveFailures, EpisodeUpdate, GrabTarget, NewEpisode, NewEpisodeHistory,
    NewGrab, NewSeason, NewSeries, SeriesFilter, SourceNames, Storage, TargetSearchOutcome,
};
use cider_test_support::FakeDownloadClient;
use cider_test_support::mocks::{
    EMPTY_FEED, FeedItem, failing_newznab_mock, feed, mount_search, torznab_item, tv_newznab_mock,
};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use tempfile::TempDir;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::acquire::ClientList;
use crate::acquire::strategy::{MediaAcquisition as _, PlanOutcome, TickMetrics};
use crate::acquire::test_support::{no_throttle, quiet_bus};
use crate::reconcile::dead_post::DeadPosts;
use crate::tv::plan::{Seeking, SeriesVisit};
use crate::tv::test_support::{
    RELEASE_MAGNET, SEASON_PACK_TITLE, SERIES_TITLE, hd_profile, pack_candidate,
    seed_great_greek_myths, seed_series, seed_series_in, series_grabs,
};

use super::{TvAcquisition, TvSub, episode_target, rss_sync_once, season_target};

mod better_copies;
mod clients;
mod coverage;
mod identity;
mod indexers;
mod search_missing;
mod season_packs;
mod turns;

// A 1080p WEB-DL release title that parses to `QualityTier::WebDl1080p`, inside the seeded HD profile's allowed set.
const RELEASE_TITLE: &str = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-FLUX";
const OTHER_MAGNET: &str = "magnet:?xt=urn:btih:0therdeadbeefcafef00dba5eba11feedfacedd";
const UHD_MAGNET: &str = "magnet:?xt=urn:btih:4c03e07deadbeefcafef00dba5eba11feedface0";

fn titled_episode(number: u16, title: Option<&str>) -> cider_core::Episode {
    cider_core::Episode {
        id: i64::from(number),
        series_id: 1,
        season_id: 1,
        number,
        absolute_number: None,
        title: title.map(str::to_owned),
        aired_at: None,
        monitored: true,
    }
}

fn missing_visit(series: &Series) -> SeriesVisit {
    SeriesVisit {
        series: series.clone(),
        seeking: Seeking::Missing,
    }
}

fn bare_series(title: &str) -> cider_core::Series {
    cider_core::Series {
        id: 1,
        tvdb_id: TvdbId::try_from(1_i64).expect("tvdb"),
        tmdb_id: None,
        imdb_id: None,
        title: title.to_owned(),
        original_title: None,
        original_language: None,
        year: None,
        status: SeriesStatus::Continuing,
        overview: None,
        network: None,
        poster_url: None,
        backdrop_url: None,
        monitored: true,
        quality_profile_id: 1,
        root_folder_id: 1,
        path: None,
        added_at: at(0),
        last_search_at: None,
        aliases: Vec::new(),
    }
}

#[test]
fn a_season_search_exempts_every_covered_episode_title() {
    // The threading this branch exists for: without the episode titles the
    // scoring cliff reads `Show.S01E03.The.Trailer.Park.1080p.WEB` as a
    // trailer and drops a real episode.
    let series = bare_series("Show");
    let covered = vec![
        titled_episode(1, Some("Pilot")),
        titled_episode(2, None),
        titled_episode(3, Some("The Trailer Park")),
    ];
    assert_eq!(
        &cider_core::TargetTitles::new(["Show", "Pilot", "The Trailer Park"]),
        season_target(&series, &covered).titles(),
        "a titleless episode contributes nothing, the rest contribute their titles",
    );
}

#[test]
fn an_episode_search_exempts_that_episodes_title() {
    let series = bare_series("Show");
    assert_eq!(
        &cider_core::TargetTitles::new(["Show", "The Trailer Park"]),
        episode_target(&series, &titled_episode(3, Some("The Trailer Park"))).titles(),
    );
    assert_eq!(
        &cider_core::TargetTitles::new(["Show"]),
        episode_target(&series, &titled_episode(4, None)).titles(),
        "a titleless episode leaves the series title alone as the exemption",
    );
}

fn english_hd_profile() -> QualityProfile {
    QualityProfile {
        language: ProfileLanguage::Only(Language::English),
        ..hd_profile()
    }
}

async fn seed_indexer(storage: &Storage, name: &str, server: &MockServer) {
    storage
        .indexers()
        .create(&test_util::new_indexer(
            name,
            TrackerKind::Torznab,
            &format!("{}/api", server.uri()),
            &[5040],
        ))
        .await
        .expect("indexer");
}

async fn grabbed_rows(storage: &Storage, episode_id: i64) -> usize {
    storage
        .episode_history()
        .by_episode(episode_id)
        .await
        .expect("history")
        .iter()
        .filter(|row| row.kind == EpisodeHistoryKind::Grabbed)
        .count()
}

// Acceptance: a tick with a fake indexer returning one result matching a
// missing monitored episode → exactly one grab fires + a Grabbed row.
#[tokio::test]
async fn tick_grabs_a_missing_episode_and_records_grabbed_history() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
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

    assert_eq!(1, metrics.considered, "one missing episode considered");
    assert_eq!(1, metrics.grabbed, "exactly one grab fired");
    assert_eq!(0, metrics.errored, "no errors");
    assert_eq!(1, client.enqueued_count(), "exactly one enqueue");
    assert_eq!(Some(RELEASE_MAGNET.to_owned()), client.last_enqueued_url());
    assert_eq!(
        Some(RELEASE_TITLE.to_owned()),
        client.last_enqueued_title(),
        "the episode grab carries the release title to the client",
    );
    assert_eq!(
        1,
        grabbed_rows(&storage, episodes[0]).await,
        "one Grabbed history row for the episode",
    );
}

// Under an English profile, a series' own original language
// passes the language cliff on the per-episode path.
#[tokio::test]
async fn the_loop_grabs_an_episode_release_in_the_series_original_language() {
    const KOREAN_EPISODE: &str = "Breaking.Bad.S03E07.1080p.WEB-DL.KOREAN.x264-FLUX";
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series_in(
        &storage,
        81189,
        &[7],
        english_hd_profile(),
        LanguageCode::parse("ko"),
    )
    .await;
    let indexer = tv_newznab_mock(KOREAN_EPISODE, RELEASE_MAGNET).await;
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

    assert_eq!(1, metrics.grabbed, "the KOREAN episode release is grabbed");
    assert_eq!(
        1,
        grabbed_rows(&storage, episodes[0]).await,
        "one Grabbed history row for the episode",
    );
}

// The season-pack path of the test above.
#[tokio::test]
async fn the_loop_grabs_a_season_pack_in_the_series_original_language() {
    const KOREAN_PACK: &str = "Breaking.Bad.S03.1080p.WEB-DL.KOREAN.x264-FLUX";
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series_in(
        &storage,
        81189,
        &[1, 2, 3],
        english_hd_profile(),
        LanguageCode::parse("ko"),
    )
    .await;
    let indexer = season_pack_query_indexer(SERIES_TITLE, 3, KOREAN_PACK).await;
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

    assert_eq!(1, metrics.grabbed, "the KOREAN season pack is grabbed once");
    assert_eq!(
        1,
        client.enqueued_count(),
        "exactly one enqueue for the pack"
    );
}

// Monitoring is leaf-owned, so a series whose only monitored row is
// an episode — switched on under a season left off — is a monitored series,
// and the loop walks it and grabs the episode.
#[tokio::test]
async fn the_loop_walks_a_series_whose_only_monitored_row_is_an_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    set_monitoring(&storage, &[(episodes[0], true)]).await;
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

    assert_eq!(1, metrics.considered, "the monitored episode is considered");
    assert_eq!(1, metrics.grabbed, "and grabbed");
    assert_eq!(
        1,
        grabbed_rows(&storage, episodes[0]).await,
        "one Grabbed history row for the episode",
    );
}

// The walk itself — no tick metric tells "walked, nothing wanted" from "not
// walked" — so this reads the loop's scope list.
#[tokio::test]
async fn the_loop_does_not_walk_a_series_with_no_monitored_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    set_monitoring(&storage, &[(episodes[0], false)]).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();
    let strategy = TvAcquisition::new(series_grabs(
        &storage,
        &bus,
        Arc::new(ClientList::qbittorrent(1, client.clone())),
    ))
    .await
    .expect("the indexer list loads");

    let scopes = strategy.scopes(at(10_000)).await.expect("scopes");

    assert!(
        scopes.is_empty(),
        "an all-off series is not walked: {scopes:?}"
    );
}

async fn failed_rows(storage: &Storage, episode_id: i64) -> usize {
    storage
        .episode_history()
        .by_episode(episode_id)
        .await
        .expect("history")
        .iter()
        .filter(|row| row.kind == EpisodeHistoryKind::Failed)
        .count()
}

async fn history_rows(storage: &Storage, episode_id: i64, kind: EpisodeHistoryKind) -> usize {
    storage
        .episode_history()
        .by_episode(episode_id)
        .await
        .expect("history")
        .iter()
        .filter(|row| row.kind == kind)
        .count()
}

#[tokio::test]
async fn the_episode_pass_searches_its_sxxeyy_text() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[7, 8]).await;
    let indexer = MockServer::start().await;
    Mock::given(wiremock::matchers::method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(EMPTY_FEED))
        .mount(&indexer)
        .await;
    seed_indexer(&storage, "primary", &indexer).await;

    rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    let asked: Vec<(String, String)> = indexer
        .received_requests()
        .await
        .expect("request recording")
        .iter()
        .map(|request| {
            let param = |name: &str| {
                request
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.into_owned())
                    .unwrap_or_default()
            };
            (param("t"), param("q"))
        })
        .collect();
    assert_eq!(
        vec![
            ("search".to_owned(), "Breaking Bad S03".to_owned()),
            ("search".to_owned(), "Breaking Bad S03E07".to_owned()),
            ("search".to_owned(), "Breaking Bad S03E08".to_owned()),
        ],
        asked,
        "the tick asks a plain search for the season pack's text, then each episode's `Title SxxEyy` text",
    );
    storage.close().await;
}

// Acceptance: a release seen on the indexer that parses to no quality
// tier is dropped before becoming a grab candidate, but is reported as
// `unmatched` (not silently discarded) so a parser gap is diagnosable.
#[tokio::test]
async fn tick_reports_an_unparseable_release_as_unmatched() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let _episodes = seed_series(&storage, 81189, &[7]).await;
    // No source / resolution / codec tokens in the title → no quality tier →
    // disqualified. The tick sees it but cannot make it a grab candidate.
    let indexer = tv_newznab_mock("Breaking Bad bootleg no quality tokens", RELEASE_MAGNET).await;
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

    assert_eq!(1, metrics.considered, "the missing episode is considered");
    assert_eq!(0, metrics.grabbed, "the unparseable release is not grabbed");
    assert_eq!(1, metrics.unmatched, "it is surfaced as seen-but-unmatched");
    assert_eq!(1, metrics.rejected, "and counted as a rejected candidate");
    assert_eq!(0, client.enqueued_count(), "nothing is enqueued");
}

// Acceptance: a SECOND tick over the same fixture does NOT double-grab — the
// recorded Grabbed row makes the episode ineligible.
#[tokio::test]
async fn second_tick_does_not_double_grab() {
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
    assert_eq!(1, first.grabbed, "first tick grabs once");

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
    assert_eq!(0, second.grabbed, "second tick grabs nothing");
    assert_eq!(
        0, second.considered,
        "the open-grab episode is no longer a wanted candidate on the second tick \
             (the open-grab gate is the wanted predicate — skipped, not considered)",
    );

    assert_eq!(1, client.enqueued_count(), "still exactly one enqueue");
    assert_eq!(
        1,
        grabbed_rows(&storage, episodes[0]).await,
        "still exactly one Grabbed history row",
    );
}

// Acceptance (blocklist filter): a release whose `release_id` is blocklisted
// is skipped during selection; when it is the only candidate the episode is
// rejected, never grabbed. Driven by grabbing once to learn the derived
// `release_id`, blocklisting it, retiring the grab so the file-less episode
// re-opens, and asserting the next tick rejects the blocklisted release
// instead of re-grabbing it.
#[tokio::test]
async fn blocklisted_release_is_skipped_and_the_episode_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let _episodes = seed_series(&storage, 81189, &[7]).await;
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
    assert_eq!(
        1, first.grabbed,
        "first tick grabs, recording the release_id"
    );

    // Blocklist the exact release the indexer serves, then retire the grab so
    // the still file-less episode re-opens for search.
    let grab = storage
        .grab_history()
        .list()
        .await
        .expect("grabs")
        .into_iter()
        .next()
        .expect("one grab");
    storage
        .blocklist()
        .insert(&cider_storage::NewBlocklistEntry {
            release_id: grab.release_id.clone(),
            title: Some(grab.title.clone()),
            target: None,
            reason: "test".to_owned(),
            indexer: None,
            blocklisted_at: 10_000,
        })
        .await
        .expect("blocklist the release");
    storage
        .grab_history()
        .mark_status(grab.id, GrabStatus::Failed, 1_000)
        .await
        .expect("flip grab to failed");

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
        "the sole candidate is blocklisted, so nothing is grabbed",
    );
    assert_eq!(
        1, second.rejected,
        "an all-blocklisted candidate set rejects the episode",
    );
    assert_eq!(1, client.enqueued_count(), "no second enqueue fired");
}

async fn status_of_episode(storage: &Storage, id: i64) -> AcquisitionStatusView {
    let axum::Json(status) = cider_api::acquisition_routes::episode::episode_acquisition(
        axum::extract::State(storage.clone()),
        axum::extract::State(cider_api::EventHub::new()),
        axum::extract::Path(id),
    )
    .await
    .expect("the acquisition status answers");
    status
}

async fn episode_of(storage: &Storage, episode_id: i64) -> Episode {
    storage
        .episodes()
        .by_id(episode_id)
        .await
        .expect("episode lookup")
        .expect("the seeded episode")
}

// Acceptance: an episode that already has a file is NOT grabbed (not
// "missing").
#[tokio::test]
async fn episode_with_a_file_is_not_grabbed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    // Attach a file at the profile's cutoff to the episode so it drops out
    // of `missing` and is sought for no better copy.
    let file = storage
        .episode_files()
        .create(&cider_storage::test_util::episode_file(
            "/data/tv-81189/Breaking Bad/Season 03/Breaking Bad - S03E07.mkv".to_owned(),
            900_000_000,
            Some(QualityTier::BluRay1080p),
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
        "an episode with a file is not a missing candidate",
    );
    assert_eq!(0, metrics.grabbed, "nothing grabbed");
    assert_eq!(0, client.enqueued_count(), "no enqueue");
}

fn four_k_profile() -> QualityProfile {
    test_util::quality_profile(
        "4K",
        MediaType::Tv,
        &[
            QualityTier::WebDl2160p,
            QualityTier::BluRay1080p,
            QualityTier::WebDl1080p,
            QualityTier::WebDl720p,
        ],
        QualityTier::WebDl2160p,
    )
}

async fn hold_file(storage: &Storage, episodes: &[i64], name: &str, tier: Option<QualityTier>) {
    let file = storage
        .episode_files()
        .create(&test_util::episode_file(
            format!("/data/tv-81189/Breaking Bad/Season 03/{name}"),
            900_000_000,
            tier,
            None,
            at(5_000),
        ))
        .await
        .expect("the held file is stored");
    storage
        .episode_files()
        .attach(file.id, episodes)
        .await
        .expect("the held file backs its episodes");
}

async fn tick_at(
    storage: &Storage,
    client: &FakeDownloadClient,
    recheck: SignedDuration,
    second: i64,
) -> TickMetrics {
    let (bus, _disp) = quiet_bus();
    rss_sync_once(
        series_grabs(
            storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        recheck,
        move || at(second),
    )
    .await
}

fn torrent_and_usenet_clients(
    qbit: &FakeDownloadClient,
    sab: &FakeDownloadClient,
) -> Arc<ClientList> {
    use cider_download::DownloadClientKind;

    use crate::acquire::ListedClient;

    Arc::new(ClientList(vec![
        ListedClient {
            id: 1,
            kind: DownloadClientKind::Qbittorrent,
            client: Arc::new(qbit.clone()),
        },
        ListedClient {
            id: 2,
            kind: DownloadClientKind::Sabnzbd,
            client: Arc::new(sab.clone()),
        },
    ]))
}

// Lets a test drive the auto-grab down the `.torrent`-fetch path instead of a magnet.
async fn torrent_url_indexer(torrent_path: &str, torrent_bytes: &[u8]) -> MockServer {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    let server = MockServer::start().await;
    let link = format!("{}{torrent_path}", server.uri());
    let body = feed(&[torznab_item(RELEASE_TITLE, &link, 5040)]);
    mount_search(&server, None, &body, None).await;
    Mock::given(method("GET"))
        .and(path(torrent_path.to_owned()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(torrent_bytes.to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    server
}

// Acceptance: when the chosen release is a `.torrent` URL
// (not a magnet), the RSS auto-grab must fetch the file and enqueue it with
// inline bytes — the synchronous qBittorrent file-part path — rather than
// handing qBit the URL to fetch asynchronously.
#[tokio::test]
async fn tick_fetches_torrent_bytes_for_a_torrent_url_release() {
    const TORRENT_BYTES: &[u8] = b"d8:announce4:test4:infod4:name7:S03E07ee";
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let indexer = torrent_url_indexer("/dl/S03E07.torrent", TORRENT_BYTES).await;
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

    assert_eq!(1, metrics.grabbed, "exactly one grab fired");
    assert_eq!(0, metrics.errored, "no errors");
    assert_eq!(1, client.enqueued_count(), "exactly one enqueue");
    assert_eq!(
        Some(bytes::Bytes::from_static(TORRENT_BYTES)),
        client.last_enqueued_content(),
        "the auto-grab must enqueue the fetched torrent bytes (file-part path), not a bare URL",
    );
    assert_eq!(
        1,
        grabbed_rows(&storage, episodes[0]).await,
        "one Grabbed history row for the episode",
    );
}

// A `.torrent` URL the egress policy refuses condemns that release, not the
// operator's configuration: the grab stamps a `Failed` row so the backoff
// damps the episode. Were it exempted like a refused stored URL, the
// same refused release would be re-picked every tick.
#[tokio::test]
async fn a_refused_torrent_url_records_a_grab_failure_for_backoff() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let indexer = MockServer::start().await;
    let body = feed(&[torznab_item(
        RELEASE_TITLE,
        "http://169.254.169.254/dl/S03E07.torrent",
        5040,
    )]);
    mount_search(&indexer, None, &body, None).await;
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

    assert_eq!(0, metrics.grabbed, "the refused release is not grabbed");
    assert_eq!(1, metrics.errored, "the refused grab counts as an error");
    assert_eq!(0, client.enqueued_count(), "nothing reaches the client");
    let failed = storage
        .episode_history()
        .by_episode(episodes[0])
        .await
        .expect("history")
        .iter()
        .filter(|row| row.kind == EpisodeHistoryKind::Failed)
        .count();
    assert_eq!(
        1, failed,
        "the refused grab stamps one Failed row, so the backoff damps the episode",
    );
}

#[tokio::test]
async fn a_series_copy_whose_grab_is_refused_twice_is_blocklisted() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[7]).await;
    let indexer = MockServer::start().await;
    let link = format!("{}/dl/S03E07.torrent", indexer.uri());
    let body = feed(&[torznab_item(RELEASE_TITLE, &link, 5040)]);
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&indexer)
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/S03E07.torrent"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&indexer)
        .await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();
    let clients = Arc::new(ClientList::qbittorrent(1, client.clone()));
    let blocklisted = || async {
        storage
            .blocklist()
            .list()
            .await
            .expect("the blocklist reads")
            .into_iter()
            .map(|entry| (entry.target_title, entry.reason))
            .collect::<Vec<_>>()
    };

    let first = rss_sync_once(
        series_grabs(&storage, &bus, clients.clone()),
        no_throttle(),
        || at(10_000),
    )
    .await;
    let after_first = blocklisted().await;
    // Five hours on: past the 4 h backoff a failed grab may start.
    let second = rss_sync_once(series_grabs(&storage, &bus, clients), no_throttle(), || {
        at(28_000)
    })
    .await;

    assert_eq!(
        (
            (1, 1),
            Vec::new(),
            vec![(
                Some(SERIES_TITLE.to_owned()),
                "grab refused twice: torrent fetch returned status 404 Not Found".to_owned(),
            )],
            0,
        ),
        (
            (first.errored, second.errored),
            after_first,
            blocklisted().await,
            client.enqueued_count(),
        ),
        "refused once the copy is not blocklisted; refused twice it is, for its series",
    );
}

// One row of `tests/fixtures/tv_identity/corpus.json`: a library series, a release title an indexer advertised for it, and whether the release really is that series.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityCase {
    series: String,
    year: Option<u16>,
    #[serde(default)]
    original_title: Option<String>,
    release: String,
    accept: bool,
    source: String,
    #[serde(default)]
    shape: Option<String>,
}

impl IdentityCase {
    fn describe(&self) -> String {
        format!(
            "[{}{}] series {:?} ({:?}) <- release {:?}",
            self.source,
            self.shape
                .as_deref()
                .map(|shape| format!(": {shape}"))
                .unwrap_or_default(),
            self.series,
            self.year,
            self.release,
        )
    }
}

fn identity_corpus() -> Vec<IdentityCase> {
    let path: PathBuf = [
        env!("CARGO_MANIFEST_DIR"),
        "tests",
        "fixtures",
        "tv_identity",
        "corpus.json",
    ]
    .iter()
    .collect();
    let body = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("identity corpus {} unreadable: {err}", path.display()));
    serde_json::from_str(&body).expect("the identity corpus deserialises")
}

// A TV profile allowing every video tier, so no identity case is dropped for its quality — only the acceptance decision is under test.
fn any_video_profile() -> QualityProfile {
    let ladder = QualityTier::video_ladder();
    QualityProfile {
        name: "Any".to_owned(),
        media_type: MediaType::Tv,
        allowed: ladder.iter().copied().collect(),
        preferred_order: ladder.iter().rev().copied().collect(),
        upgrade_allowed: false,
        cutoff: QualityTier::BluRay2160p,
        language: ProfileLanguage::Any,
    }
}

// For a whole-season pack — a fully-missing two-episode season, so the season-pack pass is planned ahead of the per-episode pass.
async fn seed_series_for_release(
    storage: &Storage,
    title: &str,
    year: Option<u16>,
    original_title: Option<&str>,
    release: &str,
) -> Vec<i64> {
    let parsed = cider_parser::parse(release);
    let season_number = parsed.season.unwrap_or(1);
    let numbers = if parsed.episodes.is_empty() {
        vec![1, 2]
    } else {
        parsed.episodes.clone()
    };
    let placement = Placement::seed(storage, "/data/tv", any_video_profile()).await;
    let series = storage
        .series()
        .create(&NewSeries {
            // Production rows carry the original title even when it equals
            // the display title.
            original_title: Some(original_title.unwrap_or(title).to_owned()),
            year,
            ..test_util::new_series(1, title, placement)
        })
        .await
        .expect("series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: season_number,
            monitored: true,
        })
        .await
        .expect("season");
    let mut episode_ids = Vec::new();
    for number in numbers {
        let episode = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number,
                absolute_number: None,
                title: Some(format!("Episode {number}")),
                aired_at: Some(at(1_000)),
                monitored: true,
            })
            .await
            .expect("episode");
        episode_ids.push(episode.id);
    }
    episode_ids
}

// Each with the same seeders, so the profile's quality preference alone ranks them.
async fn ranked_tv_indexer(releases: &[(&str, &str)]) -> MockServer {
    let server = MockServer::start().await;
    let items: Vec<FeedItem<'_>> = releases
        .iter()
        .map(|&(title, magnet)| torznab_item(title, magnet, 5040))
        .collect();
    mount_search(&server, None, &feed(&items), None).await;
    server
}

fn positive_case(release: &str) -> IdentityCase {
    identity_corpus()
        .into_iter()
        .find(|case| case.accept && case.release == release)
        .unwrap_or_else(|| panic!("{release:?} is a positive identity-corpus row"))
}

async fn seed_library_for(storage: &Storage, release: &str) -> Vec<i64> {
    let case = positive_case(release);
    seed_series_for_release(
        storage,
        &case.series,
        case.year,
        case.original_title.as_deref(),
        release,
    )
    .await
}

// A grab of the seeded series by another run, still downloading `episodes`.
async fn record_open_grab(storage: &Storage, episodes: &[i64], title: &str, grabbed_at: Timestamp) {
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-open".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: 1,
            }),
            ..test_util::new_grab("rid-open", title, grabbed_at.as_second())
        })
        .await
        .expect("the open grab is stored");
    for &episode_id in episodes {
        storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: Some(title.to_owned()),
                quality: None,
                error: None,
                grab_id: Some(grab.id),
                created_at: grabbed_at,
            })
            .await
            .expect("the grab covers the episode");
    }
}

async fn grabbed_rows_of(storage: &Storage, episodes: &[i64]) -> Vec<usize> {
    let mut rows = Vec::with_capacity(episodes.len());
    for &episode in episodes {
        rows.push(grabbed_rows(storage, episode).await);
    }
    rows
}

async fn coverage_by_grab(storage: &Storage) -> Vec<Vec<i64>> {
    let mut coverage = Vec::new();
    for grab in storage
        .grab_history()
        .list()
        .await
        .expect("grab_history lists its rows")
    {
        coverage.push(
            storage
                .episode_history()
                .episode_ids_for_grab(grab.id)
                .await
                .expect("each grab's covered episode ids read back"),
        );
    }
    coverage.sort();
    coverage
}

async fn per_episode_tv_indexer(releases: &[(&str, &str, &str)]) -> MockServer {
    use wiremock::matchers::{method, path, query_param, query_param_contains};
    use wiremock::{Mock, ResponseTemplate};
    let server = MockServer::start().await;
    for (needle, title, magnet) in releases {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .and(query_param_contains("q", *needle))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(feed(&[torznab_item(title, magnet, 5040)])),
            )
            .with_priority(1)
            .mount(&server)
            .await;
    }
    mount_search(&server, None, EMPTY_FEED, None).await;
    server
}

// Answers only the season-pack pass's query with `release` and every other search with an empty channel, so a grab of `release` can only be the season-pack pass's.
async fn season_pack_query_indexer(series_title: &str, season: u16, release: &str) -> MockServer {
    ranked_season_pack_query_indexer(series_title, season, &[(release, RELEASE_MAGNET)]).await
}

async fn ranked_season_pack_query_indexer(
    series_title: &str,
    season: u16,
    releases: &[(&str, &str)],
) -> MockServer {
    let pack_query = super::season_pack_query(series_title, season, super::TvQueryForm::Loop);
    let server = MockServer::start().await;
    let items: Vec<FeedItem<'_>> = releases
        .iter()
        .map(|&(title, magnet)| torznab_item(title, magnet, 5040))
        .collect();
    mount_search(
        &server,
        Some(pack_query.text.as_str()),
        &feed(&items),
        Some(1),
    )
    .await;
    mount_search(&server, None, EMPTY_FEED, None).await;
    server
}

// The per-row switches, without the season cascade.
async fn set_monitoring(storage: &Storage, episodes: &[(i64, bool)]) {
    for series in storage
        .series()
        .list(&SeriesFilter::default())
        .await
        .expect("series")
    {
        for season in storage
            .seasons()
            .by_series(series.id)
            .await
            .expect("seasons")
        {
            cider_test_support::fault::set_season_flag_alone(storage, season.id, false).await;
        }
    }
    for &(episode_id, monitored) in episodes {
        storage
            .episodes()
            .set_monitored(episode_id, monitored)
            .await
            .expect("episode flag");
    }
}

async fn great_greek_myths_tick(storage: &Storage, release: &str) -> TickMetrics {
    let (bus, _disp) = quiet_bus();
    let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
    seed_indexer(storage, "primary", &indexer).await;
    rss_sync_once(
        series_grabs(
            storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await
}
