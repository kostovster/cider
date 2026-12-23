use std::time::Duration;

use serde_json::{Value, json};

use cider_api::music_routes::port::ArtistLibrary as _;
use cider_common::settings_validation::EgressPolicy;
use cider_core::{MbId, ReleaseType};
use cider_download::DownloadClientKind;
use cider_import::ImportError;
use cider_search::{AdapterCache, GrabRelease, ReleaseOrigin};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{NewAlbum, NewTrack};
use cider_test_support::FakeMusicMetadataProvider;

use super::{
    ALBUM_RG, collaborators_with, event_capture, quiet_bus, seed_artist_and_album, year_secs,
};
use crate::acquire::shared::test::{SOULSEEK_URL, seed_client};
use crate::music;

// A manual album grab no enabled download client can take answers the one
// 400 every grab route gives, never a 502 download failure.
#[tokio::test]
async fn an_album_grab_no_enabled_client_accepts_is_no_capable_client() {
    const MAGNET: &str = "magnet:?xt=urn:btih:animalsdeadbeef";
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_artist_and_album(&storage, "/music").await;
    let artist_id = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("album")
        .expect("the seeded album")
        .artist_id;
    seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;
    let (bus, _disp) = quiet_bus();
    let collaborators = collaborators_with(
        &storage,
        FakeMusicMetadataProvider::new(),
        bus,
        AdapterCache::with_policy(EgressPolicy::new(true)),
    );
    let release = GrabRelease {
        release_id: "rid".to_owned(),
        title: "Pink Floyd - Animals (1977) [FLAC]".to_owned(),
        download_url: MAGNET.to_owned(),
        indexer: None,
    };

    let err = collaborators
        .grab_album(
            artist_id,
            album_id,
            &release,
            ReleaseOrigin::AlbumSearch,
            at(10_000),
        )
        .await
        .expect_err("no enabled client accepts a magnet");

    let expected = cider_search::unserviceable_release_message(
        &cider_search::parse_release_url(MAGNET).expect("a magnet"),
    );
    assert!(
        matches!(&err, ImportError::NoCapableClient { detail } if *detail == expected),
        "the album grab names the client a magnet needs, got {err:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn one_copy_grabs_for_two_albums_but_not_twice_for_one() {
    const RELEASE_TITLE: &str = "Pink Floyd - Animals (1977) [FLAC]";
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_artist_and_album(&storage, "/music").await;
    let artist_id = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("album")
        .expect("the seeded album")
        .artist_id;
    let other_album_id = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: Some(MbId::try_from("b84ee12a-09ef-421b-82de-0441a926375b").expect("rg mbid")),
            title: "Wish You Were Here".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(year_secs(1975))),
            monitored: true,
        })
        .await
        .expect("album")
        .id;
    let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let (bus, _disp) = quiet_bus();
    let collaborators = collaborators_with(
        &storage,
        FakeMusicMetadataProvider::new(),
        bus,
        AdapterCache::with_policy(EgressPolicy::new(true)),
    );
    let release = GrabRelease {
        release_id: "rid".to_owned(),
        title: RELEASE_TITLE.to_owned(),
        download_url: "magnet:?xt=urn:btih:animalsdeadbeef".to_owned(),
        indexer: None,
    };
    let grab = |album| {
        collaborators.grab_album(
            artist_id,
            album,
            &release,
            ReleaseOrigin::AlbumSearch,
            at(10_000),
        )
    };

    let first = grab(album_id).await;
    let other = grab(other_album_id).await;
    let again = grab(album_id).await;

    assert_eq!(
        (true, true, true),
        (
            first.is_ok(),
            other.is_ok(),
            matches!(again, Err(ImportError::AlreadyDownloading)),
        ),
        "one copy grabs for each of two albums and is refused a second time for one, got \
             {first:?}, {other:?}, {again:?}",
    );
    assert_eq!(
        2,
        storage.grab_history().list().await.expect("grabs").len(),
        "one grab row per album",
    );
    storage.close().await;
}

// With no client to grab through, a verb that got past the album's guard would fail; it answers not found instead.
#[tokio::test]
async fn album_verbs_answer_not_found_for_another_artist_s_album_or_a_missing_one() {
    use cider_api::ArtistLibrary as _;

    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_artist_and_album(&storage, "/music").await;
    let artist_id = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("album")
        .expect("the seeded album")
        .artist_id;
    let (bus, _disp) = quiet_bus();
    let collaborators = collaborators_with(
        &storage,
        FakeMusicMetadataProvider::new(),
        bus,
        AdapterCache::with_policy(EgressPolicy::new(true)),
    );
    let release = GrabRelease {
        release_id: "rid".to_owned(),
        title: "Pink Floyd - Animals (1977) [FLAC]".to_owned(),
        download_url: "magnet:?xt=urn:btih:animalsdeadbeef".to_owned(),
        indexer: None,
    };

    for (artist, album) in [(artist_id + 999, album_id), (artist_id, album_id + 999)] {
        let grabbed = collaborators
            .grab_album(
                artist,
                album,
                &release,
                ReleaseOrigin::AlbumSearch,
                at(10_000),
            )
            .await
            .expect("an album the artist does not hold is no grab failure");
        let toggled = collaborators
            .set_album_monitored(artist, album, false)
            .await
            .expect("an album the artist does not hold is no toggle failure");
        let searched = collaborators.search_album(artist, album).await;
        assert_eq!(
            (None, None, true),
            (
                grabbed,
                toggled.map(|toggled| toggled.id),
                matches!(searched, Err(ImportError::AlbumNotFound { id }) if id == album),
            ),
            "artist {artist}, album {album}: nothing is grabbed, toggled or searched",
        );
    }
    assert!(
        storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album")
            .expect("the seeded album")
            .monitored,
        "the album stays monitored",
    );
    storage.close().await;
}

