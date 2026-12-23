use async_trait::async_trait;
use cider_download::{DownloadClientAuthKind, ReleaseUrl, ReleaseUrlKind};
use cider_events::EventBus;
use cider_search::{RoutedClient, SearchServiceError};
use cider_storage::{NewDownloadClient, StorageError};

use crate::acquire::ClientRouter;
use crate::acquire::shared::test::{
    ALWAYS_BLOCKED_CLIENT_URL, SOULSEEK_URL, qbit_adds, recorded_clients, seed_client,
};
use crate::acquire::test_support::dialling_cache;
use crate::tv::rss::rss_sync_tick;

use super::*;

// Its `btih` is no info-hash, so the grab adds it without asking qBittorrent for it first.
const ROUTED_MAGNET: &str = "magnet:?xt=urn:btih:breakingbaddeadbeef";
// A loopback Usenet client URL the tests' opted-in policy permits; no test dials it.
const PERMITTED_USENET_CLIENT_URL: &str = "http://127.0.0.1:8085";

async fn stored_tick(storage: &Storage, bus: &EventBus) -> Option<TickMetrics> {
    rss_sync_tick(storage, &dialling_cache(), bus, no_throttle(), || {
        at(10_000)
    })
    .await
}

#[tokio::test]
async fn an_episode_grab_routes_past_a_lower_id_soulseek_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[7]).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, ROUTED_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    assert_eq!(
        1,
        seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await,
        "Soulseek is client 1",
    );
    let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
    assert_eq!(
        2,
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await,
        "qBittorrent is client 2",
    );

    let metrics = stored_tick(&storage, &bus).await.expect("the tick runs");

    assert_eq!(
        TickMetrics {
            considered: 1,
            grabbed: 1,
            ..TickMetrics::default()
        },
        metrics,
        "the episode was grabbed",
    );
    assert_eq!(1, qbit_adds(&qbit).await, "qBittorrent received the magnet");
    assert_eq!(
        vec![2],
        recorded_clients(&storage).await,
        "the grab is recorded against qBittorrent, not the lower-id Soulseek client",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_season_pack_grab_records_the_routed_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
    let indexer =
        ranked_season_pack_query_indexer(SERIES_TITLE, 3, &[(SEASON_PACK_TITLE, ROUTED_MAGNET)])
            .await;
    seed_indexer(&storage, "primary", &indexer).await;
    assert_eq!(
        1,
        seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await,
        "Soulseek is client 1",
    );
    let qbit = cider_test_support::mocks::qbittorrent_mock("cider", SEASON_PACK_TITLE, "/dl").await;
    assert_eq!(
        2,
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await,
        "qBittorrent is client 2",
    );

    let metrics = stored_tick(&storage, &bus).await.expect("the tick runs");

    assert_eq!(
        TickMetrics {
            considered: 1,
            grabbed: 1,
            ..TickMetrics::default()
        },
        metrics,
        "the pack was grabbed once",
    );
    assert_eq!(1, qbit_adds(&qbit).await, "qBittorrent received the pack");
    assert_eq!(
        vec![2],
        recorded_clients(&storage).await,
        "the pack's grab is recorded against qBittorrent",
    );
    for episode_id in &episodes {
        assert_eq!(
            1,
            grabbed_rows(&storage, *episode_id).await,
            "every covered episode links the one pack grab",
        );
    }
    storage.close().await;
}

async fn seed_usenet_indexer(storage: &Storage, name: &str, server: &MockServer) {
    storage
        .indexers()
        .create(&test_util::new_indexer(
            name,
            TrackerKind::Newznab,
            &format!("{}/api", server.uri()),
            &[5040],
        ))
        .await
        .expect("indexer");
}

async fn nzb_host() -> (MockServer, String) {
    let host = MockServer::start().await;
    Mock::given(wiremock::matchers::path("/getnzb/pack.nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            br#"<?xml version="1.0" encoding="UTF-8"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"></nzb>"#
                .as_slice(),
            "application/x-nzb",
        ))
        .mount(&host)
        .await;
    let link = format!("{}/getnzb/pack.nzb", host.uri());
    (host, link)
}

