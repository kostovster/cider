use cider_core::{GrabStatus, GrabTargetKind};
use cider_download::DownloadClientKind;
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{GrabTarget, MatcherVersion, NewDownloadClient, NewGrab, Storage};
use cider_test_support::FakeDownloadClient;
use cider_test_support::mocks::tv_newznab_mock;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::acquire::strategy::TickMetrics;
use crate::acquire::test_support::{dialling_cache, no_throttle};

use super::super::{album_is_wanted, music_search_once};
use super::{
    RELEASE_MAGNET, RELEASE_TITLE, SLSK_BATCH_ID, SLSK_FOLDER, SLSK_PEER, failed_track_rows,
    grabbed_track_rows, mount_slsk_search, one_client, qbit_router, quiet_collaborators,
    seed_artist_album_tracks, seed_indexer, seed_soulseek_indexer, stored_clients,
};

fn slsk_downloads_body(state1: &str, state2: &str) -> serde_json::Value {
    serde_json::json!([{
        "username": SLSK_PEER,
        "directories": [{
            "directory": SLSK_FOLDER,
            "files": [
                {"id": "f1", "filename": "01 Track 1.flac", "state": state1, "size": 30_000_000, "bytesTransferred": 30_000_000},
                {"id": "f2", "filename": "02 Track 2.flac", "state": state2, "size": 31_000_000, "bytesTransferred": 31_000_000}
            ]
        }]
    }])
}

// The pre-enqueue directory listing (the folder's two audio files, so the fail-closed count gate sees 2 == the matched expectation).
async fn mount_slsk_transfers(server: &MockServer, downloads: serde_json::Value) {
    Mock::given(method("POST"))
        .and(path(format!("/api/v0/users/{SLSK_PEER}/directory")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "name": SLSK_FOLDER,
                "fileCount": 2,
                "files": [
                    {"filename": "01 Track 1.flac", "size": 30_000_000},
                    {"filename": "02 Track 2.flac", "size": 31_000_000}
                ]
            }])),
        )
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v0/transfers/downloads/batches"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
            "failures": []
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(downloads))
        .mount(server)
        .await;
}

async fn seed_soulseek_download_client(storage: &Storage, server: &MockServer) {
    storage
        .download_clients()
        .create(&NewDownloadClient {
            password: Some("k".to_owned()),
            downloads_dir: Some("/downloads".to_owned()),
            ..test_util::new_download_client("slskd", DownloadClientKind::Soulseek, &server.uri())
        })
        .await
        .expect("soulseek download client");
}

// Acceptance: a wanted album whose MusicBrainz
// tracklist matches a Soulseek folder is grabbed end-to-end — the search loop
// fans out the slskd indexer, the matcher groups the per-file hits into a
// folder candidate, it routes to the REAL SoulseekDownloadClient by capability
// (PeerFolder -> soulseek), grabs as a whole-folder batch, records the typed
// ALBUM grab (the no-double-grab gate) + the per-track Grabbed records, and
// the batch is visible in queue().
#[tokio::test]
async fn soulseek_engine_loop_grabs_a_matched_folder_end_to_end() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;

    let search_server = MockServer::start().await;
    mount_slsk_search(&search_server).await;
    seed_soulseek_indexer(&storage, &search_server).await;

    let transfers_server = MockServer::start().await;
    mount_slsk_transfers(
        &transfers_server,
        slsk_downloads_body("Completed, Succeeded", "Completed, Succeeded"),
    )
    .await;
    seed_soulseek_download_client(&storage, &transfers_server).await;

    let collaborators = quiet_collaborators(&storage);
    let clients = stored_clients(&storage);

    let metrics = music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;

    assert_eq!(1, metrics.considered, "the wanted album is considered");
    assert_eq!(
        1, metrics.grabbed,
        "the matched Soulseek folder is grabbed once"
    );
    assert_eq!(0, metrics.errored, "no grab error");

    // The grab is the whole folder (a per-file row would carry a different
    // batch id), keyed to the ALBUM target on the Soulseek client row.
    let open = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs");
    assert_eq!(1, open.len(), "exactly one open grab");
    let grab = &open[0];
    assert_eq!(
        Some(SLSK_BATCH_ID.to_owned()),
        grab.external_id,
        "the grab keyed the whole folder batch, not a per-file row",
    );
    assert_eq!(
        Some(cider_storage::GrabTarget {
            kind: GrabTargetKind::Album,
            id: album_id,
        }),
        grab.media_target,
        "the grab records the typed ALBUM target",
    );

    // Every track of the album carries its Grabbed record.
    for track_id in &track_ids {
        assert_eq!(
            1,
            grabbed_track_rows(&storage, *track_id).await,
            "every track carries one Grabbed row",
        );
    }

    // The batch is visible on the live queue via the same download client row.
    let search = cider_search::SearchService::new(&storage, dialling_cache());
    let items = search.queue().await.expect("queue");
    assert_eq!(1, items.len(), "the grabbed batch is visible in queue()");
    assert_eq!(
        SLSK_BATCH_ID, items[0].id,
        "the visible queue item is this grab's folder batch",
    );
    storage.close().await;
}

