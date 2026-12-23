use jiff::{SignedDuration, Timestamp};

use crate::client::{QueueState, TransferFailures, TransferOutcome};
use crate::soulseek::test::undelivered;
use crate::soulseek::wire::{SlskdFile, parse_slskd_time};

use super::{FileState, aggregate_state, map_file_state};

#[test]
fn maps_each_slskd_file_state() {
    assert_eq!(FileState::Waiting, map_file_state("Requested"));
    assert_eq!(FileState::Waiting, map_file_state("Queued, Remotely"));
    assert_eq!(FileState::Waiting, map_file_state("Queued, Locally"));
    assert_eq!(FileState::Downloading, map_file_state("Initializing"));
    assert_eq!(FileState::Downloading, map_file_state("InProgress"));
    for (flags, outcome) in [
        ("Succeeded", TransferOutcome::Transferred),
        ("Errored", TransferOutcome::Failed),
        ("Rejected", TransferOutcome::Rejected),
        ("TimedOut", TransferOutcome::TimedOut),
        ("Cancelled", TransferOutcome::Cancelled),
        ("Aborted", TransferOutcome::Aborted),
    ] {
        assert_eq!(
            FileState::Ended(outcome),
            map_file_state(&format!("Completed, {flags}")),
            "Completed|{flags} ends as {outcome:?}",
        );
    }
}

#[test]
fn batch_completes_only_when_every_file_succeeds() {
    let files = vec![
        file("Completed, Succeeded", 100, 100),
        file("Completed, Succeeded", 100, 100),
    ];
    assert_eq!(QueueState::Completed, aggregate_state(&files, now()));
}

#[test]
fn a_batch_whose_every_file_failed_is_undelivered_naming_each_failure() {
    let files = vec![
        file("Completed, Rejected", 100, 0),
        file("Completed, Rejected", 100, 0),
        file("Completed, Errored", 100, 20),
    ];
    assert_eq!(
        vec![Some(
            "no file transferred: 2 rejected by the peer, 1 failed".to_owned()
        )],
        undelivered(vec![aggregate_state(&files, now())]),
        "a batch whose every file ended failed is undelivered, counting why",
    );
}

#[test]
fn a_batch_that_ended_with_some_files_failed_is_partially_completed() {
    let files = vec![
        file("Completed, Succeeded", 100, 100),
        file("Completed, Cancelled", 100, 20),
    ];
    assert_eq!(
        QueueState::PartiallyCompleted {
            failures: failures(&[TransferOutcome::Transferred, TransferOutcome::Cancelled]),
        },
        aggregate_state(&files, now()),
        "a batch that ended with one file succeeded and one failed is partially completed",
    );
}

#[test]
fn transfer_failures_read_as_one_sentence_counting_each_kind() {
    assert_eq!(
        vec![
            "2 of 4 files did not transfer: 1 rejected by the peer, 1 still waiting in the peer's queue"
                .to_owned(),
            "no file transferred: 2 timed out".to_owned(),
        ],
        vec![
            failures(&[
                TransferOutcome::Transferred,
                TransferOutcome::LeftWaiting,
                TransferOutcome::Rejected,
                TransferOutcome::Transferred,
            ])
            .to_string(),
            failures(&[TransferOutcome::TimedOut, TransferOutcome::TimedOut]).to_string(),
        ],
    );
    assert_eq!(
        None,
        TransferFailures::of([TransferOutcome::Transferred]),
        "a batch whose every file transferred has no failures",
    );
}

#[test]
fn a_failed_file_does_not_end_a_batch_whose_other_files_are_in_flight() {
    let files = vec![
        file("Completed, Succeeded", 100, 100),
        file("Completed, Aborted", 100, 20),
        file("InProgress", 100, 40),
    ];
    assert_eq!(
        QueueState::Downloading,
        aggregate_state(&files, now()),
        "a batch with a file still in flight is downloading despite a failed file",
    );
}

#[test]
fn a_failed_file_and_one_the_peer_still_queues_wait_on_the_peer() {
    let files = vec![
        requested(
            file("Completed, Rejected", 100, 0),
            SignedDuration::from_hours(2),
        ),
        requested(
            file("Queued, Remotely", 100, 0),
            SignedDuration::from_hours(2),
        ),
    ];
    assert_eq!(
        QueueState::Queued,
        aggregate_state(&files, now()),
        "a batch whose peer still queues a file waits for it, never on the stall clock",
    );
}

