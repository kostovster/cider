use jiff::Timestamp;
use tempfile::TempDir;

use cider_api::music_routes::port::ManualImportDownload;
use cider_core::{GrabStatus, ReleaseType};
use cider_download::DownloadClient as _;
use cider_import::ImportError;
use cider_storage::test_util;
use cider_storage::{NewAlbum, Storage};
use cider_test_support::FakeDownloadClient;

use super::{ReadableDownload, with_files};
use crate::music::DownloadKey;
use crate::music::test::{
    album_grab_id, collaborators, grab_of, grab_status, insert_album_grab, instrumental_edition,
    loopback_collaborators, mapped, qbit_row, refused_download, seed_populated_album,
};

#[tokio::test]
async fn a_listed_download_counts_its_audio_files_and_one_that_cannot_be_read_is_left_out() {
    let downloads = TempDir::new().expect("download dir");
    let release = downloads.path().join("Animals");
    std::fs::create_dir_all(&release).expect("release dir");
    for (name, size) in [
        ("01 Pigs on the Wing 1.flac", 3),
        ("02 Dogs.flac", 5),
        ("cover.jpg", 7),
    ] {
        std::fs::write(release.join(name), vec![0_u8; size]).expect("file");
    }
    let client = FakeDownloadClient::new();
    client.add_completed("hash-read", "Animals", release);
    client.add_completed("hash-gone", "Gone", downloads.path().join("gone"));
    client.set_default_save_path(downloads.path().to_path_buf());
    let queue = client.queue().await.expect("queue");
    let readable = queue
        .iter()
        .zip(1..)
        .map(|(item, grab_id)| ReadableDownload {
            grab_id,
            release_title: item.name.clone(),
            grabbed_at: 1_000,
            item,
        })
        .collect();

    let listed = with_files(&client, readable).await;

    let read_grab = queue
        .iter()
        .position(|item| item.handle.external_id == "hash-read")
        .expect("the readable download is queued")
        + 1;
    assert_eq!(
        vec![ManualImportDownload {
            grab_id: i64::try_from(read_grab).expect("grab id"),
            release_title: "Animals".to_owned(),
            client: queue[read_grab - 1].client.clone(),
            grabbed_at: 1_000,
            file_count: 2,
            size_bytes: 8,
        }],
        listed,
        "a download is listed with its audio files' count and size; one whose files are gone \
         is left out",
    );
}

#[tokio::test]
async fn a_manual_import_that_fails_part_way_settles_the_grab_for_what_landed() {
    let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, "hash-manual", GrabStatus::Grabbed).await;
    let release = instrumental_edition(&[
        (1, "Pigs on the Wing 1 (Instrumental)"),
        (2, "Dogs (Instrumental)"),
    ]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed("hash-manual", "Animals (Instrumentals)", release.1.clone());
    client.set_default_save_path(release.0.path().to_path_buf());
    let collaborators = collaborators(&storage, provider);
    let grab = grab_of(&storage, "hash-manual").await;
    let files = super::files_with_client(&collaborators, &client, album_id, "hash-manual")
        .await
        .expect("listing");
    cider_test_support::fail_inserts_matching(&storage, "track_files", "track_id", tracks[1].id)
        .await;

    let outcome = super::import_with_client(
        &collaborators,
        &client,
        album_id,
        &grab,
        &DownloadKey::of_grab(&grab).expect("the grab names its download"),
        &[
            mapped(&files, 0, tracks[0].id),
            mapped(&files, 1, tracks[1].id),
        ],
        Timestamp::now(),
    )
    .await;

    assert_eq!(
        (true, GrabStatus::Imported, vec![Some(grab.id)]),
        (
            outcome.is_err(),
            grab_status(&storage, "hash-manual").await,
            storage
                .track_files()
                .by_track(tracks[0].id)
                .await
                .expect("track files")
                .into_iter()
                .map(|file| file.grab_id)
                .collect::<Vec<_>>(),
        ),
        "the failed landing is reported; the file before it stays landed and its grab \
             settles as imported",
    );
    storage.close().await;
}

async fn qbit_listing(
    save_dir: &std::path::Path,
    content_path: &std::path::Path,
) -> wiremock::MockServer {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "hash": cider_test_support::mocks::QBIT_INFO_HASH,
                "name": "Animals (Instrumentals)",
                "category": cider_download::CIDER_CATEGORY,
                "progress": 1.0_f32,
                "state": "uploading",
                "size": 1_u64,
                "downloaded": 1_u64,
                "dlspeed": 0_u64,
                "eta": -1_i64,
                "save_path": save_dir,
                "content_path": content_path,
            }])),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/defaultSavePath"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(save_dir.to_string_lossy().into_owned()),
        )
        .mount(&server)
        .await;
    server
}

