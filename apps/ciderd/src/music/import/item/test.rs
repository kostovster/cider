use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use tempfile::TempDir;

use cider_core::{FailureReason, GrabStatus, Track};
use cider_storage::{ActivitySubject, MatcherVersion, Storage};
use cider_test_support::FakeDownloadClient;
use cider_test_support::activity_events::activity_events;

use crate::music::import;
use crate::music::import::settle::DrainReason;
use crate::music::import::test::{
    ITEM_FILE, album_failed_rows, album_history_rows, cover_track_with, removed_handles,
    run_import_ticks, write_item_flac_lasting,
};
use crate::music::test::{
    ALBUM_RG, album_grab_id, collaborators, grab_of, grab_status, insert_album_grab, mapped,
    seed_populated_album, write_flac,
};
use crate::music::{DownloadKey, MusicCollaborators, manual_import};

const ITEM: &str = "slsk://peer/Late Night Tales";

struct ItemGrabbed {
    storage: Storage,
    album_id: i64,
    tracks: Vec<Track>,
    grab_id: i64,
    folder: PathBuf,
    client: FakeDownloadClient,
    collaborators: Arc<MusicCollaborators>,
    library: TempDir,
    _db: TempDir,
    download: TempDir,
}

async fn item_grabbed(status: GrabStatus) -> ItemGrabbed {
    item_grabbed_selecting(status, ITEM_FILE).await
}

async fn item_grabbed_selecting(status: GrabStatus, file: &str) -> ItemGrabbed {
    let (storage, album_id, tracks, provider, dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, ITEM, status).await;
    cover_track_with(&storage, ITEM, tracks[0].id, file).await;
    let dl = TempDir::new().expect("download dir");
    let folder = dl.path().join("Late Night Tales");
    std::fs::create_dir_all(&folder).expect("mkdir the folder");
    let client = FakeDownloadClient::new();
    client.add_completed(ITEM, "Late Night Tales", folder.clone());
    ItemGrabbed {
        grab_id: album_grab_id(&storage, ITEM).await,
        collaborators: collaborators(&storage, provider),
        storage,
        album_id,
        tracks,
        folder,
        client,
        library: dirs.0,
        _db: dirs.1,
        download: dl,
    }
}

fn write_item_flac(path: &Path, title: &str) {
    write_item_flac_lasting(path, title, Duration::from_secs(200));
}

#[derive(Debug, PartialEq, Eq)]
struct ItemCells {
    status: GrabStatus,
    failure_reason: Option<String>,
    blocklist_entries: usize,
    failed_track_rows: usize,
    matcher_version: Option<i64>,
    removed: Vec<(String, bool)>,
}

impl ItemCells {
    fn removed_with(status: GrabStatus, failure_reason: Option<String>) -> Self {
        Self {
            status,
            failure_reason,
            blocklist_entries: 0,
            failed_track_rows: 0,
            matcher_version: None,
            removed: vec![(ITEM.to_owned(), true)],
        }
    }

    fn judged(self) -> Self {
        Self {
            matcher_version: Some(cider_import::MATCHER_VERSION),
            ..self
        }
    }
}

async fn item_cells(grabbed: &ItemGrabbed) -> ItemCells {
    let grab = grabbed
        .storage
        .grab_history()
        .by_id(grabbed.grab_id)
        .await
        .expect("the grab reads")
        .expect("the grab exists");
    ItemCells {
        status: grab.status,
        failure_reason: grab.failure_reason,
        blocklist_entries: grabbed
            .storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .len(),
        failed_track_rows: album_failed_rows(&grabbed.storage, grabbed.album_id).await,
        matcher_version: cider_test_support::grab_verdict::matcher_version(
            &grabbed.storage,
            grabbed.grab_id,
        )
        .await,
        removed: removed_handles(&grabbed.client),
    }
}

async fn holds_file(storage: &Storage, track_id: i64) -> bool {
    !storage
        .track_files()
        .by_track(track_id)
        .await
        .expect("files")
        .is_empty()
}

