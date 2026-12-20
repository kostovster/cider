use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use cider_download::{DownloadClientId, QueueItem};
use cider_search::QueueItemView;
use cider_storage::GrabRecord;

/// A download as its client's queue names it: the client's row and the
/// client's handle for the download.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DownloadKey {
    client: DownloadClientId,
    external_id: String,
}

impl DownloadKey {
    #[must_use]
    pub fn of_item(item: &QueueItem) -> Self {
        Self {
            client: item.handle.client_id,
            external_id: item.handle.external_id.clone(),
        }
    }

    #[must_use]
    pub fn of_view(item: &QueueItemView) -> Self {
        Self {
            client: DownloadClientId::new(item.client_id),
            external_id: item.id.clone(),
        }
    }

    /// The key of the download `grab` pushed; `None` when it recorded no handle.
    #[must_use]
    pub fn of_grab(grab: &GrabRecord) -> Option<Self> {
        grab.external_id.clone().map(|external_id| Self {
            client: DownloadClientId::new(grab.download_client),
            external_id,
        })
    }

    #[must_use]
    pub fn external_id(&self) -> &str {
        &self.external_id
    }

    #[must_use]
    pub const fn is_on(&self, client: DownloadClientId) -> bool {
        self.client.row() == client.row()
    }
}

/// One lock per completed download, shared by the music import loop and the
/// manual import; it keeps only the locks someone holds.
#[derive(Debug, Default)]
pub struct DownloadLocks {
    locks: Mutex<HashMap<DownloadKey, Weak<tokio::sync::Mutex<()>>>>,
}

impl DownloadLocks {
    /// The lock of `download`: the one every live caller shares, else a new
    /// one.
    pub fn lock_for(&self, download: DownloadKey) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(&download).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(download, Arc::downgrade(&lock));
        lock
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_download::DownloadClientId;

    use super::{DownloadKey, DownloadLocks};

    #[tokio::test]
    async fn one_download_shares_one_lock_and_others_are_free() {
        let locks = DownloadLocks::default();
        let held = locks.lock_for(key(1, "hash-a"));
        let _guard = held.lock().await;

        assert_eq!(
            (true, false, false),
            (
                locks.lock_for(key(1, "hash-a")).try_lock().is_err(),
                locks.lock_for(key(2, "hash-a")).try_lock().is_err(),
                locks.lock_for(key(1, "hash-b")).try_lock().is_err(),
            ),
            "the held download's lock is taken; another client's or handle's is free",
        );
    }

    #[tokio::test]
    async fn a_released_lock_is_free_again_and_forgotten() {
        let locks = DownloadLocks::default();
        {
            let held = locks.lock_for(key(1, "hash-a"));
            let _guard = held.lock().await;
        }
        let free = locks.lock_for(key(1, "hash-a")).try_lock().is_ok();
        let live = locks.lock_for(key(1, "hash-b"));
        let remembered = locks.locks.lock().expect("registry").len();

        assert_eq!(
            (true, 1),
            (free, remembered),
            "a dropped lock is free again, and a later call forgets every lock no one holds",
        );
        drop(live);
    }

    fn key(client: i64, external_id: &str) -> DownloadKey {
        DownloadKey {
            client: DownloadClientId::new(client),
            external_id: external_id.to_owned(),
        }
    }
}
