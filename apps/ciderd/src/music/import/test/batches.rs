use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use cider_common::settings_validation::EgressPolicy;
use cider_core::{GrabStatus, GrabTargetKind};
use cider_download::{
    DownloadClient, DownloadClientAuthKind, DownloadClientKind, ReleaseUrl, TransferFailures,
    TransferOutcome,
};
use cider_events::NoopLibraryPublisher;
use cider_search::AdapterCache;
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{GrabTarget, MatcherVersion, NewDownloadClient, NewGrab, Storage};
use cider_test_support::FakeDownloadClient;

use crate::acquire::{ClientRouter as _, StoredClients};
use crate::music::MusicCollaborators;
use crate::music::import;
use crate::music::import::progress::ZeroProgressTracker;
use crate::music::import::settle::{DrainReason, Fact, ZERO_PROGRESS_RETIRE_TICKS};
use crate::music::refresh::refresh_once;
use crate::music::test::{
    ALBUM_RG, collaborators, collaborators_with, grab_of, grab_status, insert_album_grab,
    instrumental_edition, provider_with_tracks, quiet_bus, seed_artist_and_album,
    seed_populated_album, track_meta, write_flac,
};

use super::{
    completed_download, insert_untargeted_grab, insert_untargeted_grab_at, one_file_refused,
    removed_handles, run_import_ticks, settle_with_the_album_tracks_unreadable,
};

const SLSKD_FOLDER: &str = "Animals";

const SLSKD_BATCH: &str = "slsk://peer/Animals";

struct SoulseekAlbumGrab {
    storage: Storage,
    album_id: i64,
    folder: PathBuf,
    client: Arc<dyn DownloadClient>,
    collaborators: Arc<MusicCollaborators>,
    _slskd: MockServer,
    _dirs: (TempDir, TempDir, TempDir),
}

// As slskd does, the listing drops a transfer once a `remove=true` delete
// names it.
async fn slskd_listing_one_batch(files: &[(String, u64)]) -> MockServer {
    let server = MockServer::builder().start().await;
    let dropped = Arc::new(Mutex::new(BTreeSet::<String>::new()));
    let records: Vec<(String, String, u64)> = files
        .iter()
        .enumerate()
        .map(|(n, (name, size))| (format!("t{n}"), name.clone(), *size))
        .collect();
    let completions: Vec<Value> = records
        .iter()
        .map(|(id, name, _size)| {
            json!({
                "timestamp": "2026-11-21T10:42:00",
                "type": "DownloadFileComplete",
                "data": json!({
                    "localFilename": format!("/downloads/{SLSKD_FOLDER}/{name}"),
                    "transfer": {"id": id},
                })
                .to_string(),
            })
        })
        .collect();
    let listed = Arc::clone(&dropped);
    Mock::given(matchers::method("GET"))
        .and(matchers::path("/api/v0/transfers/downloads"))
        .respond_with(move |_request: &Request| {
            let dropped = listed.lock().expect("the dropped records lock");
            let files: Vec<Value> = records
                .iter()
                .filter(|(id, _, _)| !dropped.contains(id))
                .map(|(id, name, size)| {
                    json!({
                        "id": id,
                        "filename": format!("{SLSKD_FOLDER}\\{name}"),
                        "state": "Completed, Succeeded",
                        "size": size,
                        "bytesTransferred": size,
                    })
                })
                .collect();
            let listing = if files.is_empty() {
                json!([])
            } else {
                json!([{"username": "peer", "directories": [
                    {"directory": SLSKD_FOLDER, "files": files}
                ]}])
            };
            ResponseTemplate::new(200).set_body_json(listing)
        })
        .mount(&server)
        .await;
    Mock::given(matchers::method("GET"))
        .and(matchers::path("/api/v0/events"))
        .respond_with(ResponseTemplate::new(200).set_body_json(completions))
        .mount(&server)
        .await;
    Mock::given(matchers::method("DELETE"))
        .and(matchers::path_regex(
            r"^/api/v0/transfers/downloads/peer/[^/]+$",
        ))
        .respond_with(move |request: &Request| {
            let removes = request
                .url
                .query_pairs()
                .any(|(name, value)| name == "remove" && value == "true");
            if removes {
                let id = request
                    .url
                    .path_segments()
                    .and_then(Iterator::last)
                    .unwrap_or_default()
                    .to_owned();
                dropped.lock().expect("the dropped records lock").insert(id);
            }
            ResponseTemplate::new(204)
        })
        .mount(&server)
        .await;
    server
}