#[tokio::test]
async fn a_landed_item_download_leaves_its_client_while_the_album_misses_other_tracks() {
    let grabbed = item_grabbed(GrabStatus::Grabbed).await;
    write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");

    run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

    assert_eq!(
        (
            ItemCells::removed_with(GrabStatus::Imported, None),
            (true, false),
        ),
        (
            item_cells(&grabbed).await,
            (
                holds_file(&grabbed.storage, grabbed.tracks[0].id).await,
                holds_file(&grabbed.storage, grabbed.tracks[1].id).await,
            ),
        ),
        "the item lands, its grab imports, and its download leaves the client although the \
             album still misses Dogs",
    );
    grabbed.storage.close().await;
}

#[tokio::test]
async fn an_item_download_goes_to_its_open_grab_once_a_newer_one_failed() {
    let grabbed = item_grabbed(GrabStatus::Grabbed).await;
    write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");
    insert_album_grab(
        &grabbed.storage,
        grabbed.album_id,
        ITEM,
        GrabStatus::Grabbed,
    )
    .await;
    // The folder holds no such file, so the newer grab fails.
    cover_track_with(&grabbed.storage, ITEM, grabbed.tracks[1].id, "06 Dogs.flac").await;

    run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;
    let after_the_newer = (
        grab_status(&grabbed.storage, ITEM).await,
        removed_handles(&grabbed.client),
    );
    run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

    assert_eq!(
        (
            (GrabStatus::Failed, Vec::new()),
            ItemCells::removed_with(GrabStatus::Imported, None),
        ),
        (after_the_newer, item_cells(&grabbed).await),
        "the download the older grab waits on is kept, then serves it and leaves",
    );
    grabbed.storage.close().await;
}

#[tokio::test]
async fn an_item_import_writes_no_failed_row_on_the_album_s_other_tracks() {
    let grabbed = item_grabbed(GrabStatus::Grabbed).await;
    write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");

    run_import_ticks(&grabbed.collaborators, &grabbed.client, 2).await;

    assert_eq!(
        (0, vec![cider_core::TrackHistoryKind::Imported]),
        (
            album_failed_rows(&grabbed.storage, grabbed.album_id).await,
            album_history_rows(&grabbed.storage, grabbed.album_id)
                .await
                .into_iter()
                .map(|row| row.kind)
                .collect::<Vec<_>>(),
        ),
        "the item's track gets its Imported row, and the file-less Dogs no gap failure",
    );
    grabbed.storage.close().await;
}

#[tokio::test]
async fn a_terminal_item_download_is_never_rewalked_by_the_album_matcher() {
    let grabbed = item_grabbed(GrabStatus::Failed).await;
    for (n, title) in [(1u32, "Pigs on the Wing 1"), (2, "Dogs")] {
        write_flac(
            &grabbed.folder.join(format!("{n:02} {title}.flac")),
            n,
            title,
            ALBUM_RG,
        );
    }

    run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

    assert_eq!(
        (
            ItemCells::removed_with(GrabStatus::Failed, None),
            (false, false),
        ),
        (
            item_cells(&grabbed).await,
            (
                holds_file(&grabbed.storage, grabbed.tracks[0].id).await,
                holds_file(&grabbed.storage, grabbed.tracks[1].id).await,
            ),
        ),
        "an ended item grab's download is removed, its folder never matched to the album",
    );
    grabbed.storage.close().await;
}

#[tokio::test]
async fn an_item_grab_that_holds_no_wanted_track_fails_for_that_track_only() {
    let grabbed = item_grabbed(GrabStatus::Grabbed).await;
    write_item_flac(&grabbed.folder.join(ITEM_FILE), "Echoes");

    run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

    assert_eq!(
        (
            ItemCells::removed_with(
                GrabStatus::Failed,
                Some("the download holds no copy of the wanted track".to_owned()),
            )
            .judged(),
            0,
        ),
        (
            item_cells(&grabbed).await,
            grabbed
                .storage
                .grab_history()
                .judged_releases(
                    grabbed.album_id,
                    MatcherVersion::new(cider_import::MATCHER_VERSION),
                )
                .await
                .expect("judged releases")
                .len(),
        ),
        "the grab fails at once, judged on its own row, its download removed, with no \
             blocklist entry, no Failed row and nothing judged for the album",
    );
    grabbed.storage.close().await;
}

