use cider_search::{ErrorCause, QueueStateView};
use cider_storage::ClientReportedError;

use super::super::Sighting::{self, InQueue as Seen};
use super::super::{DownloadClientKind, FailReason, Verdict, classify, within_stall_window};
use super::{
    NOW, REMOVAL_GRACE_SECS, SOULSEEK_REMOVAL_GRACE_SECS, STALL_TTL_SECS, STARTED_LONG_AGO, config,
    grab, queue_item,
};

#[test]
fn completed_is_left() {
    let record = grab(
        Some("hash-1"),
        NOW - STALL_TTL_SECS - 1,
        Some(NOW - STALL_TTL_SECS - 1),
    );
    let item = queue_item(QueueStateView::Completed, 1.0);
    assert_eq!(
        Verdict::Leave,
        classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
    );
}

#[test]
fn fresh_progress_is_left() {
    // Downloading with a progress timestamp inside the stall TTL: in-flight,
    // never re-grabbed.
    let record = grab(Some("hash-1"), NOW - STALL_TTL_SECS - 100, Some(NOW - 10));
    let item = queue_item(QueueStateView::Downloading, 0.4);
    assert_eq!(
        Verdict::Leave,
        classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
    );
}

#[test]
fn null_progress_within_ttl_of_grab_is_left() {
    // A downloading torrent with no progress recorded yet, but grabbed within
    // the stall TTL: still in-flight, never re-grabbed.
    let record = grab(Some("hash-1"), NOW - 10, None);
    let item = queue_item(QueueStateView::Downloading, 0.0);
    assert_eq!(
        Verdict::Leave,
        classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
    );
}

#[test]
fn stale_progress_incomplete_is_stalled() {
    let record = grab(
        Some("hash-1"),
        NOW - STALL_TTL_SECS - 100,
        Some(NOW - STALL_TTL_SECS - 1),
    );
    let item = queue_item(QueueStateView::Downloading, 0.4);
    assert_eq!(
        Verdict::Fail(FailReason::Stalled),
        classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
    );
}

#[test]
fn null_progress_past_ttl_is_stalled() {
    // A downloading torrent that has never recorded progress and was grabbed
    // past the stall TTL (with an old process start) is stalled. Only
    // `Downloading` is stall-eligible — the `Queued` case is covered by
    // `queued_past_stall_ttl_is_left`.
    let record = grab(Some("hash-1"), NOW - STALL_TTL_SECS - 1, None);
    let item = queue_item(QueueStateView::Downloading, 0.0);
    assert_eq!(
        Verdict::Fail(FailReason::Stalled),
        classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
    );
}

#[test]
fn stale_but_complete_bytes_is_left() {
    // Fully downloaded yet not marked Completed by the client, and past the
    // stall TTL: left for the client/import to finalize, never failed.
    let record = grab(
        Some("hash-1"),
        NOW - STALL_TTL_SECS - 100,
        Some(NOW - STALL_TTL_SECS - 1),
    );
    let item = queue_item(QueueStateView::Downloading, 1.0);
    assert_eq!(
        Verdict::Leave,
        classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
    );
}

#[test]
fn errored_is_failed_with_reason() {
    let record = grab(Some("hash-1"), NOW - 10, Some(NOW - 10));
    let item = queue_item(
        QueueStateView::Errored {
            reason: "disk full".to_owned(),
            cause: ErrorCause::Unspecified,
        },
        0.4,
    );
    assert_eq!(
        Verdict::Fail(FailReason::Errored(ClientReportedError::new("disk full"))),
        classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
    );
}

#[test]
fn relocating_is_left_regardless_of_duration() {
    // A `moving` torrent (files being relocated) is byte-complete and healthy.
    // A large library move on spinning disks can run far past the stall TTL at
    // progress 1.0; the reconciler must leave it structurally — never stalled,
    // never errored, never retired — rather than deleting a torrent mid-move.
    // Grabbed and last-progressed long before the stall window, with an
    // old process start so no restart grace rescues it: still left.
    let record = grab(
        Some("hash-1"),
        NOW - STALL_TTL_SECS * 10,
        Some(NOW - STALL_TTL_SECS * 10),
    );
    let item = queue_item(QueueStateView::Relocating, 1.0);
    assert_eq!(
        Verdict::Leave,
        classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config()),
    );
}

