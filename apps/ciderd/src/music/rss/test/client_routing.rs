use cider_download::{DownloadClientAuthKind, DownloadClientKind, ReleaseUrl};
use cider_import::ImportError;
use cider_search::{RoutedClient, SearchServiceError};
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{ActivitySubject, NewDownloadClient};
use cider_test_support::FakeDownloadClient;
use cider_test_support::mocks::tv_newznab_mock;

use crate::acquire::shared::test::{
    ALWAYS_BLOCKED_CLIENT_URL, SOULSEEK_URL, recorded_clients, seed_client,
};
use crate::acquire::test_support::no_throttle;

use super::super::music_search_once;
use super::{
    RELEASE_MAGNET, RELEASE_TITLE, one_client, pack_release, quiet_collaborators,
    seed_artist_album_tracks, seed_indexer, stored_clients,
};

#[tokio::test]
async fn capability_router_picks_the_accepting_client_lowest_id_first() {
    let magnet = ReleaseUrl::Magnet("magnet:?xt=urn:btih:x".to_owned());
    let folder = ReleaseUrl::PeerFolder {
        peer: "p".to_owned(),
        remote_dir: "Album".to_owned(),
    };
    let only_qbit_storage = storage().await;
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        "http://127.0.0.1:8080",
    )
    .await;
    seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        "http://127.0.0.1:8081",
    )
    .await;
    seed_client(
        &only_qbit_storage.storage,
        DownloadClientKind::Qbittorrent,
        "http://127.0.0.1:8080",
    )
    .await;

    let routed = |outcome: Result<RoutedClient, _>| outcome.map(|chosen| chosen.id);
    let mixed = stored_clients(&storage);
    let seen = (
        routed(mixed.route(&magnet).await).map_err(|err| err.to_string()),
        routed(mixed.route(&folder).await).map_err(|err| err.to_string()),
        matches!(
            stored_clients(&only_qbit_storage.storage)
                .route(&folder)
                .await,
            Err(SearchServiceError::NoCapableClient(_))
        ),
    );

    assert_eq!(
        (Ok(1), Ok(2), true),
        seen,
        "a magnet goes to the lowest-id qBittorrent, a peer folder to Soulseek, and a peer \
             folder with no Soulseek client nowhere",
    );
    storage.close().await;
    only_qbit_storage.storage.close().await;
}

#[tokio::test]
async fn the_music_loop_grabs_past_an_egress_blocked_client_to_the_next_capable_one() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_artist_album_tracks(&storage, 2).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        ALWAYS_BLOCKED_CLIENT_URL,
    )
    .await;
    let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
    let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);
    let clients = stored_clients(&storage);

    let metrics = music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;

    assert_eq!(
        (1, vec![qbit_id]),
        (metrics.grabbed, recorded_clients(&storage).await),
        "the album grab passes over the blocked client and lands on the next qBittorrent",
    );
    storage.close().await;
}

#[tokio::test]
async fn music_search_missing_with_only_a_blocked_usenet_client_is_refused() {
    use cider_api::ArtistLibrary as _;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    seed_client(
        &storage,
        DownloadClientKind::Sabnzbd,
        ALWAYS_BLOCKED_CLIENT_URL,
    )
    .await;
    let collaborators = quiet_collaborators(&storage);

    let refusal = collaborators.search_missing(artist_id, at(10_000)).await;

    assert!(
        matches!(&refusal, Err(ImportError::EgressBlocked { detail })
            if detail.starts_with("download-client url")),
        "a Usenet client takes albums, so the only one being blocked refuses the verb, \
             got {refusal:?}",
    );
    assert_eq!(
        None,
        storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Album(album_id)])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome),
        "a refused verb searches nothing",
    );
    storage.close().await;
}

#[tokio::test]
async fn music_search_missing_takes_a_usenet_client_as_its_route() {
    use cider_api::ArtistLibrary as _;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        ALWAYS_BLOCKED_CLIENT_URL,
    )
    .await;
    seed_client(
        &storage,
        DownloadClientKind::Soulseek,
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
                "http://127.0.0.1:8085",
            )
        })
        .await
        .expect("store the permitted SABnzbd");
    let collaborators = quiet_collaborators(&storage);

    let searched = collaborators.search_missing(artist_id, at(10_000)).await;

    assert!(
        matches!(&searched, Ok(Some(_))),
        "a permitted Usenet client takes albums, so the blocked torrent and Soulseek \
             clients refuse nothing, got {searched:?}",
    );
    storage.close().await;
}

// A release no enabled client takes (a magnet, with only a Soulseek client)
// is a no-capable-client failure, the answer the movie and TV grabs give,
// not a bad reference.
#[tokio::test]
async fn a_music_grab_no_enabled_client_takes_is_no_capable_client() {
    use crate::acquire::strategy::MediaAcquisition as _;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let collaborators = quiet_collaborators(&storage);
    let soulseek_only = one_client(DownloadClientKind::Soulseek, &FakeDownloadClient::new());
    let strategy = super::super::MusicAcquisition::new(collaborators.as_ref(), &soulseek_only);
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("the seeded artist is readable")
        .expect("the seeded artist exists");
    let subs = strategy.plan(&artist, at(10_000)).await.expect("plan");
    let sub = subs.first().expect("the album is planned");

    let err = strategy
        .record_grab(sub, &pack_release("magnet", RELEASE_MAGNET), at(10_000))
        .await
        .expect_err("no client takes a magnet")
        .error;

    assert!(
        matches!(err, cider_import::ImportError::NoCapableClient { .. }),
        "got {err:?}",
    );
    storage.close().await;
}
