use std::path::PathBuf;

use cider_core::{
    DownloadClientAuthKind, DownloadClientKind, GrabTargetKind, MediaType, QualityTier,
};
use cider_storage::test_util::{self, Placement, TestStorage, seed_title, storage};
use cider_storage::{
    DownloadClientRecord, DownloadClientUpdate, GrabTarget, NewDownloadClient, NewGrab, Storage,
};
use jiff::Timestamp;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::adapters;
use crate::error::SearchServiceError;
use crate::fixtures::{answer_deletes, client_id_of_kind, dialling_cache, with_qbit};
use crate::service::SearchService;

use super::{QueueItemView, QueueStateView, resolve_queue_media};

const QUEUED_HASH: &str = "abc0abc0abc0abc0abc0abc0abc0abc0abc0abc0";
// The info-hash one qBittorrent of two holds.
const HELD_HASH: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
// The info-hash two qBittorrents report for two downloads.
const SHARED_HASH: &str = "0123456789abcdef0123456789abcdef01234567";
const ALBUM_COVER_MB: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";

#[test]
fn a_partly_transferred_batch_reads_completed_so_the_reconciler_leaves_its_files() {
    assert_eq!(
        QueueStateView::Completed,
        QueueStateView::from(&cider_download::QueueState::PartiallyCompleted {
            failures: cider_download::TransferFailures::of([
                cider_download::TransferOutcome::Transferred,
                cider_download::TransferOutcome::Rejected,
            ])
            .expect("one refused file"),
        }),
        "a partly transferred batch reads completed, which the reconciler leaves alone",
    );
}

#[test]
fn an_undelivered_batch_reads_errored_carrying_its_failure_counts() {
    let failures = cider_download::TransferFailures::of([
        cider_download::TransferOutcome::TimedOut,
        cider_download::TransferOutcome::Rejected,
    ])
    .expect("two failed files");
    assert_eq!(
        QueueStateView::Errored {
            reason: "no file transferred: 1 rejected by the peer, 1 timed out".to_owned(),
            cause: super::ErrorCause::Undelivered(failures),
        },
        QueueStateView::from(&cider_download::QueueState::Undelivered { failures }),
        "the reconciler retires it as errored and can see which files timed out",
    );
}

#[test]
fn a_dead_post_reads_errored_on_the_wire_and_names_its_cause_to_the_reconciler() {
    let dead = QueueStateView::from(&cider_download::QueueState::DeadPost {
        reason: "Aborted".to_owned(),
    });
    assert_eq!(
        (
            QueueStateView::Errored {
                reason: "Aborted".to_owned(),
                cause: super::ErrorCause::DeadPost,
            },
            serde_json::json!({"kind": "errored", "reason": "Aborted"}),
        ),
        (dead.clone(), serde_json::to_value(dead).expect("json")),
    );
}

async fn qbit_queue_mock() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "hash": QUEUED_HASH, "name": "Show.S01E01", "category": "cider",
                "progress": 0.5_f32, "state": "downloading", "size": 1000_u64,
                "downloaded": 500_u64, "dlspeed": 300_u64, "eta": 120_i64, "save_path": "/dl", "content_path": "/dl/The.Matrix"
            }])),
        )
        .mount(&server)
        .await;
    answer_queue_verbs(&server).await;
    server
}

#[tokio::test]
async fn queue_list_pause_resume_remove_drive_the_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = qbit_queue_mock().await;
    with_qbit(&storage, &server).await;
    let service = SearchService::new(&storage, dialling_cache());

    let items = service.queue().await.expect("queue");
    assert_eq!(1, items.len());
    assert_eq!(
        QUEUED_HASH, items[0].id,
        "the queue reports the torrent by its hash"
    );
    assert_eq!(Some(120), items[0].eta_secs);
    assert_eq!("Show.S01E01", items[0].name);

    service.pause(QUEUED_HASH).await.expect("pause");
    service.resume(QUEUED_HASH).await.expect("resume");
    service.remove(QUEUED_HASH, true).await.expect("remove");
    storage.close().await;
}