// The folder is passed over before the pick: nothing is
// grabbed or failed, the search records that no client could take it, and
// the next tick searches the album again.
#[tokio::test]
async fn a_soulseek_folder_with_no_soulseek_client_is_skipped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let search_server = MockServer::start().await;
    mount_slsk_search(&search_server).await;
    seed_soulseek_indexer(&storage, &search_server).await;
    let qbit = FakeDownloadClient::new();
    let clients = qbit_router(&qbit);
    let collaborators = quiet_collaborators(&storage);

    let first = music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;
    let second = music_search_once(&collaborators, &clients, no_throttle(), || at(10_060)).await;

    let passed_over = TickMetrics {
        considered: 1,
        rejected: 1,
        ..TickMetrics::default()
    };
    let mut failed = Vec::new();
    for track_id in &track_ids {
        failed.push(failed_track_rows(&storage, *track_id).await);
    }
    assert_eq!(
        (
            [passed_over, passed_over],
            0,
            vec![0; track_ids.len()],
            Some(cider_storage::TargetSearchOutcome::NoCapableClient { candidates: 1 }),
        ),
        (
            [first, second],
            qbit.enqueued_count(),
            failed,
            storage
                .activity_events()
                .latest_search_outcome(&[cider_storage::ActivitySubject::Album(album_id)])
                .await
                .expect("the outcome reads back")
                .map(|stored| stored.outcome),
        ),
        "the folder is passed over on both ticks with no grab and no failure row",
    );
    storage.close().await;
}

// A Soulseek folder is the same release as an earlier grab of the same peer and folder, whatever release id that grab recorded.
#[tokio::test]
async fn a_soulseek_folder_the_running_matcher_judged_is_not_grabbed_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let search_server = MockServer::start().await;
    mount_slsk_search(&search_server).await;
    seed_soulseek_indexer(&storage, &search_server).await;
    let transfers_server = MockServer::start().await;
    mount_slsk_transfers(
        &transfers_server,
        slsk_downloads_body("Completed, Succeeded", "Completed, Succeeded"),
    )
    .await;
    seed_soulseek_download_client(&storage, &transfers_server).await;
    let repo = storage.grab_history();
    repo.insert(&NewGrab {
        external_id: Some(SLSK_BATCH_ID.to_owned()),
        media_target: Some(GrabTarget {
            kind: GrabTargetKind::Album,
            id: album_id,
        }),
        status: GrabStatus::Failed,
        ..test_util::new_grab("rid-of-an-earlier-listing", "Pink Floyd - Animals", 1)
    })
    .await
    .expect("earlier grab");
    repo.stamp_matcher_version(
        1,
        SLSK_BATCH_ID,
        album_id,
        MatcherVersion::new(cider_import::MATCHER_VERSION),
    )
    .await
    .expect("stamp");
    let collaborators = quiet_collaborators(&storage);
    let clients = stored_clients(&storage);

    let metrics = music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;

    assert_eq!(
        (1, 0, 1, 0),
        (
            metrics.considered,
            metrics.grabbed,
            metrics.rejected,
            repo.open_grabs().await.expect("open grabs").len(),
        ),
        "the judged peer folder is left ungrabbed",
    );
    storage.close().await;
}