// The pack pass stops at the first indexer holding the series' pack; an NZB
// pack no client takes is not that, so the pass goes on to the torrent
// indexer behind it rather than handing the engine a pack it must pass over.
#[tokio::test]
async fn the_season_pack_pass_skips_usenet_packs_without_a_usenet_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
    let (_nzb_host, nzb) = nzb_host().await;
    let usenet =
        ranked_season_pack_query_indexer(SERIES_TITLE, 3, &[(SEASON_PACK_TITLE, &nzb)]).await;
    seed_usenet_indexer(&storage, "usenet", &usenet).await;
    let torrents = season_pack_query_indexer(SERIES_TITLE, 3, SEASON_PACK_TITLE).await;
    seed_indexer(&storage, "torrents", &torrents).await;
    let qbit = FakeDownloadClient::new();

    let metrics = rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, qbit.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        (
            TickMetrics {
                considered: 1,
                grabbed: 1,
                ..TickMetrics::default()
            },
            Some(RELEASE_MAGNET.to_owned()),
            vec![episodes],
        ),
        (
            metrics,
            qbit.last_enqueued_url(),
            coverage_by_grab(&storage).await,
        ),
        "the torrent pack is grabbed for the whole season",
    );
    storage.close().await;
}

// A client router whose rows cannot be read, except that it answers `readable` as taken by no client.
struct UnreadableClients {
    readable: Option<ReleaseUrlKind>,
}

fn unreadable() -> SearchServiceError {
    SearchServiceError::Storage(StorageError::PoolInit(
        "the client rows cannot be read".to_owned(),
    ))
}

#[async_trait]
impl ClientRouter for UnreadableClients {
    async fn route(&self, _release_url: &ReleaseUrl) -> Result<RoutedClient, SearchServiceError> {
        Err(unreadable())
    }

    async fn accepts_any(&self, kind: ReleaseUrlKind) -> Result<bool, SearchServiceError> {
        if self.readable == Some(kind) {
            Ok(false)
        } else {
            Err(unreadable())
        }
    }
}

async fn pack_tick_with(
    router: UnreadableClients,
) -> (TickMetrics, Option<cider_storage::TargetSearchOutcome>) {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[1, 2, 3]).await;
    let indexer = season_pack_query_indexer(SERIES_TITLE, 3, SEASON_PACK_TITLE).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let season_id = storage.episodes().by_series(1).await.expect("episodes")[0].season_id;

    let metrics = rss_sync_once(
        series_grabs(&storage, &bus, Arc::new(router)),
        no_throttle(),
        || at(10_000),
    )
    .await;
    let outcome = storage
        .activity_events()
        .latest_search_outcome(&[cider_storage::ActivitySubject::Season(season_id)])
        .await
        .expect("the outcome reads back")
        .map(|stored| stored.outcome);
    storage.close().await;
    (metrics, outcome)
}

// The pack pass reads the clients to order the indexers before asking any;
// when they cannot be read the pack searches nothing and reads as a search
// error, while each episode, which its search finds nothing for, is
// rejected as before.
#[tokio::test]
async fn a_season_pack_search_whose_clients_cannot_be_read_is_a_search_error() {
    assert_eq!(
        (
            TickMetrics {
                considered: 4,
                rejected: 3,
                errored: 1,
                ..TickMetrics::default()
            },
            Some(cider_storage::TargetSearchOutcome::SearchError),
        ),
        pack_tick_with(UnreadableClients { readable: None }).await,
    );
}

// The pack pass reads the clients again to tell which packs one takes; a
// failure there is a search error too, and nothing is grabbed.
#[tokio::test]
async fn a_season_pack_search_whose_clients_fail_on_its_packs_is_a_search_error() {
    assert_eq!(
        (
            TickMetrics {
                considered: 4,
                rejected: 3,
                errored: 1,
                ..TickMetrics::default()
            },
            Some(cider_storage::TargetSearchOutcome::SearchError),
        ),
        pack_tick_with(UnreadableClients {
            readable: Some(ReleaseUrlKind::NzbFile),
        })
        .await,
    );
}