async fn stage_soulseek_album_grab() -> SoulseekAlbumGrab {
    let lib = TempDir::new().expect("library dir");
    let TestStorage {
        storage,
        dir: db_dir,
    } = storage().await;
    let album_id = seed_artist_and_album(&storage, &lib.path().to_string_lossy()).await;
    let tracklist = [
        (1_u16, "Pigs on the Wing 1"),
        (2, "Dogs"),
        (3, "Pigs (Three Different Ones)"),
    ];
    let provider = provider_with_tracks(
        tracklist
            .iter()
            .map(|(n, title)| track_meta(1, *n, title))
            .collect(),
    );
    let _ = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
    let downloads = TempDir::new().expect("slskd downloads dir");
    let folder = downloads.path().join(SLSKD_FOLDER);
    let files: Vec<(String, u64)> = tracklist
        .iter()
        .map(|(n, title)| {
            let name = format!("{n:02} {title}.flac");
            write_flac(&folder.join(&name), u32::from(*n), title, ALBUM_RG);
            let size = std::fs::metadata(folder.join(&name))
                .expect("the staged file")
                .len();
            (name, size)
        })
        .collect();
    let slskd = slskd_listing_one_batch(&files).await;
    storage
        .download_clients()
        .create(&NewDownloadClient {
            auth_kind: DownloadClientAuthKind::ApiKey,
            password: Some("k".to_owned()),
            downloads_dir: Some(downloads.path().to_string_lossy().into_owned()),
            ..test_util::new_download_client("slskd", DownloadClientKind::Soulseek, &slskd.uri())
        })
        .await
        .expect("store the slskd client");
    let routed = StoredClients::new(
        storage.clone(),
        cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
    )
    .route(&ReleaseUrl::PeerFolder {
        peer: "peer".to_owned(),
        remote_dir: SLSKD_FOLDER.to_owned(),
    })
    .await
    .expect("a peer folder routes to the stored slskd client");
    storage
        .grab_history()
        .insert(&NewGrab {
            download_client: routed.id,
            external_id: Some(SLSKD_BATCH.to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            ..test_util::new_grab("rid-animals", "Pink Floyd - Animals", 100)
        })
        .await
        .expect("grab");
    let (bus, _disp) = quiet_bus();
    let collaborators = Arc::new(collaborators_with(
        &storage,
        provider,
        bus,
        AdapterCache::default(),
    ));
    SoulseekAlbumGrab {
        storage,
        album_id,
        folder,
        client: routed.client,
        collaborators,
        _slskd: slskd,
        _dirs: (lib, db_dir, downloads),
    }
}

#[tokio::test]
async fn an_imported_soulseek_batch_leaves_slskd_with_its_files() {
    let grab = stage_soulseek_album_grab().await;

    import::import_completed_with_client(
        &grab.collaborators,
        grab.client.as_ref(),
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("import tick");

    let landed = grab
        .storage
        .track_files()
        .own_file_paths(grab.album_id)
        .await
        .expect("the album's files");
    assert_eq!(
        (
            Vec::<String>::new(),
            false,
            GrabStatus::Imported,
            vec![true; 3],
        ),
        (
            grab.client
                .queue()
                .await
                .expect("slskd's listing reads")
                .into_iter()
                .map(|item| item.handle.external_id)
                .collect::<Vec<_>>(),
            grab.folder.exists(),
            grab_status(&grab.storage, SLSKD_BATCH).await,
            landed
                .iter()
                .map(|path| Path::new(path).exists())
                .collect::<Vec<_>>(),
        ),
        "the imported batch's files and folder are deleted and every transfer record of \
             it is dropped, so slskd lists it no more; the grab is imported and every track \
             keeps its library file",
    );
    grab.storage.close().await;
}

#[tokio::test]
async fn a_partly_transferred_batch_lands_its_files_then_retires_blocklisted() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
    let collaborators = collaborators(&storage, provider);

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("import tick");

    let grab = storage
        .grab_history()
        .by_external_id(BATCH)
        .await
        .expect("grab lookup")
        .expect("grab row");
    assert_eq!(
        (
            GrabStatus::Failed,
            Some("1 of 2 files did not transfer: 1 rejected by the peer"),
        ),
        (grab.status, grab.failure_reason.as_deref()),
        "the grab fails saying which files did not transfer and why",
    );
    let mut landed = Vec::new();
    let mut failed = Vec::new();
    for track in &tracks {
        if !storage
            .track_files()
            .by_track(track.id)
            .await
            .expect("track files")
            .is_empty()
        {
            landed.push(track.track_number);
        }
        if storage
            .track_history()
            .by_track(track.id)
            .await
            .expect("history")
            .iter()
            .any(|history| history.kind == cider_core::TrackHistoryKind::Failed)
        {
            failed.push(track.track_number);
        }
    }
    assert_eq!(
        (vec![1], Vec::<u16>::new()),
        (landed, failed),
        "the file that arrived lands, and the peer's fault fails no track",
    );
    storage
        .blocklist()
        .expire(0, MatcherVersion::new(cider_import::MATCHER_VERSION + 1))
        .await
        .expect("expire");
    let blocklisted: Vec<(String, String)> = storage
        .blocklist()
        .list()
        .await
        .expect("blocklist")
        .into_iter()
        .map(|entry| (entry.release_id, entry.reason))
        .collect();
    assert_eq!(
        vec![(format!("rid-{BATCH}"), transfer_failed_label(),)],
        blocklisted,
        "the peer's folder is blocklisted, and no matcher bump lifts it",
    );
    assert_eq!(
        vec![(BATCH.to_owned(), true)],
        client
            .removed()
            .into_iter()
            .map(|(handle, delete_files)| (handle.external_id, delete_files))
            .collect::<Vec<_>>(),
        "the batch is removed with its files once the import pass is done",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_partly_transferred_batch_leaves_no_matcher_verdict_on_its_copy() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
    let collaborators = collaborators(&storage, provider);

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("import tick");

    assert_eq!(
        Vec::<String>::new(),
        storage
            .grab_history()
            .judged_releases(album_id, MatcherVersion::new(cider_import::MATCHER_VERSION))
            .await
            .expect("judged releases")
            .into_iter()
            .map(|judged| judged.release_id)
            .collect::<Vec<_>>(),
        "the retired batch leaves no matcher verdict on the album",
    );
    crate::reconcile::expire_blocklist(
        &storage,
        Timestamp::now() + SignedDuration::from_hours(24 * 14),
    )
    .await;
    assert!(
        !storage
            .blocklist()
            .release_ids()
            .await
            .expect("release_ids")
            .contains(&format!("rid-{BATCH}")),
        "the copy's entry expires after fourteen days, and nothing else bars it",
    );
    storage.close().await;
}

fn transfer_failed_label() -> String {
    DrainReason::TransferFailed {
        failures: one_file_refused(),
        remove_failed: Fact::Known(true),
    }
    .stored()
    .to_string()
}

#[tokio::test]
async fn a_batch_whose_file_timed_out_asks_the_peer_again_once_before_it_retires() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
    let timed_out = TransferFailures::of([TransferOutcome::Transferred, TransferOutcome::TimedOut])
        .expect("one timed-out file");
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_partially_completed(BATCH, "Animals", arrived.1, timed_out);
    let collaborators = collaborators(&storage, provider);
    let mut tracker = ZeroProgressTracker::default();

    import::import_completed_with_client(&collaborators, &client, &mut tracker)
        .await
        .expect("retry tick");
    let after_the_retry = (
        grab_status(&storage, BATCH).await,
        client
            .resumed()
            .into_iter()
            .map(|handle| handle.external_id)
            .collect::<Vec<_>>(),
    );
    import::import_completed_with_client(&collaborators, &client, &mut tracker)
        .await
        .expect("judging tick");

    assert_eq!(
        (
            (GrabStatus::Grabbed, vec![BATCH.to_owned()]),
            GrabStatus::Failed,
            1,
        ),
        (
            after_the_retry,
            grab_status(&storage, BATCH).await,
            client.resumed().len(),
        ),
        "the first tick asks the peer again and waits; the batch ended again, the grab retires",
    );
    storage.close().await;
}

// Every transfer has ended, so no later tick can bring more.
#[tokio::test]
async fn a_partly_transferred_batch_that_lands_nothing_retires_on_its_first_tick() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
    let collaborators = collaborators(&storage, provider);

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("import tick");

    let reasons: Vec<String> = storage
        .blocklist()
        .list()
        .await
        .expect("blocklist")
        .into_iter()
        .map(|entry| entry.reason)
        .collect();
    assert_eq!(
        (GrabStatus::Failed, vec![transfer_failed_label()],),
        (grab_status(&storage, BATCH).await, reasons),
        "the grab fails and the peer's folder is blocklisted on the first tick",
    );
    storage.close().await;
}

