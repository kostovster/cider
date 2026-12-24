use std::path::Path;

use cider_core::{FailureReason, GrabStatus, GrabTargetKind};
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{GrabTarget, NewDownloadClient, Storage};
use cider_test_support::mocks::{
    NzbgetEdit, SabnzbdDelete, nzbget_capture, nzbget_client_row, nzbget_edits,
    nzbget_mock_serving, sabnzbd_capture, sabnzbd_client_row, sabnzbd_deletes,
    sabnzbd_mock_serving,
};
use futures_util::FutureExt as _;
use jiff::Timestamp;
use wiremock::MockServer;

use crate::acquire::SearchWakes;

use super::super::dead_post::DeadPosts;
use super::{
    STARTED_LONG_AGO, failure_reason_of, grab_state, left_open, open_grab_of, retired_blocklisted,
    retired_unblocklisted, seed_grab, seed_movie, tick, tick_long_missing, tick_waking,
};

// The failed job `history-failed.json` reports (its articles are not on the server).
const SAB_FAILED_JOB: &str = "01ddceb5-8866-4b6a-8ea5-fbb2d796aaae";

// The job `history-post-processing.json` reports running its post-processing script.
const SAB_POST_PROCESSING_JOB: &str = "e97512d1-8f11-47d8-95b3-1419eb6e77b9";
// The job `queue-downloading-multi.json` lists downloading, a few percent in.
const SAB_DOWNLOADING_JOB: &str = "c2b94e61-ea61-4648-9a07-b6f4e1df53fc";
// The two jobs `queue-downloading-multi.json` lists behind [`SAB_DOWNLOADING_JOB`], each reading `Downloading` at 0%.
const SAB_WAITING_JOBS: [&str; 2] = [
    "c47b9bcb-d667-4730-a15f-9c71dd6d7979",
    "55a2f9bc-80c1-4a77-acf0-0e244e3e3d12",
];
// The job `queue-globally-paused.json` lists while SABnzbd is paused.
const SAB_GLOBALLY_PAUSED_JOB: &str = "0f059a5d-ad22-4a61-b7e3-2b7bee7ef4e8";
// An NZBGet handle is the job id and the first 16 hex characters of the
// SHA-256 of its `NZBFilename`.
// The handle of `history-failures.json`'s `FAILURE/HEALTH` row (NZBID 14).
const NZBGET_HEALTH_FAILED_JOB: &str = "14:7444375828b9004e";
// The handle of `history-failures.json`'s `DELETED/MANUAL` row (NZBID 13).
const NZBGET_DELETED_JOB: &str = "13:6c5021778c9016f3";
// The handle of `listgroups-dead-provider.json`'s group, `DOWNLOADING` with no article fetched.
const NZBGET_DEAD_PROVIDER_JOB: &str = "28:7e83a330d7bef5f0";
// The handle of `listgroups-downloading.json`'s group, part-way through its download.
const NZBGET_DOWNLOADING_JOB: &str = "11:b229971d71c32687";

async fn seed_usenet_client(
    storage: &Storage,
    server: &MockServer,
    row: fn(&MockServer, &Path) -> NewDownloadClient,
) -> i64 {
    storage
        .download_clients()
        // The reconciler never reads the host side of the path mapping.
        .create(&row(server, Path::new("/srv/downloads")))
        .await
        .expect("store the Usenet client")
        .id
}