// With a Usenet client enabled the pack pass asks the Usenet indexers
// first, so a season the Usenet indexer holds is grabbed from it, and the
// torrent indexer is not asked at all.
#[tokio::test]
async fn the_season_pack_pass_asks_usenet_indexers_first_with_a_usenet_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[1, 2, 3]).await;
    let torrents = season_pack_query_indexer(SERIES_TITLE, 3, SEASON_PACK_TITLE).await;
    seed_indexer(&storage, "torrents", &torrents).await;
    let (_nzb_host, nzb) = nzb_host().await;
    let usenet =
        ranked_season_pack_query_indexer(SERIES_TITLE, 3, &[(SEASON_PACK_TITLE, &nzb)]).await;
    seed_usenet_indexer(&storage, "usenet", &usenet).await;
    let qbit = FakeDownloadClient::new();
    let sab = FakeDownloadClient::new();

    rss_sync_once(
        series_grabs(&storage, &bus, torrent_and_usenet_clients(&qbit, &sab)),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        (0, Some(nzb), 0),
        (
            qbit.enqueued_count(),
            sab.last_enqueued_url(),
            torrents
                .received_requests()
                .await
                .expect("request recording")
                .len(),
        ),
        "the Usenet indexer's pack is grabbed and the torrent indexer is never asked",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_loop_grab_whose_lowest_capable_client_is_egress_blocked_lands_on_the_next() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[7]).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, ROUTED_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        ALWAYS_BLOCKED_CLIENT_URL,
    )
    .await;
    let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
    let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;

    let metrics = stored_tick(&storage, &bus).await.expect("the tick runs");

    assert_eq!(
        (
            TickMetrics {
                considered: 1,
                grabbed: 1,
                ..TickMetrics::default()
            },
            vec![qbit_id],
        ),
        (metrics, recorded_clients(&storage).await),
        "the episode grab passes over the blocked client and lands on the next qBittorrent",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_release_only_a_blocked_client_takes_is_passed_over_as_no_capable_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, ROUTED_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        ALWAYS_BLOCKED_CLIENT_URL,
    )
    .await;
    storage
        .download_clients()
        .create(&NewDownloadClient {
            auth_kind: DownloadClientAuthKind::ApiKey,
            password: Some("sab-key".to_owned()),
            ..test_util::new_download_client(
                "sab",
                DownloadClientKind::Sabnzbd,
                PERMITTED_USENET_CLIENT_URL,
            )
        })
        .await
        .expect("store the permitted SABnzbd");

    let metrics = stored_tick(&storage, &bus)
        .await
        .expect("a permitted client still takes episode releases, so the tick runs");

    assert_eq!(
        (
            TickMetrics {
                considered: 1,
                rejected: 1,
                ..TickMetrics::default()
            },
            Vec::<i64>::new(),
            Some(TargetSearchOutcome::NoCapableClient { candidates: 1 }),
            0,
        ),
        (
            metrics,
            recorded_clients(&storage).await,
            storage
                .activity_events()
                .latest_search_outcome(&[ActivitySubject::Episode(episodes[0])])
                .await
                .expect("the outcome reads back")
                .map(|stored| stored.outcome),
            failed_rows(&storage, episodes[0]).await,
        ),
        "the magnet no permitted client takes is passed over: no grab, no Failed row",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_loop_passes_over_a_newznab_release_with_no_usenet_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let link_host = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            b"<?xml version=\"1.0\"?><nzb></nzb>".as_slice(),
            "application/x-nzb",
        ))
        .expect(0)
        .mount(&link_host)
        .await;
    let link = format!(
        "http://localhost:{}/getnzb/1.nzb",
        link_host.address().port()
    );
    let indexer = tv_newznab_mock(RELEASE_TITLE, &link).await;
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "primary",
            TrackerKind::Newznab,
            &format!("{}/api", indexer.uri()),
            &[5040],
        ))
        .await
        .expect("indexer");
    let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;

    let metrics = stored_tick(&storage, &bus).await.expect("the tick runs");

    assert_eq!(
        TickMetrics {
            considered: 1,
            rejected: 1,
            ..TickMetrics::default()
        },
        metrics,
        "the Usenet release no client takes is passed over, not grabbed",
    );
    assert_eq!(
        0,
        qbit_adds(&qbit).await,
        "qBittorrent is never handed the NZB"
    );
    assert_eq!(Vec::<i64>::new(), recorded_clients(&storage).await);
    assert_eq!(
        (
            Some(cider_storage::TargetSearchOutcome::NoCapableClient { candidates: 1 }),
            0
        ),
        (
            storage
                .activity_events()
                .latest_search_outcome(&[cider_storage::ActivitySubject::Episode(episodes[0])])
                .await
                .expect("the outcome reads back")
                .map(|stored| stored.outcome),
            failed_rows(&storage, episodes[0]).await,
        ),
        "the search records that no client could take what it found, and no failure",
    );
    // `link_host`'s `expect(0)` verifies on drop: the NZB was never fetched.
    storage.close().await;
}