// A qBittorrent mock that only answers the remove (`delete`) endpoint — enough to observe which client a removal was routed to.
async fn qbit_delete_mock() -> MockServer {
    let server = MockServer::start().await;
    answer_deletes(&server).await;
    server
}

async fn answer_queue_verbs(server: &MockServer) {
    for endpoint in ["stop", "start"] {
        Mock::given(method("POST"))
            .and(path(format!("/api/v2/torrents/{endpoint}")))
            .and(body_string_contains("hashes="))
            .respond_with(ResponseTemplate::new(200))
            .mount(server)
            .await;
    }
    answer_deletes(server).await;
}

async fn saw_delete(server: &MockServer) -> bool {
    server
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .any(|request| request.url.path() == "/api/v2/torrents/delete")
}

// A qBittorrent mock whose queue reports `holds` (a single info-hash) or nothing (`None`), and answers pause/resume/delete — enough to observe which client an operator verb was routed to.
async fn qbit_mock_holding(holds: Option<&str>) -> MockServer {
    let server = MockServer::start().await;
    let body = holds.map_or_else(
        || serde_json::json!([]),
        |hash| {
            serde_json::json!([{
                "hash": hash, "name": "Show.S01E01", "category": "cider",
                "progress": 0.5_f32, "state": "downloading", "size": 1000_u64,
                "downloaded": 500_u64, "dlspeed": 0_u64, "eta": -1_i64,
                "save_path": "/dl", "content_path": "/dl/Show"
            }])
        },
    );
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    answer_queue_verbs(&server).await;
    server
}

async fn create_qbit_client(
    storage: &Storage,
    name: &str,
    server: &MockServer,
    created_at: i64,
) -> DownloadClientRecord {
    storage
        .download_clients()
        .create(&NewDownloadClient {
            created_at,
            ..test_util::new_download_client(name, DownloadClientKind::Qbittorrent, &server.uri())
        })
        .await
        .expect("create qbit client")
}

async fn seed_grab_on(storage: &Storage, handle: &str, download_client: i64) {
    storage
        .grab_history()
        .insert(&NewGrab {
            indexer: Some("primary".to_owned()),
            download_client,
            external_id: Some(handle.to_owned()),
            ..test_util::new_grab(&format!("rid-{handle}"), &format!("{handle} release"), 100)
        })
        .await
        .expect("seed grab");
}

#[tokio::test]
async fn remove_routes_to_the_client_that_holds_the_handle_not_the_first_enabled() {
    // With two enabled qBittorrent clients, the handle lives on client B
    // only. remove() must act on B — resolving by the first-enabled client A
    // would target the wrong instance.
    let TestStorage { storage, dir: _dir } = storage().await;
    let server_a = qbit_mock_holding(None).await;
    with_qbit(&storage, &server_a).await;
    let server_b = qbit_mock_holding(Some(HELD_HASH)).await;
    create_qbit_client(&storage, "qbit-b", &server_b, 2).await;

    SearchService::new(&storage, dialling_cache())
        .remove(HELD_HASH, true)
        .await
        .expect("remove the handle held by client B");
    assert!(
        saw_delete(&server_b).await,
        "removal is routed to the client that reports the handle",
    );
    assert!(
        !saw_delete(&server_a).await,
        "the first-enabled client is not contacted for a handle it does not hold",
    );
    storage.close().await;
}

#[tokio::test]
async fn remove_disambiguates_a_shared_handle_via_grab_history() {
    // Both clients report the SAME info-hash. The grab was
    // recorded against B, so remove acts on B, not the first-enabled A.
    let TestStorage { storage, dir: _dir } = storage().await;
    let server_a = qbit_mock_holding(Some(SHARED_HASH)).await;
    with_qbit(&storage, &server_a).await;
    let server_b = qbit_mock_holding(Some(SHARED_HASH)).await;
    let client_b = create_qbit_client(&storage, "qbit-b", &server_b, 2).await;
    seed_grab_on(&storage, SHARED_HASH, client_b.id).await;

    SearchService::new(&storage, dialling_cache())
        .remove(SHARED_HASH, true)
        .await
        .expect("remove the shared handle on its grab's client");
    assert!(
        saw_delete(&server_b).await,
        "the grab's client B is targeted"
    );
    assert!(
        !saw_delete(&server_a).await,
        "the first-enabled client A (not the grab's client) is not contacted",
    );
    storage.close().await;
}