#[tokio::test]
async fn a_failed_sabnzbd_job_is_retired_blocklisted_and_cleared_from_history() {
    // SABnzbd fails a job whose articles are missing and keeps it in its
    // history; the retirement removes it there, as it is no longer queued.
    let TestStorage { storage, dir: _dir } = storage().await;
    let sab = sabnzbd_mock_serving(
        sabnzbd_capture("queue-empty.json"),
        sabnzbd_capture("history-failed.json"),
    )
    .await;
    let client = seed_usenet_client(&storage, &sab, sabnzbd_client_row).await;
    seed_grab(&storage, client, SAB_FAILED_JOB, GrabStatus::Grabbed).await;

    tick(&storage, STARTED_LONG_AGO).await;

    let delete = |list: &str| SabnzbdDelete {
        list: list.to_owned(),
        job: SAB_FAILED_JOB.to_owned(),
        delete_files: true,
    };
    assert_eq!(
        (
            retired_blocklisted(),
            vec![delete("queue"), delete("history")]
        ),
        (
            grab_state(&storage, SAB_FAILED_JOB).await,
            sabnzbd_deletes(&sab).await
        ),
        "the failed job's grab retires, its release is blocklisted, and its history \
             row is deleted with its files",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_failed_nzbget_health_job_is_retired_and_blocklisted() {
    // NZBGet ends a job whose health fell below critical as
    // `FAILURE/HEALTH`; the retirement drops its history row.
    let TestStorage { storage, dir: _dir } = storage().await;
    let nzbget = nzbget_mock_serving(
        nzbget_capture("status-downloading.json"),
        nzbget_capture("listgroups-dead-provider.json"),
        nzbget_capture("history-failures.json"),
    )
    .await;
    let client = seed_usenet_client(&storage, &nzbget, nzbget_client_row).await;
    seed_grab(
        &storage,
        client,
        NZBGET_HEALTH_FAILED_JOB,
        GrabStatus::Grabbed,
    )
    .await;

    tick(&storage, STARTED_LONG_AGO).await;

    assert_eq!(
        (
            retired_blocklisted(),
            vec![NzbgetEdit {
                command: "HistoryDelete".to_owned(),
                jobs: vec![14],
            }]
        ),
        (
            grab_state(&storage, NZBGET_HEALTH_FAILED_JOB).await,
            nzbget_edits(&nzbget).await
        ),
        "the failed job's grab retires, its release is blocklisted, and its history \
             row is deleted",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_dead_provider_job_stalls_out_after_the_ttl() {
    // With its provider gone a job reads `Downloading` at 0%
    // and is never reported failed. It is left while the stall window runs
    // and retired as stalled once it has passed.
    let TestStorage { storage, dir: _dir } = storage().await;
    let nzbget = nzbget_mock_serving(
        nzbget_capture("status-downloading.json"),
        nzbget_capture("listgroups-dead-provider.json"),
        nzbget_capture("history-success.json"),
    )
    .await;
    let client = seed_usenet_client(&storage, &nzbget, nzbget_client_row).await;
    seed_grab(
        &storage,
        client,
        NZBGET_DEAD_PROVIDER_JOB,
        GrabStatus::Grabbed,
    )
    .await;

    tick(&storage, Timestamp::now().as_second()).await;
    let within_ttl = grab_state(&storage, NZBGET_DEAD_PROVIDER_JOB).await;
    tick(&storage, STARTED_LONG_AGO).await;

    assert_eq!(
        (
            left_open(),
            retired_blocklisted(),
            vec![NzbgetEdit {
                command: "GroupFinalDelete".to_owned(),
                jobs: vec![28],
            }]
        ),
        (
            within_ttl,
            grab_state(&storage, NZBGET_DEAD_PROVIDER_JOB).await,
            nzbget_edits(&nzbget).await
        ),
        "the job is left within the stall window, then retired, blocklisted and \
             deleted with its files",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_dead_post_within_its_bound_wakes_its_media_search_loop() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = GrabTarget {
        kind: GrabTargetKind::Movie,
        id: seed_movie(&storage).await,
    };
    let posts = DeadPosts::serve(&storage).await;
    let bound = usize::try_from(cider_core::MAX_RETRIES_AT_ONCE).expect("the bound counts posts");
    let mut woken = Vec::new();

    for job in 0..=bound {
        posts.retire(&storage, job, movie, &[]).await;
        woken.push(woken_loops(posts.wakes()));
    }

    let mut expected = vec![[true, false, false]; bound];
    expected.push([false, false, false]);
    assert_eq!(
        expected, woken,
        "each dead post within the bound wakes the movie loop alone, the one past it none",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_stalled_grab_wakes_no_search_loop() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let nzbget = nzbget_mock_serving(
        nzbget_capture("status-downloading.json"),
        nzbget_capture("listgroups-dead-provider.json"),
        nzbget_capture("history-success.json"),
    )
    .await;
    seed_usenet_client(&storage, &nzbget, nzbget_client_row).await;
    let movie = GrabTarget {
        kind: GrabTargetKind::Movie,
        id: seed_movie(&storage).await,
    };
    open_grab_of(&storage, movie, NZBGET_DEAD_PROVIDER_JOB).await;
    let wakes = SearchWakes::default();

    tick_waking(&storage, STARTED_LONG_AGO, &wakes).await;

    assert_eq!(
        (GrabStatus::Failed, [false, false, false]),
        (
            grab_state(&storage, NZBGET_DEAD_PROVIDER_JOB).await.status,
            woken_loops(&wakes),
        ),
        "a stalled grab retires and wakes no search loop",
    );
    storage.close().await;
}

fn woken_loops(wakes: &SearchWakes) -> [bool; 3] {
    [
        GrabTargetKind::Movie,
        GrabTargetKind::Series,
        GrabTargetKind::Album,
    ]
    .map(|kind| wakes.of(kind).notified().now_or_never().is_some())
}

#[tokio::test]
async fn a_removal_nzbget_refuses_leaves_the_stalled_grab_retired() {
    // The mock keeps listing the group after the delete, and NZBGet's
    // reads after the edit show the adapter checked, so the removal is
    // refused. The retirement stands, as stalled, and a later tick does
    // not reopen it.
    let TestStorage { storage, dir: _dir } = storage().await;
    let nzbget = nzbget_mock_serving(
        nzbget_capture("status-downloading.json"),
        nzbget_capture("listgroups-dead-provider.json"),
        nzbget_capture("history-success.json"),
    )
    .await;
    let client = seed_usenet_client(&storage, &nzbget, nzbget_client_row).await;
    seed_grab(
        &storage,
        client,
        NZBGET_DEAD_PROVIDER_JOB,
        GrabStatus::Grabbed,
    )
    .await;

    tick(&storage, STARTED_LONG_AGO).await;
    let edits = nzbget_edits(&nzbget).await;
    let reads_after_the_edit = nzbget_calls_after_the_edit(&nzbget).await;
    tick(&storage, STARTED_LONG_AGO).await;

    assert_eq!(
        (
            retired_blocklisted(),
            Some(FailureReason::Stalled.to_string()),
            vec![NzbgetEdit {
                command: "GroupFinalDelete".to_owned(),
                jobs: vec![28],
            }],
            vec!["listgroups".to_owned()],
        ),
        (
            grab_state(&storage, NZBGET_DEAD_PROVIDER_JOB).await,
            failure_reason_of(&storage, NZBGET_DEAD_PROVIDER_JOB).await,
            edits,
            reads_after_the_edit,
        ),
        "the delete is sent, NZBGet's groups are read again and still list the job, \
             and the refused removal leaves the grab retired as stalled and blocklisted",
    );
    storage.close().await;
}

async fn nzbget_calls_after_the_edit(server: &MockServer) -> Vec<String> {
    let methods: Vec<String> = server
        .received_requests()
        .await
        .expect("request recording is on for an NZBGet mock")
        .iter()
        .filter_map(|request| serde_json::from_slice::<serde_json::Value>(&request.body).ok())
        .map(|call| call["method"].as_str().unwrap_or_default().to_owned())
        .collect();
    let edited_at = methods
        .iter()
        .rposition(|method| method == "editqueue")
        .expect("NZBGet was asked for an edit");
    methods.into_iter().skip(edited_at + 1).collect()
}

#[tokio::test]
async fn a_globally_paused_sabnzbd_job_is_never_stalled() {
    // Under a daemon-wide pause (`mode=pause`, a quota, a scheduled pause)
    // SABnzbd reads its jobs `Queued`; cider reports them paused, so none
    // stalls however long the pause. The failed job shows the tick read the
    // daemon.
    let TestStorage { storage, dir: _dir } = storage().await;
    let sab = sabnzbd_mock_serving(
        sabnzbd_capture("queue-globally-paused.json"),
        sabnzbd_capture("history-failed.json"),
    )
    .await;
    let client = seed_usenet_client(&storage, &sab, sabnzbd_client_row).await;
    for job in [SAB_GLOBALLY_PAUSED_JOB, SAB_FAILED_JOB] {
        seed_grab(&storage, client, job, GrabStatus::Grabbed).await;
    }

    tick(&storage, STARTED_LONG_AGO).await;

    assert_eq!(
        [left_open(), retired_blocklisted()],
        [
            grab_state(&storage, SAB_GLOBALLY_PAUSED_JOB).await,
            grab_state(&storage, SAB_FAILED_JOB).await,
        ],
        "a paused SABnzbd's job stays open past the stall window; its failed job retires",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_globally_paused_nzbget_job_is_never_stalled() {
    // Under `pausedownload` NZBGet keeps a job `DOWNLOADING` while its last
    // in-flight articles land; cider reports it paused, so it never stalls
    // however long the pause. The failed job shows the tick read the daemon.
    let TestStorage { storage, dir: _dir } = storage().await;
    let nzbget = nzbget_mock_serving(
        nzbget_capture("status-paused.json"),
        nzbget_capture("listgroups-downloading.json"),
        nzbget_capture("history-failures.json"),
    )
    .await;
    let client = seed_usenet_client(&storage, &nzbget, nzbget_client_row).await;
    for job in [NZBGET_DOWNLOADING_JOB, NZBGET_HEALTH_FAILED_JOB] {
        seed_grab(&storage, client, job, GrabStatus::Grabbed).await;
    }

    tick(&storage, STARTED_LONG_AGO).await;

    assert_eq!(
        [left_open(), retired_blocklisted()],
        [
            grab_state(&storage, NZBGET_DOWNLOADING_JOB).await,
            grab_state(&storage, NZBGET_HEALTH_FAILED_JOB).await,
        ],
        "a paused NZBGet's job stays open past the stall window; its failed job retires",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_post_processing_job_is_never_stalled() {
    // SABnzbd lists a job running its post-processing script in its
    // history, neither completed nor failed; it is finishing, never stalled.
    // The queue's long-stalled download shows the tick judged the job.
    let TestStorage { storage, dir: _dir } = storage().await;
    let sab = sabnzbd_mock_serving(
        sabnzbd_capture("queue-downloading-multi.json"),
        sabnzbd_capture("history-post-processing.json"),
    )
    .await;
    let client = seed_usenet_client(&storage, &sab, sabnzbd_client_row).await;
    seed_grab(
        &storage,
        client,
        SAB_POST_PROCESSING_JOB,
        GrabStatus::Grabbed,
    )
    .await;
    seed_grab(&storage, client, SAB_DOWNLOADING_JOB, GrabStatus::Grabbed).await;

    tick(&storage, STARTED_LONG_AGO).await;

    assert_eq!(
        (left_open(), retired_blocklisted()),
        (
            grab_state(&storage, SAB_POST_PROCESSING_JOB).await,
            grab_state(&storage, SAB_DOWNLOADING_JOB).await
        ),
        "a job being post-processed stays open past the stall window",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_operator_deleted_nzbget_job_retires_without_a_blocklist() {
    // NZBGet keeps an operator's deletion in its history as
    // `DELETED/MANUAL`, which cider does not report: the grab reads as
    // vanished, retires once past the grace, and its release stays
    // acquirable. Nothing is asked of NZBGet.
    let TestStorage { storage, dir: _dir } = storage().await;
    let nzbget = nzbget_mock_serving(
        nzbget_capture("status-downloading.json"),
        nzbget_capture("listgroups-dead-provider.json"),
        nzbget_capture("history-failures.json"),
    )
    .await;
    let client = seed_usenet_client(&storage, &nzbget, nzbget_client_row).await;
    seed_grab(&storage, client, NZBGET_DELETED_JOB, GrabStatus::Grabbed).await;

    tick_long_missing(&storage).await;

    assert_eq!(
        (retired_unblocklisted(), Vec::<NzbgetEdit>::new()),
        (
            grab_state(&storage, NZBGET_DELETED_JOB).await,
            nzbget_edits(&nzbget).await
        ),
        "the deleted job's grab retires unblocklisted and nothing is removed",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_sabnzbd_job_waiting_behind_another_never_stalls() {
    // SABnzbd downloads one job at a time and reads every job waiting
    // its turn `Downloading` at 0%; those jobs are queued, never stalled.
    // Only the job actually downloading can stall out.
    let TestStorage { storage, dir: _dir } = storage().await;
    let sab = sabnzbd_mock_serving(
        sabnzbd_capture("queue-downloading-multi.json"),
        sabnzbd_capture("history-one-file.json"),
    )
    .await;
    let client = seed_usenet_client(&storage, &sab, sabnzbd_client_row).await;
    for job in [
        SAB_DOWNLOADING_JOB,
        SAB_WAITING_JOBS[0],
        SAB_WAITING_JOBS[1],
    ] {
        seed_grab(&storage, client, job, GrabStatus::Grabbed).await;
    }

    tick(&storage, STARTED_LONG_AGO).await;

    assert_eq!(
        [retired_blocklisted(), left_open(), left_open()],
        [
            grab_state(&storage, SAB_DOWNLOADING_JOB).await,
            grab_state(&storage, SAB_WAITING_JOBS[0]).await,
            grab_state(&storage, SAB_WAITING_JOBS[1]).await,
        ],
        "past the stall window the downloading job stalls out; the jobs waiting \
             their turn stay open",
    );
    storage.close().await;
}