const OTHER_PEER: &str = "peerB";
const OTHER_PEER_COPY: &str = "Share/Pink Floyd - Animals";
const OTHER_PEER_DELUXE: &str = "Share/Pink Floyd - Animals (Deluxe)";

async fn mount_other_peer_search(server: &MockServer) {
    let files = |folder: &str| {
        serde_json::json!([
            {"filename": format!("{folder}/01 Track 1.flac"), "size": 30_000_000, "bitRate": 1000},
            {"filename": format!("{folder}/02 Track 2.flac"), "size": 31_000_000, "bitRate": 1000}
        ])
    };
    let mut all = files(OTHER_PEER_COPY);
    if let (Some(copy), Some(deluxe)) = (all.as_array_mut(), files(OTHER_PEER_DELUXE).as_array()) {
        copy.extend(deluxe.iter().cloned());
    }
    let body = serde_json::json!({
        "id": "search-1",
        "isComplete": true,
        "responses": [{
            "username": OTHER_PEER,
            "hasFreeUploadSlot": true,
            "uploadSpeed": 500_000,
            "queueLength": 0,
            "files": all
        }]
    });
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201).set_body_json(body.clone()))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v0/searches/.+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(r"^/api/v0/searches/.+$"))
        .respond_with(ResponseTemplate::new(200))
        .mount(server)
        .await;
}

#[derive(Debug, PartialEq, Eq)]
struct PeerCopy {
    peer: String,
    folder: String,
}

async fn grabbed_after_peer_a(status: GrabStatus) -> Option<PeerCopy> {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let search_server = MockServer::start().await;
    mount_other_peer_search(&search_server).await;
    seed_soulseek_indexer(&storage, &search_server).await;
    let transfers_server = MockServer::start().await;
    seed_soulseek_download_client(&storage, &transfers_server).await;
    let repo = storage.grab_history();
    repo.insert(&NewGrab {
        external_id: Some(SLSK_BATCH_ID.to_owned()),
        media_target: Some(GrabTarget {
            kind: GrabTargetKind::Album,
            id: album_id,
        }),
        status,
        ..test_util::new_grab("rid-of-peer-a", "Pink Floyd - Animals", 1)
    })
    .await
    .expect("peer A's grab");
    repo.stamp_matcher_version(
        1,
        SLSK_BATCH_ID,
        album_id,
        MatcherVersion::new(cider_import::MATCHER_VERSION),
    )
    .await
    .expect("peer A's verdict");
    let fake = FakeDownloadClient::new();
    let clients = one_client(DownloadClientKind::Soulseek, &fake);
    let collaborators = quiet_collaborators(&storage);

    music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;

    storage.close().await;
    fake.last_enqueued_url().map(|url| {
        match cider_search::parse_release_url(&url).expect("an enqueued link parses") {
            cider_download::ReleaseUrl::PeerFolder { peer, remote_dir } => PeerCopy {
                peer,
                folder: remote_dir,
            },
            other => panic!("a peer folder is enqueued, not {other:?}"),
        }
    })
}

fn other_peer_link(folder: &str) -> PeerCopy {
    PeerCopy {
        peer: OTHER_PEER.to_owned(),
        folder: folder.to_owned(),
    }
}

#[tokio::test]
async fn an_imported_folder_name_is_a_verdict_on_every_peers_copy() {
    assert_eq!(
        Some(other_peer_link(OTHER_PEER_DELUXE)),
        grabbed_after_peer_a(GrabStatus::Imported).await,
        "peer B's copy of the imported folder is passed over for its Deluxe folder",
    );
}