#[tokio::test]
async fn remove_rejects_an_ambiguous_shared_handle_with_no_grab() {
    // Both clients report the same handle and NO grab claims it: acting on
    // either could remove the wrong download, so the verb refuses.
    let TestStorage { storage, dir: _dir } = storage().await;
    let server_a = qbit_mock_holding(Some(SHARED_HASH)).await;
    with_qbit(&storage, &server_a).await;
    let server_b = qbit_mock_holding(Some(SHARED_HASH)).await;
    create_qbit_client(&storage, "qbit-b", &server_b, 2).await;

    let err = SearchService::new(&storage, dialling_cache())
        .remove(SHARED_HASH, true)
        .await
        .expect_err("an unclaimed duplicate handle must be rejected");
    assert!(
        matches!(err, SearchServiceError::Invalid(_)),
        "expected an ambiguity rejection, got {err:?}",
    );
    assert!(
        !saw_delete(&server_a).await && !saw_delete(&server_b).await,
        "no client is contacted for an ambiguous handle",
    );
    storage.close().await;
}

#[tokio::test]
async fn remove_on_client_targets_the_named_client_not_the_first_enabled() {
    // With two enabled qBittorrent clients both holding the same
    // info-hash, a removal must go to the client the grab was recorded
    // against, bypassing queue-snapshot resolution entirely.
    let TestStorage { storage, dir: _dir } = storage().await;
    let server_a = qbit_delete_mock().await;
    with_qbit(&storage, &server_a).await;
    let server_b = qbit_delete_mock().await;
    let client_b = storage
        .download_clients()
        .create(&NewDownloadClient {
            created_at: 2,
            ..test_util::new_download_client(
                "qbit-b",
                DownloadClientKind::Qbittorrent,
                &server_b.uri(),
            )
        })
        .await
        .expect("create client B");

    let service = SearchService::new(&storage, dialling_cache());
    service
        .remove_on_client(client_b.id, SHARED_HASH, true)
        .await
        .expect("remove on client B");

    assert!(
        saw_delete(&server_b).await,
        "the removal is routed to client B, the client the grab belongs to",
    );
    assert!(
        !saw_delete(&server_a).await,
        "the first-enabled client A is never contacted for a grab it does not own",
    );
    storage.close().await;
}

#[tokio::test]
async fn remove_on_client_absent_client_is_no_download_client() {
    // A grab pointing at a since-deleted client row has nothing to remove.
    let TestStorage { storage, dir: _dir } = storage().await;
    let service = SearchService::new(&storage, crate::AdapterCache::default());
    assert!(
        matches!(
            service.remove_on_client(999, "hash-gone", true).await,
            Err(SearchServiceError::NoDownloadClient)
        ),
        "an absent client id surfaces NoDownloadClient rather than a spurious removal",
    );
    storage.close().await;
}

fn queue_view(id: &str) -> QueueItemView {
    QueueItemView {
        id: id.to_owned(),
        client_id: 1,
        name: id.to_owned(),
        client: "qbit".to_owned(),
        category: "movies".to_owned(),
        progress: 0.5,
        state: QueueStateView::Downloading,
        size_bytes: 100,
        downloaded_bytes: 50,
        speed_bytes_per_sec: 0,
        eta_secs: None,
        save_path: "/data".to_owned(),
        movie_id: None,
        series_id: None,
        poster_url: None,
        album_id: None,
        artist_id: None,
        title: None,
        artist: None,
    }
}

