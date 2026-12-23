use std::path::PathBuf;
use std::sync::Arc;

use cider_core::{
    DownloadClientKind, GrabStatus, GrabTargetKind, MediaType, SoulseekMatch, TrackerKind,
};
use cider_download::{
    ClientEndpoint, CopyFault, DownloadClient, DownloadClientId, DownloadError, DownloadHandle,
    EnqueueRequest, FileSelection, FinishedOutput, NetworkSession, QueueItem, ReleaseUrl,
    ReleaseUrlKind, WantedFiles,
};
use cider_storage::test_util::{self, Placement, TestStorage, storage};
use cider_storage::{GrabTarget, GrabbedBy, Storage};
use jiff::Timestamp;
use wiremock::matchers::{body_string_contains, method, path, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::error::SearchServiceError;
use crate::fixtures::{
    INDEXER_KEY, NZB_BYTES, QBIT_HASH, SLSKD_BATCHES, TORRENT_BYTES, animals, answer_deletes,
    client_id_of_kind, create_indexer_of_kind, dialling_cache, folder_match, grab_the_nzb,
    grabbed_as, grabbed_on, nzb_naming, pack_torrent_bytes, qbit_add_mock, qbit_capturing_add_mock,
    sabnzbd_accepting, seed_album_two_tracks, usenet_indexer_serving_the_nzb, verified_at,
    with_qbit, with_sabnzbd, with_soulseek,
};
use crate::routing::{ClientRouter, RoutedClient, StoredClients};
use crate::service::fixtures::usenet_candidate;
use crate::service::{self, ReleaseView, SearchService, VerifyFor, release_view};

use super::{GrabRelease, MediaTarget, ReleaseOrigin};

const QBIT_ADD: &str = "/api/v2/torrents/add";
const BROKEN_NZB: &[u8] =
    b"<nzb><file subject=\"&quot;02 - Track 2.flac&quot;\"><segments></segments>";

#[test]
fn a_refused_copy_maps_to_unprocessable_without_naming_a_client() {
    let err = SearchServiceError::Download(DownloadError::CopyRefused {
        reason: super::NO_EPISODE_FILE.to_owned(),
        fault: cider_download::CopyFault::Release,
    });
    let cider: cider_common::error::CiderError = err.into();
    assert!(
        matches!(
            &cider,
            cider_common::error::CiderError::Unprocessable(msg)
                if msg == "the release's copy was refused: the release's file list names no episode the grab covers"
        ),
        "the push's own refusal reads as the copy's, not a client's: {cider:?}",
    );
}

#[tokio::test]
async fn grab_writes_history_row_and_returns_ack() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = qbit_add_mock().await;
    with_qbit(&storage, &server).await;

    let service = SearchService::new(&storage, dialling_cache());
    let ack = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                indexer: Some("primary".to_owned()),
            },
            Some(MediaTarget {
                hint: Some("movies".to_owned()),
            }),
            None,
            100,
        )
        .await
        .expect("grab");
    assert_eq!("grabbed", ack.status);
    assert_eq!(
        Some(QBIT_HASH.to_owned()),
        ack.external_id,
        "the ack carries the new torrent hash"
    );

    let history = storage.grab_history().list().await.expect("list");
    assert_eq!(1, history.len());
    assert_eq!("rid", history[0].release_id);
    assert_eq!(Some("movies".to_owned()), history[0].target);
    storage.close().await;
}

#[tokio::test]
async fn an_album_s_release_list_grab_is_the_operators_and_a_grab_naming_no_title_is_not() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let server = qbit_add_mock().await;
    with_qbit(&storage, &server).await;
    let service = SearchService::new(&storage, dialling_cache());
    let release = |release_id: &str| GrabRelease {
        release_id: release_id.to_owned(),
        title: "Pink Floyd - Animals".to_owned(),
        download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
        indexer: None,
    };

    service
        .grab_album(
            &release("picked"),
            album_id,
            ReleaseOrigin::AlbumSearch,
            100,
        )
        .await
        .expect("the album's release list grabs");
    service
        .grab(&release("raw"), None, None, 200)
        .await
        .expect("the raw grab");

    let mut chosen: Vec<(String, GrabbedBy)> = storage
        .grab_history()
        .list()
        .await
        .expect("the grabs read")
        .into_iter()
        .map(|grab| (grab.release_id, grab.by))
        .collect();
    chosen.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(
        vec![
            (
                "picked".to_owned(),
                GrabbedBy::Operator { episode_id: None },
            ),
            ("raw".to_owned(), GrabbedBy::Cider),
        ],
        chosen,
        "only a grab made for a title's release list is recorded as picked by hand",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_grab_hands_its_release_over_while_registering_it() {
    // An import loop snapshotting the queue while the client holds the
    // release but the grab row is not written yet defers its tick
    // (`try_settled_grabs` is `None`) rather than claiming the download
    // with no row to link it by.
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = qbit_add_mock().await;
    let probe = storage.clone();
    let settled_at_push = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = std::sync::Arc::clone(&settled_at_push);
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(move |_req: &Request| {
            observed
                .lock()
                .expect("probe lock")
                .push(probe.try_settled_grabs().is_some());
            ResponseTemplate::new(200).set_body_string("Ok.")
        })
        .with_priority(1)
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;

    SearchService::new(&storage, dialling_cache())
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect("grab");

    assert_eq!(
        (vec![false], true),
        (
            settled_at_push.lock().expect("probe lock").clone(),
            storage.try_settled_grabs().is_some(),
        ),
        "the push lands mid-registration, and the registration ends with the grab",
    );
    storage.close().await;
}

// A download client the connect-time guard refuses is the operator's
// configuration, not an unreachable upstream: the grab fails with the same
// typed `EgressBlocked` a pre-dial refusal gets, so it answers 400 and the
// acquisition loops exempt it from the backoff.
#[tokio::test]
async fn a_grab_the_connect_time_guard_refuses_is_egress_blocked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    Mock::given(path_regex("^/api/v2/"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "http://169.254.169.254/latest/meta-data"),
        )
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;

    let err = SearchService::new(&storage, dialling_cache())
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect_err("the redirect to the metadata address is refused");

    assert!(
        matches!(&err, SearchServiceError::EgressBlocked(reason) if reason.contains("link-local")),
        "a connect-time refusal is typed as the operator's egress block: {err:?}",
    );
    storage.close().await;
}

// The qBittorrent mock requires exactly one `filePrio` and one `resume`.
async fn grab_the_discography_pack(storage: &Storage, album_id: i64) -> String {
    grab_pack(
        storage,
        album_id,
        &[
            (&["Animals", "01 - Track 1.flac"], 10),
            (&["Animals", "02 - Track 2.flac"], 10),
            (&["Meddle", "01 - Echoes.flac"], 10),
        ],
    )
    .await
}

async fn grab_pack(storage: &Storage, album_id: i64, files: &[(&[&str], u64)]) -> String {
    let server = qbit_add_mock().await;
    let listing: Vec<serde_json::Value> = files
        .iter()
        .map(|(parts, _)| serde_json::json!({ "name": format!("Discography/{}", parts.join("/")) }))
        .collect();
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(listing))
        .mount(&server)
        .await;
    let prio_body = std::sync::Arc::new(std::sync::Mutex::new(Option::<String>::None));
    let capture = std::sync::Arc::clone(&prio_body);
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/filePrio"))
        .and(body_string_contains("hash="))
        .respond_with(move |req: &Request| {
            *capture.lock().expect("lock") = Some(String::from_utf8_lossy(&req.body).into_owned());
            ResponseTemplate::new(200)
        })
        .expect(1)
        .mount(&server)
        .await;
    // The pack path resumes the paused torrent after setting priorities.
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/start"))
        .and(body_string_contains("hashes="))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    with_qbit(storage, &server).await;

    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/pack.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            pack_torrent_bytes("Discography", files),
            "application/x-bittorrent",
        ))
        .mount(&tracker)
        .await;
    let download_url = format!("{}/dl/pack.torrent", tracker.uri());

    let ack = SearchService::new(storage, dialling_cache())
        .grab_album(
            &GrabRelease {
                release_id: "packid".to_owned(),
                title: "Pink Floyd Discography".to_owned(),
                download_url,
                indexer: None,
            },
            album_id,
            ReleaseOrigin::PackFallback,
            100,
        )
        .await
        .expect("pack grab");
    assert_eq!(
        "grabbed", ack.status,
        "the pack grab is recorded as grabbed"
    );
    let body = prio_body.lock().expect("lock").clone();
    body.expect("filePrio must be called for a pack grab")
}

#[tokio::test]
async fn manual_album_grab_of_a_pack_restricts_to_the_wanted_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;

    let body = grab_the_discography_pack(&storage, album_id).await;

    // filePrio fired with the "Meddle" file's index (2) set to skip (priority 0).
    assert!(body.contains("priority=0"), "body: {body}");
    assert!(
        body.contains("id=2"),
        "the unwanted sibling-album file (index 2) is deprioritized; body: {body}",
    );
    storage.close().await;
}

