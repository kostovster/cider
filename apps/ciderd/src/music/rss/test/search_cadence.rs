use cider_core::{GrabTargetKind, ReleaseType};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{GrabTarget, NewAlbum, NewTrack, Storage};
use cider_test_support::FakeDownloadClient;
use cider_test_support::mocks::tv_newznab_mock;
use jiff::{SignedDuration, Timestamp};
use wiremock::MockServer;

use crate::acquire::strategy::TickMetrics;
use crate::reconcile::dead_post::DeadPosts;

use super::super::music_search_once;
use super::{
    RELEASE_MAGNET, item, qbit_router, quiet_collaborators, seed_artist_album_tracks,
    seed_download_client, seed_indexer, seed_soulseek_indexer,
};

// An album missing for 30 days or more is searched once a day: the loop
// stamps the album it searched, and five hours on leaves it while its
// artist is due again.
#[tokio::test]
async fn an_album_missing_for_over_thirty_days_is_searched_once_a_day() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist, album, _tracks) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock("Another Band - Another Record 2001 FLAC", RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let clients = qbit_router(&client);
    let day = 86_400;
    let four_hours = SignedDuration::from_hours(4);

    let first = music_search_once(&collaborators, &clients, four_hours, || at(40 * day)).await;
    let second = music_search_once(&collaborators, &clients, four_hours, || {
        at(40 * day + 5 * 3_600)
    })
    .await;

    assert_eq!(
        ((1, 0), Some(at(40 * day))),
        (
            (first.considered, second.considered),
            storage
                .albums()
                .last_search_at(album)
                .await
                .expect("the album's stamp"),
        ),
        "the album is searched and stamped on day 40, then not again five hours on",
    );
    storage.close().await;
}

// Acceptance: a second tick inside the recheck window does not
// re-examine the artist — `last_search_at` gates the re-search.
#[tokio::test]
async fn tick_within_recheck_window_skips_the_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let _seeded = seed_artist_album_tracks(&storage, 1).await;
    seed_download_client(&storage).await;
    // The indexer answers nothing → the first tick finds no release (considered
    // but not grabbed) and still stamps the artist.
    let _slskd = silent_source(&storage).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let recheck = SignedDuration::from_hours(1);

    let routed = qbit_router(&client);
    let first = music_search_once(&collaborators, &routed, recheck, || at(10_000)).await;
    assert_eq!(1, first.considered, "first tick examines the wanted album");

    let routed = qbit_router(&client);
    let second = music_search_once(&collaborators, &routed, recheck, || at(10_001)).await;
    assert_eq!(
        TickMetrics::default(),
        second,
        "a tick inside the recheck window does not re-examine the artist",
    );
    storage.close().await;
}

// Acceptance: once the recheck window has elapsed, the artist
// is examined again.
#[tokio::test]
async fn tick_after_recheck_window_re_examines_the_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    // Two tracks, so the second empty search brings the album to no item fill.
    let _seeded = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let _slskd = silent_source(&storage).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let recheck = SignedDuration::from_hours(1);

    let routed = qbit_router(&client);
    let first = music_search_once(&collaborators, &routed, recheck, || at(10_000)).await;
    assert_eq!(1, first.considered, "first tick examines the wanted album");

    let routed = qbit_router(&client);
    let later = music_search_once(&collaborators, &routed, recheck, || at(13_601)).await;
    assert_eq!(
        1, later.considered,
        "a tick past the recheck window re-examines the artist",
    );
    storage.close().await;
}