async fn seed_grab(storage: &Storage, handle: &str, target: Option<GrabTarget>) {
    if let Some(target) = target {
        seed_title(storage, target).await;
    }
    storage
        .grab_history()
        .insert(&NewGrab {
            indexer: Some("primary".to_owned()),
            external_id: Some(handle.to_owned()),
            media_target: target,
            ..test_util::new_grab(&format!("rid-{handle}"), &format!("{handle} release"), 100)
        })
        .await
        .expect("seed grab");
}

#[tokio::test]
async fn resolve_queue_media_maps_grab_targets_and_leaves_unmatched_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_grab(
        &storage,
        "h-movie",
        Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        }),
    )
    .await;
    seed_grab(
        &storage,
        "h-series",
        Some(GrabTarget {
            kind: GrabTargetKind::Series,
            id: 9,
        }),
    )
    .await;

    let mut items = vec![
        queue_view("h-movie"),
        queue_view("h-series"),
        queue_view("h-unmatched"),
    ];
    resolve_queue_media(&storage, &mut items)
        .await
        .expect("resolve");

    assert_eq!(Some(7), items[0].movie_id);
    assert_eq!(None, items[0].series_id);
    // Movie 7 is seeded with no poster, so the id maps but the poster
    // stays absent.
    assert_eq!(None, items[0].poster_url);

    assert_eq!(Some(9), items[1].series_id);
    assert_eq!(None, items[1].movie_id);
    assert_eq!(None, items[1].poster_url);

    // A handle cider never grabbed keeps every enrichment field None.
    assert_eq!(None, items[2].movie_id);
    assert_eq!(None, items[2].series_id);
    assert_eq!(None, items[2].poster_url);

    storage.close().await;
}

// Seed a root folder, quality + metadata profiles, an artist, and one album carrying [`ALBUM_COVER_MB`] (so a Cover Art Archive URL derives on create).
async fn seed_music_album(storage: &Storage) -> (i64, i64) {
    use cider_core::{MbId, ReleaseType};
    use cider_storage::repo::{NewAlbum, NewArtist};
    use cider_storage::{NewQualityProfile, NewRootFolder};

    let created_at = Timestamp::from_second(1).expect("timestamp");
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/data/music".to_owned(),
            media_type: MediaType::Music,
            created_at,
        })
        .await
        .expect("root folder")
        .id;
    let quality = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: test_util::quality_profile(
                "Lossless",
                MediaType::Music,
                &[QualityTier::Flac],
                QualityTier::Flac,
            ),
            created_at,
        })
        .await
        .expect("quality profile")
        .id;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    let artist_id = storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(MbId::try_from("b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").expect("mbid")),
            path: Some("/data/music/Artist".to_owned()),
            ..test_util::new_artist(
                "Artist",
                Placement {
                    root_folder_id: root,
                    quality_profile_id: quality,
                },
                metadata,
            )
        })
        .await
        .expect("artist")
        .id;
    let album_id = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: Some(MbId::try_from(ALBUM_COVER_MB).expect("mbid")),
            title: "Album".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album")
        .id;
    (artist_id, album_id)
}

#[tokio::test]
async fn resolve_queue_media_fills_album_and_artist_ids_for_music_grabs() {
    use cider_core::MbId;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id) = seed_music_album(&storage).await;

    seed_grab(
        &storage,
        "h-album",
        Some(GrabTarget {
            kind: GrabTargetKind::Album,
            id: album_id,
        }),
    )
    .await;
    // A grab whose album was deleted mid-download names no album any more.
    seed_grab(
        &storage,
        "h-album-gone",
        Some(GrabTarget {
            kind: GrabTargetKind::Album,
            id: 9_999,
        }),
    )
    .await;
    storage
        .albums()
        .delete(9_999)
        .await
        .expect("the album is deleted");

    let mut items = vec![queue_view("h-album"), queue_view("h-album-gone")];
    resolve_queue_media(&storage, &mut items)
        .await
        .expect("resolve");

    assert_eq!(Some(album_id), items[0].album_id);
    assert_eq!(Some(artist_id), items[0].artist_id);
    assert_eq!(None, items[0].movie_id);
    assert_eq!(None, items[0].series_id);
    assert_eq!(
        Some(cider_core::release_group_cover_art_url(
            &MbId::try_from(ALBUM_COVER_MB).expect("mbid")
        )),
        items[0].poster_url,
        "the album's derived Cover Art Archive cover surfaces on the queue item",
    );

    assert_eq!(None, items[1].album_id);
    assert_eq!(None, items[1].artist_id);
    assert_eq!(
        None, items[1].poster_url,
        "a grab whose album was deleted maps no album and so no cover",
    );

    storage.close().await;
}