#[tokio::test]
async fn an_item_download_whose_files_vanished_retires_without_a_blocklist_entry() {
    let grabbed = item_grabbed(GrabStatus::Grabbed).await;

    run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

    assert_eq!(
        ItemCells::removed_with(
            GrabStatus::Failed,
            Some(DrainReason::SourceGone.stored().to_string())
        ),
        item_cells(&grabbed).await,
        "a selected file gone from the download retires the grab with no blocklist entry \
             and no Failed row, and the download is removed",
    );
    grabbed.storage.close().await;
}

#[tokio::test]
async fn an_item_download_with_no_importable_audio_writes_no_blocklist_row() {
    const AIFF: &str = "05 Pigs on the Wing 1.aiff";
    let grabbed = item_grabbed_selecting(GrabStatus::Grabbed, AIFF).await;
    std::fs::write(grabbed.folder.join(AIFF), b"FORM").expect("aiff");
    let mut zero_progress = super::ZeroProgressTracker::default();
    let mut open = Vec::new();
    for _ in 0..super::ZERO_PROGRESS_RETIRE_TICKS {
        open.push(grab_status(&grabbed.storage, ITEM).await);
        import::import_completed_with_client(
            &grabbed.collaborators,
            &grabbed.client,
            &mut zero_progress,
        )
        .await
        .expect("import tick");
    }

    assert_eq!(
        (
            vec![GrabStatus::Grabbed; 3],
            ItemCells::removed_with(
                GrabStatus::Failed,
                Some(DrainReason::NoImportableAudio.stored().to_string()),
            ),
        ),
        (open, item_cells(&grabbed).await),
        "a download whose selected files cider never imports retires at the zero-progress \
             ceiling with no blocklist entry and no Failed row",
    );
    grabbed.storage.close().await;
}

#[tokio::test]
async fn an_item_whose_name_another_file_holds_fails_without_a_verdict() {
    let grabbed = item_grabbed(GrabStatus::Grabbed).await;
    write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");
    let taken = cider_import::album_destination_dir(
        grabbed.library.path(),
        "Pink Floyd",
        "Animals",
        Some(1977),
        false,
        None,
    )
    .join("01 - Pigs on the Wing 1.flac");
    write_flac(&taken, 1, "An unrecorded file the operator kept", ALBUM_RG);

    run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

    assert_eq!(
        (
            ItemCells::removed_with(
                GrabStatus::Failed,
                Some(
                    super::ItemEnd::NotLanded { name_taken: true }
                        .stored()
                        .to_string()
                ),
            ),
            false,
            true,
        ),
        (
            item_cells(&grabbed).await,
            holds_file(&grabbed.storage, grabbed.tracks[0].id).await,
            taken.exists(),
        ),
        "the grab fails with no verdict, no blocklist entry and no Failed row, its download \
             is removed, and the file holding the name stays",
    );
    grabbed.storage.close().await;
}