// The client took the operator's release and its grab row gates the album,
// so a per-track record that cannot be written does not fail the grab.
#[tokio::test]
async fn a_manual_album_grab_whose_track_records_fail_still_answers_its_handle() {
    const RELEASE_TITLE: &str = "Pink Floyd - Animals (1977) [FLAC]";
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_artist_and_album(&storage, "/music").await;
    let artist_id = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("album")
        .expect("the seeded album")
        .artist_id;
    storage
        .tracks()
        .create(&NewTrack {
            album_id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Pigs on the Wing".to_owned(),
            duration_ms: Some(85_000),
        })
        .await
        .expect("track");
    let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let (bus, _disp) = quiet_bus();
    let collaborators = collaborators_with(
        &storage,
        FakeMusicMetadataProvider::new(),
        bus,
        AdapterCache::with_policy(EgressPolicy::new(true)),
    );
    let release = GrabRelease {
        release_id: "rid".to_owned(),
        title: RELEASE_TITLE.to_owned(),
        download_url: "magnet:?xt=urn:btih:animalsdeadbeef".to_owned(),
        indexer: None,
    };
    cider_test_support::fault::fail_inserts(&storage, "track_history").await;

    let handle = collaborators
        .grab_album(
            artist_id,
            album_id,
            &release,
            ReleaseOrigin::AlbumSearch,
            at(10_000),
        )
        .await
        .expect("the grab the client took succeeds");

    assert_eq!(
        Some(cider_test_support::mocks::QBIT_INFO_HASH.to_owned()),
        handle,
        "the grab answers the handle qBittorrent reported",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_manual_album_grab_announces_the_album_to_webhook_subscribers() {
    const RELEASE_TITLE: &str = "Pink Floyd - Animals (1977) [FLAC]";
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_artist_and_album(&storage, "/music").await;
    let artist_id = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("album")
        .expect("the seeded album")
        .artist_id;
    let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let (server, bus, _disp) = event_capture().await;
    let collaborators = collaborators_with(
        &storage,
        FakeMusicMetadataProvider::new(),
        bus,
        AdapterCache::with_policy(EgressPolicy::new(true)),
    );
    let release = GrabRelease {
        release_id: "rid".to_owned(),
        title: RELEASE_TITLE.to_owned(),
        download_url: "magnet:?xt=urn:btih:animalsdeadbeef".to_owned(),
        indexer: None,
    };

    collaborators
        .grab_album(
            artist_id,
            album_id,
            &release,
            ReleaseOrigin::AlbumSearch,
            at(10_000),
        )
        .await
        .expect("the client takes the release");

    let grabbed: Vec<(Value, Value)> = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let grabbed: Vec<_> = server
                .received_requests()
                .await
                .expect("received requests recorded")
                .iter()
                .filter_map(|req| serde_json::from_slice::<Value>(&req.body).ok())
                .filter(|event| event["type"] == "cider.media.grabbed.v1")
                .map(|event| (event["subject"].clone(), event["data"].clone()))
                .collect();
            if !grabbed.is_empty() {
                return grabbed;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_default();
    assert_eq!(
        vec![(
            json!(format!("mb_id:{ALBUM_RG}")),
            json!({
                "album_id": album_id,
                "album": "Animals",
                "artist_id": artist_id,
                "artist": "Pink Floyd",
                "release_group_mbid": ALBUM_RG,
                "release_name": RELEASE_TITLE,
                "quality": "Flac",
            }),
        )],
        grabbed,
        "the subscriber hears of the album grab once",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_grab_of_a_release_naming_no_tier_announces_quality_null() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_artist_and_album(&storage, "/music").await;
    let album = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("album")
        .expect("the seeded album");
    let (server, bus, disp) = event_capture().await;

    music::record_and_announce_album_grab(
        &storage,
        &bus,
        &album,
        "Pink Floyd - Animals",
        at(10_000),
    )
    .await;
    drop(bus);
    disp.await.expect("the dispatcher drains its deliveries");

    let qualities: Vec<Value> = server
        .received_requests()
        .await
        .expect("received requests recorded")
        .iter()
        .filter_map(|req| serde_json::from_slice::<Value>(&req.body).ok())
        .filter(|event| event["type"] == "cider.media.grabbed.v1")
        .map(|event| event["data"]["quality"].clone())
        .collect();
    assert_eq!(
        vec![Value::Null],
        qualities,
        "the grab event of a release naming no tier carries quality: null",
    );
}