// The pack's album folder holds the standard edition; the album's extra
// track, optional because the standard edition lacks it, is not looked for.
#[tokio::test]
async fn a_pack_grab_selects_the_standard_edition_of_an_album_whose_extra_track_is_optional() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let bonus = storage
        .tracks()
        .create(&cider_storage::NewTrack {
            album_id,
            mb_id: None,
            disc_number: 1,
            track_number: 3,
            title: "Bonus".to_owned(),
            duration_ms: Some(200_000),
        })
        .await
        .expect("bonus track")
        .id;
    storage
        .tracks()
        .mark_edition_extras(
            album_id,
            &[bonus],
            Timestamp::from_second(50).expect("timestamp"),
        )
        .await
        .expect("the bonus track is marked optional");

    let body = grab_the_discography_pack(&storage, album_id).await;

    assert!(
        body.contains("id=2") && body.contains("priority=0"),
        "the album's two-track folder is selected and the sibling album skipped; body: {body}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_pack_grab_of_a_flat_discography_downloads_only_the_albums_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;

    let body = grab_pack(
        &storage,
        album_id,
        &[
            (&["Meddle - 01 - Echoes.flac"], 10),
            (&["Animals - 01 - Track 1.flac"], 10),
            (&["Animals - 02 - Track 2.flac"], 10),
        ],
    )
    .await;

    assert_eq!(format!("hash={QBIT_HASH}&id=0&priority=0"), body);
    storage.close().await;
}

#[tokio::test]
async fn a_pack_grab_leaves_an_extra_track_of_the_albums_folder_undownloaded() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;

    let body = grab_pack(
        &storage,
        album_id,
        &[
            (&["Animals", "01 - Track 1.flac"], 10),
            (&["Animals", "02 - Track 2.flac"], 10),
            (&["Animals", "03 - Bonus Beat.flac"], 10),
            (&["Meddle", "01 - Echoes.flac"], 10),
        ],
    )
    .await;

    assert_eq!(
        format!("hash={QBIT_HASH}&id=2%7C3&priority=0"),
        body,
        "the folder's extra track (2) and the sibling album (3) are skipped",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_torrent_item_push_downloads_only_the_track_s_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_2 = second_track(&storage, album_id).await;
    let torrent = item_torrent(
        &storage,
        "Compilation",
        &[
            (&["01 - Another Song.flac"], 10),
            (&["02 - Track 2.flac"], 10),
            (&["03 - Track 22 Remix.flac"], 10),
            (&["cover.jpg"], 1),
        ],
    )
    .await;

    push_item(&storage, &torrent.download_url, album_id, track_2)
        .await
        .expect("the item push is grabbed");

    assert_eq!(
        vec![format!("hash={QBIT_HASH}&id=0%7C2%7C3&priority=0")],
        torrent
            .prio
            .lock()
            .expect("the file selection capture is not poisoned")
            .clone(),
        "every file but the track's own is skipped, the artwork included",
    );
    storage.close().await;
}

// Only the search judges whether the retag writes the file's format; an
// item push downloads the file its track names.
#[tokio::test]
async fn a_torrent_item_push_downloads_a_track_file_its_retag_cannot_write() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_2 = second_track(&storage, album_id).await;
    let torrent = item_torrent(
        &storage,
        "Compilation",
        &[
            (&["01 - Another Song.flac"], 10),
            (&["02 - Track 2.ogg"], 10),
        ],
    )
    .await;

    push_item(&storage, &torrent.download_url, album_id, track_2)
        .await
        .expect("the item push is grabbed");

    assert_eq!(
        vec![format!("hash={QBIT_HASH}&id=0&priority=0")],
        torrent
            .prio
            .lock()
            .expect("the file selection capture is not poisoned")
            .clone(),
        "the Ogg file the track names is the one left to download",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_torrent_item_push_with_no_file_list_is_refused_not_downloaded_whole() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_2 = second_track(&storage, album_id).await;
    let qbit = qbit_add_mock().await;
    with_qbit(&storage, &qbit).await;

    let pushed = push_item(
        &storage,
        "magnet:?xt=urn:btih:deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
        album_id,
        track_2,
    )
    .await;

    assert_refused_unrecorded(super::NO_FILE_LIST, &storage, &qbit, &pushed).await;
    storage.close().await;
}

#[tokio::test]
async fn a_torrent_item_push_whose_file_list_lacks_the_track_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_2 = second_track(&storage, album_id).await;
    let torrent = item_torrent(&storage, "Compilation", &[(&["01 - Other.flac"], 10)]).await;

    let pushed = push_item(&storage, &torrent.download_url, album_id, track_2).await;

    assert_refused_unrecorded(super::NO_TRACK_FILE, &storage, &torrent.qbit, &pushed).await;
    storage.close().await;
}

#[tokio::test]
async fn an_item_push_records_a_file_relative_to_the_download_s_content_path() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_2 = second_track(&storage, album_id).await;
    let torrent = item_torrent(
        &storage,
        "Compilation",
        &[
            (&["CD1", "01 - Other.flac"], 10),
            (&["CD1", "02 - Track 2.flac"], 10),
        ],
    )
    .await;

    let grab = push_item(&storage, &torrent.download_url, album_id, track_2)
        .await
        .expect("the item push is grabbed");
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "hash": QBIT_HASH, "name": "Compilation", "category": "cider",
                "progress": 1.0_f32, "state": "uploading", "size": 20_u64,
                "downloaded": 20_u64, "dlspeed": 0_u64, "eta": 0_i64,
                "save_path": "/dl", "content_path": "/dl/Compilation"
            }])),
        )
        .with_priority(1)
        .mount(&torrent.qbit)
        .await;
    let client = ClientRouter::route(
        &StoredClients::new(storage.clone(), dialling_cache()),
        &ReleaseUrl::Magnet(
            "magnet:?xt=urn:btih:deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_owned(),
        ),
    )
    .await
    .expect("the qBittorrent client routes")
    .client;
    let queued = client.queue().await.expect("qBittorrent's queue reads");
    let file = storage
        .grab_tracks()
        .for_grab(grab.id)
        .await
        .expect("the grab's coverage reads")
        .into_iter()
        .map(|row| row.file)
        .collect::<Vec<_>>();

    assert_eq!(
        vec![PathBuf::from("/dl/Compilation/CD1/02 - Track 2.flac")],
        queued
            .iter()
            .flat_map(|item| file.iter().map(|file| item.content_path.join(file)))
            .collect::<Vec<_>>(),
        "qBittorrent's content path joined with the recorded file is the selected file",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_single_file_torrent_item_push_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_2 = second_track(&storage, album_id).await;
    let qbit = qbit_add_mock().await;
    with_qbit(&storage, &qbit).await;
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/single.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            b"d4:infod6:lengthi10e4:name17:02 - Track 2.flacee".to_vec(),
            "application/x-bittorrent",
        ))
        .mount(&tracker)
        .await;

    // qBittorrent's content path of a single-file torrent is the file itself.
    let pushed = push_item(
        &storage,
        &format!("{}/dl/single.torrent", tracker.uri()),
        album_id,
        track_2,
    )
    .await;

    assert_refused_unrecorded(super::NO_TRACK_FILE, &storage, &qbit, &pushed).await;
    storage.close().await;
}

