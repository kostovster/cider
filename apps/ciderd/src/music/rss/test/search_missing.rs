use cider_core::{QualityTier, ReleaseType};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{NewAlbum, NewTrack};
use cider_test_support::FakeDownloadClient;
use cider_test_support::mocks::{FeedItem, feed, mount_search, torznab_item, tv_newznab_mock};
use wiremock::MockServer;

use super::super::album_is_wanted;
use super::{
    MusicFixture, RELEASE_MAGNET, RELEASE_TITLE, build_pack_torrent, grabbed_track_rows,
    numbered_flacs, qbit_router, quiet_collaborators, seed_artist_album_tracks,
    seed_download_client, seed_indexer,
};

// Acceptance (Search missing): the on-demand per-artist auto-grab grabs
// the artist's wanted albums now and records the same Grabbed track-history
// gate the loop records, returning the run tally.
#[tokio::test]
async fn search_artist_missing_now_grabs_the_wanted_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("by_id")
        .expect("artist");

    let routed = qbit_router(&client);
    let summary = super::super::search_artist_missing_now(
        collaborators.as_ref(),
        &routed,
        &artist,
        at(10_000),
    )
    .await;

    assert_eq!(1, summary.grabbed, "the one wanted album grabbed");
    assert_eq!(0, summary.errored, "no errors");
    assert_eq!(1, client.enqueued_count(), "one enqueue");
    for track_id in &track_ids {
        assert_eq!(
            1,
            grabbed_track_rows(&storage, *track_id).await,
            "every track carries a Grabbed row",
        );
    }
    storage.close().await;
}

#[tokio::test]
async fn search_artist_missing_now_counts_one_error_when_its_plan_cannot_be_read() {
    const LOGGED: &str = "music search-missing failed for an artist";
    let capture = crate::acquire::shared::test::capture();
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let collaborators = quiet_collaborators(&storage);
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("by_id")
        .expect("artist");
    cider_test_support::fault::drop_table(&storage, "tracks").await;
    let logged_before = capture.text().matches(LOGGED).count();

    let routed = qbit_router(&FakeDownloadClient::new());
    let summary = super::super::search_artist_missing_now(
        collaborators.as_ref(),
        &routed,
        &artist,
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
        "an unreadable plan is one error, logged",
    );
}

#[tokio::test]
async fn search_album_missing_now_searches_only_that_album_and_stamps_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let other = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: None,
            title: "Meddle".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("second album");
    storage
        .tracks()
        .create(&NewTrack {
            album_id: other.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Echoes".to_owned(),
            duration_ms: Some(200_000),
        })
        .await
        .expect("track");
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("by_id")
        .expect("artist");

    let routed = qbit_router(&client);
    let summary = super::super::search_album_missing_now(
        collaborators.as_ref(),
        &routed,
        &artist,
        album_id,
        at(10_000),
    )
    .await;

    let stamps = (
        storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("by_id")
            .expect("artist")
            .last_search_at,
        storage
            .albums()
            .last_searched(artist_id)
            .await
            .expect("stamps"),
    );
    assert_eq!(
        ((1, 1), 1, (None, std::collections::HashMap::new())),
        (
            (summary.considered, summary.grabbed),
            client.enqueued_count(),
            stamps,
        ),
        "only the named album is searched and grabbed, and nothing is stamped",
    );
    storage.close().await;
}

async fn serve_album_torrent_slow_to_grab(
    tracks: &[&str],
    grab_fetch: std::time::Duration,
) -> MusicFixture {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    let fixture = MusicFixture {
        indexer: MockServer::start().await,
        tracker: MockServer::start().await,
    };
    let files = numbered_flacs(tracks);
    let components: Vec<[&str; 1]> = files.iter().map(|file| [file.as_str()]).collect();
    let entries: Vec<(&[&str], u64)> = components
        .iter()
        .map(|component| (component.as_slice(), 30_000_000))
        .collect();
    let torrent = build_pack_torrent(RELEASE_TITLE, &entries);
    Mock::given(method("GET"))
        .and(path("/animals.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(torrent.clone()))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&fixture.tracker)
        .await;
    Mock::given(method("GET"))
        .and(path("/animals.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(torrent)
                .set_delay(grab_fetch),
        )
        .mount(&fixture.tracker)
        .await;
    let link = format!("{}/animals.torrent", fixture.tracker.uri());
    let answer = feed(&[FeedItem {
        length: 400_000_000,
        ..torznab_item(RELEASE_TITLE, &link, 3040)
    }]);
    mount_search(&fixture.indexer, None, &answer, None).await;
    fixture
}

// Search-missing runs inline behind the router timeout, which drops the
// request wherever it is. An album grab it already started must still end
// recorded — the album's grab row and every track's `Grabbed` row — or the
// open-grab gate cannot see the live download and the album is grabbed
// again.
#[tokio::test]
async fn an_album_grab_the_request_timeout_cuts_off_still_records_its_tracks() {
    use std::time::Duration;

    const GRAB_FETCH: Duration = Duration::from_secs(3);
    // Past the search and its file-list check, while the grab's `.torrent`
    // fetch still waits.
    const REQUEST_CUT: Duration = Duration::from_secs(1);
    const RECORD_WAIT: Duration = Duration::from_secs(10);
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let fixture = serve_album_torrent_slow_to_grab(&["Track 1", "Track 2"], GRAB_FETCH).await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("by_id")
        .expect("artist");
    let routed = qbit_router(&client);

    let request = super::super::search_artist_missing_now(
        collaborators.as_ref(),
        &routed,
        &artist,
        at(10_000),
    );
    let cut = tokio::time::timeout(REQUEST_CUT, request).await;
    assert!(
        cut.is_err(),
        "the request is dropped while its album grab fetches the .torrent",
    );
    tokio::time::timeout(RECORD_WAIT, async {
        loop {
            let mut recorded = 0;
            for track_id in &track_ids {
                recorded += grabbed_track_rows(&storage, *track_id).await;
            }
            if recorded == track_ids.len() {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the cut-off album grab still records every track");

    assert_eq!(1, client.enqueued_count(), "the album is enqueued once");
    assert!(
        !album_is_wanted(&storage, album_id, at(10_100))
            .await
            .expect("wanted check"),
        "the album's grab row closes the open-grab gate, so it is not grabbed again",
    );
    storage.close().await;
}

// Acceptance: the on-demand auto-grab grabs nothing when the artist is already
// satisfied (every track has a file → the album is not wanted).
#[tokio::test]
async fn search_artist_missing_now_is_a_noop_when_nothing_is_wanted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 1).await;
    storage
        .track_files()
        .insert(&cider_storage::test_util::track_file(
            track_ids[0],
            "/music/Pink Floyd/Animals/01 Track 1.flac".to_owned(),
            30_000_000,
            Some(QualityTier::Flac),
            None,
            at(5_000),
        ))
        .await
        .expect("track file");
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("by_id")
        .expect("artist");

    let routed = qbit_router(&client);
    let summary = super::super::search_artist_missing_now(
        collaborators.as_ref(),
        &routed,
        &artist,
        at(10_000),
    )
    .await;

    assert_eq!(0, summary.grabbed, "a satisfied artist grabs nothing");
    assert_eq!(0, client.enqueued_count(), "no enqueue");
    storage.close().await;
}
