use cider_core::{GrabStatus, GrabTargetKind, ReleaseType, TrackHistoryKind};
use cider_download::{DownloadClientKind, DownloadError};
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{
    ActivitySubject, BlocklistKind, GrabTarget, MatcherVersion, NewAlbum, NewGrab, NewTrack,
    NewTrackHistory, Storage, TargetSearchOutcome,
};
use cider_test_support::FakeDownloadClient;
use cider_test_support::mocks::{FeedItem, feed, torznab_item, tv_newznab_mock};
use jiff::Timestamp;
use wiremock::MockServer;

use crate::acquire::test_support::no_throttle;

use super::super::music_search_once;
use super::{
    MusicTorrent, RELEASE_MAGNET, RELEASE_TITLE, RefusesEveryGrab, blocklisted_titles,
    enqueued_slugs, failed_track_rows, numbered_flacs, qbit_router, quiet_collaborators,
    seed_artist_album_tracks, seed_download_client, seed_indexer, serve_music_torrents,
    stored_clients,
};

#[tokio::test]
async fn a_copy_whose_grab_is_refused_twice_is_blocklisted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let _seeded = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let routed = qbit_router(&RefusesEveryGrab::new(peer_folder_drifted));

    let first = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;
    let after_first = blocklisted_titles(&storage).await;
    // Five hours on, past the 4 h backoff any failed grab may start.
    let second = music_search_once(&collaborators, &routed, no_throttle(), || at(28_000)).await;

    assert_eq!(
        (
            (1, 1),
            Vec::<Option<String>>::new(),
            (1, 1),
            vec![Some(RELEASE_TITLE.to_owned())],
        ),
        (
            (first.considered, first.errored),
            after_first,
            (second.considered, second.errored),
            blocklisted_titles(&storage).await,
        ),
        "the first refusal blocklists nothing; the second blocklists the copy",
    );
    storage.close().await;
}

const REFUSED_COPIES: [(&str, &str, u32); 3] = [
    (
        "Pink Floyd - Animals (1977) [FLAC]",
        "magnet:?xt=urn:btih:a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
        90,
    ),
    (
        "Pink Floyd - Animals (1977) [FLAC] [CD]",
        "magnet:?xt=urn:btih:b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2",
        80,
    ),
    (
        "Pink Floyd - Animals (1977) [FLAC] [Vinyl]",
        "magnet:?xt=urn:btih:c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3",
        70,
    ),
];

async fn three_copies_indexer() -> MockServer {
    use wiremock::matchers::{method, query_param};
    use wiremock::{Mock, ResponseTemplate};

    let items: Vec<FeedItem<'_>> = REFUSED_COPIES
        .iter()
        .map(|&(title, magnet, seeders)| FeedItem {
            length: 300_000_000,
            seeders: Some(seeders),
            ..torznab_item(title, magnet, 3040)
        })
        .collect();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed(&items)))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn an_album_refused_six_times_by_soulseek_peers_is_not_damped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let indexer = three_copies_indexer().await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let routed = qbit_router(&RefusesEveryGrab::new(peer_silent));

    let mut ticks = Vec::new();
    for minute in 0..6 {
        let tick = music_search_once(&collaborators, &routed, no_throttle(), || {
            at(10_000 + 60 * minute)
        })
        .await;
        ticks.push((tick.considered, tick.errored));
    }
    let mut failure_rows = 0;
    for track_id in &track_ids {
        failure_rows += failed_track_rows(&storage, *track_id).await;
    }
    let mut blocklisted = blocklisted_titles(&storage).await;
    blocklisted.sort();

    assert_eq!(
        (
            vec![(1, 1); 6],
            0,
            REFUSED_COPIES
                .map(|(title, _magnet, _seeders)| Some(title.to_owned()))
                .to_vec(),
        ),
        (ticks, failure_rows, blocklisted),
        "every tick searches the album, no failure row damps it, and each copy is \
             blocklisted after its second refusal",
    );
    storage.close().await;
}