// The grab is stored failed.
async fn grab_on(
    storage: &Storage,
    client: i64,
    album_id: i64,
    external_id: Option<&str>,
    grabbed_at: i64,
) -> i64 {
    storage
        .grab_history()
        .insert(&cider_storage::NewGrab {
            download_client: client,
            external_id: external_id.map(str::to_owned),
            media_target: Some(cider_storage::GrabTarget {
                kind: cider_core::GrabTargetKind::Album,
                id: album_id,
            }),
            status: GrabStatus::Failed,
            ..test_util::new_grab(
                &format!("rid-{client}-{grabbed_at}"),
                "Pink Floyd - Animals (Instrumentals)",
                grabbed_at,
            )
        })
        .await
        .expect("grab")
        .id
}

#[tokio::test]
async fn the_manual_import_reaches_only_the_albums_own_grabs_on_an_enabled_client() {
    let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
    let release = instrumental_edition(&[
        (1, "Pigs on the Wing 1 (Instrumental)"),
        (2, "Dogs (Instrumental)"),
    ]);
    let qbit = qbit_listing(release.0.path(), &release.1).await;
    let enabled = qbit_row(&storage, "qbit", &qbit.uri(), true).await;
    let disabled = qbit_row(&storage, "qbit-off", &qbit.uri(), false).await;
    let artist_id = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("album lookup")
        .expect("album")
        .artist_id;
    let other_album = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: None,
            title: "Meddle".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("another album")
        .id;
    let hash = Some(cider_test_support::mocks::QBIT_INFO_HASH);
    let own = grab_on(&storage, enabled, album_id, hash, 100).await;
    let unreachable = [
        grab_on(&storage, enabled, other_album, hash, 101).await,
        grab_on(&storage, enabled, album_id, None, 102).await,
        grab_on(&storage, disabled, album_id, hash, 103).await,
        grab_on(&storage, disabled + 1, album_id, hash, 104).await,
    ];
    let collaborators = loopback_collaborators(&storage, provider);

    let files = super::files(&collaborators, album_id, own)
        .await
        .expect("the album's own download lists");
    let mut not_found = Vec::new();
    for grab_id in unreachable {
        let listed = super::files(&collaborators, album_id, grab_id).await;
        let imported = super::import(
            &collaborators,
            album_id,
            grab_id,
            &[mapped(&files, 0, tracks[0].id)],
            Timestamp::now(),
        )
        .await;
        not_found.push((
            matches!(listed, Err(ImportError::DownloadItemNotFound { .. })),
            matches!(imported, Err(ImportError::DownloadItemNotFound { .. })),
        ));
    }
    let landed = super::import(
        &collaborators,
        album_id,
        own,
        &[mapped(&files, 0, tracks[0].id)],
        Timestamp::now(),
    )
    .await
    .expect("the album's own download imports");

    assert_eq!(
        (
            2,
            vec![(true, true); 4],
            vec![cider_import::music::MappedOutcome::Imported],
        ),
        (
            files.len(),
            not_found,
            landed
                .into_iter()
                .map(|file| file.outcome)
                .collect::<Vec<_>>(),
        ),
        "another album's grab, a grab with no handle and a grab on a disabled or \
             deleted client are not found; the album's own grab lists and imports",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_albums_downloads_merge_every_enabled_client_newest_grab_first() {
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    let first = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
    let second = instrumental_edition(&[(2, "Dogs (Instrumental)")]);
    let older = qbit_listing(first.0.path(), &first.1).await;
    let newer = qbit_listing(second.0.path(), &second.1).await;
    let broken = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(500))
        .mount(&broken)
        .await;
    let hash = Some(cider_test_support::mocks::QBIT_INFO_HASH);
    let older_client = qbit_row(&storage, "qbit-a", &older.uri(), true).await;
    let newer_client = qbit_row(&storage, "qbit-b", &newer.uri(), true).await;
    let broken_client = qbit_row(&storage, "qbit-c", &broken.uri(), true).await;
    let from_older = grab_on(&storage, older_client, album_id, hash, 100).await;
    let from_newer = grab_on(&storage, newer_client, album_id, hash, 200).await;
    grab_on(&storage, broken_client, album_id, hash, 300).await;
    let collaborators = loopback_collaborators(&storage, provider);

    let listed: Vec<i64> = super::downloads(&collaborators, album_id)
        .await
        .expect("downloads")
        .into_iter()
        .map(|download| download.grab_id)
        .collect();

    assert_eq!(
        vec![from_newer, from_older],
        listed,
        "both readable clients' downloads are listed, the newer grab first; the \
             unreadable client's is not",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_manual_import_waits_seconds_for_a_client_that_never_answers() {
    use std::time::Duration;

    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use crate::search_budget;

    // Past the 5 s a prompt read gives a client.
    const PAST_THE_LIMIT: Duration = Duration::from_secs(6);
    const CLIENTS_OWN_LIMIT: Duration = Duration::from_secs(10);
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    let edition = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
    let (asked, mut asks) = tokio::sync::mpsc::unbounded_channel();
    // Asked only once the queue was read, so no limit runs on this client
    // any more when the clock moves.
    let queue_was_read = asked.clone();
    let save_dir = edition.0.path().display().to_string();
    let answering = qbit_listing(edition.0.path(), &edition.1).await;
    Mock::given(wiremock::matchers::path("/api/v2/app/defaultSavePath"))
        .respond_with(move |_request: &Request| {
            queue_was_read.send(()).ok();
            ResponseTemplate::new(200).set_body_string(save_dir.clone())
        })
        .with_priority(1)
        .mount(&answering)
        .await;
    let hanging = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(move |_request: &Request| {
            asked.send(()).ok();
            ResponseTemplate::new(200).set_delay(Duration::from_hours(1))
        })
        .mount(&hanging)
        .await;
    let hash = Some(cider_test_support::mocks::QBIT_INFO_HASH);
    let hangs = qbit_row(&storage, "Hangs", &hanging.uri(), true).await;
    let answers = qbit_row(&storage, "Answers", &answering.uri(), true).await;
    let on_hanging = grab_on(&storage, hangs, album_id, hash, 200).await;
    let on_answering = grab_on(&storage, answers, album_id, hash, 100).await;
    let collaborators = loopback_collaborators(&storage, provider);

    let _frozen = search_budget::test::freeze_clock();
    let (listed, refused) = search_budget::test::step_once_asked(
        tokio::time::timeout(CLIENTS_OWN_LIMIT, async {
            tokio::join!(
                super::downloads(&collaborators, album_id),
                super::files(&collaborators, album_id, on_hanging),
            )
        }),
        &mut asks,
        3,
        PAST_THE_LIMIT,
    )
    .await
    .expect("both answer within seconds");

    let silence = format!(
        "No answer from {}. Is qBittorrent running there? If cider runs in Docker, use the \
             server's network address.",
        hanging.address(),
    );
    assert_eq!(
        (vec![on_answering], Some(silence)),
        (
            listed
                .expect("the downloads are listed")
                .into_iter()
                .map(|download| download.grab_id)
                .collect::<Vec<_>>(),
            refused.err().and_then(|err| err.download_silence()),
        ),
        "the answering client's download is listed; the other's is refused in a Test's words",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_albums_readable_downloads_are_its_grabs_still_on_the_client() {
    let (storage, album_id, _tracks, _provider, _dirs) = seed_populated_album().await;
    let client = cider_test_support::FakeDownloadClient::new();
    let _refused = refused_download(&storage, album_id, &client, "hash-refused").await;
    for (external_id, status) in [
        ("hash-gone", GrabStatus::Failed),
        ("hash-done", GrabStatus::Imported),
        ("hash-done", GrabStatus::Grabbed),
    ] {
        insert_album_grab(&storage, album_id, external_id, status).await;
    }
    let done = TempDir::new().expect("download");
    client.add_completed("hash-done", "Animals", done.path().to_path_buf());
    let grabs = storage
        .grab_history()
        .for_target(cider_core::GrabTargetKind::Album, album_id)
        .await
        .expect("grabs");
    let queue = cider_download::DownloadClient::queue(&client)
        .await
        .expect("queue");

    let listed: Vec<i64> = super::readable_downloads(1, &queue, &grabs)
        .into_iter()
        .map(|download| download.grab_id)
        .collect();

    let newest_done = grabs
        .iter()
        .find(|grab| grab.external_id.as_deref() == Some("hash-done"))
        .expect("a grab of hash-done")
        .id;
    assert_eq!(
        vec![newest_done, album_grab_id(&storage, "hash-refused").await],
        listed,
        "each completed download is listed once under its newest grab, a refused one \
             as well; the gone one is not",
    );
    storage.close().await;
}
