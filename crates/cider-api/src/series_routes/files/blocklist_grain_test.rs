#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use axum::extract::{Path, State};
use cider_common::api::AppQuery;
use cider_core::{EpisodeHistoryKind, GrabStatus, GrabTargetKind};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{GrabTarget, GrabbedBy, NewEpisodeHistory, NewGrab, Storage};
use cider_test_support::file_grab_link::FileTable;

use super::test::{
    delete_episode_file, delete_footprint, library_root, searching_library, seeded_file,
    seeded_series,
};
use crate::file_delete::{DeleteFileOutcome, DeleteFileParams};
use crate::ws::EventHub;

const BLOCKLISTED: DeleteFileOutcome = DeleteFileOutcome::BLOCKLISTED;
const UNRESOLVED: DeleteFileOutcome = DeleteFileOutcome::UNRESOLVED;
// A grab id no seeded `grab_history` row carries.
const MISSING_GRAB_ID: i64 = 999;

#[tokio::test]
async fn deleting_an_episode_file_blocklists_that_episodes_release() {
    let TestStorage { storage, dir } = storage().await;
    let (series, episode_1, episode_2) = seeded_series(&storage).await;
    let landed = landed_grab(&storage, series, episode_1, "rid-episode-1", 1_000).await;
    landed_grab(&storage, series, episode_2, "rid-episode-2", 2_000).await;
    let (file_id, path) = seeded_file(&storage, &dir, "e1.mkv", &[episode_1]).await;
    link_file(&storage, file_id, Some(landed)).await;

    let outcome = delete_episode_file(
        State(storage.clone()),
        Path((series, episode_1, file_id)),
        blocklisting(&path),
    )
    .await
    .expect("delete");

    assert!(outcome.0.blocklisted);
    let listed = storage.blocklist().list().await.expect("blocklist");
    assert_eq!(1, listed.len());
    assert_eq!(
        "rid-episode-1", listed[0].release_id,
        "the deleted episode's own release is blocklisted, not the series' newest",
    );
    assert_eq!(Some("rutracker".to_owned()), listed[0].indexer);
}

#[tokio::test]
async fn an_episode_with_no_landed_grab_reports_the_opt_in_found_nothing() {
    let TestStorage { storage, dir } = storage().await;
    let (series, episode_1, _episode_2) = seeded_series(&storage).await;
    let (file_id, path) = seeded_file(&storage, &dir, "e1.mkv", &[episode_1]).await;

    let outcome = delete_episode_file(
        State(storage.clone()),
        Path((series, episode_1, file_id)),
        blocklisting(&path),
    )
    .await
    .expect("delete");

    assert!(!outcome.0.blocklisted);
    assert!(
        outcome.0.blocklist_unresolved,
        "an opt-in that found nothing to act on must say so",
    );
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
    let (series, episode_1, _episode_2) = seeded_series(&storage).await;
    let landed = landed_grab(&storage, series, episode_1, "rid-episode-1", 1_000).await;
    let (file_id, path) = seeded_file(&storage, &dir, "e1.mkv", &[episode_1]).await;
    link_file(&storage, file_id, Some(landed)).await;
    let before = delete_footprint(&storage, file_id, episode_1).await;
    cider_test_support::fail_inserts(&storage, "download_blocklist").await;

    let err = delete_episode_file(
        State(storage.clone()),
        Path((series, episode_1, file_id)),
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
        delete_footprint(&storage, file_id, episode_1).await,
        "a delete whose blocklist write fails keeps the file row and adds no history row",
    );
}

#[tokio::test]
async fn deleting_one_of_two_files_backing_an_episode_blocklists_that_files_release() {
    // An episode backed by two files (a dual version, or an upgrade kept
    // beside the original) blocklisted the episode's newest landed release
    // whichever file the operator deleted.
    let TestStorage { storage, dir } = storage().await;
    let (series, episode_1, _episode_2) = seeded_series(&storage).await;
    let first = landed_grab(&storage, series, episode_1, "rid-first", 1_000).await;
    let second = landed_grab(&storage, series, episode_1, "rid-second", 2_000).await;
    let (first_file, path) = seeded_file(&storage, &dir, "e1-720p.mkv", &[episode_1]).await;
    let (second_file, _path) = seeded_file(&storage, &dir, "e1-1080p.mkv", &[episode_1]).await;
    link_file(&storage, first_file, Some(first)).await;
    link_file(&storage, second_file, Some(second)).await;

    let outcome = delete_episode_file(
        State(storage.clone()),
        Path((series, episode_1, first_file)),
        blocklisting(&path),
    )
    .await
    .expect("delete");

    assert_eq!(
        (BLOCKLISTED, vec!["rid-first".to_owned()]),
        (outcome.0, blocklisted_releases(&storage).await),
        "the deleted file's own release is blocklisted, not the episode's newest",
    );
}