#[tokio::test]
async fn an_item_push_records_its_coverage_before_the_grab_is_released() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_2 = second_track(&storage, album_id).await;
    let torrent = item_torrent(&storage, "Compilation", &[(&["02 - Track 2.flac"], 10)]).await;
    let router = StoredClients::new(storage.clone(), dialling_cache());
    let service = SearchService::new(&storage, dialling_cache());

    let pushed = service
        .push_release(
            super::PushRequest {
                release: &item_release(&torrent.download_url),
                fetch_by_label: false,
                target: super::PushTarget::TrackItem {
                    album_id,
                    track_id: track_2,
                },
                by: GrabbedBy::Cider,
                hint: None,
                nzb: None,
            },
            &router,
            100,
        )
        .await
        .expect("the item push is grabbed");
    let while_registered = (
        storage.try_settled_grabs().is_none(),
        storage
            .grab_tracks()
            .for_grab(pushed.grab.id)
            .await
            .expect("the grab's coverage reads")
            .len(),
    );
    drop(pushed);

    assert_eq!(
        ((true, 1), true),
        (while_registered, storage.try_settled_grabs().is_some()),
        "the coverage row is there while the grab is still registering",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_item_push_records_the_file_it_selected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_2 = second_track(&storage, album_id).await;
    let server = item_slskd(
        &storage,
        r"Music\Comp\CD2",
        &["04 - Other.flac", "05 - Track 2.flac"],
    )
    .await;
    let link = item_link(&storage, r"Music\Comp\CD2\05 - Track 2.flac").await;

    let grab = push_item(&storage, &link, album_id, track_2)
        .await
        .expect("the item push is grabbed");

    assert_eq!(
        (
            Some(format!(
                "slsk://peer/{}",
                cider_common::path::encode_path_segment(r"Music\Comp")
            )),
            vec![cider_storage::GrabTrack {
                track_id: Some(track_2),
                file: "Disc 2/05 - Track 2.flac".to_owned(),
            }],
            vec![
                serde_json::json!([{"filename": r"Music\Comp\CD2\05 - Track 2.flac", "size": 100}])
            ],
        ),
        (
            grab.external_id.clone(),
            storage
                .grab_tracks()
                .for_grab(grab.id)
                .await
                .expect("the grab's coverage reads"),
            request_bodies(&server, SLSKD_BATCHES)
                .await
                .iter()
                .map(|body| body["files"].clone())
                .collect::<Vec<_>>(),
        ),
        "the grab is the album folder's batch queueing only the named file, recorded in the batch's disc folder",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_file_url_splits_into_its_folder_and_file_on_a_backslashed_path() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_2 = second_track(&storage, album_id).await;
    let server = item_slskd(&storage, r"@@abc\Music\Comp", &["05 - Track 2.flac"]).await;
    let link = item_link(&storage, r"@@abc\Music\Comp\05 - Track 2.flac").await;

    push_item(&storage, &link, album_id, track_2)
        .await
        .expect("the item push is grabbed");

    assert_eq!(
        (
            vec![serde_json::json!({"directory": r"@@abc\Music\Comp"})],
            vec![
                serde_json::json!([{"filename": r"@@abc\Music\Comp\05 - Track 2.flac", "size": 100}])
            ],
        ),
        (
            request_bodies(&server, "/api/v0/users/peer/directory").await,
            request_bodies(&server, SLSKD_BATCHES)
                .await
                .iter()
                .map(|body| body["files"].clone())
                .collect::<Vec<_>>(),
        ),
        "the folder before the last backslash is listed and the name after it queued",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_soulseek_item_push_of_a_link_naming_no_file_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_2 = second_track(&storage, album_id).await;
    let server = item_slskd(&storage, r"Music\Comp", &["05 - Track 2.flac"]).await;
    let link = item_link(&storage, r"Music\Comp\").await;

    let pushed = push_item(&storage, &link, album_id, track_2).await;

    assert_refused_unrecorded(super::NO_PEER_FILE, &storage, &server, &pushed).await;
    storage.close().await;
}

#[tokio::test]
async fn a_track_item_push_naming_a_track_of_another_album_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let artist_id = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("the album reads")
        .expect("the seeded album exists")
        .artist_id;
    let other = storage
        .albums()
        .create(&cider_storage::NewAlbum {
            artist_id,
            mb_id: None,
            title: "Meddle".to_owned(),
            release_type: cider_core::ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("the other album is created");
    let foreign = storage
        .tracks()
        .create(&cider_storage::NewTrack {
            album_id: other.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Track 2".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("the other album's track is created")
        .id;
    let torrent = item_torrent(&storage, "Compilation", &[(&["02 - Track 2.flac"], 10)]).await;

    let pushed = push_item(&storage, &torrent.download_url, album_id, foreign).await;

    assert_refused_unrecorded(super::NOT_ON_THE_ALBUM, &storage, &torrent.qbit, &pushed).await;
    storage.close().await;
}

#[tokio::test]
async fn an_episode_pack_push_downloads_only_the_covered_episodes_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2, 3]).await;
    let torrent = item_torrent(
        &storage,
        "Show.S03.1080p.WEB-DL",
        &[
            (&["Show.S03E01.1080p.WEB-DL.mkv"], 10),
            (&["Show.S03E02.1080p.WEB-DL.mkv"], 10),
            (&["Show.S03E02.1080p.WEB-DL.en.srt"], 1),
            (&["Show.S03E03E04.1080p.WEB-DL.mkv"], 10),
            (&["Show.S03.1080p.WEB-DL.nfo"], 1),
        ],
    )
    .await;

    let grab = push_episode_pack(
        &storage,
        &torrent.download_url,
        series_id,
        vec![episodes[1], episodes[2]],
    )
    .await
    .expect("the pack is grabbed");

    assert_eq!(
        (
            vec![format!("hash={QBIT_HASH}&id=0%7C4&priority=0")],
            Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            }),
        ),
        (
            torrent
                .prio
                .lock()
                .expect("the file selection capture is not poisoned")
                .clone(),
            grab.media_target,
        ),
        "the files naming a covered episode download, a subtitle and a two-episode file included; the held episode's file and the pack's own sidecar are skipped",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_push_keeping_every_media_file_downloads_whole() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
    let torrent = item_torrent(
        &storage,
        "Show.S03E02.1080p.WEB-DL",
        &[
            (&["show.s03e02.1080p.mkv"], 10),
            (&["show.s03e02.1080p.en.srt"], 1),
            (&["Show.S03E02.1080p.WEB-DL.nfo"], 1),
        ],
    )
    .await;

    let grab = push_episode_pack(
        &storage,
        &torrent.download_url,
        series_id,
        vec![episodes[1]],
    )
    .await
    .expect("the episode is grabbed");

    assert_pushed_whole(&torrent.qbit, &grab).await;
    storage.close().await;
}

#[tokio::test]
async fn a_pack_from_a_magnet_downloads_whole() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
    let qbit = qbit_add_mock().await;
    with_qbit(&storage, &qbit).await;

    let grab = push_episode_pack(
        &storage,
        "magnet:?xt=urn:btih:deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
        series_id,
        episodes,
    )
    .await
    .expect("a magnet pack is grabbed");

    assert_pushed_whole(&qbit, &grab).await;
    storage.close().await;
}

#[tokio::test]
async fn a_pack_whose_torrent_does_not_decode_downloads_whole() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
    let qbit = qbit_add_mock().await;
    with_qbit(&storage, &qbit).await;
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/pack.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            b"d8:announce4:test4:infod4:name4:packee".to_vec(),
            "application/x-bittorrent",
        ))
        .mount(&tracker)
        .await;

    let grab = push_episode_pack(
        &storage,
        &format!("{}/dl/pack.torrent", tracker.uri()),
        series_id,
        episodes,
    )
    .await
    .expect("a pack whose file list cannot be read is grabbed");

    assert_pushed_whole(&qbit, &grab).await;
    storage.close().await;
}

#[tokio::test]
async fn a_pack_whose_file_selection_fails_is_removed_with_its_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
    let qbit = qbit_add_mock().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "name": "Show.S03.1080p.WEB-DL/Show.S03E01.1080p.WEB-DL.mkv" },
            { "name": "Show.S03.1080p.WEB-DL/Show.S03E02.1080p.WEB-DL.mkv" },
        ])))
        .mount(&qbit)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/filePrio"))
        .and(body_string_contains("hash="))
        .respond_with(ResponseTemplate::new(500))
        .mount(&qbit)
        .await;
    answer_deletes(&qbit).await;
    with_qbit(&storage, &qbit).await;
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/pack.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            pack_torrent_bytes(
                "Show.S03.1080p.WEB-DL",
                &[
                    (&["Show.S03E01.1080p.WEB-DL.mkv"], 10),
                    (&["Show.S03E02.1080p.WEB-DL.mkv"], 10),
                ],
            ),
            "application/x-bittorrent",
        ))
        .mount(&tracker)
        .await;

    let pushed = push_episode_pack(
        &storage,
        &format!("{}/dl/pack.torrent", tracker.uri()),
        series_id,
        vec![episodes[1]],
    )
    .await;

    let deletes: Vec<String> = qbit
        .received_requests()
        .await
        .expect("the mock server records requests")
        .iter()
        .filter(|request| request.url.path() == "/api/v2/torrents/delete")
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();
    assert_eq!(
        (
            true,
            vec![format!("hashes={QBIT_HASH}&deleteFiles=true")],
            0,
            true,
        ),
        (
            pushed.is_err(),
            deletes,
            storage
                .grab_history()
                .list()
                .await
                .expect("the grab history reads")
                .len(),
            storage.try_settled_grabs().is_some(),
        ),
        "a pack whose file selection fails is removed with its files, records no grab and releases its registration: {pushed:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_pack_pushed_as_a_magnet_already_in_qbittorrent_leaves_that_torrent_alone() {
    // A push that set priorities would remove the listed torrent when
    // qBittorrent refused them, and restrict it when it took them.
    for file_prio_status in [409, 200] {
        assert_listed_magnet_left_alone(file_prio_status).await;
    }
}

async fn assert_listed_magnet_left_alone(file_prio_status: u16) {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let qbit = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([{
            "hash": QBIT_HASH, "name": "Listed", "category": "cider",
            "progress": 0.0_f32, "state": "downloading", "size": 1000_u64,
            "downloaded": 0_u64, "dlspeed": 0_u64, "eta": -1_i64, "save_path": "/dl", "content_path": "/dl/Listed"
        }])))
        .mount(&qbit)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "name": "Discography/Animals/01 - Track 1.flac" },
            { "name": "Discography/Meddle/01 - Echoes.flac" },
        ])))
        .mount(&qbit)
        .await;
    for (endpoint, field, status) in [
        ("/api/v2/torrents/filePrio", "hash=", file_prio_status),
        ("/api/v2/torrents/start", "hashes=", 200),
    ] {
        Mock::given(method("POST"))
            .and(path(endpoint))
            .and(body_string_contains(field))
            .respond_with(ResponseTemplate::new(status))
            .mount(&qbit)
            .await;
    }
    answer_deletes(&qbit).await;
    with_qbit(&storage, &qbit).await;
    let router = StoredClients::new(storage.clone(), dialling_cache());

    let pushed = SearchService::new(&storage, dialling_cache())
        .push_release(
            super::PushRequest {
                release: &GrabRelease {
                    release_id: "packid".to_owned(),
                    title: "Pink Floyd Discography".to_owned(),
                    download_url: format!("magnet:?xt=urn:btih:{QBIT_HASH}"),
                    indexer: None,
                },
                fetch_by_label: false,
                target: super::PushTarget::Title {
                    link: GrabTarget {
                        kind: GrabTargetKind::Album,
                        id: album_id,
                    },
                    pack: FileSelection::Only(WantedFiles::one(
                        "Animals/01 - Track 1.flac".to_owned(),
                    )),
                },
                by: GrabbedBy::Cider,
                hint: None,
                nzb: None,
            },
            &router,
            100,
        )
        .await
        .map(|pushed| pushed.grab.external_id);

    let calls: Vec<String> = qbit
        .received_requests()
        .await
        .expect("the mock server records requests")
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .map(|request| request.url.path().to_owned())
        .collect();
    assert_eq!(
        (true, Vec::<String>::new(), 0, true),
        (
            matches!(
                &pushed,
                Err(super::PushError::Push(SearchServiceError::Download(
                    DownloadError::CopyRefused {
                        fault: CopyFault::Release,
                        ..
                    }
                )))
            ),
            calls,
            storage
                .grab_history()
                .list()
                .await
                .expect("the grab history reads")
                .len(),
            storage.try_settled_grabs().is_some(),
        ),
        "with priorities answered {file_prio_status}, the copy is refused, the listed torrent \
             neither restricted nor removed, no grab recorded and the registration released: \
             {pushed:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_push_choosing_files_adds_its_torrent_stopped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_2 = second_track(&storage, album_id).await;
    let torrent = item_torrent(
        &storage,
        "Compilation",
        &[
            (&["01 - Another Song.flac"], 10),
            (&["02 - Track 2.flac"], 10),
        ],
    )
    .await;

    push_item(&storage, &torrent.download_url, album_id, track_2)
        .await
        .expect("the item push is grabbed");

    assert_eq!(
        vec![Some("true".to_owned())],
        added_stopped(&torrent.qbit).await
    );
    storage.close().await;
}