// A wanted album whose grab fails (here a qBittorrent client that
// answers nothing it is asked) records a `Failed` track-history row per
// track, and the backoff then damps the album so a later tick does not
// re-grab it.
#[tokio::test]
async fn a_failed_grab_records_a_failure_row_and_backs_off_the_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let silent_client = MockServer::start().await;
    crate::acquire::shared::test::seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        &silent_client.uri(),
    )
    .await;
    let clients = stored_clients(&storage);
    let collaborators = quiet_collaborators(&storage);

    // Tick one: the album is considered, the grab fails at the client, and a
    // `Failed` row lands on every track.
    let first = music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;
    assert_eq!(1, first.considered, "the wanted album is considered");
    assert_eq!(0, first.grabbed, "nothing grabbed through a failing client");
    assert_eq!(1, first.errored, "the failed grab errors");
    for track_id in &track_ids {
        assert_eq!(
            1,
            failed_track_rows(&storage, *track_id).await,
            "every track carries one Failed row for the failed grab",
        );
    }

    // Tick two, a minute later: the recorded failure damps the album, so it
    // is skipped — not considered, not re-grabbed, and no second batch of
    // Failed rows (the hot-loop is closed).
    let second = music_search_once(&collaborators, &clients, no_throttle(), || at(10_060)).await;
    assert_eq!(0, second.considered, "the damped album is skipped");
    assert_eq!(0, second.errored, "no re-grab, no new error");
    for track_id in &track_ids {
        assert_eq!(
            1,
            failed_track_rows(&storage, *track_id).await,
            "still exactly one Failed row — no re-grab wrote a second",
        );
    }
    storage.close().await;
}

async fn record_failure_batch(storage: &Storage, track_ids: &[i64], at: Timestamp) {
    for track_id in track_ids {
        storage
            .track_history()
            .insert(&NewTrackHistory {
                track_id: *track_id,
                kind: TrackHistoryKind::Failed,
                release_title: Some(RELEASE_TITLE.to_owned()),
                created_at: at,
            })
            .await
            .expect("the failure row lands");
    }
}

// How many releases one tick a week after the album's `failures`-th
// failure enqueues — far past the longest backoff.
async fn enqueued_after_failures(failures: i64) -> usize {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    for batch in 1..=failures {
        record_failure_batch(&storage, &track_ids, at(batch * 1_000)).await;
    }
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();

    let _metrics = music_search_once(&collaborators, &qbit_router(&client), no_throttle(), || {
        at(failures * 1_000 + 7 * 86_400)
    })
    .await;

    storage.close().await;
    client.enqueued_count()
}

#[tokio::test]
async fn an_album_with_six_failed_grabs_keeps_searching_once_its_backoff_passes() {
    assert_eq!(
        (1, 1),
        (
            enqueued_after_failures(5).await,
            enqueued_after_failures(6).await
        ),
        "five failures and six alike search again once the backoff passed",
    );
}

#[tokio::test]
async fn an_album_whose_download_brought_nothing_new_searches_again_once_its_backoff_passes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-refused-copy".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            status: GrabStatus::Failed,
            ..test_util::new_grab(
                "rid-refused-copy",
                "Pink Floyd - Animals (Instrumentals) [FLAC]",
                1_000,
            )
        })
        .await
        .expect("the refused grab is recorded");
    storage
        .grab_history()
        .stamp_matcher_version(
            1,
            "hash-refused-copy",
            album_id,
            MatcherVersion::new(cider_import::MATCHER_VERSION),
        )
        .await
        .expect("the matcher's verdict is stamped");
    record_failure_batch(&storage, &track_ids, at(2_000)).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();

    // A day on, past the 4 h backoff the one failure started.
    let metrics = music_search_once(&collaborators, &qbit_router(&client), no_throttle(), || {
        at(2_000 + 86_400)
    })
    .await;

    assert_eq!(
        (1, 1),
        (metrics.considered, client.enqueued_count()),
        "the album searches again on its own, and another copy is grabbed",
    );
    storage.close().await;
}