#[tokio::test]
async fn a_failed_folder_does_not_stop_another_peers_copy() {
    assert_eq!(
        Some(other_peer_link(OTHER_PEER_COPY)),
        grabbed_after_peer_a(GrabStatus::Failed).await,
        "peer B's copy of the folder peer A's failed grab had is grabbed",
    );
}

// Acceptance: a grabbed folder batch whose transfers go errored is retired by the
// reconciler, its release blocklisted, and the no-double-grab gate reopens so
// the album is a search candidate again (the blocklisted release aside).
#[tokio::test]
async fn soulseek_failure_path_reconciler_retires_blocklists_and_reopens() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;

    let search_server = MockServer::start().await;
    mount_slsk_search(&search_server).await;
    seed_soulseek_indexer(&storage, &search_server).await;

    // The batch's transfers go errored: every file terminally fails, so the
    // batch aggregates Errored.
    let transfers_server = MockServer::start().await;
    mount_slsk_transfers(
        &transfers_server,
        slsk_downloads_body("Completed, Errored", "Completed, Errored"),
    )
    .await;
    seed_soulseek_download_client(&storage, &transfers_server).await;

    let collaborators = quiet_collaborators(&storage);
    let clients = stored_clients(&storage);

    // Tick 1: the folder is matched and grabbed; the open grab freezes the
    // album (the no-double-grab gate is closed while a release is in flight).
    let first = music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;
    assert_eq!(1, first.grabbed, "the matched folder is grabbed");
    assert!(
        !album_is_wanted(&storage, album_id, at(10_100))
            .await
            .expect("wanted check"),
        "the open grab freezes the album",
    );

    // Capture the open grab's release id for the blocklist assertion.
    let open = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs");
    assert_eq!(1, open.len(), "one open grab before reconcile");
    let release_id = open[0].release_id.clone();

    // Reconcile: the loop reads the live queue through the REAL
    // Soulseek client (the batch reports Errored) and retires the stuck grab.
    // `reconcile_open_grabs` is the loop's per-tick core, reached here through
    // reconcile's test module. The first errored read takes the grab's one retry of
    // its timed-out files (there are none), so the second tick retires it.
    // Client-side removal is disabled so no DELETE round-trip is needed.
    let search = cider_search::SearchService::new(&storage, dialling_cache());
    let items = search.queue().await.expect("queue");
    assert_eq!(1, items.len(), "the errored batch is on the live queue");
    let grabs = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs");
    let config = crate::reconcile::ReconcileConfig {
        stall_ttl_secs: 3600,
        removal_grace_secs: 3600,
        soulseek_removal_grace_secs: 21600,
        remove_failed_from_client: false,
    };
    for _tick in 0..2 {
        crate::reconcile::test::open_grabs_pass(&storage, &search, &items, &grabs, &config, 0)
            .await;
    }

    // The grab retired (no longer open) and — an errored batch being a real
    // release-quality signal — the release is blocklisted.
    assert!(
        storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs")
            .is_empty(),
        "the stuck grab is retired",
    );
    assert!(
        storage
            .blocklist()
            .release_ids()
            .await
            .expect("release_ids")
            .contains(release_id.as_str()),
        "the errored release is blocklisted",
    );

    // The no-double-grab gate REOPENS: the album is wanted again...
    assert!(
        album_is_wanted(&storage, album_id, at(20_000))
            .await
            .expect("wanted check"),
        "retiring the grab reopens the album for another attempt",
    );

    // (Reopen is proven above by `album_is_wanted` flipping back to true once
    // the grab retired. The specific release is now blocklisted, so the album
    // is free to acquire a DIFFERENT release on a later cycle, never frozen
    // forever; a peer's fault writes no per-track `Failed` history, so no
    // failure backoff delays that cycle.)
    storage.close().await;
}