#[tokio::test]
async fn a_whole_push_adds_its_torrent_started() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
    let qbit = qbit_add_mock().await;
    with_qbit(&storage, &qbit).await;

    push_episode_pack(
        &storage,
        &format!("magnet:?xt=urn:btih:{QBIT_HASH}"),
        series_id,
        episodes,
    )
    .await
    .expect("a magnet pack is grabbed");

    assert_eq!(vec![Some("false".to_owned())], added_stopped(&qbit).await);
    storage.close().await;
}

async fn added_stopped(qbit: &MockServer) -> Vec<Option<String>> {
    qbit.received_requests()
        .await
        .expect("the mock server records requests")
        .iter()
        .filter(|request| request.url.path() == QBIT_ADD)
        .map(|request| {
            String::from_utf8_lossy(&request.body)
                .split_once("name=\"stopped\"\r\n\r\n")
                .and_then(|(_, rest)| rest.split_once("\r\n"))
                .map(|(value, _)| value.to_owned())
        })
        .collect()
}

#[tokio::test]
async fn a_download_whose_file_selection_fails_is_removed_through_remove_from_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let client = Arc::new(RefusesTheSelection::default());

    let pushed = SearchService::new(&storage, dialling_cache())
        .push_release(
            super::PushRequest {
                release: &GrabRelease {
                    release_id: "packid".to_owned(),
                    title: "Pink Floyd Discography".to_owned(),
                    download_url: format!("magnet:?xt=urn:btih:{QBIT_HASH}"),
                    indexer: None,
                },
                fetch_by_label: false,
                target: super::PushTarget::Title {
                    link: GrabTarget {
                        kind: GrabTargetKind::Album,
                        id: album_id,
                    },
                    pack: FileSelection::Only(WantedFiles::one(
                        "Animals/01 - Track 1.flac".to_owned(),
                    )),
                },
                by: GrabbedBy::Cider,
                hint: None,
                nzb: None,
            },
            &OneClient(Arc::<RefusesTheSelection>::clone(&client)),
            100,
        )
        .await
        .map(|pushed| pushed.grab.id);

    assert!(
        matches!(
            pushed,
            Err(super::PushError::Push(SearchServiceError::Download(
                DownloadError::CopyRefused {
                    fault: CopyFault::Release,
                    ..
                }
            )))
        ),
        "the push answers the selection's own failure: {pushed:?}",
    );
    assert_eq!(
        (
            vec![
                "finished_output".to_owned(),
                format!("remove {QBIT_HASH} with files"),
            ],
            0,
        ),
        (
            client.calls(),
            storage
                .grab_history()
                .list()
                .await
                .expect("the grab history reads")
                .len(),
        ),
        "the added download is removed the way every removal with files is, its finished output asked first",
    );
    storage.close().await;
}

#[derive(Default)]
struct RefusesTheSelection {
    calls: std::sync::Mutex<Vec<String>>,
}

impl RefusesTheSelection {
    fn log(&self, call: String) {
        self.calls.lock().expect("the call log").push(call);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("the call log").clone()
    }
}

#[async_trait::async_trait]
impl DownloadClient for RefusesTheSelection {
    fn id(&self) -> DownloadClientId {
        DownloadClientId::new(1)
    }

    fn name(&self) -> &'static str {
        "refuses-the-selection"
    }

    fn endpoint(&self) -> ClientEndpoint {
        ClientEndpoint::stored(DownloadClientKind::Qbittorrent, "http://qbit.test:8080/")
    }

    async fn enqueue(&self, _request: EnqueueRequest) -> Result<DownloadHandle, DownloadError> {
        Err(DownloadError::SelectionRefused {
            handle: DownloadHandle {
                client_id: self.id(),
                external_id: QBIT_HASH.to_owned(),
            },
            source: Box::new(DownloadError::CopyRefused {
                reason: "no file matched".to_owned(),
                fault: CopyFault::Release,
            }),
        })
    }

    async fn queue(&self) -> Result<Vec<QueueItem>, DownloadError> {
        Ok(Vec::new())
    }

    async fn pause(&self, _handle: &DownloadHandle) -> Result<(), DownloadError> {
        Ok(())
    }

    async fn resume(&self, _handle: &DownloadHandle) -> Result<(), DownloadError> {
        Ok(())
    }

    async fn remove(
        &self,
        handle: &DownloadHandle,
        delete_files: bool,
    ) -> Result<(), DownloadError> {
        let files = if delete_files { "with" } else { "without" };
        self.log(format!("remove {} {files} files", handle.external_id));
        Ok(())
    }

    async fn finished_output(
        &self,
        _handle: &DownloadHandle,
    ) -> Result<Option<FinishedOutput>, DownloadError> {
        self.log("finished_output".to_owned());
        Ok(None)
    }

    async fn health(&self) -> Result<(), DownloadError> {
        Ok(())
    }

    async fn default_save_path(&self) -> Result<PathBuf, DownloadError> {
        Ok(PathBuf::from("/downloads"))
    }

    fn network_session(&self) -> Option<&dyn NetworkSession> {
        None
    }
}

struct OneClient(Arc<dyn DownloadClient>);

#[async_trait::async_trait]
impl ClientRouter for OneClient {
    async fn route(&self, _release_url: &ReleaseUrl) -> Result<RoutedClient, SearchServiceError> {
        Ok(RoutedClient {
            id: 1,
            client: Arc::clone(&self.0),
        })
    }

    async fn accepts_any(&self, _kind: ReleaseUrlKind) -> Result<bool, SearchServiceError> {
        Ok(true)
    }
}

