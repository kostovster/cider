use std::path::PathBuf;

use cider_common::settings_validation::EgressPolicy;
use cider_core::{GrabStatus, GrabTargetKind};
use cider_search::{AdapterCache, QueueStateView, SearchService};
use cider_storage::test_util::{self, TestStorage, storage};
use cider_storage::{GrabTarget, NewGrab, Storage};
use cider_test_support::mocks::{
    SabnzbdDelete, sabnzbd_capture, sabnzbd_client_row, sabnzbd_deletes, sabnzbd_mock_serving,
};
use jiff::Timestamp;
use tempfile::TempDir;
use wiremock::matchers::{any, body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::{
    DownloadClientKind, MissingSince, ReconcileConfig, client_index, reconcile_queue,
};
use super::{
    BATCH, BATCH_FILE, NOW, STARTED_LONG_AGO, config, downloads_with_the_batch_file, errored,
    item_on, long_running, mount_batch, reconcile_items, seed_album_with_a_track,
    seed_download_client, seed_grab, seed_movie, seed_movie_rooted, seed_series, tick,
};

#[tokio::test]
async fn an_errored_qbittorrent_torrent_of_a_retired_grab_is_not_swept() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbit = MockServer::builder().start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&qbit)
        .await;
    let client = seed_download_client(&storage, DownloadClientKind::Qbittorrent, &qbit, None).await;
    seed_grab(&storage, client, "hash-retired", GrabStatus::Failed).await;

    reconcile_items(
        &storage,
        &[item_on(client, "hash-retired", errored())],
        &config(),
    )
    .await;

    qbit.verify().await;
}

// A 40-hex qBittorrent handle.
const REFUSED_HASH: &str = "0123456789abcdef0123456789abcdef01234567";

async fn seed_targeted_grab(
    storage: &Storage,
    download_client: i64,
    external_id: &str,
    status: GrabStatus,
    media_target: Option<GrabTarget>,
) {
    storage
        .grab_history()
        .insert(&NewGrab {
            download_client,
            external_id: Some(external_id.to_owned()),
            media_target,
            status,
            ..test_util::new_grab(
                &format!("rid-{external_id}"),
                "Title.2024.1080p.WEB-DL",
                NOW,
            )
        })
        .await
        .expect("seed grab");
}

async fn qbittorrent_expecting_removals(removals: u64) -> MockServer {
    let qbit = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .and(body_string_contains(format!("hashes={REFUSED_HASH}")))
        .and(body_string_contains("deleteFiles=true"))
        .respond_with(ResponseTemplate::new(200))
        .expect(removals)
        .mount(&qbit)
        .await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&qbit)
        .await;
    qbit
}

#[tokio::test]
async fn a_completed_torrent_the_movie_import_refused_is_removed_with_its_files() {
    // The movie loop retired its grab `Unusable` (an `.iso`, say) and left
    // the seeding torrent; cider is done with it, so the sweep removes it.
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbit = qbittorrent_expecting_removals(1).await;
    let client = seed_download_client(&storage, DownloadClientKind::Qbittorrent, &qbit, None).await;
    let movie = seed_movie(&storage).await;
    seed_targeted_grab(
        &storage,
        client,
        REFUSED_HASH,
        GrabStatus::Failed,
        Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: movie,
        }),
    )
    .await;

    reconcile_items(
        &storage,
        &[item_on(client, REFUSED_HASH, QueueStateView::Completed)],
        &config(),
    )
    .await;

    qbit.verify().await;
}