#[test]
fn a_batch_the_peer_leaves_queued_for_a_day_keeps_what_arrived() {
    let day = SignedDuration::from_hours(24);
    let files = vec![
        ended(requested(file("Completed, Succeeded", 100, 100), day), day),
        requested(file("Queued, Remotely", 100, 0), day),
    ];
    assert_eq!(
        (
            QueueState::Queued,
            QueueState::PartiallyCompleted {
                failures: failures(&[TransferOutcome::Transferred, TransferOutcome::LeftWaiting,]),
            },
        ),
        (
            aggregate_state(&files, now() - SignedDuration::from_secs(1)),
            aggregate_state(&files, now()),
        ),
        "the queued file counts as not delivered once nothing moved for a day",
    );
}

#[test]
fn a_retry_re_request_does_not_restart_the_peer_queue_day() {
    let h = SignedDuration::from_hours;
    let arrived = SlskdFile {
        filename: "01.flac".to_owned(),
        enqueued_at: Some(slskd_time(h(30))),
        started_at: Some(slskd_time(h(30))),
        ..ended(
            requested(file("Completed, Succeeded", 100, 100), h(30)),
            h(29),
        )
    };
    let waiting = SlskdFile {
        filename: "03.flac".to_owned(),
        enqueued_at: Some(slskd_time(h(30))),
        ..requested(file("Queued, Remotely", 100, 0), h(30))
    };
    let asked_again = SlskdFile {
        filename: "02.flac".to_owned(),
        ..requested(file("Requested", 100, 0), SignedDuration::from_mins(1))
    };
    assert_eq!(
        QueueState::PartiallyCompleted {
            failures: failures(&[
                TransferOutcome::Transferred,
                TransferOutcome::LeftWaiting,
                TransferOutcome::LeftWaiting,
            ]),
        },
        aggregate_state(&[arrived, waiting, asked_again], now()),
        "a re-request ends the day its batch would have ended without it",
    );
}

#[test]
fn a_re_request_waits_out_its_day_once_no_file_of_the_first_request_waits() {
    let h = SignedDuration::from_hours;
    let files = |asked_ago| {
        vec![
            ended(
                requested(file("Completed, Succeeded", 100, 100), h(30)),
                h(29),
            ),
            requested(file("Requested", 100, 0), asked_ago),
        ]
    };
    assert_eq!(
        (
            QueueState::Queued,
            QueueState::PartiallyCompleted {
                failures: failures(&[TransferOutcome::Transferred, TransferOutcome::LeftWaiting,]),
            },
        ),
        (
            aggregate_state(&files(h(23)), now()),
            aggregate_state(&files(h(24)), now()),
        ),
        "the re-requested file waits a day from its request, then counts as not delivered",
    );
}

#[test]
fn a_timed_out_file_is_held_for_its_retry() {
    let files = |ago| {
        vec![
            file("Completed, Succeeded", 100, 100),
            ended(file("Completed, TimedOut", 100, 0), ago),
        ]
    };
    assert_eq!(
        (
            QueueState::Queued,
            QueueState::PartiallyCompleted {
                failures: failures(&[TransferOutcome::Transferred, TransferOutcome::TimedOut]),
            },
        ),
        (
            aggregate_state(&files(SignedDuration::from_mins(9)), now()),
            aggregate_state(&files(SignedDuration::from_mins(10)), now()),
        ),
        "a timed-out file waits ten minutes for its retry before the batch ends",
    );
}

#[test]
fn an_in_flight_batch_is_downloading_not_completed() {
    let files = vec![
        file("Completed, Succeeded", 100, 100),
        file("InProgress", 100, 40),
    ];
    assert_eq!(QueueState::Downloading, aggregate_state(&files, now()));
}

#[test]
fn an_all_queued_batch_is_queued() {
    let files = vec![file("Queued, Remotely", 100, 0), file("Requested", 100, 0)];
    assert_eq!(QueueState::Queued, aggregate_state(&files, now()));
}

fn file(state: &str, size: u64, transferred: u64) -> SlskdFile {
    SlskdFile {
        id: "id".to_owned(),
        filename: "a.flac".to_owned(),
        state: state.to_owned(),
        size,
        bytes_transferred: transferred,
        average_speed: 0.0,
        requested_at: None,
        enqueued_at: None,
        started_at: None,
        ended_at: None,
    }
}

fn now() -> Timestamp {
    parse_slskd_time("2026-11-11T12:00:00Z").expect("fixture instant")
}

fn slskd_time(ago: SignedDuration) -> String {
    (now() - ago).strftime("%Y-%m-%dT%H:%M:%S%.6f").to_string()
}

fn requested(file: SlskdFile, ago: SignedDuration) -> SlskdFile {
    SlskdFile {
        requested_at: Some(slskd_time(ago)),
        ..file
    }
}

fn ended(file: SlskdFile, ago: SignedDuration) -> SlskdFile {
    SlskdFile {
        ended_at: Some(slskd_time(ago)),
        ..file
    }
}

fn failures(outcomes: &[TransferOutcome]) -> TransferFailures {
    TransferFailures::of(outcomes.iter().copied()).expect("a failure among the outcomes")
}