// Its NZB's one file quotes no name, so the post lists nothing to choose
// from and is judged by its name.
#[tokio::test]
async fn a_usenet_series_pack_naming_no_file_downloads_whole() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
    let sabnzbd = sabnzbd_accepting("SABnzbd_nzo_1", 1).await;
    with_sabnzbd(&storage, &sabnzbd).await;
    let indexer = usenet_indexer_serving_the_nzb(&storage).await;
    let router = StoredClients::new(storage.clone(), dialling_cache());

    let pushed = SearchService::new(&storage, dialling_cache())
        .push_release(
            super::PushRequest {
                release: &GrabRelease {
                    release_id: "packid".to_owned(),
                    title: "Show.S03.1080p.WEB-DL".to_owned(),
                    download_url: format!("{}/getnzb/1.nzb?apikey={INDEXER_KEY}", indexer.uri()),
                    indexer: Some("usenet".to_owned()),
                },
                fetch_by_label: true,
                target: super::PushTarget::EpisodePack {
                    series_id,
                    episode_ids: episodes,
                },
                by: GrabbedBy::Cider,
                hint: None,
                nzb: None,
            },
            &router,
            100,
        )
        .await
        .map(|pushed| pushed.grab.status);

    assert!(
        matches!(pushed, Ok(GrabStatus::Grabbed)),
        "the Usenet pack is grabbed whole: {pushed:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_usenet_item_push_uploads_the_nzb_trimmed_to_the_track_s_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_id = second_track(&storage, album_id).await;
    let body = nzb_naming(&[
        "01 - Track 1.flac",
        "02 - Track 2.flac",
        "Animals.nfo",
        "Animals.par2",
        "Animals.sfv",
    ]);

    let (pushed, uploads) = push_usenet(
        &storage,
        "Pink Floyd - Animals [FLAC]",
        body,
        super::PushTarget::TrackItem { album_id, track_id },
        None,
        1,
    )
    .await;

    assert_eq!(
        (true, vec![(true, false, false, false, false)]),
        (
            pushed.is_ok(),
            uploads
                .iter()
                .map(|upload| (
                    holds(upload, "02 - Track 2.flac"),
                    holds(upload, "01 - Track 1.flac"),
                    holds(upload, "Animals.nfo"),
                    holds(upload, ".par2"),
                    holds(upload, ".sfv"),
                ))
                .collect::<Vec<_>>(),
        ),
        "SABnzbd receives the NZB holding the track's file alone: {pushed:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_archived_usenet_item_push_is_refused_not_downloaded_whole() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_id = second_track(&storage, album_id).await;

    let (pushed, uploads) = push_usenet(
        &storage,
        "Pink Floyd - Animals [FLAC]",
        nzb_naming(&["animals.part01.rar", "animals.part02.rar"]),
        super::PushTarget::TrackItem { album_id, track_id },
        None,
        0,
    )
    .await;

    assert!(
        matches!(&pushed, Err(super::PushError::Push(SearchServiceError::Invalid(reason))) if reason == super::NO_FILE_LIST)
            && uploads.is_empty(),
        "an archived post lists no file of the track, so it is refused: {pushed:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_usenet_series_pack_naming_its_episodes_uploads_only_the_covered_episodes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2, 3]).await;
    let body = nzb_naming(&[
        "Show.S03E01.1080p.WEB-DL.mkv",
        "Show.S03E02.1080p.WEB-DL.mkv",
        "Show.S03E03.1080p.WEB-DL.mkv",
        "Show.S03.1080p.WEB-DL.par2",
    ]);

    let (pushed, uploads) = push_usenet(
        &storage,
        "Show.S03.1080p.WEB-DL",
        body,
        super::PushTarget::EpisodePack {
            series_id,
            episode_ids: vec![episodes[1]],
        },
        None,
        1,
    )
    .await;

    assert_eq!(
        (true, vec![(true, false, false, false)]),
        (
            pushed.is_ok(),
            uploads
                .iter()
                .map(|upload| (
                    holds(upload, "S03E02"),
                    holds(upload, "S03E01"),
                    holds(upload, "S03E03"),
                    holds(upload, ".par2"),
                ))
                .collect::<Vec<_>>(),
        ),
        "SABnzbd receives the covered episode's file alone: {pushed:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_usenet_series_pack_naming_no_covered_episode_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2, 3]).await;

    let (pushed, uploads) = push_usenet(
        &storage,
        "Show.S03.1080p.WEB-DL",
        nzb_naming(&[
            "Show.S03E01.1080p.WEB-DL.mkv",
            "Show.S03E03.1080p.WEB-DL.mkv",
        ]),
        super::PushTarget::EpisodePack {
            series_id,
            episode_ids: vec![episodes[1]],
        },
        None,
        0,
    )
    .await;

    assert!(
        matches!(
            &pushed,
            Err(super::PushError::Push(SearchServiceError::Download(
                cider_download::DownloadError::CopyRefused {
                    fault: CopyFault::Release,
                    ..
                }
            )))
        ) && uploads.is_empty(),
        "a post naming other episodes only is refused as the copy's fault: {pushed:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_single_episode_nzb_naming_its_file_uploads_verbatim() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
    let body = nzb_naming(&[
        "show.s03e02.1080p.mkv",
        "Show.S03E02.1080p.WEB-DL.nfo",
        "Show.S03E02.1080p.WEB-DL.par2",
        "Show.S03E02.1080p.WEB-DL.sfv",
    ]);

    let (pushed, uploads) = push_usenet(
        &storage,
        "Show.S03E02.1080p.WEB-DL-GRP",
        body.clone(),
        super::PushTarget::EpisodePack {
            series_id,
            episode_ids: vec![episodes[1]],
        },
        None,
        1,
    )
    .await;

    assert_eq!(
        (true, vec![true]),
        (
            pushed.is_ok(),
            uploads
                .iter()
                .map(|upload| holds_bytes(upload, &body))
                .collect::<Vec<_>>(),
        ),
        "the one episode's file is every video file, so the NZB goes as fetched, par2 \
             included: {pushed:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_usenet_series_pack_whose_media_are_all_covered_uploads_verbatim() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
    let body = nzb_naming(&[
        "Show.S03E01.1080p.WEB-DL.mkv",
        "Show.S03E02.1080p.WEB-DL.mkv",
        "Show.S03.1080p.WEB-DL.par2",
    ]);

    let (pushed, uploads) = push_usenet(
        &storage,
        "Show.S03.1080p.WEB-DL",
        body.clone(),
        super::PushTarget::EpisodePack {
            series_id,
            episode_ids: episodes,
        },
        None,
        1,
    )
    .await;

    assert_eq!(
        (true, vec![true]),
        (
            pushed.is_ok(),
            uploads
                .iter()
                .map(|upload| holds_bytes(upload, &body))
                .collect::<Vec<_>>(),
        ),
        "covering every episode file keeps every video file: {pushed:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_obfuscated_single_episode_nzb_downloads_whole() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
    let body = nzb_naming(&["a1b2c3d4e5f60718.mkv", "a1b2c3d4e5f60718.par2"]);

    let (pushed, uploads) = push_usenet(
        &storage,
        "Show.S03E02.1080p.WEB-DL-GRP",
        body.clone(),
        super::PushTarget::EpisodePack {
            series_id,
            episode_ids: vec![episodes[1]],
        },
        None,
        1,
    )
    .await;

    assert_eq!(
        (true, vec![true]),
        (
            pushed.is_ok(),
            uploads
                .iter()
                .map(|upload| holds_bytes(upload, &body))
                .collect::<Vec<_>>(),
        ),
        "a post whose names read no episode is judged by its name and goes whole: \
             {pushed:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_nzb_that_does_not_read_at_an_item_push_refuses_the_copy() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;
    let track_id = second_track(&storage, album_id).await;

    let (pushed, uploads) = push_usenet(
        &storage,
        "Pink Floyd - Animals [FLAC]",
        nzb_naming(&["02 - Track 2.flac"]),
        super::PushTarget::TrackItem { album_id, track_id },
        Some(bytes::Bytes::from_static(BROKEN_NZB)),
        0,
    )
    .await;

    assert_refused_as_the_copy_s(&pushed, &uploads);
    storage.close().await;
}

#[tokio::test]
async fn an_nzb_that_does_not_read_at_a_series_push_goes_whole() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;

    let (pushed, uploads) = push_usenet(
        &storage,
        "Show.S03.1080p.WEB-DL",
        nzb_naming(&["Show.S03E02.1080p.WEB-DL.mkv"]),
        super::PushTarget::EpisodePack {
            series_id,
            episode_ids: vec![episodes[1]],
        },
        Some(bytes::Bytes::from_static(BROKEN_NZB)),
        1,
    )
    .await;

    assert_eq!(
        (true, vec![true]),
        (
            pushed.is_ok(),
            uploads
                .iter()
                .map(|upload| holds_bytes(upload, BROKEN_NZB))
                .collect::<Vec<_>>(),
        ),
        "the bytes go to the daemon as they are, which refuses them as it does today: \
             {pushed:?}",
    );
    storage.close().await;
}

async fn push_usenet(
    storage: &Storage,
    title: &str,
    body: Vec<u8>,
    target: super::PushTarget,
    nzb: Option<bytes::Bytes>,
    uploads: u64,
) -> (
    Result<cider_storage::GrabRecord, super::PushError>,
    Vec<Vec<u8>>,
) {
    let sabnzbd = sabnzbd_accepting("SABnzbd_nzo_1", uploads).await;
    with_sabnzbd(storage, &sabnzbd).await;
    let indexer = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/getnzb/2.nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/x-nzb"))
        .mount(&indexer)
        .await;
    create_indexer_of_kind(
        storage,
        "usenet",
        TrackerKind::Newznab,
        format!("{}/api", indexer.uri()),
    )
    .await;
    let pushed = SearchService::new(storage, dialling_cache())
        .push_release(
            super::PushRequest {
                release: &GrabRelease {
                    release_id: "usenetid".to_owned(),
                    title: title.to_owned(),
                    download_url: format!("{}/getnzb/2.nzb?apikey={INDEXER_KEY}", indexer.uri()),
                    indexer: Some("usenet".to_owned()),
                },
                fetch_by_label: true,
                target,
                by: GrabbedBy::Cider,
                hint: None,
                nzb,
            },
            &StoredClients::new(storage.clone(), dialling_cache()),
            100,
        )
        .await
        .map(|pushed| pushed.grab);
    let received = sabnzbd
        .received_requests()
        .await
        .expect("the mock server records requests")
        .into_iter()
        .filter(|request| request.method.as_str() == "POST")
        .map(|request| request.body)
        .collect();
    (pushed, received)
}

fn holds(upload: &[u8], name: &str) -> bool {
    holds_bytes(upload, name.as_bytes())
}

fn holds_bytes(upload: &[u8], wanted: &[u8]) -> bool {
    upload.windows(wanted.len()).any(|window| window == wanted)
}

fn assert_refused_as_the_copy_s(
    pushed: &Result<cider_storage::GrabRecord, super::PushError>,
    uploads: &[Vec<u8>],
) {
    assert!(
        matches!(
            pushed,
            Err(super::PushError::Push(SearchServiceError::Download(
                cider_download::DownloadError::CopyRefused {
                    fault: CopyFault::Release,
                    ..
                }
            )))
        ) && uploads.is_empty(),
        "an NZB that does not read is refused as the copy's fault, before any upload: \
             {pushed:?}",
    );
}

#[tokio::test]
async fn a_pack_file_list_naming_no_wanted_episode_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 3, &[1, 2]).await;
    let torrent = item_torrent(
        &storage,
        "Show.S03.1080p.WEB-DL",
        &[
            (&["Show.S03E01.1080p.WEB-DL.mkv"], 10),
            (&["Show.S04E02.1080p.WEB-DL.mkv"], 10),
        ],
    )
    .await;

    let pushed = push_episode_pack(
        &storage,
        &torrent.download_url,
        series_id,
        vec![episodes[1]],
    )
    .await;

    assert_pack_refused(&storage, &torrent.qbit, &pushed).await;
    storage.close().await;
}

#[tokio::test]
async fn a_pack_whose_episode_numbers_are_only_in_season_folders_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_series_episodes(&storage, 1, &[1, 2]).await;
    let torrent = item_torrent(
        &storage,
        "Show",
        &[
            (&["Season 1", "01 - Pilot.mkv"], 10),
            (&["Season 1", "02 - Second.mkv"], 10),
        ],
    )
    .await;

    let pushed = push_episode_pack(&storage, &torrent.download_url, series_id, episodes).await;

    assert_pack_refused(&storage, &torrent.qbit, &pushed).await;
    storage.close().await;
}

// ROKU numbers Great Greek Myths otherwise than TMDB, and writes the
// episode title after the number: its S01E03 is Hades, cider's E04, and
// its S01E04 Orpheus, cider's E13.
#[tokio::test]
async fn an_episode_pack_push_keeps_the_file_whose_title_names_a_covered_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episodes) = seed_titled_series_episodes(
        &storage,
        1,
        &[
            (3, Some("Prometheus, The Rebel of Olympus")),
            (4, Some("Hades, A Reluctant King")),
            (13, Some("Orpheus, A Hymn of Impossible Love")),
        ],
    )
    .await;
    let torrent = item_torrent(
        &storage,
        "Great.Greek.Myths.2015.S01.1080p.ROKU.WEB-DL",
        &[
            (
                &["Great.Greek.Myths.2015.S01E03.Hades.A.Reluctant.King.1080p.ROKU.WEB-DL.AAC2.0.H.264.mkv"],
                10,
            ),
            (
                &["Great.Greek.Myths.2015.S01E04.Orpheus.An.Hymn.of.Impossible.Love.1080p.ROKU.WEB-DL.AAC2.0.H.264.mkv"],
                10,
            ),
        ],
    )
    .await;

    push_episode_pack(
        &storage,
        &torrent.download_url,
        series_id,
        vec![episodes[1]],
    )
    .await
    .expect("the pack is grabbed");

    assert_eq!(
        vec![format!("hash={QBIT_HASH}&id=1&priority=0")],
        torrent
            .prio
            .lock()
            .expect("the file selection capture is not poisoned")
            .clone(),
        "covering E04 keeps the Hades file, numbered E03, and skips the Orpheus file, numbered E04",
    );
    storage.close().await;
}

#[tokio::test]
async fn manual_album_grab_of_a_single_album_downloads_whole() {
    grab_downloads_whole(&[(&["01 - Track 1.flac"], 10), (&["02 - Track 2.flac"], 10)]).await;
}

#[tokio::test]
async fn manual_album_grab_of_a_single_album_with_an_extra_track_downloads_whole() {
    grab_downloads_whole(&[
        (&["01 - Track 1.flac"], 10),
        (&["02 - Track 2.flac"], 10),
        (&["03 - Bonus Beat.flac"], 10),
    ])
    .await;
}

#[tokio::test]
async fn an_album_scoped_grab_of_a_torrent_holding_other_albums_downloads_whole() {
    grab_downloads_whole(&[
        (&["Animals", "01 - Track 1.flac"], 10),
        (&["Animals", "02 - Track 2.flac"], 10),
        (&["Meddle", "01 - Echoes.flac"], 10),
    ])
    .await;
}

#[tokio::test]
async fn an_album_scoped_grab_with_a_bonus_audio_subfolder_downloads_whole() {
    grab_downloads_whole(&[
        (&["01 - Track 1.flac"], 10),
        (&["02 - Track 2.flac"], 10),
        (&["Bonus", "01 - Bonus Beat.flac"], 10),
    ])
    .await;
}

#[tokio::test]
async fn an_album_scoped_grab_with_scans_and_an_extra_track_downloads_whole() {
    grab_downloads_whole(&[
        (&["01 - Track 1.flac"], 10),
        (&["02 - Track 2.flac"], 10),
        (&["03 - Bonus Beat.flac"], 10),
        (&["Scans", "front.jpg"], 10),
    ])
    .await;
}

#[tokio::test]
async fn an_album_scoped_grab_with_disc_folders_and_scans_downloads_whole() {
    grab_downloads_whole(&[
        (&["CD1", "01 - Track 1.flac"], 10),
        (&["CD1", "02 - Track 2.flac"], 10),
        (&["CD2", "01 - Bonus Beat.flac"], 10),
        (&["Scans", "front.jpg"], 10),
    ])
    .await;
}

async fn grab_downloads_whole(files: &[(&[&str], u64)]) {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_two_tracks(&storage).await;

    let server = qbit_add_mock().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/filePrio"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/start"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;

    // A single-album torrent: root "Animals", its files directly under it —
    // the matched folder is the whole torrent, so NOT a pack.
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/album.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            pack_torrent_bytes("Animals", files),
            "application/x-bittorrent",
        ))
        .mount(&tracker)
        .await;
    let download_url = format!("{}/dl/album.torrent", tracker.uri());

    let ack = SearchService::new(&storage, dialling_cache())
        .grab_album(
            &GrabRelease {
                release_id: "albumid".to_owned(),
                title: "Pink Floyd - Animals".to_owned(),
                download_url,
                indexer: None,
            },
            album_id,
            ReleaseOrigin::AlbumSearch,
            100,
        )
        .await
        .expect("single-album grab");
    assert_eq!("grabbed", ack.status);
    // filePrio / resume `expect(0)` are verified on the server's drop.
    storage.close().await;
}