// Acceptance: the manual album release search — `ArtistLibrary::
// search_album`, the seam behind the picker — merges the Soulseek album leg
// into the ranked releases instead of returning torrents only. A wanted album
// with a torrent indexer AND a Soulseek indexer whose peer offers the album's
// folder returns BOTH sources; the matched folder view carries its
// `expected_audio_count` as informational search output.
#[tokio::test]
async fn search_album_merges_the_soulseek_leg_with_torrents() {
    use cider_api::music_routes::port::ArtistLibrary;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;

    // A torrent (newznab) indexer serving the FLAC release for the album query.
    let torrent = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &torrent).await;

    // A Soulseek indexer whose peer offers the album's two FLAC files under one
    // folder; the matcher groups the per-file hits into a folder candidate.
    let search_server = MockServer::start().await;
    mount_slsk_search(&search_server).await;
    seed_soulseek_indexer(&storage, &search_server).await;

    let collaborators = quiet_collaborators(&storage);

    let releases = collaborators
        .search_album(artist_id, album_id)
        .await
        .expect("search_album")
        .releases;

    // The torrent release survives (the torrent fan-out still runs)...
    assert!(
        releases
            .iter()
            .any(|release| release.title == RELEASE_TITLE),
        "the torrent release is present in the merged picker result",
    );
    // ...alongside the matched Soulseek folder. A Soulseek folder
    // view is the only release carrying `expected_audio_count` (`None` for
    // torrents), so it is the unambiguous discriminator.
    let soulseek = releases
        .iter()
        .find(|release| release.expected_audio_count.is_some())
        .expect("the matched Soulseek folder is merged into the picker result");
    assert_eq!(
        Some(2),
        soulseek.expected_audio_count,
        "the merged Soulseek ReleaseView carries its match-time \
             expected_audio_count as informational output (persisted server-side \
             for the grab gate)",
    );

    storage.close().await;
}

#[tokio::test]
async fn the_picker_does_not_offer_a_folder_an_open_grab_holds() {
    use cider_api::music_routes::port::ArtistLibrary;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let search_server = MockServer::start().await;
    mount_slsk_search(&search_server).await;
    seed_soulseek_indexer(&storage, &search_server).await;
    let transfers_server = MockServer::start().await;
    seed_soulseek_download_client(&storage, &transfers_server).await;
    storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(SLSK_BATCH_ID.to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            ..test_util::new_grab("rid-of-the-open-grab", "Pink Floyd - Animals", 1)
        })
        .await
        .expect("the open grab");
    let collaborators = quiet_collaborators(&storage);

    let offered: Vec<String> = collaborators
        .search_album(artist_id, album_id)
        .await
        .expect("the picker search succeeds")
        .releases
        .into_iter()
        .map(|release| release.title)
        .collect();

    assert_eq!(
        Vec::<String>::new(),
        offered,
        "the folder the open grab holds is not offered",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_picker_names_a_failed_soulseek_leg_among_its_failures() {
    use cider_api::music_routes::port::ArtistLibrary;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let torrent = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &torrent).await;
    let search_server = MockServer::start().await;
    mount_slsk_search(&search_server).await;
    seed_soulseek_indexer(&storage, &search_server).await;
    // The leg records each matched folder's file count, so it fails here.
    cider_test_support::drop_table(&storage, "soulseek_match_expectations").await;
    let collaborators = quiet_collaborators(&storage);

    let found = collaborators
        .search_album(artist_id, album_id)
        .await
        .expect("the picker search succeeds");

    // A release is compared by its title alone: its score and links are
    // the torrent fixture's.
    assert_eq!(
        (
            vec![RELEASE_TITLE.to_owned()],
            vec![cider_search::IndexerFailureView {
                indexer: "Soulseek".to_owned(),
                reason: "Soulseek search failed".to_owned(),
            }],
        ),
        (
            found
                .releases
                .into_iter()
                .map(|release| release.title)
                .collect::<Vec<_>>(),
            found.failures,
        ),
        "the torrent release is offered and the failed Soulseek leg is named in plain words",
    );
    storage.close().await;
}