// cider deletes nothing it did not grab.
#[tokio::test]
async fn a_partly_transferred_batch_cider_never_grabbed_is_left_on_the_client() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
    let collaborators = collaborators(&storage, provider);

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("import tick");

    assert_eq!(
        (Vec::<(String, bool)>::new(), 0),
        (
            client
                .removed()
                .into_iter()
                .map(|(handle, delete_files)| (handle.external_id, delete_files))
                .collect::<Vec<_>>(),
            storage.blocklist().list().await.expect("blocklist").len(),
        ),
        "a batch with no grab behind it is neither removed nor blocklisted",
    );
    storage.close().await;
}

// A partly refused batch behind an open grab with no library target — a
// raw `/api/grab` of a `slsk://` folder — that lands nothing
// retires like a targeted one: the grab fails, the peer's folder is
// blocklisted and the batch is removed. Left open, nothing else would
// ever close it: the reconciler leaves a batch that reads completed.
#[tokio::test]
async fn an_untargeted_partly_transferred_batch_that_lands_nothing_retires() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_untargeted_grab(&storage, BATCH).await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
    let collaborators = collaborators(&storage, provider);

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("import tick");

    let reasons: Vec<String> = storage
        .blocklist()
        .list()
        .await
        .expect("blocklist")
        .into_iter()
        .map(|entry| entry.reason)
        .collect();
    assert_eq!(
        (
            GrabStatus::Failed,
            vec![transfer_failed_label()],
            vec![(BATCH.to_owned(), true)],
        ),
        (
            grab_status(&storage, BATCH).await,
            reasons,
            client
                .removed()
                .into_iter()
                .map(|(handle, delete_files)| (handle.external_id, delete_files))
                .collect::<Vec<_>>(),
        ),
        "the open untargeted grab fails, its folder is blocklisted and the batch removed",
    );
    storage.close().await;
}

