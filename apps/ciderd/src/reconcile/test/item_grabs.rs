use cider_core::{GrabStatus, GrabTargetKind};
use cider_search::{QueueItemView, QueueStateView};
use cider_storage::test_util::{self, TestStorage, storage};
use cider_storage::{
    BlocklistEntry, ClientReportedError, ConsecutiveFailures, GrabTarget, NewGrab, RetryScope,
};
use jiff::Timestamp;
use wiremock::MockServer;

use super::super::{ChildHistory, DownloadClientKind, FailReason, retire_in_storage};
use super::{
    BATCH, NOW, config, downloads_with_the_batch_file, errored, grab_status, item_on, mount_batch,
    open_grab_of, reconcile_items, seed_album_with_a_track, seed_download_client, seed_movie,
};

#[derive(Debug, PartialEq, Eq)]
struct RetiredItem {
    status: GrabStatus,
    blocklist: Vec<BlocklistEntry>,
    album_failures: ConsecutiveFailures,
}

fn retired_item() -> RetiredItem {
    RetiredItem {
        status: GrabStatus::Failed,
        blocklist: Vec::new(),
        album_failures: ConsecutiveFailures::none(),
    }
}

async fn retire_item_grab(reason: &FailReason) -> RetiredItem {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_with_a_track(&storage).await;
    let track_id = storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("the tracks read")[0]
        .id;
    let grab = open_grab_of(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: album_id,
        },
        "hash-item",
    )
    .await;
    let coverage = storage
        .grab_tracks()
        .insert(&cider_storage::NewGrabTrack {
            grab_id: grab.id,
            track_id,
            file: "Compilation/05 Song.flac",
        })
        .await
        .expect("the coverage writes");
    assert_eq!(cider_storage::Coverage::Recorded, coverage);

    retire_in_storage(
        &storage,
        &grab,
        reason,
        ChildHistory::Failed,
        Timestamp::now(),
    )
    .await
    .expect("the retirement");

    RetiredItem {
        status: storage
            .grab_history()
            .by_id(grab.id)
            .await
            .expect("grab lookup")
            .expect("grab row")
            .status,
        blocklist: storage.blocklist().list().await.expect("blocklist"),
        album_failures: storage
            .track_history()
            .album_failures(album_id)
            .await
            .expect("failure history"),
    }
}

#[tokio::test]
async fn an_item_grab_whose_post_is_dead_backs_its_track_off_and_asks_for_no_retry() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_with_a_track(&storage).await;
    let track_id = storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("the tracks read")[0]
        .id;
    let grab = open_grab_of(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: album_id,
        },
        "item-job",
    )
    .await;
    let coverage = storage
        .grab_tracks()
        .insert(&cider_storage::NewGrabTrack {
            grab_id: grab.id,
            track_id,
            file: "05 Song.flac",
        })
        .await
        .expect("the coverage writes");
    assert_eq!(cider_storage::Coverage::Recorded, coverage);
    let dead = QueueStateView::from(&cider_download::QueueState::DeadPost {
        reason: "Aborted".to_owned(),
    });

    reconcile_items(&storage, &[item_on(1, "item-job", dead)], &config()).await;

    let now = Timestamp::now();
    assert_eq!(
        (None, Some(1), 0),
        (
            storage
                .track_history()
                .album_failures(album_id)
                .await
                .expect("the album's streak")
                .failure()
                .map(|(count, _last)| count),
            storage
                .grab_history()
                .item_failures(track_id)
                .await
                .expect("the track's streak")
                .failure()
                .map(|(count, _last)| count),
            storage
                .grab_history()
                .retries_owed(RetryScope::Artist(1), now)
                .await
                .expect("the owed retries read")
                .len(),
        ),
    );
}

#[tokio::test]
async fn a_failed_repair_a_stall_and_a_vanished_job_back_their_movie_off_and_owe_no_retry() {
    let failed_repair = QueueStateView::from(&cider_download::QueueState::Errored {
        reason: "Repair failed, not enough repair blocks (38 short)".to_owned(),
    });
    for state in [Some(failed_repair), Some(QueueStateView::Downloading), None] {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = seed_movie(&storage).await;
        open_grab_of(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            },
            "job",
        )
        .await;
        let items: Vec<QueueItemView> = state
            .iter()
            .map(|state| item_on(1, "job", state.clone()))
            .collect();

        reconcile_items(&storage, &items, &config()).await;

        assert_eq!(
            (Some(1), 0),
            (
                storage
                    .movie_history()
                    .consecutive_failures(movie_id)
                    .await
                    .expect("the movie's streak")
                    .failure()
                    .map(|(count, _last)| count),
                storage
                    .grab_history()
                    .retries_owed(RetryScope::Movie(movie_id), Timestamp::now())
                    .await
                    .expect("the owed retries read")
                    .len(),
            ),
            "{state:?}",
        );
    }
}

#[tokio::test]
async fn a_stalled_item_torrent_writes_no_blocklist_row_and_no_failed_track_rows() {
    assert_eq!(
        retired_item(),
        retire_item_grab(&FailReason::Stalled).await,
        "a stalled item grab retires with no blocklist entry and no Failed track row",
    );
}

#[tokio::test]
async fn an_errored_item_download_is_retired_without_a_blocklist_entry() {
    assert_eq!(
        retired_item(),
        retire_item_grab(&FailReason::Errored(ClientReportedError::new(
            "tracker error"
        )))
        .await,
        "an errored item grab retires with no blocklist entry and no Failed track row",
    );
}

#[tokio::test]
async fn a_vanished_item_grab_writes_no_failed_track_rows() {
    assert_eq!(
        retired_item(),
        retire_item_grab(&FailReason::Removed).await,
        "a vanished item grab retires with no Failed track row",
    );
}

#[tokio::test]
async fn an_errored_undelivered_one_file_item_batch_writes_no_blocklist_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let downloads = downloads_with_the_batch_file();
    let slskd = MockServer::builder().start().await;
    mount_batch(&slskd, 1).await;
    let client = seed_download_client(
        &storage,
        DownloadClientKind::Soulseek,
        &slskd,
        Some(downloads.path()),
    )
    .await;
    let album_id = seed_album_with_a_track(&storage).await;
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            download_client: client,
            external_id: Some(BATCH.to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            ..test_util::new_grab(
                &format!("rid-{BATCH}"),
                "Various Artists - Compilation",
                NOW,
            )
        })
        .await
        .expect("item grab");
    let track_id = storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("the tracks read")[0]
        .id;
    let coverage = storage
        .grab_tracks()
        .insert(&cider_storage::NewGrabTrack {
            grab_id: grab.id,
            track_id,
            file: "01.flac",
        })
        .await
        .expect("the coverage writes");
    assert_eq!(cider_storage::Coverage::Recorded, coverage);

    reconcile_items(&storage, &[item_on(client, BATCH, errored())], &config()).await;

    assert_eq!(
        (GrabStatus::Failed, Vec::new(), ConsecutiveFailures::none()),
        (
            grab_status(&storage, client).await,
            storage
                .blocklist()
                .list()
                .await
                .expect("blocklist")
                .into_iter()
                .map(|entry| entry.release_id)
                .collect::<Vec<_>>(),
            storage
                .track_history()
                .album_failures(album_id)
                .await
                .expect("failure history"),
        ),
        "a one-file item batch its peer did not deliver retires through the reconciler \
             with no blocklist entry and no Failed track row",
    );
}