// The grab can only succeed if a match-time expectation persisted server-side reached the fail-closed gate — with no persisted row it is rejected before any of these mocks is hit.
async fn slskd_mock(audio_files: usize) -> MockServer {
    let server = MockServer::start().await;
    let files: Vec<serde_json::Value> = (0..audio_files)
        .map(|n| serde_json::json!({"filename": format!("{n:02}.flac"), "size": 100}))
        .collect();
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "name": "Album",
                "fileCount": audio_files,
                "files": files,
            }])),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v0/transfers/downloads/batches"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
            "failures": []
        })))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn manual_grab_of_a_slsk_release_routes_to_the_soulseek_client() {
    // With BOTH a qBittorrent (first-enabled) and a Soulseek client
    // enabled, a manual grab of a slsk:// release must be enqueued on the
    // Soulseek client, never the first-enabled qBittorrent client, which
    // rejects a peer-folder with a typed "cannot service a peer-folder"
    // error.
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbit = qbit_add_mock().await;
    with_qbit(&storage, &qbit).await;
    let slskd = slskd_mock(2).await;
    with_soulseek(&storage, &slskd).await;
    storage
        .soulseek_expectations()
        .record(
            &[(
                &release_view::release_id_of_url("slsk://peer/Album"),
                &folder_match(2, "Album"),
            )],
            100,
        )
        .await
        .expect("persist the match-time expectation");

    let ack = SearchService::new(&storage, dialling_cache())
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Some Artist - Some Album".to_owned(),
                download_url: "slsk://peer/Album".to_owned(),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect("a slsk:// grab must route to the soulseek client, not qBittorrent");
    assert_eq!("grabbed", ack.status);
    let soulseek_id = client_id_of_kind(&storage, DownloadClientKind::Soulseek).await;
    let history = storage.grab_history().list().await.expect("list");
    assert_eq!(
        soulseek_id, history[0].download_client,
        "the grab is recorded against the soulseek client, proving it was enqueued there",
    );
    storage.close().await;
}

#[tokio::test]
async fn manual_grab_of_a_slsk_release_without_a_soulseek_client_is_rejected() {
    // Only a qBittorrent client is enabled. A slsk:// grab must fail with
    // a typed, operator-actionable error at routing — before any enqueue — not
    // qBittorrent's opaque adapter rejection.
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbit = qbit_add_mock().await;
    with_qbit(&storage, &qbit).await;

    let err = SearchService::new(&storage, crate::AdapterCache::default())
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Some Artist - Some Album".to_owned(),
                download_url: "slsk://peer/Album".to_owned(),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect_err("a slsk:// grab with no soulseek client must be rejected");
    assert!(
        matches!(err, SearchServiceError::NoCapableClient(_)),
        "expected a typed capability-routing rejection, got {err:?}",
    );
    assert!(
        storage
            .grab_history()
            .list()
            .await
            .expect("list")
            .is_empty(),
        "no grab is recorded for an unserviceable release",
    );
    storage.close().await;
}