#[tokio::test]
async fn a_download_imported_in_part_is_kept_though_a_newer_grab_on_it_was_taken_back() {
    for (imported_at, removals) in [(NOW + 60, 0), (NOW - 60, 1)] {
        let TestStorage { storage, dir: _dir } = storage().await;
        let qbit = qbittorrent_expecting_removals(removals).await;
        let client =
            seed_download_client(&storage, DownloadClientKind::Qbittorrent, &qbit, None).await;
        let (series, _episode) = seed_series(&storage, 81_189).await;
        let pack = GrabTarget {
            kind: GrabTargetKind::Series,
            id: series,
        };
        for (grabbed_at, end, at) in [
            (NOW - 120, GrabStatus::Imported, imported_at),
            (NOW, GrabStatus::Failed, NOW + 30),
        ] {
            let grab = storage
                .grab_history()
                .insert(&NewGrab {
                    download_client: client,
                    external_id: Some(REFUSED_HASH.to_owned()),
                    media_target: Some(pack),
                    ..test_util::new_grab("rid-pack", "Series.S01.1080p.WEB-DL", grabbed_at)
                })
                .await
                .expect("the grab");
            storage
                .grab_history()
                .mark_status(grab.id, end, at)
                .await
                .expect("its end");
        }

        reconcile_items(
            &storage,
            &[item_on(client, REFUSED_HASH, QueueStateView::Completed)],
            &config(),
        )
        .await;

        // Zero removals for the gap the import left, one for a refused download whose hash an
        // earlier download had.
        qbit.verify().await;
    }
}

#[tokio::test]
async fn a_completed_download_no_retired_movie_or_series_grab_is_behind_is_never_swept() {
    // An untargeted grab's download, one behind an imported grab (a partial
    // import keeps its download) and an album's (the music loop re-walks
    // it) are not the sweep's.
    for (status, kind) in [
        (GrabStatus::Failed, None),
        (GrabStatus::Imported, Some(GrabTargetKind::Movie)),
        (GrabStatus::Failed, Some(GrabTargetKind::Album)),
    ] {
        let TestStorage { storage, dir: _dir } = storage().await;
        let target = match kind {
            Some(GrabTargetKind::Movie) => Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: seed_movie(&storage).await,
            }),
            Some(kind) => Some(GrabTarget {
                kind,
                id: seed_album_with_a_track(&storage).await,
            }),
            None => None,
        };
        let qbit = qbittorrent_expecting_removals(0).await;
        let client =
            seed_download_client(&storage, DownloadClientKind::Qbittorrent, &qbit, None).await;
        seed_targeted_grab(&storage, client, REFUSED_HASH, status, target).await;

        reconcile_items(
            &storage,
            &[item_on(client, REFUSED_HASH, QueueStateView::Completed)],
            &config(),
        )
        .await;

        qbit.verify().await;
    }
}

#[tokio::test]
async fn a_refused_download_stays_on_its_client_while_failed_removal_is_off() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbit = qbittorrent_expecting_removals(0).await;
    let client = seed_download_client(&storage, DownloadClientKind::Qbittorrent, &qbit, None).await;
    let movie = seed_movie(&storage).await;
    seed_targeted_grab(
        &storage,
        client,
        REFUSED_HASH,
        GrabStatus::Failed,
        Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: movie,
        }),
    )
    .await;
    let keep = ReconcileConfig {
        remove_failed_from_client: false,
        ..config()
    };

    reconcile_items(
        &storage,
        &[item_on(client, REFUSED_HASH, QueueStateView::Completed)],
        &keep,
    )
    .await;

    qbit.verify().await;
}

#[tokio::test]
async fn a_completed_usenet_job_the_series_import_refused_leaves_with_its_completed_output() {
    // SABnzbd keeps a finished job's completed folder when its history row
    // goes, so the removal deletes it inside the complete directory.
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = TempDir::new().expect("complete dir");
    let job_file = downloads.path().join(
        "cider/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP/\
             Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.mkv",
    );
    std::fs::create_dir_all(job_file.parent().expect("job folder")).expect("job folder");
    std::fs::write(&job_file, b"refused").expect("job file");
    let sab = sabnzbd_mock_serving(
        sabnzbd_capture("queue-empty.json"),
        sabnzbd_capture("history-one-file.json"),
    )
    .await;
    let client = storage
        .download_clients()
        .create(&sabnzbd_client_row(&sab, downloads.path()))
        .await
        .expect("store the Usenet client")
        .id;
    let (series, _episode) = seed_series(&storage, 7).await;
    seed_targeted_grab(
        &storage,
        client,
        SAB_ONE_FILE_JOB,
        GrabStatus::Failed,
        Some(GrabTarget {
            kind: GrabTargetKind::Series,
            id: series,
        }),
    )
    .await;

    tick(&storage, STARTED_LONG_AGO).await;

    let delete = |list: &str| SabnzbdDelete {
        list: list.to_owned(),
        job: SAB_ONE_FILE_JOB.to_owned(),
        delete_files: true,
    };
    assert_eq!(
        (vec![delete("queue"), delete("history")], false),
        (sabnzbd_deletes(&sab).await, job_file.exists()),
        "the job leaves SABnzbd's history and its completed file the complete directory",
    );
    storage.close().await;
}