#[tokio::test]
async fn an_episode_file_that_names_no_grab_blocklists_nothing_the_episode_landed() {
    let TestStorage { storage, dir } = storage().await;
    library_root(&storage, &dir).await;
    let (series, episode_1, _episode_2) = seeded_series(&storage).await;
    landed_grab(&storage, series, episode_1, "rid-landed", 1_000).await;
    let (first, first_path) = seeded_file(&storage, &dir, "e1.mkv", &[episode_1]).await;
    let (second, second_path) = seeded_file(&storage, &dir, "e1b.mkv", &[episode_1]).await;
    let (library, _steps) = searching_library();

    let plain = delete_episode_file(
        State(storage.clone()),
        Path((series, episode_1, first)),
        blocklisting(&first_path),
    )
    .await
    .expect("delete");
    let another = super::delete_episode_file(
        State(Some(library)),
        State(storage.clone()),
        State(EventHub::new()),
        Path((series, episode_1, second)),
        DeleteFileParams::getting_another(&second_path.to_string_lossy(), 5),
    )
    .await
    .expect("delete");

    assert_eq!(
        (UNRESOLVED, UNRESOLVED, Vec::<String>::new()),
        (plain.0, another.0, blocklisted_releases(&storage).await),
        "the release the episode once landed is not blamed, and the caller is told",
    );
}

#[tokio::test]
async fn an_episode_file_whose_grab_is_still_open_blocklists_nothing() {
    // Blocklisting a grab that is still open would let its download, still
    // present, import the file again on the next tick.
    let TestStorage { storage, dir } = storage().await;
    let (series, episode_1, _episode_2) = seeded_series(&storage).await;
    landed_grab(&storage, series, episode_1, "rid-landed", 1_000).await;
    let open = open_grab(&storage, series, episode_1, "rid-open", 2_000).await;
    let (file_id, path) = seeded_file(&storage, &dir, "e1.mkv", &[episode_1]).await;
    link_file(&storage, file_id, Some(open)).await;

    let outcome = delete_episode_file(
        State(storage.clone()),
        Path((series, episode_1, file_id)),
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
async fn an_episode_file_linked_to_a_missing_grab_blocklists_nothing() {
    let TestStorage { storage, dir } = storage().await;
    let (series, episode_1, _episode_2) = seeded_series(&storage).await;
    landed_grab(&storage, series, episode_1, "rid-landed", 1_000).await;
    let (file_id, path) = seeded_file(&storage, &dir, "e1.mkv", &[episode_1]).await;
    cider_test_support::file_grab_link::link_file_to_missing_grab(
        &storage,
        FileTable::Episode,
        file_id,
        MISSING_GRAB_ID,
    )
    .await;

    let outcome = delete_episode_file(
        State(storage.clone()),
        Path((series, episode_1, file_id)),
        blocklisting(&path),
    )
    .await
    .expect("delete");

    assert_eq!(
        (UNRESOLVED, Vec::<String>::new()),
        (outcome.0, blocklisted_releases(&storage).await),
        "a link to a grab row that is gone answers unresolved and never falls back \
             to the episode's newest landed release",
    );
}

async fn landed_grab(
    storage: &Storage,
    series_id: i64,
    episode_id: i64,
    release_id: &str,
    created_at: i64,
) -> i64 {
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            release_id: release_id.to_owned(),
            title: format!("{release_id} title"),
            indexer: Some("rutracker".to_owned()),
            download_client: 1,
            external_id: Some(format!("hash-{release_id}")),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Imported,
            grabbed_at: created_at,
        })
        .await
        .expect("grab");
    storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: Some(format!("{release_id} title")),
            quality: None,
            error: None,
            grab_id: Some(grab.id),
            created_at: at(created_at),
        })
        .await
        .expect("history");
    grab.id
}

async fn open_grab(
    storage: &Storage,
    series_id: i64,
    episode_id: i64,
    release_id: &str,
    created_at: i64,
) -> i64 {
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            release_id: release_id.to_owned(),
            title: format!("{release_id} title"),
            indexer: Some("rutracker".to_owned()),
            download_client: 1,
            external_id: Some(format!("hash-{release_id}")),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: created_at,
        })
        .await
        .expect("grab");
    storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: Some(format!("{release_id} title")),
            quality: None,
            error: None,
            grab_id: Some(grab.id),
            created_at: at(created_at),
        })
        .await
        .expect("history");
    grab.id
}

async fn link_file(storage: &Storage, file_id: i64, grab_id: Option<i64>) {
    cider_test_support::file_grab_link::link_file_to_grab(
        storage,
        FileTable::Episode,
        file_id,
        grab_id,
    )
    .await;
}

fn blocklisting(listed: &std::path::Path) -> AppQuery<DeleteFileParams> {
    DeleteFileParams::echoing(false, true, &listed.to_string_lossy())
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