// Two albums of one artist, both last searched 23 h 59 min ago on the daily
// tier, so each is due in a minute: the albums searched by the tick 50
// seconds on, and whether the second is searched by the one 5 minutes on.
async fn sibling_searched_when_due(dead_post: bool) -> (usize, bool) {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _tracks) = seed_artist_album_tracks(&storage, 1).await;
    let sibling = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: None,
            title: "The Wall".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("the sibling album")
        .id;
    storage
        .tracks()
        .create(&NewTrack {
            album_id: sibling,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "In the Flesh?".to_owned(),
            duration_ms: Some(200_000),
        })
        .await
        .expect("the sibling's track");
    let _slskd = silent_source(&storage).await;
    let posts = DeadPosts::serve(&storage).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let routed = qbit_router(&client);
    let started = Timestamp::now().as_second();
    let last = at(started - 86_400 + 60);
    for id in [album_id, sibling] {
        storage
            .albums()
            .mark_searched(id, last)
            .await
            .expect("stamp the album");
    }
    storage
        .artists()
        .mark_searched(artist_id, last)
        .await
        .expect("stamp the artist");
    if dead_post {
        posts
            .retire(
                &storage,
                0,
                GrabTarget {
                    kind: GrabTargetKind::Album,
                    id: album_id,
                },
                &[],
            )
            .await;
    }
    let four_hours = SignedDuration::from_hours(4);

    let early = music_search_once(&collaborators, &routed, four_hours, || at(started + 50))
        .await
        .considered;
    music_search_once(&collaborators, &routed, four_hours, || at(started + 300)).await;

    let stamp = storage
        .albums()
        .last_search_at(sibling)
        .await
        .expect("the sibling's stamp");
    storage.close().await;
    (early, stamp == Some(at(started + 300)))
}

#[tokio::test]
async fn the_search_after_a_dead_post_does_not_hold_back_a_sibling_album_due_next() {
    assert_eq!(
        [(0, true), (1, true)],
        [
            sibling_searched_when_due(false).await,
            sibling_searched_when_due(true).await,
        ],
        "the dead post's album alone is searched early, and that search holds back no sibling",
    );
}

// The artist's run stamps the artist at its end, so a post that died while
// the run went on leaves the artist stamped after it.
#[tokio::test]
async fn an_album_whose_usenet_post_died_mid_run_is_searched_again_at_the_next_tick() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _tracks) = seed_artist_album_tracks(&storage, 1).await;
    let _slskd = silent_source(&storage).await;
    let posts = DeadPosts::serve(&storage).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let started = Timestamp::now();
    let minutes = |count| started + SignedDuration::from_mins(count);
    storage
        .albums()
        .mark_searched(album_id, minutes(-1))
        .await
        .expect("stamp the search that grabbed the dead post");

    posts
        .retire(
            &storage,
            0,
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            },
            &[],
        )
        .await;
    storage
        .artists()
        .mark_searched(artist_id, minutes(1))
        .await
        .expect("the run stamps its artist at its end");
    let four_hours = SignedDuration::from_hours(4);
    let routed = qbit_router(&client);
    let next = music_search_once(&collaborators, &routed, four_hours, || minutes(5)).await;
    let after = music_search_once(&collaborators, &routed, four_hours, || minutes(10)).await;

    assert_eq!(
        (1, 0, cider_storage::ConsecutiveFailures::none()),
        (
            next.considered,
            after.considered,
            storage
                .track_history()
                .album_failures(album_id)
                .await
                .expect("the failure streak"),
        ),
        "the dead post backs the album off nothing and leaves it due once",
    );
    storage.close().await;
}

// Only a search re-arms the recheck throttle. The track-refresh walk visits
// every monitored artist on every `rss_sync_secs` tick, so a refresh write
// to `last_search_at` would keep every artist inside the 4 h default window
// forever and the search loop would never consider an album.
#[tokio::test]
async fn refresh_tick_does_not_consume_the_search_throttle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    // Two tracks, so the second empty search brings the album to no item fill.
    let _seeded = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let _slskd = silent_source(&storage).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let provider = cider_test_support::FakeMusicMetadataProvider::new();
    let recheck = SignedDuration::from_hours(4);

    let routed = qbit_router(&client);
    let first = music_search_once(&collaborators, &routed, recheck, || at(10_000)).await;
    assert_eq!(1, first.considered, "first tick examines the wanted album");

    // A refresh tick runs between the two searches; the second search comes
    // one second after the window opened by the first has elapsed.
    crate::music::refresh::refresh_once(
        &storage,
        &provider,
        &cider_events::NoopLibraryPublisher,
        at(20_000),
    )
    .await;

    let routed = qbit_router(&client);
    let later = music_search_once(&collaborators, &routed, recheck, || at(24_401)).await;
    assert_eq!(
        1, later.considered,
        "four hours after the last search the artist is due again, refresh tick or not",
    );
    storage.close().await;
}

// A Soulseek indexer answering every search with nothing, so a tick has a
// source to ask and finds no release.
async fn silent_source(storage: &Storage) -> MockServer {
    let slskd = item::slskd_answering(&[]).await;
    seed_soulseek_indexer(storage, &slskd).await;
    slskd
}
