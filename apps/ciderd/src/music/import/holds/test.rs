use cider_core::GrabStatus;
use cider_download::QueueState;
use cider_storage::test_util;

use crate::music::import;
use crate::music::import::progress::ZeroProgressTracker;
use crate::music::import::test::{held_handles, removed_handles};
use crate::music::test::{
    collaborators, grab_of, grab_status, held_download, hold, insert_album_grab,
    seed_populated_album,
};

#[tokio::test]
async fn a_hold_left_from_before_the_upgrade_is_removed_with_its_download_on_the_first_tick() {
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    let client = cider_test_support::FakeDownloadClient::new();
    let _release = held_download(&storage, album_id, &client, "hash-held").await;
    let collaborators = collaborators(&storage, provider);

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("tick");

    assert_eq!(
        (vec![("hash-held".to_owned(), true)], Vec::<String>::new()),
        (removed_handles(&client), held_handles(&storage).await),
        "a download held when cider upgraded is removed with its files on the first \
             tick and its hold ended",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_held_download_that_left_completed_is_swept_on_the_first_tick() {
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    let client = cider_test_support::FakeDownloadClient::new();
    let _release = held_download(&storage, album_id, &client, "hash-held").await;
    client.set_state(
        "hash-held",
        &QueueState::Errored {
            reason: "missingFiles".to_owned(),
        },
    );
    let collaborators = collaborators(&storage, provider);

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("tick");

    assert_eq!(
        (vec![("hash-held".to_owned(), true)], Vec::<String>::new()),
        (removed_handles(&client), held_handles(&storage).await),
        "a held download is swept whatever state it reads",
    );
    storage.close().await;
}

// Ending the hold keeps the download for the newer grab, judged on its own.
#[tokio::test]
async fn a_newer_grab_on_a_held_handle_ends_the_old_hold() {
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    let client = cider_test_support::FakeDownloadClient::new();
    let _release = held_download(&storage, album_id, &client, "hash-held").await;
    let regrab = storage
        .grab_history()
        .insert(&cider_storage::NewGrab {
            external_id: Some("hash-held".to_owned()),
            media_target: Some(cider_storage::GrabTarget {
                kind: cider_core::GrabTargetKind::Album,
                id: album_id,
            }),
            ..test_util::new_grab("rid-regrab", "Pink Floyd - Animals (Instrumentals)", 200)
        })
        .await
        .expect("re-grab")
        .id;
    let collaborators = collaborators(&storage, provider);
    let mut tracker = ZeroProgressTracker::default();

    for _ in 0..4 {
        import::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("tick");
    }

    assert_eq!(
        (
            (GrabStatus::Failed, regrab),
            Vec::<String>::new(),
            vec![("hash-held".to_owned(), true)],
        ),
        (
            (
                grab_status(&storage, "hash-held").await,
                grab_of(&storage, "hash-held").await.id,
            ),
            held_handles(&storage).await,
            removed_handles(&client),
        ),
        "the re-grab is judged and retired, and its download removed with its files",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_hold_whose_download_left_its_client_is_ended() {
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    insert_album_grab(&storage, album_id, "hash-gone", GrabStatus::Failed).await;
    hold(&storage, "hash-gone").await;
    let client = cider_test_support::FakeDownloadClient::new();
    let collaborators = collaborators(&storage, provider);

    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("tick");

    assert_eq!(
        Vec::<String>::new(),
        held_handles(&storage).await,
        "the hold of a download missing from the client is ended",
    );
    storage.close().await;
}