// Seed the movie "Heat" and the series "Severance" under one root folder,
// returning their ids.
async fn seed_movie_and_series(storage: &Storage) -> (i64, i64) {
    let created_at = Timestamp::from_second(1).expect("timestamp");
    let root = storage
        .root_folders()
        .create(&cider_storage::NewRootFolder {
            path: "/data/video".to_owned(),
            media_type: MediaType::Movies,
            created_at,
        })
        .await
        .expect("root folder")
        .id;
    let profile = storage
        .quality_profiles()
        .list()
        .await
        .expect("quality profiles")
        .first()
        .expect("a seeded quality profile")
        .id;
    let placement = Placement {
        root_folder_id: root,
        quality_profile_id: profile,
    };
    let movie_id = storage
        .movies()
        .create(&cider_storage::NewMovie {
            year: Some(1995),
            ..test_util::new_movie(949, "Heat", placement)
        })
        .await
        .expect("movie")
        .id;
    let series_id = storage
        .series()
        .create(&cider_storage::NewSeries {
            year: Some(2022),
            ..test_util::new_series(371_980, "Severance", placement)
        })
        .await
        .expect("series")
        .id;
    (movie_id, series_id)
}

#[tokio::test]
async fn resolve_queue_media_names_each_item_by_its_library_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id) = seed_music_album(&storage).await;
    let (movie_id, series_id) = seed_movie_and_series(&storage).await;
    for (handle, kind, id) in [
        ("h-movie", GrabTargetKind::Movie, movie_id),
        ("h-series", GrabTargetKind::Series, series_id),
        ("h-album", GrabTargetKind::Album, album_id),
        ("h-album-gone", GrabTargetKind::Album, 9_999),
    ] {
        seed_grab(&storage, handle, Some(GrabTarget { kind, id })).await;
    }
    storage
        .albums()
        .delete(9_999)
        .await
        .expect("the album is deleted");

    let mut items = vec![
        queue_view("h-movie"),
        queue_view("h-series"),
        queue_view("h-album"),
        queue_view("h-album-gone"),
        queue_view("h-unmatched"),
    ];
    resolve_queue_media(&storage, &mut items)
        .await
        .expect("resolve");

    assert_eq!(
        vec![
            (Some("Heat".to_owned()), None),
            (Some("Severance".to_owned()), None),
            (Some("Album".to_owned()), Some("Artist".to_owned())),
            (None, None),
            (None, None),
        ],
        items
            .iter()
            .map(|item| (item.title.clone(), item.artist.clone()))
            .collect::<Vec<_>>(),
        "each grabbed item carries its library title, an album its artist too; a gone \
             album and an ungrabbed download carry neither",
    );
    storage.close().await;
}

// A download client's directory decides where an import looks for a
// finished transfer, so an edit must rebuild the cached client. A Soulseek
// client reports that directory as its default save path, straight from the
// config it was built with.
#[tokio::test]
async fn editing_a_download_client_directory_rebuilds_its_cached_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = slskd_queue_mock().await;
    with_soulseek_dir(&storage, &server, "/downloads/slskd").await;
    let client_id = client_id_of_kind(&storage, DownloadClientKind::Soulseek).await;
    let cache = dialling_cache();
    assert_eq!(
        PathBuf::from("/downloads/slskd"),
        enabled_client_save_path(&storage, &cache).await,
        "the client reports its configured directory",
    );

    set_downloads_dir(&storage, client_id, "/mnt/slskd").await;

    assert_eq!(
        PathBuf::from("/mnt/slskd"),
        enabled_client_save_path(&storage, &cache).await,
        "the edited directory rebuilt the cached client",
    );
    storage.close().await;
}