// A permitted Soulseek client takes no episode release, so it leaves the
// tick nowhere to send one: the tick is skipped as if every client were
// blocked, rather than grabbing into the blocked qBittorrent.
#[tokio::test]
async fn a_tick_whose_permitted_clients_take_no_episode_release_is_skipped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, &[7]).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, ROUTED_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        ALWAYS_BLOCKED_CLIENT_URL,
    )
    .await;
    seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;

    let metrics = stored_tick(&storage, &bus).await;

    assert_eq!(
        (None, 0),
        (
            metrics,
            indexer
                .received_requests()
                .await
                .expect("request recording")
                .len(),
        ),
        "nothing a permitted client takes is left, so no indexer is searched",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_tick_with_every_client_egress_blocked_is_skipped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series(&storage, 81189, &[7]).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, ROUTED_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        ALWAYS_BLOCKED_CLIENT_URL,
    )
    .await;

    let metrics = stored_tick(&storage, &bus).await;

    assert_eq!(None, metrics, "nothing is left to route to");
    assert_eq!(
        0,
        indexer
            .received_requests()
            .await
            .expect("request recording")
            .len(),
        "a skipped tick searches no indexer",
    );
    assert_eq!(
        0,
        failed_rows(&storage, episodes[0]).await,
        "a skipped tick stamps no Failed row",
    );
    storage.close().await;
}

async fn production_shaped_tick(episodes: &[u16], release: &str, indexer: MockServer) -> Vec<i64> {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series(&storage, 81189, episodes).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let qbit = cider_test_support::mocks::qbittorrent_mock("cider", release, "/dl").await;
    assert_eq!(
        1,
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await,
        "qBittorrent is client 1",
    );
    assert_eq!(
        2,
        seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await,
        "Soulseek is client 2",
    );

    stored_tick(&storage, &bus).await.expect("the tick runs");

    assert_eq!(1, qbit_adds(&qbit).await, "qBittorrent received the grab");
    let recorded = recorded_clients(&storage).await;
    storage.close().await;
    recorded
}

// Production runs qBittorrent id 1 beside Soulseek id 2, and every TV
// release is a magnet or a `.torrent`: routing must keep each grab on id 1.
#[tokio::test]
async fn a_qbittorrent_only_install_grabs_tv_exactly_as_before() {
    assert_eq!(
        vec![1],
        production_shaped_tick(
            &[7],
            RELEASE_TITLE,
            tv_newznab_mock(RELEASE_TITLE, ROUTED_MAGNET).await,
        )
        .await,
        "an episode grab records qBittorrent, client 1",
    );
    assert_eq!(
        vec![1],
        production_shaped_tick(
            &[1, 2, 3],
            SEASON_PACK_TITLE,
            ranked_season_pack_query_indexer(
                SERIES_TITLE,
                3,
                &[(SEASON_PACK_TITLE, ROUTED_MAGNET)],
            )
            .await,
        )
        .await,
        "a season-pack grab records qBittorrent, client 1",
    );
}