#[test]
fn paused_is_left() {
    let record = grab(
        Some("hash-1"),
        NOW - STALL_TTL_SECS - 1,
        Some(NOW - STALL_TTL_SECS - 1),
    );
    let item = queue_item(QueueStateView::Paused, 0.4);
    assert_eq!(
        Verdict::Leave,
        classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
    );
}

#[test]
fn absent_within_grace_is_left() {
    let record = grab(Some("hash-1"), NOW - 10, None);
    assert_eq!(
        Verdict::Leave,
        classify(
            &record,
            Sighting::MissingSince(record.grabbed_at),
            NOW,
            STARTED_LONG_AGO,
            None,
            &config()
        )
    );
}

#[test]
fn soulseek_absent_past_qbt_grace_but_within_soulseek_grace_is_left() {
    // A Soulseek batch sits "Queued, Remotely" and stays
    // absent from slskd's transfer list until a peer grants an upload slot —
    // routinely past the 5-minute qBittorrent grace. Absent, older than the
    // qBittorrent grace but younger than the Soulseek grace: still in-flight,
    // left open rather than retired as vanished.
    let grabbed_at = NOW - REMOVAL_GRACE_SECS - 1;
    assert!(
        grabbed_at > NOW - SOULSEEK_REMOVAL_GRACE_SECS,
        "fixture: past the qBittorrent grace yet within the Soulseek grace",
    );
    let record = grab(Some("hash-1"), grabbed_at, None);
    assert_eq!(
        Verdict::Leave,
        classify(
            &record,
            Sighting::MissingSince(record.grabbed_at),
            NOW,
            STARTED_LONG_AGO,
            Some(DownloadClientKind::Soulseek),
            &config(),
        )
    );
}

#[test]
fn qbittorrent_absent_past_grace_is_still_removed() {
    // The same absence age retires a qBittorrent grab unchanged — the per-kind
    // grace does not weaken genuine-removal detection for qBittorrent.
    let record = grab(Some("hash-1"), NOW - REMOVAL_GRACE_SECS - 1, None);
    assert_eq!(
        Verdict::Fail(FailReason::Removed),
        classify(
            &record,
            Sighting::MissingSince(record.grabbed_at),
            NOW,
            STARTED_LONG_AGO,
            Some(DownloadClientKind::Qbittorrent),
            &config(),
        )
    );
}

#[test]
fn a_sabnzbd_grab_uses_the_standard_removal_grace() {
    // A SABnzbd job is listed from the moment it is added, so its absence
    // is judged on the standard grace, not Soulseek's peer-queue one.
    let record = grab(Some("SABnzbd_nzo_1"), NOW - REMOVAL_GRACE_SECS - 1, None);
    assert_eq!(
        Verdict::Fail(FailReason::Removed),
        classify(
            &record,
            Sighting::MissingSince(record.grabbed_at),
            NOW,
            STARTED_LONG_AGO,
            Some(DownloadClientKind::Sabnzbd),
            &config(),
        ),
        "a SABnzbd grab absent past the standard grace is removed"
    );
}

#[test]
fn an_nzbget_grab_uses_the_standard_removal_grace() {
    // An NZBGet job is listed from the moment it is appended, so its
    // absence is judged on the standard grace, not Soulseek's one.
    let record = grab(
        Some("11:b229971d71c32687"),
        NOW - REMOVAL_GRACE_SECS - 1,
        None,
    );
    assert_eq!(
        Verdict::Fail(FailReason::Removed),
        classify(
            &record,
            Sighting::MissingSince(record.grabbed_at),
            NOW,
            STARTED_LONG_AGO,
            Some(DownloadClientKind::Nzbget),
            &config(),
        ),
        "an NZBGet grab absent past the standard grace is removed"
    );
}