#[tokio::test]
async fn manual_grab_of_a_torrent_still_routes_to_qbittorrent() {
    // With both clients enabled, a magnet/torrent
    // release still routes to qBittorrent — capability routing must not regress
    // the torrent path.
    let TestStorage { storage, dir: _dir } = storage().await;
    let qbit = qbit_add_mock().await;
    with_qbit(&storage, &qbit).await;
    let slskd = slskd_mock(2).await;
    with_soulseek(&storage, &slskd).await;

    let ack = SearchService::new(&storage, dialling_cache())
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect("a torrent grab must route to qBittorrent");
    assert_eq!("grabbed", ack.status);
    let qbit_id = client_id_of_kind(&storage, DownloadClientKind::Qbittorrent).await;
    let history = storage.grab_history().list().await.expect("list");
    assert_eq!(
        qbit_id, history[0].download_client,
        "the torrent grab is recorded against the qBittorrent client",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_of_a_soulseek_release_reads_the_persisted_match_expectation() {
    // The Soulseek count gate reads the match-time audio-file count
    // PERSISTED server-side, keyed by the id derived from the DOWNLOAD URL
    // (never a client-echoed value) — so a grab whose `GrabRelease` carries no
    // count still passes the gate when the server recorded the expectation
    // under this URL's key at match time.
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = slskd_mock(2).await;
    with_soulseek(&storage, &server).await;
    let key = release_view::release_id_of_url("slsk://peer/Album");
    storage
        .soulseek_expectations()
        .record(&[(&key, &folder_match(2, "Album"))], 100)
        .await
        .expect("persist the match-time expectation");

    let ack = SearchService::new(&storage, dialling_cache())
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Some Artist - Some Album".to_owned(),
                download_url: "slsk://peer/Album".to_owned(),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect("a soulseek grab with a persisted expectation must pass the gate");
    assert_eq!("grabbed", ack.status);

    let history = storage.grab_history().list().await.expect("list");
    assert_eq!(1, history.len());
    assert_eq!("rid", history[0].release_id);
    storage.close().await;
}

#[tokio::test]
async fn grab_of_a_soulseek_release_without_a_persisted_expectation_fails_closed() {
    // A soulseek grab for a release the server never matched (no
    // persisted expectation) fails closed — a caller cannot satisfy the drift
    // gate by supplying its own count, because the wire count no longer exists
    // in the trust path.
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = slskd_mock(2).await;
    with_soulseek(&storage, &server).await;

    let err = SearchService::new(&storage, dialling_cache())
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Some Artist - Some Album".to_owned(),
                download_url: "slsk://peer/Album".to_owned(),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect_err("a soulseek grab with no persisted expectation must fail closed");
    assert!(
        matches!(
            err,
            SearchServiceError::Download(DownloadError::Rejected { .. })
        ),
        "expected a fail-closed rejection, got {err:?}",
    );
    assert!(
        storage
            .grab_history()
            .list()
            .await
            .expect("list")
            .is_empty(),
        "a rejected grab records no history",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_cannot_borrow_another_folders_expectation_via_the_wire_release_id() {
    // The expectation is keyed by the DOWNLOAD URL, not the
    // client-echoed `release_id`. A caller pairs the served folder's
    // download_url with a DIFFERENT matched folder's `release_id` — whose
    // expectation happens to match the served folder's live count — to try to
    // satisfy the gate. It must fail closed, because the lookup key is derived
    // from the URL that will actually be fetched, for which no expectation was
    // recorded.
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = slskd_mock(2).await;
    with_soulseek(&storage, &server).await;
    // An expectation exists ONLY for another folder, with the same count (2)
    // the served folder happens to have.
    let other_key = release_view::release_id_of_url("slsk://peer/OtherAlbum");
    storage
        .soulseek_expectations()
        .record(&[(&other_key, &folder_match(2, "OtherAlbum"))], 100)
        .await
        .expect("persist the other folder's expectation");

    let err = SearchService::new(&storage, dialling_cache())
        .grab(
            &GrabRelease {
                // The caller echoes the OTHER folder's release_id...
                release_id: other_key.clone(),
                title: "Some Artist - Some Album".to_owned(),
                // ...while the download URL points at the served folder, which
                // has no persisted expectation of its own.
                download_url: "slsk://peer/Album".to_owned(),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect_err("the swap must fail closed: the URL-derived key has no expectation");
    assert!(
        matches!(
            err,
            SearchServiceError::Download(DownloadError::Rejected { .. })
        ),
        "expected a fail-closed rejection, got {err:?}",
    );
    assert!(
        storage
            .grab_history()
            .list()
            .await
            .expect("list")
            .is_empty(),
        "the swapped grab records no history",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_rejects_a_non_torrent_download_url() {
    // The `/api/grab` REST route reaches the client
    // through this `grab` seam; an `ftp:`/`file:` URL must be rejected with
    // `Invalid` (→ 400) before any download client is touched.
    let TestStorage { storage, dir: _dir } = storage().await;
    with_qbit(&storage, &qbit_add_mock().await).await;

    let err = SearchService::new(&storage, crate::AdapterCache::default())
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Some.Movie.2024.1080p".to_owned(),
                download_url: "ftp://evil.example/payload".to_owned(),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect_err("a non-torrent scheme must be rejected");
    assert!(
        matches!(err, SearchServiceError::Invalid(_)),
        "expected Invalid, got {err:?}"
    );
    assert!(
        storage
            .grab_history()
            .list()
            .await
            .expect("list")
            .is_empty(),
        "a rejected grab records no history",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_without_client_is_no_download_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let service = SearchService::new(&storage, crate::AdapterCache::default());
    let err = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "x".to_owned(),
                download_url: "magnet:?xt=urn:btih:x".to_owned(),
                indexer: None,
            },
            None,
            None,
            1,
        )
        .await
        .expect_err("should fail");
    assert!(matches!(err, SearchServiceError::NoDownloadClient));
    storage.close().await;
}

#[tokio::test]
async fn grab_fetches_the_nzb_and_sends_its_bytes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let sabnzbd = sabnzbd_accepting("SABnzbd_nzo_1", 1).await;
    let sab_id = with_sabnzbd(&storage, &sabnzbd).await;
    let indexer = usenet_indexer_serving_the_nzb(&storage).await;

    let ack = grab_the_nzb(&storage, &indexer).await;

    assert_eq!(
        grabbed_as("SABnzbd_nzo_1"),
        ack,
        "the grab acknowledges SABnzbd's job"
    );
    assert_eq!(
        vec![sab_id],
        grabbed_on(&storage).await,
        "the grab is recorded on SABnzbd"
    );
    let received = sabnzbd.received_requests().await.expect("recorded");
    let upload = received
        .iter()
        .find(|request| request.method.as_str() == "POST")
        .expect("the NZB was uploaded");
    assert!(
        upload
            .body
            .windows(NZB_BYTES.len())
            .any(|window| window == NZB_BYTES),
        "SABnzbd receives the fetched NZB bytes",
    );
    assert!(
        received
            .iter()
            .all(|request| !request.url.as_str().contains(INDEXER_KEY)
                && !request
                    .body
                    .windows(INDEXER_KEY.len())
                    .any(|window| window == INDEXER_KEY.as_bytes())),
        "the indexer key never reaches SABnzbd",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_loop_grab_sends_the_nzb_its_search_checked_without_fetching_it_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let sabnzbd = sabnzbd_accepting("SABnzbd_nzo_1", 1).await;
    with_sabnzbd(&storage, &sabnzbd).await;
    let indexer = usenet_indexer_serving_the_nzb(&storage).await;
    let candidate = ReleaseView {
        served_by: "usenet".to_owned(),
        ..usenet_candidate(
            "usenet",
            &format!("{}/getnzb/1.nzb?apikey={INDEXER_KEY}", indexer.uri()),
        )
    };
    let service = SearchService::new(&storage, dialling_cache());
    let checked = service
        .verify_album_candidates(
            vec![candidate],
            &animals(),
            verified_at(),
            None,
            VerifyFor::Grab,
        )
        .await;
    let release = checked.first().expect("the NZB is kept on its name");

    service
        .push_release(
            super::PushRequest {
                release: &GrabRelease::from(release),
                fetch_by_label: false,
                target: super::PushTarget::Untargeted,
                by: GrabbedBy::Cider,
                hint: None,
                nzb: release.nzb.clone(),
            },
            &StoredClients::new(storage.clone(), dialling_cache()),
            100,
        )
        .await
        .expect("the grab is pushed");

    let received = sabnzbd.received_requests().await.expect("recorded");
    assert!(
        received
            .iter()
            .any(|request| request.method.as_str() == "POST"
                && request
                    .body
                    .windows(NZB_BYTES.len())
                    .any(|window| window == NZB_BYTES)),
        "SABnzbd receives the NZB the search read",
    );
    // The indexer's mock expects one request: the check's, never a second at the grab.
    storage.close().await;
}

#[tokio::test]
async fn a_torrent_grab_is_unchanged() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
    Mock::given(method("GET"))
        .and(path("/dl/file.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
        .expect(1)
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;
    create_indexer_of_kind(
        &storage,
        "usenet",
        TrackerKind::Newznab,
        "https://indexer.example/api".to_owned(),
    )
    .await;
    create_indexer_of_kind(
        &storage,
        "tz",
        TrackerKind::Torznab,
        format!("{}/api", server.uri()),
    )
    .await;

    let ack = SearchService::new(&storage, dialling_cache())
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                download_url: format!("{}/dl/file.torrent", server.uri()),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect("a torznab .torrent grab goes through beside a Usenet indexer");

    assert_eq!(
        ("grabbed", Some(QBIT_HASH)),
        (ack.status.as_str(), ack.external_id.as_deref())
    );
    let body = captured.lock().expect("lock add body").clone();
    assert!(
        body.windows(TORRENT_BYTES.len())
            .any(|w| w == TORRENT_BYTES),
        "the fetched torrent bytes reach qBittorrent unchanged",
    );
    storage.close().await;
}

struct ItemTorrent {
    download_url: String,
    prio: Arc<std::sync::Mutex<Vec<String>>>,
    qbit: MockServer,
    _tracker: MockServer,
}

async fn item_torrent(storage: &Storage, name: &str, files: &[(&[&str], u64)]) -> ItemTorrent {
    let qbit = qbit_add_mock().await;
    let listing: Vec<serde_json::Value> = files
        .iter()
        .map(|(parts, _)| serde_json::json!({ "name": format!("{name}/{}", parts.join("/")) }))
        .collect();
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(listing))
        .mount(&qbit)
        .await;
    let prio = Arc::new(std::sync::Mutex::new(Vec::new()));
    let capture = Arc::clone(&prio);
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/filePrio"))
        .and(body_string_contains("hash="))
        .respond_with(move |req: &Request| {
            capture
                .lock()
                .expect("the file selection capture is not poisoned")
                .push(String::from_utf8_lossy(&req.body).into_owned());
            ResponseTemplate::new(200)
        })
        .mount(&qbit)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/start"))
        .and(body_string_contains("hashes="))
        .respond_with(ResponseTemplate::new(200))
        .mount(&qbit)
        .await;
    with_qbit(storage, &qbit).await;
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/item.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(pack_torrent_bytes(name, files), "application/x-bittorrent"),
        )
        .mount(&tracker)
        .await;
    ItemTorrent {
        download_url: format!("{}/dl/item.torrent", tracker.uri()),
        prio,
        qbit,
        _tracker: tracker,
    }
}

async fn item_slskd(storage: &Storage, folder: &str, files: &[&str]) -> MockServer {
    let server = MockServer::start().await;
    let listed: Vec<serde_json::Value> = files
        .iter()
        .map(|file| serde_json::json!({"filename": file, "size": 100}))
        .collect();
    Mock::given(method("POST"))
        .and(path("/api/v0/users/peer/directory"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!([{"name": folder, "files": listed}])),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(SLSKD_BATCHES))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
            "failures": []
        })))
        .mount(&server)
        .await;
    with_soulseek(storage, &server).await;
    server
}

// The item matcher records an expectation of one file in its own folder
// under the file's link.
async fn item_link(storage: &Storage, peer_path: &str) -> String {
    let link = format!(
        "slsk://peer/{}",
        cider_common::path::encode_path_segment(peer_path)
    );
    let folder = peer_path
        .rsplit_once(['\\', '/'])
        .map_or(peer_path, |(folder, _name)| folder)
        .to_owned();
    storage
        .soulseek_expectations()
        .record(
            &[(
                &release_view::release_id_of_url(&link),
                &SoulseekMatch::one_file(folder),
            )],
            100,
        )
        .await
        .expect("the item's match-time expectation is stored");
    link
}

fn item_release(download_url: &str) -> GrabRelease {
    GrabRelease {
        release_id: "itemid".to_owned(),
        title: "Various Artists - Compilation".to_owned(),
        download_url: download_url.to_owned(),
        indexer: None,
    }
}

async fn push_item(
    storage: &Storage,
    download_url: &str,
    album_id: i64,
    track_id: i64,
) -> Result<cider_storage::GrabRecord, super::PushError> {
    let router = StoredClients::new(storage.clone(), dialling_cache());
    SearchService::new(storage, dialling_cache())
        .push_release(
            super::PushRequest {
                release: &item_release(download_url),
                fetch_by_label: false,
                target: super::PushTarget::TrackItem { album_id, track_id },
                by: GrabbedBy::Cider,
                hint: None,
                nzb: None,
            },
            &router,
            100,
        )
        .await
        .map(|pushed| pushed.grab)
}

async fn second_track(storage: &Storage, album_id: i64) -> i64 {
    storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("the album's tracks read")
        .get(1)
        .expect("the seeded album has a second track")
        .id
}

async fn request_bodies(server: &MockServer, endpoint: &str) -> Vec<serde_json::Value> {
    server
        .received_requests()
        .await
        .expect("the mock server records requests")
        .iter()
        .filter(|request| request.url.path() == endpoint)
        .map(|request| serde_json::from_slice(&request.body).expect("the request body is JSON"))
        .collect()
}

async fn assert_refused_unrecorded(
    reason: &str,
    storage: &Storage,
    client: &MockServer,
    pushed: &Result<cider_storage::GrabRecord, super::PushError>,
) {
    let enqueues = client
        .received_requests()
        .await
        .expect("the mock server records requests")
        .iter()
        .filter(|request| [QBIT_ADD, SLSKD_BATCHES].contains(&request.url.path()))
        .count();
    assert!(
        matches!(
            pushed,
            Err(super::PushError::Push(SearchServiceError::Invalid(refused))) if refused == reason
        ),
        "the item push is refused as `{reason}`: {pushed:?}",
    );
    assert_eq!(
        (0, 0),
        (
            enqueues,
            storage
                .grab_history()
                .list()
                .await
                .expect("the grab history reads")
                .len(),
        ),
        "a refused item push enqueues nothing and records no grab",
    );
}

async fn seed_series_episodes(storage: &Storage, season: u16, numbers: &[u16]) -> (i64, Vec<i64>) {
    let untitled: Vec<(u16, Option<&str>)> = numbers.iter().map(|&number| (number, None)).collect();
    seed_titled_series_episodes(storage, season, &untitled).await
}

async fn seed_titled_series_episodes(
    storage: &Storage,
    season: u16,
    episodes: &[(u16, Option<&str>)],
) -> (i64, Vec<i64>) {
    use cider_storage::{NewEpisode, NewSeason, NewSeries};

    let ts = |secs: i64| Timestamp::from_second(secs).expect("timestamp");
    let placement = Placement {
        root_folder_id: test_util::seed_root_folder(storage, "/tv", MediaType::Tv).await,
        quality_profile_id: test_util::seed_quality_profile(storage, service::default_profile())
            .await,
    };
    let series = storage
        .series()
        .create(&NewSeries {
            year: Some(2008),
            ..test_util::new_series(81_189, "Show", placement)
        })
        .await
        .expect("series");
    let season_id = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: season,
            monitored: true,
        })
        .await
        .expect("season")
        .id;
    let mut ids = Vec::with_capacity(episodes.len());
    for &(number, title) in episodes {
        let episode = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id,
                number,
                absolute_number: None,
                title: title.map(str::to_owned),
                aired_at: Some(ts(1_000)),
                monitored: true,
            })
            .await
            .expect("episode");
        ids.push(episode.id);
    }
    (series.id, ids)
}