// With no album there is no missing track to hold it to.
#[tokio::test]
async fn an_untargeted_partly_transferred_batch_that_lands_files_is_imported() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_untargeted_grab(&storage, BATCH).await;
    let dl = TempDir::new().expect("download dir");
    let release = dl.path().join("Animals (1977) [FLAC]");
    write_flac(
        &release.join("01 Pigs on the Wing 1.flac"),
        1,
        "Pigs on the Wing 1",
        ALBUM_RG,
    );
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_partially_completed(BATCH, "Animals", release, one_file_refused());
    let collaborators = collaborators(&storage, provider);

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("import tick");

    assert_eq!(
        (GrabStatus::Imported, 0),
        (
            grab_status(&storage, BATCH).await,
            storage.blocklist().list().await.expect("blocklist").len(),
        ),
        "an untargeted batch that landed files is imported, not blocklisted",
    );
    storage.close().await;
}

// Nothing else would ever close it: the reconciler leaves a completed batch,
// and the zero-progress retirement needs an album.
#[tokio::test]
async fn an_untargeted_completed_batch_that_lands_nothing_retires_once_its_grab_is_a_day_old() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, _album_id, tracks, provider, _dirs) = seed_populated_album().await;
    insert_untargeted_grab(&storage, BATCH).await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed(BATCH, "Animals", arrived.1);
    let collaborators = collaborators(&storage, provider);

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("import tick");

    let mut history = Vec::new();
    for track in &tracks {
        history.extend(
            storage
                .track_history()
                .by_track(track.id)
                .await
                .expect("history"),
        );
    }
    let grab = storage
        .grab_history()
        .by_external_id(BATCH)
        .await
        .expect("grab lookup")
        .expect("grab row");
    assert_eq!(
        (
            GrabStatus::Failed,
            Some(
                DrainReason::UntargetedUnimported {
                    remove_failed: Fact::Known(true),
                }
                .stored()
                .to_string(),
            ),
            0,
            0,
            vec![(BATCH.to_owned(), true)],
        ),
        (
            grab.status,
            grab.failure_reason,
            storage.blocklist().list().await.expect("blocklist").len(),
            history.len(),
            removed_handles(&client),
        ),
        "the day-old untargeted grab fails unblocklisted, with no track history, and the batch is removed",
    );
    storage.close().await;
}