// A download client cider cannot reach fails every grab before it is sent.
// That backs the album off, but the copy is not at fault, so the search
// never stops: a tick past each of six backoff windows searches the album,
// a tick inside a window does not, and the next one past it searches again.
#[tokio::test]
async fn a_client_unreachable_across_six_backoff_windows_stops_no_album() {
    const WINDOW: i64 = 49 * 3_600;
    let TestStorage { storage, dir: _dir } = storage().await;
    let _seeded = seed_artist_album_tracks(&storage, 2).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    crate::acquire::shared::test::seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        "http://127.0.0.1:1",
    )
    .await;
    let clients = stored_clients(&storage);
    let collaborators = quiet_collaborators(&storage);

    let mut ticks = Vec::new();
    for window in 0..6 {
        let tick = music_search_once(&collaborators, &clients, no_throttle(), || {
            at(10_000 + window * WINDOW)
        })
        .await;
        ticks.push((tick.considered, tick.errored));
    }
    for later in [5 * WINDOW + 60, 6 * WINDOW] {
        let tick = music_search_once(&collaborators, &clients, no_throttle(), || {
            at(10_000 + later)
        })
        .await;
        ticks.push((tick.considered, tick.errored));
    }

    assert_eq!(
        [vec![(1, 1); 6], vec![(0, 0), (1, 1)]].concat(),
        ticks,
        "an unreachable client backs the album off and never stops its search",
    );
    storage.close().await;
}

async fn album_under(storage: &Storage, artist_id: i64, title: &str) -> (i64, Vec<i64>) {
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
        .expect("album")
        .id;
    let mut track_ids = Vec::new();
    for number in 1..=2 {
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: album,
                mb_id: None,
                disc_number: 1,
                track_number: number,
                title: format!("{title} {number}"),
                duration_ms: Some(200_000),
            })
            .await
            .expect("track");
        track_ids.push(track.id);
    }
    (album, track_ids)
}

// Search-missing bypasses the backoff, however many failures it counts: it
// searches the album that failed six times beside the one that failed once.
#[tokio::test]
async fn search_missing_searches_an_album_whatever_its_failures() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _searched, searched_tracks) = seed_artist_album_tracks(&storage, 2).await;
    let (_failing, failing_tracks) = album_under(&storage, artist_id, "Meddle").await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    for batch in 1..=6 {
        record_failure_batch(&storage, &failing_tracks, at(batch * 1_000)).await;
    }
    record_failure_batch(&storage, &searched_tracks, at(6_000)).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("by_id")
        .expect("artist");

    let summary = super::super::search_artist_missing_now(
        collaborators.as_ref(),
        &qbit_router(&client),
        &artist,
        at(6_060),
    )
    .await;

    assert_eq!(
        (2, 1, 1),
        (summary.considered, summary.grabbed, client.enqueued_count()),
        "both albums are searched; the one the indexer's release names is grabbed",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_release_the_running_matcher_judged_is_not_grabbed_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let routed = qbit_router(&client);
    let repo = storage.grab_history();

    let first = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;
    let grab = repo
        .list()
        .await
        .expect("grabs")
        .pop()
        .expect("the first tick's grab");
    let external_id = grab.external_id.clone().expect("handle");
    repo.mark_status(grab.id, GrabStatus::Imported, 1_000)
        .await
        .expect("imported");
    repo.stamp_matcher_version(
        grab.download_client,
        &external_id,
        album_id,
        MatcherVersion::new(cider_import::MATCHER_VERSION),
    )
    .await
    .expect("stamp");
    let judged = music_search_once(&collaborators, &routed, no_throttle(), || at(20_000)).await;
    repo.stamp_matcher_version(
        grab.download_client,
        &external_id,
        album_id,
        MatcherVersion::new(cider_import::MATCHER_VERSION - 1),
    )
    .await
    .expect("restamp");
    let older = music_search_once(&collaborators, &routed, no_throttle(), || at(30_000)).await;

    assert_eq!(
        (1, (1, 0, 1), 1, 2),
        (
            first.grabbed,
            (judged.considered, judged.grabbed, judged.rejected),
            older.grabbed,
            client.enqueued_count(),
        ),
        "the imported release is left ungrabbed while the running matcher's verdict \
             stands, and grabbed again once only an older matcher judged it",
    );
    storage.close().await;
}