#[test]
fn soulseek_absent_past_soulseek_grace_is_removed() {
    // A Soulseek grab absent beyond even the long grace is genuinely gone and
    // retires — the longer window defers detection, it does not disable it.
    let record = grab(Some("hash-1"), NOW - SOULSEEK_REMOVAL_GRACE_SECS - 1, None);
    assert_eq!(
        Verdict::Fail(FailReason::Removed),
        classify(
            &record,
            Sighting::MissingSince(record.grabbed_at),
            NOW,
            STARTED_LONG_AGO,
            Some(DownloadClientKind::Soulseek),
            &config(),
        )
    );
}

#[test]
fn within_stall_window_uses_grab_time_when_no_progress() {
    let record = grab(Some("hash-1"), NOW - 10, None);
    assert!(within_stall_window(
        &record,
        NOW,
        STARTED_LONG_AGO,
        STALL_TTL_SECS
    ));
    let old = grab(Some("hash-1"), NOW - STALL_TTL_SECS - 1, None);
    assert!(!within_stall_window(
        &old,
        NOW,
        STARTED_LONG_AGO,
        STALL_TTL_SECS
    ));
}

#[test]
fn within_stall_window_floors_on_process_start() {
    // A progress timestamp older than the stall TTL is rescued by a recent
    // process start (the restart grace); an old process start does not rescue.
    let stale = grab(
        Some("hash-1"),
        NOW - STALL_TTL_SECS - 100,
        Some(NOW - STALL_TTL_SECS - 1),
    );
    assert!(within_stall_window(&stale, NOW, NOW - 10, STALL_TTL_SECS));
    assert!(!within_stall_window(
        &stale,
        NOW,
        STARTED_LONG_AGO,
        STALL_TTL_SECS
    ));
}

#[test]
fn queued_past_stall_ttl_is_left() {
    // A queued item is waiting on the client's max-active-downloads limiter,
    // not dead — it must never be stalled, even well past the TTL.
    let record = grab(Some("hash-1"), NOW - STALL_TTL_SECS - 1, None);
    let item = queue_item(QueueStateView::Queued, 0.0);
    assert_eq!(
        Verdict::Leave,
        classify(&record, Seen(&item), NOW, STARTED_LONG_AGO, None, &config())
    );
}

#[test]
fn downloading_stale_progress_but_recent_start_is_left() {
    // The persisted last_progress_at is stale, but the reconciler just
    // started, so the process-start grace keeps the torrent in-flight for a
    // full TTL — no destructive false-stall on the first tick after a restart.
    let record = grab(
        Some("hash-1"),
        NOW - STALL_TTL_SECS - 100,
        Some(NOW - STALL_TTL_SECS - 1),
    );
    let item = queue_item(QueueStateView::Downloading, 0.4);
    assert_eq!(
        Verdict::Leave,
        classify(&record, Seen(&item), NOW, NOW - 10, None, &config())
    );
}

#[test]
fn remove_from_client_gates_on_reason() {
    // Destructive client removal (torrent + partial files) is allowed only
    // for reasons whose files are still on the client.
    assert!(FailReason::Stalled.remove_from_client());
    assert!(FailReason::Errored(ClientReportedError::new("disk full")).remove_from_client());
    assert!(
        !FailReason::Removed.remove_from_client(),
        "a vanished download has nothing left to remove",
    );
}

#[test]
fn a_handleless_grab_is_classified_retirable_once_past_the_grace() {
    // A grab with no handle can
    // never be correlated to a queue item, so it can never be observed
    // completing — left open it wedges its target behind the no-double-grab
    // gate forever. Asserted at `classify`, because a test that calls
    // `retire_in_storage` directly passes whether or not the loop ever
    // produces the verdict that reaches it.
    let young = grab(None, NOW - REMOVAL_GRACE_SECS + 1, None);
    assert_eq!(
        Verdict::Leave,
        classify(
            &young,
            Sighting::MissingSince(young.grabbed_at),
            NOW,
            STARTED_LONG_AGO,
            None,
            &config()
        ),
        "inside the grace window the handle may still be reported",
    );

    let old = grab(None, NOW - REMOVAL_GRACE_SECS - 1, None);
    assert_eq!(
        Verdict::Fail(FailReason::Removed),
        classify(
            &old,
            Sighting::MissingSince(old.grabbed_at),
            NOW,
            STARTED_LONG_AGO,
            None,
            &config()
        ),
        "past it there is nothing left to correlate against",
    );
}