async fn push_episode_pack(
    storage: &Storage,
    download_url: &str,
    series_id: i64,
    episode_ids: Vec<i64>,
) -> Result<cider_storage::GrabRecord, super::PushError> {
    let router = StoredClients::new(storage.clone(), dialling_cache());
    SearchService::new(storage, dialling_cache())
        .push_release(
            super::PushRequest {
                release: &GrabRelease {
                    release_id: "packid".to_owned(),
                    title: "Show.S03.1080p.WEB-DL".to_owned(),
                    download_url: download_url.to_owned(),
                    indexer: None,
                },
                fetch_by_label: false,
                target: super::PushTarget::EpisodePack {
                    series_id,
                    episode_ids,
                },
                by: GrabbedBy::Cider,
                hint: None,
                nzb: None,
            },
            &router,
            100,
        )
        .await
        .map(|pushed| pushed.grab)
}

async fn assert_pushed_whole(qbit: &MockServer, grab: &cider_storage::GrabRecord) {
    let paths: Vec<String> = qbit
        .received_requests()
        .await
        .expect("the mock server records requests")
        .iter()
        .map(|request| request.url.path().to_owned())
        .filter(|path| {
            [
                QBIT_ADD,
                "/api/v2/torrents/files",
                "/api/v2/torrents/filePrio",
                "/api/v2/torrents/start",
            ]
            .contains(&path.as_str())
        })
        .collect();
    assert_eq!(
        (vec![QBIT_ADD.to_owned()], GrabStatus::Grabbed),
        (paths, grab.status),
        "a pack with no readable file list is added once, with no file selection and no resume",
    );
}

async fn assert_pack_refused(
    storage: &Storage,
    client: &MockServer,
    pushed: &Result<cider_storage::GrabRecord, super::PushError>,
) {
    let enqueues = client
        .received_requests()
        .await
        .expect("the mock server records requests")
        .iter()
        .filter(|request| request.url.path() == QBIT_ADD)
        .count();
    assert!(
        matches!(
            pushed,
            Err(super::PushError::Push(SearchServiceError::Download(
                cider_download::DownloadError::CopyRefused {
                    reason,
                    fault: cider_download::CopyFault::Release,
                }
            ))) if reason == super::NO_EPISODE_FILE
        ),
        "the pack is refused as the copy's own fault: {pushed:?}",
    );
    assert_eq!(
        (0, 0),
        (
            enqueues,
            storage
                .grab_history()
                .list()
                .await
                .expect("the grab history reads")
                .len(),
        ),
        "a refused pack enqueues nothing and records no grab",
    );
}