// The judged release is passed over before the file-list check stops at
// the first copy holding the album, so the next copy is checked and grabbed
// rather than the search ending on the judged one.
#[tokio::test]
async fn a_judged_top_release_does_not_hide_the_next_copy() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let fixture = serve_music_torrents(&[
        MusicTorrent {
            slug: "first",
            title: "Pink Floyd - Animals (1977) [FLAC]",
            seeders: 160,
            files: numbered_flacs(&["Track 1", "Track 2"]),
        },
        MusicTorrent {
            slug: "second",
            title: "Pink Floyd - Animals 1977 FLAC",
            seeders: 100,
            files: numbered_flacs(&["Track 1", "Track 2"]),
        },
    ])
    .await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let routed = qbit_router(&client);
    let repo = storage.grab_history();

    let _first = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;
    let first = enqueued_slugs(&client, &fixture.tracker);
    let grab = repo
        .list()
        .await
        .expect("grabs")
        .pop()
        .expect("the first tick's grab");
    repo.mark_status(grab.id, GrabStatus::Imported, 1_000)
        .await
        .expect("imported");
    repo.stamp_matcher_version(
        grab.download_client,
        &grab.external_id.clone().expect("handle"),
        album_id,
        MatcherVersion::new(cider_import::MATCHER_VERSION),
    )
    .await
    .expect("stamp");
    let _second = music_search_once(&collaborators, &routed, no_throttle(), || at(20_000)).await;
    let second = enqueued_slugs(&client, &fixture.tracker);

    assert_eq!(
        (1, 2, true),
        (first.count, second.count, first.last != second.last),
        "the second tick grabs the copy the judged one ranked above: {first:?} then {second:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_lifted_blocklist_entry_lets_its_album_grab_the_release_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let routed = qbit_router(&client);

    let first = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;
    let release_id = refuse_newest_grab_track_by_track(&storage, album_id).await;
    assert!(
        storage
            .blocklist()
            .remove(&release_id)
            .await
            .expect("the entry is lifted"),
        "the entry existed",
    );
    let second = music_search_once(&collaborators, &routed, no_throttle(), || at(20_000)).await;

    assert_eq!(
        (1, 1, 2, None),
        (
            first.grabbed,
            second.grabbed,
            client.enqueued_count(),
            storage
                .activity_events()
                .latest_search_outcome(&[ActivitySubject::Album(album_id)])
                .await
                .expect("the outcome reads back")
                .map(|stored| stored.outcome)
                .filter(|outcome| { matches!(outcome, TargetSearchOutcome::AllJudged { .. }) }),
        ),
        "the lifted copy is grabbed again, not passed over as already judged",
    );
    storage.close().await;
}

fn peer_folder_drifted() -> DownloadError {
    DownloadError::CopyRefused {
        reason: "the soulseek peer folder drifted since it was matched".to_owned(),
        fault: cider_download::CopyFault::Peer,
    }
}

fn peer_silent() -> DownloadError {
    DownloadError::CopyRefused {
        reason: "the soulseek peer did not answer the folder listing".to_owned(),
        fault: cider_download::CopyFault::Peer,
    }
}

async fn refuse_newest_grab_track_by_track(storage: &Storage, album_id: i64) -> String {
    const REASON: &str = "completed download matched no track of its album";
    let repo = storage.grab_history();
    let grab = repo
        .list()
        .await
        .expect("grabs")
        .pop()
        .expect("the album's grab");
    assert!(
        storage
            .blocklist()
            .insert_for_grab(
                &grab,
                REASON,
                11_000,
                BlocklistKind::Matcher {
                    version: MatcherVersion::new(cider_import::MATCHER_VERSION),
                },
            )
            .await
            .expect("the matcher entry"),
        "the matcher entry is written",
    );
    repo.fail_by_id(grab.id, REASON, 11_000)
        .await
        .expect("the grab is retired");
    repo.stamp_matcher_version(
        grab.download_client,
        &grab.external_id.clone().expect("handle"),
        album_id,
        MatcherVersion::new(cider_import::MATCHER_VERSION),
    )
    .await
    .expect("the verdict is stamped");
    grab.release_id
}
