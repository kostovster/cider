use cider_search::QueueStateView;
use cider_storage::test_util::{TestStorage, storage};

use super::{
    NOW, STALL_TTL_SECS, at, grab_state, item_for, left_open, pass_at, retired_blocklisted,
    seed_open_grab,
};

#[tokio::test]
async fn a_job_resumed_after_waiting_past_the_ttl_gets_a_full_ttl_of_downloading() {
    // The stall clock counts only time spent downloading. A job that waited
    // (paused, queued, or relocating) for longer than the TTL is left on the
    // first pass that sees it downloading again, and retired only once it has
    // downloaded nothing for a whole TTL.
    for waiting in [
        QueueStateView::Paused,
        QueueStateView::Queued,
        QueueStateView::Relocating,
    ] {
        let label = format!("{waiting:?}");
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_open_grab(&storage, "hash-resumed", NOW - 10 * STALL_TTL_SECS).await;
        let downloading = [item_for("hash-resumed", QueueStateView::Downloading)];

        pass_at(&storage, &[item_for("hash-resumed", waiting)], at(0)).await;
        pass_at(&storage, &downloading, at(60)).await;
        let first_tick_after_resume = grab_state(&storage, "hash-resumed").await;
        pass_at(&storage, &downloading, at(STALL_TTL_SECS)).await;
        let one_ttl_after_the_wait = grab_state(&storage, "hash-resumed").await;
        pass_at(&storage, &downloading, at(60 + STALL_TTL_SECS)).await;

        assert_eq!(
            [left_open(), left_open(), retired_blocklisted()],
            [
                first_tick_after_resume,
                one_ttl_after_the_wait,
                grab_state(&storage, "hash-resumed").await,
            ],
            "a job resumed from {label} stalls only after a full TTL of downloading",
        );
        storage.close().await;
    }
}

#[tokio::test]
async fn reading_a_job_waiting_never_dates_its_download_progress() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_open_grab(&storage, "hash-waiting", NOW).await;

    pass_at(
        &storage,
        &[item_for("hash-waiting", QueueStateView::Queued)],
        at(60),
    )
    .await;

    let grab = storage
        .grab_history()
        .by_client_handle(1, "hash-waiting")
        .await
        .expect("grab lookup")
        .expect("grab row");
    assert_eq!(
        (None, Some(NOW + 60)),
        (grab.last_progress_at, grab.last_waiting_at),
        "a queued read restarts the stall clock without claiming the bytes moved",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_job_downloading_without_progress_throughout_stalls_after_the_ttl() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_open_grab(&storage, "hash-dead", NOW).await;
    let downloading = [item_for("hash-dead", QueueStateView::Downloading)];

    pass_at(&storage, &downloading, at(60)).await;
    let within_ttl = grab_state(&storage, "hash-dead").await;
    pass_at(&storage, &downloading, at(STALL_TTL_SECS + 1)).await;

    assert_eq!(
        (left_open(), retired_blocklisted()),
        (within_ttl, grab_state(&storage, "hash-dead").await),
        "a job that never progresses is left within the TTL, then retired",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_job_queued_behind_another_is_never_retired() {
    // The client's max-active-downloads limiter holds one job queued while
    // another downloads; however long it waits, it is never stalled.
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_open_grab(&storage, "hash-active", NOW).await;
    seed_open_grab(&storage, "hash-queued", NOW - 10 * STALL_TTL_SECS).await;
    let queue = [
        item_for("hash-active", QueueStateView::Downloading),
        item_for("hash-queued", QueueStateView::Queued),
    ];

    for secs in [0, 5 * STALL_TTL_SECS, 10 * STALL_TTL_SECS] {
        // The active job advances between passes, as the queue poll records.
        storage
            .grab_history()
            .touch_progress(1, "hash-active", NOW + secs)
            .await
            .expect("stamp progress");
        pass_at(&storage, &queue, at(secs)).await;
    }

    assert_eq!(
        [left_open(), left_open()],
        [
            grab_state(&storage, "hash-active").await,
            grab_state(&storage, "hash-queued").await,
        ],
        "the downloading job and the job queued behind it both stay open",
    );
    storage.close().await;
}
