//! How slskd's transfer states read: one file's, and a batch's from its files'.

use jiff::{SignedDuration, Timestamp};

use crate::client::{QueueState, TransferFailures, TransferOutcome};

use super::wire::{SlskdFile, TimeField};

// A full day reaches a peer that shares only in its own evening, in any time
// zone; the batches seen stuck in a peer's queue had waited for days.
const PEER_QUEUE_WAIT: SignedDuration = SignedDuration::from_hours(24);
// A peer whose transfer just timed out gets a while to come back before its
// file is asked for again.
const TIMED_OUT_RETRY_DELAY: SignedDuration = SignedDuration::from_mins(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FileState {
    Waiting,
    Downloading,
    Ended(TransferOutcome),
}

impl FileState {
    const fn ended_outcome(self) -> Option<TransferOutcome> {
        match self {
            Self::Waiting => Some(TransferOutcome::LeftWaiting),
            Self::Downloading => None,
            Self::Ended(outcome) => Some(outcome),
        }
    }
}

impl SlskdFile {
    pub(super) fn succeeded(&self) -> bool {
        map_file_state(&self.state) == FileState::Ended(TransferOutcome::Transferred)
    }
}

pub(super) fn aggregate_state(files: &[SlskdFile], now: Timestamp) -> QueueState {
    // An empty file set (a directory node whose `files` array is absent/empty) is
    // NON-terminal: reading it Completed/0-bytes would fire the import on nothing.
    // Queued never triggers an import,
    // and is never stall-eligible.
    if files.is_empty() {
        return QueueState::Queued;
    }
    let states: Vec<FileState> = files.iter().map(|file| file_state_at(file, now)).collect();
    if states.contains(&FileState::Downloading) {
        QueueState::Downloading
    } else if states.contains(&FileState::Waiting) && !waited_out(files, now) {
        QueueState::Queued
    } else {
        ended_state(states.into_iter().filter_map(FileState::ended_outcome))
    }
}

fn ended_state<I>(outcomes: I) -> QueueState
where
    I: IntoIterator<Item = TransferOutcome>,
{
    match TransferFailures::of(outcomes) {
        None => QueueState::Completed,
        Some(failures) if failures.any_transferred() => QueueState::PartiallyCompleted { failures },
        Some(failures) => QueueState::Undelivered { failures },
    }
}

fn file_state_at(file: &SlskdFile, now: Timestamp) -> FileState {
    let state = map_file_state(&file.state);
    let held_for_retry = state == FileState::Ended(TransferOutcome::TimedOut)
        && file
            .time(TimeField::Ended)
            .is_some_and(|ended| now.duration_since(ended) < TIMED_OUT_RETRY_DELAY);
    if held_for_retry {
        FileState::Waiting
    } else {
        state
    }
}

// A batch none of whose times reads never waits out: an unreadable time must
// not give up on a peer.
fn waited_out(files: &[SlskdFile], now: Timestamp) -> bool {
    let first_request = files
        .iter()
        .filter_map(|file| file.time(TimeField::Requested))
        .min();
    let asked_again = |file: &SlskdFile| {
        first_request
            .zip(file.time(TimeField::Requested))
            .is_some_and(|(first, requested)| {
                TIMED_OUT_RETRY_DELAY <= requested.duration_since(first)
            })
    };
    let first_request_waits = files
        .iter()
        .any(|file| !asked_again(file) && map_file_state(&file.state) == FileState::Waiting);
    files
        .iter()
        .filter(|file| !(first_request_waits && asked_again(file)))
        .flat_map(|file| TimeField::ALL.map(|field| file.time(field)))
        .flatten()
        .max()
        .is_some_and(|last| PEER_QUEUE_WAIT <= now.duration_since(last))
}

// slskd's state is a comma/space-joined bitflag set such as
// `"Completed, Succeeded"` or `"Queued, Remotely"`.
pub(super) fn map_file_state(state: &str) -> FileState {
    const FAILURES: [(&str, TransferOutcome); 5] = [
        ("Rejected", TransferOutcome::Rejected),
        ("TimedOut", TransferOutcome::TimedOut),
        ("Cancelled", TransferOutcome::Cancelled),
        ("Aborted", TransferOutcome::Aborted),
        ("Errored", TransferOutcome::Failed),
    ];
    let has = |token: &str| {
        state
            .split(|c: char| c == ',' || c.is_whitespace())
            .any(|part| part.eq_ignore_ascii_case(token))
    };
    if has("Completed") {
        FileState::Ended(if has("Succeeded") {
            TransferOutcome::Transferred
        } else {
            FAILURES
                .iter()
                .find(|(flag, _)| has(flag))
                .map_or(TransferOutcome::Failed, |(_, outcome)| *outcome)
        })
    } else if has("InProgress") || has("Initializing") {
        FileState::Downloading
    } else {
        // Requested / Queued (Locally | Remotely), and any not-yet-terminal flag.
        FileState::Waiting
    }
}

#[cfg(test)]
mod test;