// The enabled client's save path, through the cache the way every seam
// builds its client.
async fn enabled_client_save_path(storage: &Storage, cache: &crate::AdapterCache) -> PathBuf {
    let record = SearchService::new(storage, cache.clone())
        .enabled_download_client()
        .await
        .expect("an enabled client");
    let client = adapters::cached_download_client(cache, &record).expect("the client builds");
    client.default_save_path().await.expect("save path")
}

// Every queue item a client reports carries the client's name, so a rename
// must rebuild the cached client as well.
#[tokio::test]
async fn renaming_a_download_client_rebuilds_its_cached_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = slskd_queue_mock().await;
    with_soulseek_dir(&storage, &server, "/downloads").await;
    let client_id = client_id_of_kind(&storage, DownloadClientKind::Soulseek).await;
    let cache = dialling_cache();
    let before = SearchService::new(&storage, cache.clone())
        .queue()
        .await
        .expect("queue");
    assert_eq!(
        vec!["slskd"],
        before
            .iter()
            .map(|item| item.client.as_str())
            .collect::<Vec<_>>(),
        "the queue item carries the client's name",
    );

    storage
        .download_clients()
        .update(
            client_id,
            &DownloadClientUpdate {
                name: Some("slskd-main".to_owned()),
                ..DownloadClientUpdate::default()
            },
            1_000,
        )
        .await
        .expect("rename the client");

    let after = SearchService::new(&storage, cache.clone())
        .queue()
        .await
        .expect("queue");
    assert_eq!(
        vec!["slskd-main"],
        after
            .iter()
            .map(|item| item.client.as_str())
            .collect::<Vec<_>>(),
        "the rename rebuilt the cached client",
    );
    storage.close().await;
}

async fn set_downloads_dir(storage: &Storage, client_id: i64, dir: &str) {
    storage
        .download_clients()
        .update(
            client_id,
            &DownloadClientUpdate {
                downloads_dir: Some(dir.to_owned()),
                ..DownloadClientUpdate::default()
            },
            1_000,
        )
        .await
        .expect("set the downloads directory");
}

// A slskd mock whose `transfers/downloads` reports one completed batch (the array shape).
async fn slskd_queue_mock() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [
                {"directory": "Album", "files": [
                    {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 100, "bytesTransferred": 100}
                ]}
            ]}
        ])))
        .mount(&server)
        .await;
    server
}

// A slskd mock whose `transfers/downloads` fails (500) — the sub-queue failure the fail-closed contract must surface.
async fn slskd_error_mock() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    server
}

// Create an enabled soulseek client with a downloads dir (so queue folders resolve a host path), keyed after `with_qbit` so qBittorrent is lower-id.
async fn with_soulseek_dir(storage: &Storage, server: &MockServer, downloads_dir: &str) {
    storage
        .download_clients()
        .create(&NewDownloadClient {
            auth_kind: DownloadClientAuthKind::ApiKey,
            password: Some("k".to_owned()),
            downloads_dir: Some(downloads_dir.to_owned()),
            created_at: 2,
            ..test_util::new_download_client("slskd", DownloadClientKind::Soulseek, &server.uri())
        })
        .await
        .expect("create soulseek client");
}