// A SABnzbd client whose complete directory maps to a tempdir holding `history-one-file.json`'s completed job file.
async fn sab_with_its_completed_job(storage: &Storage) -> (MockServer, i64, TempDir, PathBuf) {
    let downloads = TempDir::new().expect("complete dir");
    let job_file = downloads.path().join(
        "cider/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP/\
             Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.mkv",
    );
    std::fs::create_dir_all(job_file.parent().expect("job folder")).expect("job folder");
    std::fs::write(&job_file, b"job").expect("job file");
    let sab = sabnzbd_mock_serving(
        sabnzbd_capture("queue-empty.json"),
        sabnzbd_capture("history-one-file.json"),
    )
    .await;
    let client = storage
        .download_clients()
        .create(&sabnzbd_client_row(&sab, downloads.path()))
        .await
        .expect("store the Usenet client")
        .id;
    (sab, client, downloads, job_file)
}

#[tokio::test]
async fn a_completed_usenet_job_an_open_grab_waits_on_keeps_its_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (sab, client, _downloads, job_file) = sab_with_its_completed_job(&storage).await;
    let (series, _episode) = seed_series(&storage, 7).await;
    seed_targeted_grab(
        &storage,
        client,
        SAB_ONE_FILE_JOB,
        GrabStatus::Grabbed,
        Some(GrabTarget {
            kind: GrabTargetKind::Series,
            id: series,
        }),
    )
    .await;

    let removed = SearchService::new(&storage, AdapterCache::with_policy(EgressPolicy::new(true)))
        .remove_on_client(client, SAB_ONE_FILE_JOB, true)
        .await;

    assert_eq!(
        (true, true, 0),
        (
            removed.is_err(),
            job_file.exists(),
            sabnzbd_deletes(&sab).await.len()
        ),
        "a removal with files of a download an open grab still waits on is refused whole",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_completed_usenet_job_an_older_open_grab_waits_on_keeps_its_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (sab, client, _downloads, job_file) = sab_with_its_completed_job(&storage).await;
    let (series, _episode) = seed_series(&storage, 7).await;
    for status in [GrabStatus::Grabbed, GrabStatus::Failed] {
        seed_targeted_grab(
            &storage,
            client,
            SAB_ONE_FILE_JOB,
            status,
            Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series,
            }),
        )
        .await;
    }

    let removed = SearchService::new(&storage, AdapterCache::with_policy(EgressPolicy::new(true)))
        .remove_on_client(client, SAB_ONE_FILE_JOB, true)
        .await;

    assert_eq!(
        (true, true, 0),
        (
            removed.is_err(),
            job_file.exists(),
            sabnzbd_deletes(&sab).await.len()
        ),
        "an open grab behind a newer retired one still keeps the download's files",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_refused_usenet_job_whose_mapped_folder_is_a_library_root_keeps_its_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (sab, client, downloads, job_file) = sab_with_its_completed_job(&storage).await;
    let movie = seed_movie_rooted(&storage, downloads.path().to_str().expect("utf-8")).await;
    seed_targeted_grab(
        &storage,
        client,
        SAB_ONE_FILE_JOB,
        GrabStatus::Failed,
        Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: movie,
        }),
    )
    .await;

    tick(&storage, STARTED_LONG_AGO).await;

    assert_eq!(
        (true, 0),
        (job_file.exists(), sabnzbd_deletes(&sab).await.len()),
        "a mapped folder that is a library root deletes nothing and keeps the job listed",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_refused_usenet_job_whose_mapped_folder_lies_inside_cider_s_data_keeps_its_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = storage.data_dir().join("downloads");
    let job_file = downloads.join(
        "cider/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP/\
             Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.mkv",
    );
    std::fs::create_dir_all(job_file.parent().expect("job folder")).expect("job folder");
    std::fs::write(&job_file, b"job").expect("job file");
    let sab = sabnzbd_mock_serving(
        sabnzbd_capture("queue-empty.json"),
        sabnzbd_capture("history-one-file.json"),
    )
    .await;
    let client = storage
        .download_clients()
        .create(&sabnzbd_client_row(&sab, &downloads))
        .await
        .expect("store the Usenet client")
        .id;
    let movie = seed_movie(&storage).await;
    seed_targeted_grab(
        &storage,
        client,
        SAB_ONE_FILE_JOB,
        GrabStatus::Failed,
        Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: movie,
        }),
    )
    .await;

    tick(&storage, STARTED_LONG_AGO).await;

    assert_eq!(
        (true, 0),
        (job_file.exists(), sabnzbd_deletes(&sab).await.len()),
        "a mapped folder inside cider's data deletes nothing and keeps the job listed",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_retired_grab_read_failure_skips_the_sweep() {
    // Fail-closed: without the grab-history read the sweep cannot tell a
    // retired grab's batch from the operator's own download, so it removes
    // nothing this tick.
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = downloads_with_the_batch_file();
    let slskd = MockServer::builder().start().await;
    mount_batch(&slskd, 0).await;
    let client = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &slskd,
        Some(downloads.path()),
    )
    .await;
    seed_grab(&storage, client, BATCH, GrabStatus::Failed).await;
    let records = storage
        .download_clients()
        .list()
        .await
        .expect("download clients");
    cider_test_support::drop_table(&storage, "grab_history").await;
    let search = SearchService::new(&storage, AdapterCache::with_policy(EgressPolicy::new(true)));

    reconcile_queue(
        &storage,
        &search,
        &[item_on(client, BATCH, errored())],
        &[],
        &client_index(&records),
        &config(),
        long_running(Timestamp::now(), &MissingSince::default()),
    )
    .await;

    slskd.verify().await;
    assert!(
        downloads.path().join("Album/01.flac").exists(),
        "an unreadable grab history removes nothing",
    );
}

