//! What the queue poll last learned of each enabled download client: the one
//! source of every read that only shows downloads, so none waits for a client.

use std::collections::{BTreeMap, BTreeSet};

use cider_search::QueueItemView;
use cider_storage::OpenDownload;

/// How the last read of one client's queue ended.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientQueue {
    /// The client answered.
    Answered {
        items: Vec<QueueItemView>,
        /// The newest grab recorded when the read began, `0` before the first.
        newest_grab: i64,
    },
    /// It could not be read; its downloads are left out until it can.
    Unread,
}

#[cfg(any(test, feature = "test-util"))]
impl ClientQueue {
    /// `items`, read after every grab was recorded.
    #[must_use]
    pub const fn answering(items: Vec<QueueItemView>) -> Self {
        Self::Answered {
            items,
            newest_grab: i64::MAX,
        }
    }
}

/// The last read of each enabled client, one that was never read left out.
#[derive(Debug, Clone, Default)]
pub struct ClientQueues(BTreeMap<i64, ClientQueue>);

impl ClientQueues {
    /// The downloads of the clients whose last read was answered, lowest
    /// client id first; `None` before any client was read.
    #[must_use]
    pub fn items(&self) -> Option<Vec<QueueItemView>> {
        (!self.0.is_empty()).then(|| {
            self.0
                .values()
                .flat_map(|queue| match queue {
                    ClientQueue::Answered { items, .. } => items.as_slice(),
                    ClientQueue::Unread => &[],
                })
                .cloned()
                .collect()
        })
    }

    /// Whether some client could not be read, so its downloads are unknown.
    #[must_use]
    pub fn misses_a_client(&self) -> bool {
        self.0.values().any(|queue| *queue == ClientQueue::Unread)
    }

    /// Whether `download` was grabbed after its client was last read, so the
    /// client took it and has not been asked about it yet.
    #[must_use]
    pub fn awaits(&self, download: &OpenDownload) -> bool {
        match self.0.get(&download.download_client) {
            Some(ClientQueue::Answered { items, newest_grab }) => {
                *newest_grab < download.grab_id
                    && items.iter().all(|item| item.id != download.external_id)
            }
            Some(ClientQueue::Unread) => false,
            None => true,
        }
    }

    // Whether the downloads shown changed.
    pub(crate) fn note(&mut self, client: i64, queue: ClientQueue) -> bool {
        let unread = queue == ClientQueue::Unread;
        let before = self.0.insert(client, queue);
        !(unread && before == Some(ClientQueue::Unread))
    }

    // Whether a client left.
    pub(crate) fn keep(&mut self, enabled: &BTreeSet<i64>) -> bool {
        let before = self.0.len();
        self.0.retain(|client, _queue| enabled.contains(client));
        self.0.len() < before
    }
}

#[cfg(test)]
mod test {
    use std::collections::BTreeSet;

    use cider_storage::OpenDownload;

    use super::{ClientQueue, ClientQueues};

    fn answered(newest_grab: i64) -> ClientQueue {
        ClientQueue::Answered {
            items: Vec::new(),
            newest_grab,
        }
    }

    fn grab(grab_id: i64) -> OpenDownload {
        OpenDownload {
            grab_id,
            download_client: 1,
            external_id: "handle".to_owned(),
        }
    }

    #[test]
    fn a_grab_is_awaited_until_a_read_begun_after_it_answers_or_one_fails() {
        let mut queues = ClientQueues::default();
        let never_read = queues.awaits(&grab(5));
        queues.note(1, answered(4));
        let read_before = queues.awaits(&grab(5));
        queues.note(1, answered(5));
        let read_after = queues.awaits(&grab(5));
        queues.note(1, ClientQueue::Unread);
        let failed = queues.awaits(&grab(6));

        assert_eq!(
            [true, true, false, false],
            [never_read, read_before, read_after, failed],
        );
    }

    #[test]
    fn a_client_that_is_switched_off_leaves_nothing_behind() {
        let mut queues = ClientQueues::default();
        queues.note(1, ClientQueue::Unread);
        let before = (queues.misses_a_client(), queues.items());

        let left = queues.keep(&BTreeSet::new());

        assert_eq!(
            ((true, Some(Vec::new())), true, (false, None)),
            (before, left, (queues.misses_a_client(), queues.items())),
        );
    }

    #[test]
    fn a_client_that_stays_unread_changes_nothing_shown() {
        let mut queues = ClientQueues::default();

        assert_eq!(
            [true, false, true, true],
            [
                queues.note(1, ClientQueue::Unread),
                queues.note(1, ClientQueue::Unread),
                queues.note(1, answered(0)),
                queues.note(1, answered(0)),
            ],
        );
    }
}