// A raw grab made before its album is in the library still imports once the
// album is added.
#[tokio::test]
async fn an_untargeted_completed_batch_younger_than_a_day_stays_open() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_untargeted_grab_at(
        &storage,
        BATCH,
        Timestamp::now().as_second() - import::UNTARGETED_IMPORT_GRACE_SECS + 3_600,
    )
    .await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed(BATCH, "Animals", arrived.1);
    let collaborators = collaborators(&storage, provider);

    run_import_ticks(&collaborators, &client, ZERO_PROGRESS_RETIRE_TICKS + 1).await;

    assert_eq!(
        (GrabStatus::Grabbed, Vec::<(String, bool)>::new()),
        (grab_status(&storage, BATCH).await, removed_handles(&client)),
        "a grab inside the grace stays open and its batch stays on the client",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_untargeted_batch_retires_once_its_grab_is_exactly_the_grace_old() {
    const AT_GRACE: &str = "slsk://peer/Animals";
    const YOUNGER: &str = "slsk://peer/Meddle";
    let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    let now = Timestamp::now();
    let grace_start = now.as_second() - import::UNTARGETED_IMPORT_GRACE_SECS;
    insert_untargeted_grab_at(&storage, AT_GRACE, grace_start).await;
    insert_untargeted_grab_at(&storage, YOUNGER, grace_start + 1).await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed(AT_GRACE, "Animals", arrived.1.clone());
    client.add_completed(YOUNGER, "Meddle", arrived.1);
    let collaborators = collaborators(&storage, provider);

    for item in DownloadClient::queue(&client).await.expect("queue") {
        let grab = grab_of(&storage, &item.handle.external_id).await;
        import::retire_stale_untargeted_batch(
            &completed_download(&collaborators, &client, &item, now),
            Some(&grab),
        )
        .await;
    }

    assert_eq!(
        (
            GrabStatus::Failed,
            GrabStatus::Grabbed,
            vec![(AT_GRACE.to_owned(), true)],
        ),
        (
            grab_status(&storage, AT_GRACE).await,
            grab_status(&storage, YOUNGER).await,
            removed_handles(&client),
        ),
        "the grab at the grace retires and its batch is removed; the one a second younger stays",
    );
    storage.close().await;
}

// The movie and TV loops claim it too, and may still import it.
#[tokio::test]
async fn an_untargeted_completed_torrent_that_lands_nothing_is_left_alone() {
    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
    let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_untargeted_grab(&storage, HASH).await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed(HASH, "Animals", arrived.1);
    let collaborators = collaborators(&storage, provider);

    run_import_ticks(&collaborators, &client, ZERO_PROGRESS_RETIRE_TICKS + 1).await;

    assert_eq!(
        (GrabStatus::Grabbed, Vec::<(String, bool)>::new()),
        (grab_status(&storage, HASH).await, removed_handles(&client)),
        "the music loop neither retires nor removes an untargeted torrent",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_completed_batch_cider_never_grabbed_that_lands_nothing_is_left_on_the_client() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed(BATCH, "Animals", arrived.1);
    let collaborators = collaborators(&storage, provider);

    run_import_ticks(&collaborators, &client, ZERO_PROGRESS_RETIRE_TICKS + 1).await;

    assert_eq!(
        (Vec::<(String, bool)>::new(), 0),
        (
            removed_handles(&client),
            storage.blocklist().list().await.expect("blocklist").len(),
        ),
        "a batch with no grab behind it is neither removed nor blocklisted",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_untargeted_completed_batch_stays_on_the_client_while_failed_downloads_are_kept() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_untargeted_grab(&storage, BATCH).await;
    let settings = storage
        .reconcile_settings()
        .get()
        .await
        .expect("reconcile settings");
    storage
        .reconcile_settings()
        .put(
            &cider_storage::ReconcileSettingsUpdate {
                reconcile_enabled: settings.reconcile_enabled,
                reconcile_interval_secs: settings.reconcile_interval_secs,
                stall_ttl_secs: settings.stall_ttl_secs,
                removal_grace_secs: settings.removal_grace_secs,
                soulseek_removal_grace_secs: settings.soulseek_removal_grace_secs,
                remove_failed_from_client: false,
                orphan_tmp_min_age_secs: settings.orphan_tmp_min_age_secs,
                orphan_sweep_interval_secs: settings.orphan_sweep_interval_secs,
            },
            0,
        )
        .await
        .expect("keep failed downloads");
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed(BATCH, "Animals", arrived.1);
    let collaborators = collaborators(&storage, provider);

    run_import_ticks(&collaborators, &client, 2).await;

    assert_eq!(
        (GrabStatus::Failed, Vec::<(String, bool)>::new()),
        (grab_status(&storage, BATCH).await, removed_handles(&client)),
        "the grab retires and the batch stays on the client",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_untargeted_completed_batch_that_lands_files_is_imported() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, _album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_untargeted_grab(&storage, BATCH).await;
    let dl = TempDir::new().expect("download dir");
    let release = dl.path().join("Animals (1977) [FLAC]");
    write_flac(
        &release.join("01 Pigs on the Wing 1.flac"),
        1,
        "Pigs on the Wing 1",
        ALBUM_RG,
    );
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed(BATCH, "Animals", release);
    let collaborators = collaborators(&storage, provider);

    run_import_ticks(&collaborators, &client, 1).await;

    assert_eq!(
        (GrabStatus::Imported, 0),
        (
            grab_status(&storage, BATCH).await,
            storage.blocklist().list().await.expect("blocklist").len(),
        ),
        "an untargeted batch that landed files is imported, not retired",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_partly_transferred_batch_stays_on_the_client_while_failed_downloads_are_kept() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
    let settings = storage
        .reconcile_settings()
        .get()
        .await
        .expect("reconcile settings");
    storage
        .reconcile_settings()
        .put(
            &cider_storage::ReconcileSettingsUpdate {
                reconcile_enabled: settings.reconcile_enabled,
                reconcile_interval_secs: settings.reconcile_interval_secs,
                stall_ttl_secs: settings.stall_ttl_secs,
                removal_grace_secs: settings.removal_grace_secs,
                soulseek_removal_grace_secs: settings.soulseek_removal_grace_secs,
                remove_failed_from_client: false,
                orphan_tmp_min_age_secs: settings.orphan_tmp_min_age_secs,
                orphan_sweep_interval_secs: settings.orphan_sweep_interval_secs,
            },
            0,
        )
        .await
        .expect("keep failed downloads");
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
    let collaborators = collaborators(&storage, provider);
    let mut zero_progress = ZeroProgressTracker::default();

    for _ in 0..=ZERO_PROGRESS_RETIRE_TICKS {
        import::import_completed_with_client(&collaborators, &client, &mut zero_progress)
            .await
            .expect("import tick");
    }

    assert_eq!(
        (GrabStatus::Failed, 1, Vec::<(String, bool)>::new()),
        (
            grab_status(&storage, BATCH).await,
            storage.blocklist().list().await.expect("blocklist").len(),
            client
                .removed()
                .into_iter()
                .map(|(handle, delete_files)| (handle.external_id, delete_files))
                .collect::<Vec<_>>(),
        ),
        "the grab retires blocklisted, and the batch stays on the client across later ticks",
    );
    storage.close().await;
}

// The refused file is audio outside the tracklist.
#[tokio::test]
async fn a_partly_transferred_batch_that_lands_the_whole_album_is_imported() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1"), (2, "Dogs")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
    let collaborators = collaborators(&storage, provider);

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("import tick");

    assert_eq!(
        (GrabStatus::Imported, 0),
        (
            grab_status(&storage, BATCH).await,
            storage.blocklist().list().await.expect("blocklist").len(),
        ),
        "a batch that landed every track of its album is imported, not blocklisted",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_partial_batch_that_landed_files_whose_album_cannot_be_read_is_neither_finalized_nor_retired()
 {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
    let client = FakeDownloadClient::new();
    client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
    let collaborators = collaborators(&storage, provider);

    let outcomes = settle_with_the_album_tracks_unreadable(&collaborators, &client, BATCH).await;

    let landed = outcomes
        .iter()
        .filter(|outcome| {
            matches!(
                outcome,
                cider_import::music::MusicImportOutcome::Imported { .. }
            )
        })
        .count();
    assert_eq!(
        (1, GrabStatus::Grabbed, 0, Vec::new()),
        (
            landed,
            grab_status(&storage, BATCH).await,
            storage.blocklist().list().await.expect("blocklist").len(),
            client.removed(),
        ),
        "a partly transferred batch that landed a file, settled while its album's \
             tracks cannot be read, is neither imported nor retired: its grab stays open, \
             nothing is blocklisted and the batch stays on its client",
    );
    storage.close().await;
}

// The deferred pass landed the files, so the next pass finds them held and
// imports nothing; the album's completeness still decides it.
#[tokio::test]
async fn a_partial_batch_deferred_after_landing_the_whole_album_is_imported_next_tick() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1"), (2, "Dogs")]);
    let client = FakeDownloadClient::new();
    client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
    let collaborators = collaborators(&storage, provider);
    settle_with_the_album_tracks_unreadable(&collaborators, &client, BATCH).await;
    let deferred = (
        grab_status(&storage, BATCH).await,
        storage.blocklist().list().await.expect("blocklist").len(),
    );
    cider_test_support::fault::rename_column(
        &storage,
        "tracks",
        "edition_extra_unreadable",
        "edition_extra",
    )
    .await;

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("import tick");

    assert_eq!(
        ((GrabStatus::Grabbed, 0), GrabStatus::Imported, 0),
        (
            deferred,
            grab_status(&storage, BATCH).await,
            storage.blocklist().list().await.expect("blocklist").len(),
        ),
        "a partly transferred batch deferred after landing every track of its album \
             is imported on the next tick, not retired or blocklisted",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_partly_transferred_batch_missing_only_an_optional_track_is_imported() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
    let dogs = tracks
        .iter()
        .find(|track| track.title == "Dogs")
        .expect("the seeded album lists Dogs")
        .id;
    storage
        .tracks()
        .mark_edition_extras(album_id, &[dogs], at(20_000))
        .await
        .expect("Dogs is marked optional");
    insert_album_grab(&storage, album_id, BATCH, GrabStatus::Grabbed).await;
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
    let collaborators = collaborators(&storage, provider);

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("import tick");

    assert_eq!(
        (GrabStatus::Imported, 0),
        (
            grab_status(&storage, BATCH).await,
            storage.blocklist().list().await.expect("blocklist").len(),
        ),
        "a batch that landed every wanted track of its album is imported, not blocklisted",
    );
    storage.close().await;
}

// The reconciler's errored-batch sweep never sees it: it reads as completed.
#[tokio::test]
async fn a_partly_transferred_batch_whose_grab_already_failed_is_removed() {
    const BATCH: &str = "slsk://peer/Animals";
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, BATCH, GrabStatus::Failed).await;
    storage
        .albums()
        .update(
            album_id,
            &cider_storage::AlbumUpdate {
                monitored: Some(false),
                ..cider_storage::AlbumUpdate::default()
            },
        )
        .await
        .expect("unmonitor album");
    let arrived = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_partially_completed(BATCH, "Animals", arrived.1, one_file_refused());
    let collaborators = collaborators(&storage, provider);

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("import tick");

    assert_eq!(
        vec![(BATCH.to_owned(), true)],
        client
            .removed()
            .into_iter()
            .map(|(handle, delete_files)| (handle.external_id, delete_files))
            .collect::<Vec<_>>(),
        "the retired batch is removed with its files",
    );
    storage.close().await;
}
