use std::sync::Arc;

use jiff::Timestamp;

use cider_core::GrabStatus;
use cider_storage::{BlocklistKind, MatcherVersion};

use crate::music::import;
use crate::music::import::progress::ZeroProgressTracker;
use crate::music::import::settle::DrainReason;
use crate::music::test::{
    collaborators, grab_of, grab_status, held_download, insert_album_grab, instrumental_edition,
    mapped, refused_download, seed_populated_album,
};
use crate::music::{DownloadKey, manual_import};

use super::{album_failed_rows, held_handles, removed_handles};

#[tokio::test]
async fn a_download_a_manual_import_is_reading_is_neither_swept_nor_retired() {
    let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
    let client = cider_test_support::FakeDownloadClient::new();
    let _held = held_download(&storage, album_id, &client, "hash-held").await;
    insert_album_grab(&storage, album_id, "hash-stuck", GrabStatus::Grabbed).await;
    let stuck = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
    client.add_completed("hash-stuck", "Animals (Instrumentals)", stuck.1.clone());
    let collaborators = collaborators(&storage, provider);
    let mut tracker = ZeroProgressTracker::default();

    let held_lock = collaborators
        .download_locks
        .lock_for(DownloadKey::of_grab(&grab_of(&storage, "hash-held").await).expect("held key"));
    let stuck_lock = collaborators
        .download_locks
        .lock_for(DownloadKey::of_grab(&grab_of(&storage, "hash-stuck").await).expect("stuck key"));
    let held_guard = held_lock.lock().await;
    let stuck_guard = stuck_lock.lock().await;
    for _ in 0..4 {
        import::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("locked tick");
    }
    let while_locked = (
        removed_handles(&client),
        grab_status(&storage, "hash-stuck").await,
        held_handles(&storage).await,
    );
    drop(held_guard);
    drop(stuck_guard);
    for _ in 0..3 {
        import::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("unlocked tick");
    }

    assert_eq!(
        (
            (
                Vec::new(),
                GrabStatus::Grabbed,
                vec!["hash-held".to_owned()]
            ),
            (
                vec![
                    ("hash-held".to_owned(), true),
                    ("hash-stuck".to_owned(), true)
                ],
                GrabStatus::Failed,
                Vec::<String>::new(),
            ),
        ),
        (
            while_locked,
            (
                removed_handles(&client),
                grab_status(&storage, "hash-stuck").await,
                held_handles(&storage).await,
            ),
        ),
        "a locked download is left alone; unlocked, the held download is swept and the \
             stuck one retires and is removed with its files",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_manual_import_settles_the_grab_and_later_ticks_never_retire_it() {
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

    let files = manual_import::files_with_client(&collaborators, &client, album_id, "hash-manual")
        .await
        .expect("listing");
    let outcome = manual_import::import_with_client(
        &collaborators,
        &client,
        album_id,
        &grab,
        &DownloadKey::of_grab(&grab).expect("the grab names its download"),
        &[mapped(&files, 0, tracks[0].id)],
        Timestamp::now(),
    )
    .await
    .expect("manual import");
    let settled = (
        grab_status(&storage, "hash-manual").await,
        storage
            .track_files()
            .by_track(tracks[0].id)
            .await
            .expect("track files")
            .into_iter()
            .map(|file| file.grab_id)
            .collect::<Vec<_>>(),
        album_failed_rows(&storage, album_id).await,
    );
    let mut tracker = ZeroProgressTracker::default();
    for _ in 0..4 {
        import::import_completed_with_client(&collaborators, &client, &mut tracker)
            .await
            .expect("tick");
    }

    assert_eq!(
        (
            vec![cider_import::music::MappedOutcome::Imported],
            (GrabStatus::Imported, vec![Some(grab.id)], 1),
            (
                GrabStatus::Imported,
                true,
                vec![("hash-manual".to_owned(), true)],
                Vec::<String>::new(),
            ),
        ),
        (
            outcome
                .into_iter()
                .map(|file| file.outcome)
                .collect::<Vec<_>>(),
            settled,
            (
                grab_status(&storage, "hash-manual").await,
                storage
                    .blocklist()
                    .list()
                    .await
                    .expect("blocklist")
                    .is_empty(),
                removed_handles(&client),
                held_handles(&storage).await,
            ),
        ),
        "the import lands linked to the grab and settles it; the loop keeps it imported, \
             blocklists nothing and removes the download, which brings nothing new",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_refused_download_imported_by_hand_keeps_its_blocklist_entry() {
    let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
    let client = cider_test_support::FakeDownloadClient::new();
    let downloads = refused_download(&storage, album_id, &client, "hash-refused").await;
    client.set_default_save_path(downloads.path().to_path_buf());
    let grab = grab_of(&storage, "hash-refused").await;
    storage
        .blocklist()
        .insert_for_grab(
            &grab,
            DrainReason::Unmatched.stored(),
            Timestamp::now().as_second(),
            BlocklistKind::Matcher {
                version: MatcherVersion::new(cider_import::MATCHER_VERSION),
            },
        )
        .await
        .expect("blocklist the refused release");
    let collaborators = collaborators(&storage, provider);
    let failed_before = album_failed_rows(&storage, album_id).await;

    let files = manual_import::files_with_client(&collaborators, &client, album_id, "hash-refused")
        .await
        .expect("listing");
    manual_import::import_with_client(
        &collaborators,
        &client,
        album_id,
        &grab,
        &DownloadKey::of_grab(&grab).expect("the grab names its download"),
        &[mapped(&files, 1, tracks[1].id)],
        Timestamp::now(),
    )
    .await
    .expect("manual import");

    let settled = grab_of(&storage, "hash-refused").await;
    assert_eq!(
        ((GrabStatus::Imported, None), 1, failed_before),
        (
            (settled.status, settled.failure_reason),
            storage.blocklist().list().await.expect("blocklist").len(),
            album_failed_rows(&storage, album_id).await,
        ),
        "the refused download imports; its blocklist entry stays, and no Failed row is \
             added",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_loop_tick_during_a_manual_import_leaves_the_download_alone() {
    let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
    let client = cider_test_support::FakeDownloadClient::new();
    let downloads = held_download(&storage, album_id, &client, "hash-held").await;
    client.set_default_save_path(downloads.path().to_path_buf());
    let collaborators = collaborators(&storage, provider);
    let grab = grab_of(&storage, "hash-held").await;
    let files = manual_import::files_with_client(&collaborators, &client, album_id, "hash-held")
        .await
        .expect("listing");
    let during = Arc::new(std::sync::Mutex::new(None));
    {
        let collaborators = Arc::clone(&collaborators);
        let client_in_tick = client.clone();
        let during = Arc::clone(&during);
        client.during_save_path(move || async move {
            import::import_completed_with_client(
                &collaborators,
                &client_in_tick,
                &mut ZeroProgressTracker::default(),
            )
            .await
            .expect("tick during the import");
            *during.lock().expect("record") = Some(removed_handles(&client_in_tick));
        });
    }

    let outcome = manual_import::import_with_client(
        &collaborators,
        &client,
        album_id,
        &grab,
        &DownloadKey::of_grab(&grab).expect("the grab names its download"),
        &[mapped(&files, 1, tracks[1].id)],
        Timestamp::now(),
    )
    .await
    .expect("manual import");
    import::import_completed_with_client(
        &collaborators,
        &client,
        &mut ZeroProgressTracker::default(),
    )
    .await
    .expect("tick after the import");

    assert_eq!(
        (
            Some(Vec::new()),
            vec![cider_import::music::MappedOutcome::Imported],
            vec![("hash-held".to_owned(), true)],
        ),
        (
            during.lock().expect("recorded").clone(),
            outcome
                .into_iter()
                .map(|file| file.outcome)
                .collect::<Vec<_>>(),
            removed_handles(&client),
        ),
        "the tick inside the import removes nothing; the import lands; the next tick \
             sweeps the held download",
    );
    storage.close().await;
}