#[tokio::test]
async fn an_item_takes_its_name_from_an_unreadable_file_once_it_is_recorded() {
    let grabbed = item_grabbed(GrabStatus::Grabbed).await;
    write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");
    let name = cider_import::album_destination_dir(
        grabbed.library.path(),
        "Pink Floyd",
        "Animals",
        Some(1977),
        false,
        None,
    )
    .join("01 - Pigs on the Wing 1.flac");
    std::fs::create_dir_all(name.parent().expect("the album folder")).expect("mkdir");
    std::fs::write(&name, b"a FLAC download stopped before its stream").expect("write");

    run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

    let recorded: Vec<String> = grabbed
        .storage
        .track_files()
        .by_track(grabbed.tracks[0].id)
        .await
        .expect("files")
        .into_iter()
        .map(|file| file.path)
        .collect();
    let settled: Vec<String> =
        activity_events(&grabbed.storage, ActivitySubject::Album(grabbed.album_id))
            .await
            .into_iter()
            .filter(|event| event.kind == "copy_settled")
            .map(|event| event.reason)
            .collect();
    assert_eq!(
        (
            ItemCells::removed_with(GrabStatus::Imported, None),
            vec![name.display().to_string()],
            true,
            vec!["removed_partial".to_owned()],
            false,
        ),
        (
            item_cells(&grabbed).await,
            recorded,
            cider_import::music::parse::read_tags(&name)
                .await
                .expect("tags")
                .quality
                .is_some(),
            settled,
            name.with_file_name("01 - Pigs on the Wing 1 (1).flac")
                .exists(),
        ),
        "the download lands and is recorded beside the unreadable file, which then goes as \
             its partial, and the track's file takes the name",
    );
    grabbed.storage.close().await;
}

#[tokio::test]
async fn a_track_delete_retired_item_grab_s_download_leaves_its_client() {
    let grabbed = item_grabbed(GrabStatus::Grabbed).await;
    write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");
    grabbed
        .storage
        .tracks()
        .delete(grabbed.tracks[0].id, Timestamp::now())
        .await
        .expect("the track is deleted");

    run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

    assert_eq!(
        ItemCells::removed_with(
            GrabStatus::Failed,
            Some(FailureReason::TrackDeleted.to_string()),
        ),
        item_cells(&grabbed).await,
        "the track delete retires the item grab with no blocklist entry or Failed row, and \
             the music loop's next tick removes its download",
    );
    grabbed.storage.close().await;
}

#[tokio::test]
async fn a_manual_import_of_an_item_grab_s_download_writes_no_failed_row() {
    let grabbed = item_grabbed(GrabStatus::Grabbed).await;
    write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");
    grabbed
        .client
        .set_default_save_path(grabbed.download.path().to_path_buf());
    let grab = grab_of(&grabbed.storage, ITEM).await;
    let files = manual_import::files_with_client(
        &grabbed.collaborators,
        &grabbed.client,
        grabbed.album_id,
        ITEM,
    )
    .await
    .expect("listing");

    manual_import::import_with_client(
        &grabbed.collaborators,
        &grabbed.client,
        grabbed.album_id,
        &grab,
        &DownloadKey::of_grab(&grab).expect("the grab names its download"),
        &[mapped(&files, 0, grabbed.tracks[0].id)],
        Timestamp::now(),
    )
    .await
    .expect("manual import");
    run_import_ticks(&grabbed.collaborators, &grabbed.client, 1).await;

    assert_eq!(
        ItemCells::removed_with(GrabStatus::Imported, None),
        item_cells(&grabbed).await,
        "the hand import settles the item grab with no Failed row on the album's other \
             track, and the next tick removes its download",
    );
    grabbed.storage.close().await;
}

#[tokio::test]
async fn an_item_pass_reports_its_artist_changed_once() {
    let grabbed = item_grabbed(GrabStatus::Grabbed).await;
    write_item_flac(&grabbed.folder.join(ITEM_FILE), "Pigs on the Wing 1");
    let artist_id = grabbed
        .storage
        .albums()
        .by_id(grabbed.album_id)
        .await
        .expect("album read")
        .expect("the album")
        .artist_id;

    let changed = import::import_completed_with_client(
        &grabbed.collaborators,
        &grabbed.client,
        &mut super::ZeroProgressTracker::default(),
    )
    .await
    .expect("import tick");

    assert_eq!(
        BTreeSet::from([artist_id]),
        changed,
        "an item pass that landed a file names its album's artist once",
    );
    grabbed.storage.close().await;
}