#[tokio::test]
async fn a_failed_sweep_removal_does_not_stop_the_sweep() {
    // Two errored batches of retired grabs on one client: slskd refuses the
    // first batch's record drop, and the second is still removed.
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = TempDir::new().expect("downloads dir");
    let slskd = MockServer::builder().start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [
                {"directory": "Album", "files": [
                    {"id": "f1", "filename": "Album\\01.flac", "state": "Completed, Errored",
                     "size": BATCH_FILE.len(), "bytesTransferred": BATCH_FILE.len()}
                ]},
                {"directory": "Other", "files": [
                    {"id": "g1", "filename": "Other\\01.flac", "state": "Completed, Errored",
                     "size": BATCH_FILE.len(), "bytesTransferred": BATCH_FILE.len()}
                ]}
            ]}
        ])))
        .mount(&slskd)
        .await;
    for id in ["f1", "g1"] {
        Mock::given(method("DELETE"))
            .and(path(format!("/api/v0/transfers/downloads/peer/{id}")))
            .and(query_param("remove", "false"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&slskd)
            .await;
    }
    Mock::given(method("DELETE"))
        .and(path("/api/v0/transfers/downloads/peer/f1"))
        .and(query_param("remove", "true"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&slskd)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v0/transfers/downloads/peer/g1"))
        .and(query_param("remove", "true"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&slskd)
        .await;
    let client = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &slskd,
        Some(downloads.path()),
    )
    .await;
    seed_grab(&storage, client, BATCH, GrabStatus::Failed).await;
    seed_grab(&storage, client, "slsk://peer/Other", GrabStatus::Failed).await;

    reconcile_items(
        &storage,
        &[
            item_on(client, BATCH, errored()),
            item_on(client, "slsk://peer/Other", errored()),
        ],
        &config(),
    )
    .await;

    slskd.verify().await;
}

// `history-one-file.json`'s completed one-file job.
const SAB_ONE_FILE_JOB: &str = "c56be3b3-99a4-4e63-8c5d-fe6737978b06";
