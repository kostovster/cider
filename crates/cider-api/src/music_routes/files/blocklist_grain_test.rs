#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use axum::extract::{Path, State};
use cider_common::api::AppQuery;
use cider_core::{GrabStatus, GrabTargetKind, ReleaseType};
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{GrabTarget, GrabbedBy, NewAlbum, NewGrab, NewGrabTrack, NewTrack, Storage};
use cider_test_support::file_grab_link::FileTable;

use super::list_album_files;
use super::test::{delete_album_file, library_root, searching_library, seeded_album, seeded_file};
use crate::file_delete::{DeleteFileOutcome, DeleteFileParams};
use crate::ws::EventHub;

const BLOCKLISTED: DeleteFileOutcome = DeleteFileOutcome::BLOCKLISTED;
const UNRESOLVED: DeleteFileOutcome = DeleteFileOutcome::UNRESOLVED;
const MISSING_GRAB_ID: i64 = 999;

fn blocklisting(listed: &std::path::Path) -> AppQuery<DeleteFileParams> {
    DeleteFileParams::echoing(false, true, &listed.to_string_lossy())
}

#[tokio::test]
async fn deleting_a_track_file_blocklists_the_albums_release() {
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    let landed = album_grab(&storage, album, "rid-album", GrabStatus::Imported, 1_000).await;
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
    link_file(&storage, file_id, Some(landed)).await;

    let outcome = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        blocklisting(&path),
    )
    .await
    .expect("delete");

    assert!(outcome.0.blocklisted);
    let listed = storage.blocklist().list().await.expect("blocklist");
    assert_eq!(1, listed.len());
    assert_eq!("rid-album", listed[0].release_id);
    assert_eq!(Some("mixtapetorrent".to_owned()), listed[0].indexer);
}

#[tokio::test]
async fn blocking_the_release_of_a_file_grabbed_for_one_track_bars_it_for_that_track_alone() {
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    // Grabbed for another album, whose merge into this one brought the file here.
    let artist_id = storage
        .albums()
        .by_id(album)
        .await
        .expect("by_id")
        .expect("the album")
        .artist_id;
    let merged = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: None,
            title: "Animals (Remastered)".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("the other album")
        .id;
    let its_track = seeded_second_track(&storage, merged).await;
    let landed = album_grab(&storage, merged, "rid-mix", GrabStatus::Imported, 1_000).await;
    let _recorded = storage
        .grab_tracks()
        .insert(&NewGrabTrack {
            grab_id: landed,
            track_id: its_track,
            file: "05 - Pigs.flac",
        })
        .await
        .expect("the item grab's track");
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
    link_file(&storage, file_id, Some(landed)).await;
    let listed = list_album_files(State(storage.clone()), Path(album))
        .await
        .expect("the files list");

    let outcome = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        blocklisting(&path),
    )
    .await
    .expect("delete");

    assert_eq!(
        (
            vec![true],
            DeleteFileOutcome::BARRED_FOR_TRACK,
            Vec::<String>::new(),
            vec!["rid-mix".to_owned()],
        ),
        (
            listed.0.iter().map(|file| file.grabbed_alone).collect(),
            outcome.0,
            blocklisted_releases(&storage).await,
            storage
                .grab_refusals()
                .barred_for_track(track, i64::MAX)
                .await
                .expect("the track's barred copies"),
        ),
    );
}

#[tokio::test]
async fn an_album_with_no_landed_grab_reports_the_opt_in_found_nothing() {
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;

    let outcome = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        blocklisting(&path),
    )
    .await
    .expect("delete");

    assert!(!outcome.0.blocklisted);
    assert!(outcome.0.blocklist_unresolved);
    assert!(
        storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .is_empty()
    );
}

#[tokio::test]
async fn a_failed_blocklist_write_rolls_back_the_row_delete_and_history() {
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    let landed = album_grab(&storage, album, "rid-album", GrabStatus::Imported, 1_000).await;
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
    link_file(&storage, file_id, Some(landed)).await;
    let before = (
        storage.track_files().by_id(file_id).await.expect("by_id"),
        storage
            .track_history()
            .by_track(track)
            .await
            .expect("history"),
        storage.blocklist().list().await.expect("blocklist"),
    );
    cider_test_support::fail_inserts(&storage, "download_blocklist").await;

    let err = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        blocklisting(&path),
    )
    .await
    .expect_err("a delete whose blocklist write fails reports an error");
    assert!(
        err.status().is_server_error(),
        "a failed blocklist write answers 5xx, got {}",
        err.status()
    );
    assert_eq!(
        before,
        (
            storage.track_files().by_id(file_id).await.expect("by_id"),
            storage
                .track_history()
                .by_track(track)
                .await
                .expect("history"),
            storage.blocklist().list().await.expect("blocklist"),
        ),
        "a delete whose blocklist write fails keeps the file row and adds no history row",
    );
}