#[tokio::test]
async fn queue_aggregates_across_all_enabled_clients() {
    // With qBittorrent (lowest id) and slskd both enabled, the snapshot must carry
    // BOTH clients' items.
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbit = qbit_queue_mock().await;
    with_qbit(&storage, &qbit).await;
    let slskd = slskd_queue_mock().await;
    with_soulseek_dir(&storage, &slskd, "/downloads").await;

    let views = SearchService::new(&storage, dialling_cache())
        .queue()
        .await
        .expect("queue");

    assert_eq!(2, views.len(), "both clients' queues must be concatenated");
    let ids: std::collections::BTreeSet<&str> = views.iter().map(|v| v.id.as_str()).collect();
    assert!(
        ids.contains(QUEUED_HASH),
        "qBittorrent item present: {ids:?}"
    );
    assert!(
        ids.contains("slsk://peer/Album"),
        "soulseek batch present: {ids:?}",
    );
    // Each aggregated item is stamped with its own download-client row
    // id, so a consumer can attribute it to the client it came from rather
    // than conflating two clients by the handle alone.
    let qbit_view = views
        .iter()
        .find(|v| v.id == QUEUED_HASH)
        .expect("qbit item");
    let slsk_view = views
        .iter()
        .find(|v| v.id == "slsk://peer/Album")
        .expect("slsk item");
    assert_ne!(
        qbit_view.client_id, slsk_view.client_id,
        "each item carries its originating client's row id, not a shared key",
    );
    storage.close().await;
}

#[tokio::test]
async fn queue_fails_closed_when_one_enabled_client_errors() {
    // If any enabled client's sub-queue fails,
    // queue() returns Err rather than a partial snapshot. The reconciler
    // skips its tick on a queue error, so it never retires a live grab that
    // belongs to the failed client on a view that structurally excludes it.
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbit = qbit_queue_mock().await;
    with_qbit(&storage, &qbit).await;
    let slskd = slskd_error_mock().await;
    with_soulseek_dir(&storage, &slskd, "/downloads").await;

    let err = SearchService::new(&storage, dialling_cache())
        .queue()
        .await
        .expect_err("a failed sub-queue must fail the whole snapshot");
    assert!(
        matches!(err, SearchServiceError::Download(_)),
        "got {err:?}"
    );
    storage.close().await;
}

// A row the write boundary would refuse, at an address no setting permits.
async fn with_a_refused_address(storage: &Storage) -> i64 {
    storage
        .download_clients()
        .create(&test_util::new_download_client(
            "refused",
            DownloadClientKind::Qbittorrent,
            "http://169.254.169.254:8080",
        ))
        .await
        .expect("create client")
        .id
}

#[tokio::test]
async fn each_client_s_queue_reads_alone_and_a_failure_uses_a_test_s_words() {
    let TestStorage { storage, dir: _dir } = storage().await;
    with_a_refused_address(&storage).await;
    let slskd = slskd_error_mock().await;
    with_soulseek_dir(&storage, &slskd, "/downloads").await;
    let qbit = qbit_queue_mock().await;
    with_qbit(&storage, &qbit).await;
    let service = SearchService::new(&storage, dialling_cache());

    let mut reads: Vec<Result<Vec<String>, String>> = Vec::new();
    for client in storage.download_clients().enabled().await.expect("clients") {
        reads.push(
            service
                .client_queue(&client)
                .await
                .map(|items| items.into_iter().map(|item| item.id).collect())
                .map_err(|err| err.client_failure(&client)),
        );
    }

    assert!(
        matches!(
            reads.as_slice(),
            [Err(address), Err(silent), Ok(queued)]
                if address.starts_with("download-client url host")
                    && silent.contains(" answered with an error (")
                    && queued == &[QUEUED_HASH]
        ),
        "{reads:?}"
    );
    storage.close().await;
}

#[tokio::test]
async fn a_refused_address_is_the_whole_read_s_error() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let slskd = slskd_error_mock().await;
    with_soulseek_dir(&storage, &slskd, "/downloads").await;
    with_a_refused_address(&storage).await;

    let queue = SearchService::new(&storage, dialling_cache()).queue().await;

    assert!(
        matches!(&queue, Err(SearchServiceError::EgressBlocked(_))),
        "the refusal goes before a silent client's error: {queue:?}"
    );
    storage.close().await;
}