#[tokio::test]
async fn deleting_a_track_file_blocklists_that_files_release_not_the_albums_newest() {
    // An album completed by a second release blocklisted that later
    // release when the operator deleted a track the first one landed.
    let TestStorage { storage, dir } = storage().await;
    let (album, first_track) = seeded_album(&storage).await;
    let second_track = seeded_second_track(&storage, album).await;
    let first = album_grab(&storage, album, "rid-first", GrabStatus::Imported, 1_000).await;
    let second = album_grab(&storage, album, "rid-second", GrabStatus::Imported, 2_000).await;
    let (first_file, path) = seeded_file(&storage, &dir, "01.flac", first_track).await;
    let (second_file, _path) = seeded_file(&storage, &dir, "02.flac", second_track).await;
    link_file(&storage, first_file, Some(first)).await;
    link_file(&storage, second_file, Some(second)).await;

    let outcome = delete_album_file(
        State(storage.clone()),
        Path((album, first_file)),
        blocklisting(&path),
    )
    .await
    .expect("delete");

    assert_eq!(
        (BLOCKLISTED, vec!["rid-first".to_owned()]),
        (outcome.0, blocklisted_releases(&storage).await),
        "the deleted file's own release is blocklisted, not the album's newest",
    );
}

#[tokio::test]
async fn a_track_file_that_names_no_grab_never_blames_the_release_of_another_track() {
    let TestStorage { storage, dir } = storage().await;
    library_root(&storage, &dir).await;
    let (album, scanned_track) = seeded_album(&storage).await;
    let landed_track = seeded_second_track(&storage, album).await;
    let landed = album_grab(&storage, album, "rid-landed", GrabStatus::Imported, 1_000).await;
    let (landed_file, _path) = seeded_file(&storage, &dir, "02.flac", landed_track).await;
    link_file(&storage, landed_file, Some(landed)).await;
    let (first, first_path) = seeded_file(&storage, &dir, "01.flac", scanned_track).await;
    let (second, second_path) = seeded_file(&storage, &dir, "01b.flac", scanned_track).await;
    let (library, _steps) = searching_library();

    let plain = delete_album_file(
        State(storage.clone()),
        Path((album, first)),
        blocklisting(&first_path),
    )
    .await
    .expect("delete");
    let another = super::delete_album_file(
        State(Some(library)),
        State(storage.clone()),
        State(EventHub::new()),
        Path((album, second)),
        DeleteFileParams::getting_another(&second_path.to_string_lossy(), 5),
    )
    .await
    .expect("delete");

    assert_eq!(
        (UNRESOLVED, UNRESOLVED, Vec::<String>::new()),
        (plain.0, another.0, blocklisted_releases(&storage).await),
        "the release that landed the other track is not blamed, and the caller is told",
    );
}

#[tokio::test]
async fn a_track_file_whose_grab_is_still_open_blocklists_nothing() {
    // Blocklisting a grab that is still open would let its download, still
    // present, import the file again on the next tick.
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    album_grab(&storage, album, "rid-landed", GrabStatus::Imported, 1_000).await;
    let open = album_grab(&storage, album, "rid-open", GrabStatus::Grabbed, 2_000).await;
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
    link_file(&storage, file_id, Some(open)).await;

    let outcome = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        blocklisting(&path),
    )
    .await
    .expect("delete");

    assert_eq!(
        (UNRESOLVED, Vec::<String>::new()),
        (outcome.0, blocklisted_releases(&storage).await),
        "a file whose own grab is still open answers unresolved and blocklists nothing",
    );
}

#[tokio::test]
async fn a_track_file_linked_to_a_missing_grab_blocklists_nothing() {
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    album_grab(&storage, album, "rid-landed", GrabStatus::Imported, 1_000).await;
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
    cider_test_support::file_grab_link::link_file_to_missing_grab(
        &storage,
        FileTable::Track,
        file_id,
        MISSING_GRAB_ID,
    )
    .await;

    let outcome = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        blocklisting(&path),
    )
    .await
    .expect("delete");

    assert_eq!(
        (UNRESOLVED, Vec::<String>::new()),
        (outcome.0, blocklisted_releases(&storage).await),
        "a link to a grab row that is gone answers unresolved and never falls back \
             to the album's newest landed release",
    );
}

async fn seeded_second_track(storage: &Storage, album_id: i64) -> i64 {
    storage
        .tracks()
        .create(&NewTrack {
            album_id,
            mb_id: None,
            disc_number: 1,
            track_number: 2,
            title: "Dogs".to_owned(),
            duration_ms: Some(1_024_000),
        })
        .await
        .expect("second track")
        .id
}

async fn album_grab(
    storage: &Storage,
    album_id: i64,
    release_id: &str,
    status: GrabStatus,
    grabbed_at: i64,
) -> i64 {
    storage
        .grab_history()
        .insert(&NewGrab {
            release_id: release_id.to_owned(),
            title: format!("{release_id} title"),
            indexer: Some("mixtapetorrent".to_owned()),
            download_client: 1,
            external_id: Some(format!("hash-{release_id}")),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            by: GrabbedBy::Cider,
            status,
            grabbed_at,
        })
        .await
        .expect("grab")
        .id
}

async fn link_file(storage: &Storage, file_id: i64, grab_id: Option<i64>) {
    cider_test_support::file_grab_link::link_file_to_grab(
        storage,
        FileTable::Track,
        file_id,
        grab_id,
    )
    .await;
}

async fn blocklisted_releases(storage: &Storage) -> Vec<String> {
    storage
        .blocklist()
        .list()
        .await
        .expect("blocklist")
        .into_iter()
        .map(|entry| entry.release_id)
        .collect()
}
