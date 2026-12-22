//! A fake [`DownloadClient`] for end-to-end tests.
//!
//! It performs no network I/O, so a test drives the grab → import
//! seam without a real download client.
//!
//! The client is `Clone` (its state is an `Arc`) so the same instance can back
//! both the grab seam (which enqueues) and the import pipeline (which snapshots
//! the queue) within one test, sharing the recorded state.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;

use cider_download::{
    ClientEndpoint, DownloadClient, DownloadClientId, DownloadClientKind, DownloadError,
    DownloadHandle, EnqueueRequest, FileSelection, FinishedOutput, NetworkSession, QueueItem,
    QueueState, TransferFailures,
};

const CLIENT_ID: i64 = 1;
const CLIENT_NAME: &str = "fake-qbit";
const CLIENT_URL: &str = "http://fake-qbit.test:8080/";
const DEFAULT_SAVE_PATH: &str = "/downloads";

type Hook = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

#[derive(Default)]
struct Inner {
    items: Vec<QueueItem>,
    enqueued: Vec<EnqueueRequest>,
    removed: Vec<(DownloadHandle, bool)>,
    resumed: Vec<DownloadHandle>,
    after_enqueue: Option<Hook>,
    default_save_path: Option<PathBuf>,
    during_save_path: Option<Hook>,
    during_queue: Option<Hook>,
}

/// A fake download client serving a fixed queue snapshot and recording enqueues.
///
/// Construct it empty with [`FakeDownloadClient::new`], register the completed
/// downloads a test expects via [`FakeDownloadClient::add_completed`], and read
/// back the recorded enqueues with [`FakeDownloadClient::enqueued_count`] /
/// [`FakeDownloadClient::last_enqueued_url`].
#[derive(Clone, Default)]
pub struct FakeDownloadClient {
    inner: Arc<Mutex<Inner>>,
}

fn parent_dir(content_path: &std::path::Path) -> PathBuf {
    content_path
        .parent()
        .map_or_else(|| content_path.to_path_buf(), std::path::Path::to_path_buf)
}

impl FakeDownloadClient {
    /// A fake client with an empty queue and no recorded enqueues.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A fake client holding one completed download, as
    /// [`Self::add_completed`] registers it.
    #[must_use]
    pub fn completed(external_id: &str, name: &str, content_path: PathBuf) -> Self {
        let client = Self::new();
        client.add_completed(external_id, name, content_path);
        client
    }

    /// A fake client holding one completed download, as
    /// [`Self::add_completed_with_base`] registers it.
    #[must_use]
    pub fn completed_with_base(
        external_id: &str,
        name: &str,
        save_path: PathBuf,
        content_path: PathBuf,
    ) -> Self {
        let client = Self::new();
        client.add_completed_with_base(external_id, name, save_path, content_path);
        client
    }

    /// Register a completed download the [`queue`](DownloadClient::queue)
    /// snapshot will report.
    ///
    /// `external_id` is the handle the pipeline locates the item by (the value a
    /// prior [`enqueue`](DownloadClient::enqueue) returned); `content_path` is the
    /// item's own file or directory, which the import pipeline walks for importable
    /// files. The item's `save_path` is set to the parent of `content_path` (the
    /// client's shared base dir), which the pipeline must NOT scan.
    ///
    /// # Panics
    /// Never panics in normal use: the lock is only poisoned if another holder
    /// panicked, which a test fake never does on the happy path.
    pub fn add_completed(&self, external_id: &str, name: &str, content_path: PathBuf) {
        self.add(
            external_id,
            name,
            parent_dir(&content_path),
            content_path,
            QueueState::Completed,
        );
    }

    /// Register a completed download with an explicit shared base `save_path` and
    /// a distinct `content_path`.
    ///
    /// This models a real download client where many torrents share one base
    /// directory: `save_path` is the shared base (holding sibling/foreign files),
    /// and `content_path` is this item's own file or subdirectory. The import
    /// pipeline must scan only `content_path`.
    ///
    /// # Panics
    /// Never panics in normal use: the lock is only poisoned if another holder
    /// panicked, which a test fake never does on the happy path.
    pub fn add_completed_with_base(
        &self,
        external_id: &str,
        name: &str,
        save_path: PathBuf,
        content_path: PathBuf,
    ) {
        self.add(
            external_id,
            name,
            save_path,
            content_path,
            QueueState::Completed,
        );
    }

    /// Report `state` for the registered download `external_id` from now on
    /// (a held download that leaves `Completed`, say).
    ///
    /// # Panics
    /// Never panics in normal use: the lock is only poisoned if another holder
    /// panicked, which a test fake never does on the happy path.
    pub fn set_state(&self, external_id: &str, state: &QueueState) {
        if let Ok(mut inner) = self.inner.lock() {
            for item in inner
                .items
                .iter_mut()
                .filter(|item| item.handle.external_id == external_id)
            {
                item.state = state.clone();
            }
        }
    }

    /// Register a download whose transfers all ended with only some succeeded
    /// (a Soulseek batch a peer partly refused), as [`Self::add_completed`]
    /// registers a completed one: `content_path` holds the files that arrived,
    /// and `failures` counts the ones that did not.
    pub fn add_partially_completed(
        &self,
        external_id: &str,
        name: &str,
        content_path: PathBuf,
        failures: TransferFailures,
    ) {
        self.add(
            external_id,
            name,
            parent_dir(&content_path),
            content_path,
            QueueState::PartiallyCompleted { failures },
        );
    }

    /// The handles resumed so far, in order.
    #[must_use]
    pub fn resumed(&self) -> Vec<DownloadHandle> {
        self.inner
            .lock()
            .map_or_else(|_poisoned| Vec::new(), |inner| inner.resumed.clone())
    }

    fn add(
        &self,
        external_id: &str,
        name: &str,
        save_path: PathBuf,
        content_path: PathBuf,
        state: QueueState,
    ) {
        let item = QueueItem {
            handle: DownloadHandle {
                client_id: DownloadClientId::new(CLIENT_ID),
                external_id: external_id.to_owned(),
            },
            name: name.to_owned(),
            client: "fake".to_owned(),
            category: "movies".to_owned(),
            progress: 1.0,
            state,
            size_bytes: 0,
            downloaded_bytes: 0,
            speed_bytes_per_sec: 0,
            eta: None,
            save_path,
            content_path,
        };
        if let Ok(mut inner) = self.inner.lock() {
            inner.items.push(item);
        }
    }

    /// Run `hook` inside the next enqueue, once the request is recorded and
    /// before the handle is returned: the window in which the client holds a
    /// release its grab has not recorded yet, for a test to land an import tick
    /// in. The hook is dropped once it runs, so one capturing this client does
    /// not keep it alive.
    ///
    /// # Panics
    /// Never panics in normal use: the lock is only poisoned if another holder
    /// panicked, which a test fake never does on the happy path.
    pub fn after_enqueue<F, Fut>(&self, hook: F)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let hook: Hook = Box::new(move || Box::pin(hook()));
        if let Ok(mut inner) = self.inner.lock() {
            inner.after_enqueue = Some(hook);
        }
    }

    /// Answer [`default_save_path`](DownloadClient::default_save_path) with
    /// `path` instead of `/downloads`.
    ///
    /// # Panics
    /// Never panics in normal use: the lock is only poisoned if another holder
    /// panicked, which a test fake never does on the happy path.
    pub fn set_default_save_path(&self, path: PathBuf) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.default_save_path = Some(path);
        }
    }

    /// Run `hook` inside the next
    /// [`default_save_path`](DownloadClient::default_save_path) call, before
    /// it answers: a window inside whatever reads the download directory (a
    /// manual import does, under its download's lock), for a test to land an
    /// import tick in. The hook is dropped once it runs.
    ///
    /// # Panics
    /// Never panics in normal use: the lock is only poisoned if another holder
    /// panicked, which a test fake never does on the happy path.
    pub fn during_save_path<F, Fut>(&self, hook: F)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let hook: Hook = Box::new(move || Box::pin(hook()));
        if let Ok(mut inner) = self.inner.lock() {
            inner.during_save_path = Some(hook);
        }
    }

    /// Run `hook` inside the next [`queue`](DownloadClient::queue) call, before
    /// it answers: the window of an import tick's queue read. The hook is dropped
    /// once it runs.
    ///
    /// # Panics
    /// Never panics in normal use: the lock is only poisoned if another holder
    /// panicked, which a test fake never does on the happy path.
    pub fn during_queue<F, Fut>(&self, hook: F)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let hook: Hook = Box::new(move || Box::pin(hook()));
        if let Ok(mut inner) = self.inner.lock() {
            inner.during_queue = Some(hook);
        }
    }

    /// How many enqueues this client has recorded.
    #[must_use]
    pub fn enqueued_count(&self) -> usize {
        self.inner.lock().map_or(0, |inner| inner.enqueued.len())
    }

    /// The release URL of the most recent enqueue, if any. The variant carries
    /// the magnet / file URL the grab pushed, so a test can assert the right
    /// release reached the client.
    #[must_use]
    pub fn last_enqueued_url(&self) -> Option<String> {
        let inner = self.inner.lock().ok()?;
        inner.enqueued.last().map(|req| match &req.release_url {
            cider_download::ReleaseUrl::Magnet(uri) => uri.clone(),
            cider_download::ReleaseUrl::TorrentFile { url, .. }
            | cider_download::ReleaseUrl::NzbFile { url, .. } => url.to_string(),
            cider_download::ReleaseUrl::PeerFolder { peer, remote_dir } => {
                format!("slsk://{peer}/{remote_dir}")
            }
        })
    }

    /// The release title the most recent enqueue carried, if any.
    #[must_use]
    pub fn last_enqueued_title(&self) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| inner.enqueued.last().map(|req| req.title.clone()))
    }

    /// The `(handle, delete_files)` pairs this client has recorded, oldest
    /// first — one per [`remove`](DownloadClient::remove) call. Lets a test
    /// assert the import loop removed exactly the expected torrent (and whether
    /// it asked to delete the files), mirroring the [`enqueued_count`] log.
    ///
    /// [`enqueued_count`]: Self::enqueued_count
    #[must_use]
    pub fn removed(&self) -> Vec<(DownloadHandle, bool)> {
        self.inner
            .lock()
            .map_or_else(|_| Vec::new(), |inner| inner.removed.clone())
    }

    /// The file selection the most recent enqueue carried.
    #[must_use]
    pub fn last_enqueued_files(&self) -> Option<FileSelection> {
        let inner = self.inner.lock().ok()?;
        inner.enqueued.last().map(|req| req.files.clone())
    }

    /// The pre-fetched `.torrent`/`.nzb` bytes carried by the most recent
    /// enqueue, if any. `Some(bytes)` means the grab path resolved the file
    /// content before enqueue (the synchronous qBittorrent file-part path);
    /// `None` means a magnet or an unresolved URL reference. Lets a test assert
    /// the grab fetched the file rather than deferring the fetch to the client.
    #[must_use]
    pub fn last_enqueued_content(&self) -> Option<Bytes> {
        let inner = self.inner.lock().ok()?;
        inner
            .enqueued
            .last()
            .and_then(|req| match &req.release_url {
                cider_download::ReleaseUrl::TorrentFile { content, .. }
                | cider_download::ReleaseUrl::NzbFile { content, .. } => content.clone(),
                cider_download::ReleaseUrl::Magnet(_)
                | cider_download::ReleaseUrl::PeerFolder { .. } => None,
            })
    }
}

#[async_trait]
impl DownloadClient for FakeDownloadClient {
    fn id(&self) -> DownloadClientId {
        DownloadClientId::new(CLIENT_ID)
    }

    fn name(&self) -> &str {
        CLIENT_NAME
    }

    fn endpoint(&self) -> ClientEndpoint {
        ClientEndpoint::stored(DownloadClientKind::Qbittorrent, CLIENT_URL)
    }

    async fn enqueue(&self, request: EnqueueRequest) -> Result<DownloadHandle, DownloadError> {
        let external_id = format!("hash-{}", self.enqueued_count() + 1);
        let after_enqueue = self.inner.lock().ok().and_then(|mut inner| {
            inner.enqueued.push(request);
            inner.after_enqueue.take()
        });
        if let Some(hook) = after_enqueue {
            hook().await;
        }
        Ok(DownloadHandle {
            client_id: DownloadClientId::new(CLIENT_ID),
            external_id,
        })
    }

    async fn queue(&self) -> Result<Vec<QueueItem>, DownloadError> {
        let hook = self
            .inner
            .lock()
            .ok()
            .and_then(|mut inner| inner.during_queue.take());
        if let Some(hook) = hook {
            hook().await;
        }
        Ok(self
            .inner
            .lock()
            .map_or_else(|_| Vec::new(), |inner| inner.items.clone()))
    }

    async fn pause(&self, _handle: &DownloadHandle) -> Result<(), DownloadError> {
        Ok(())
    }

    async fn resume(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
        if let Ok(mut inner) = self.inner.lock() {
            inner.resumed.push(handle.clone());
        }
        Ok(())
    }

    async fn remove(
        &self,
        handle: &DownloadHandle,
        delete_files: bool,
    ) -> Result<(), DownloadError> {
        if let Ok(mut inner) = self.inner.lock() {
            inner.removed.push((handle.clone(), delete_files));
            // Mirror a real client: a removed transfer no longer surfaces in the
            // queue snapshot, so a later tick does not re-process it.
            inner
                .items
                .retain(|item| item.handle.external_id != handle.external_id);
        }
        Ok(())
    }

    async fn finished_output(
        &self,
        _handle: &DownloadHandle,
    ) -> Result<Option<FinishedOutput>, DownloadError> {
        Ok(None)
    }

    async fn health(&self) -> Result<(), DownloadError> {
        Ok(())
    }

    async fn default_save_path(&self) -> Result<PathBuf, DownloadError> {
        let (path, hook) = self.inner.lock().map_or((None, None), |mut inner| {
            (
                inner.default_save_path.clone(),
                inner.during_save_path.take(),
            )
        });
        if let Some(hook) = hook {
            hook().await;
        }
        Ok(path.unwrap_or_else(|| PathBuf::from(DEFAULT_SAVE_PATH)))
    }

    fn network_session(&self) -> Option<&dyn NetworkSession> {
        None
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::path::PathBuf;

    use cider_download::{DownloadClient, EnqueueRequest, FileSelection, QueueState, ReleaseUrl};

    use super::FakeDownloadClient;

    fn magnet_request(uri: &str) -> EnqueueRequest {
        EnqueueRequest {
            release_url: ReleaseUrl::Magnet(uri.to_owned()),
            title: "Some.Movie.2024.1080p.WEB-DL".to_owned(),
            save_path: None,
            files: FileSelection::Whole,
            soulseek_match: None,
        }
    }

    #[tokio::test]
    async fn enqueue_records_the_request_and_returns_a_handle() {
        let client = FakeDownloadClient::new();
        assert_eq!(0, client.enqueued_count());
        let handle = client
            .enqueue(magnet_request("magnet:?xt=urn:btih:abc"))
            .await
            .expect("enqueue");
        assert_eq!("hash-1", handle.external_id);
        assert_eq!(1, client.enqueued_count());
        assert_eq!(
            Some("magnet:?xt=urn:btih:abc".to_owned()),
            client.last_enqueued_url(),
        );
    }

    #[tokio::test]
    async fn handles_are_sequential_across_enqueues() {
        let client = FakeDownloadClient::new();
        let first = client
            .enqueue(magnet_request("magnet:?xt=urn:btih:1"))
            .await
            .expect("first");
        let second = client
            .enqueue(magnet_request("magnet:?xt=urn:btih:2"))
            .await
            .expect("second");
        assert_eq!("hash-1", first.external_id);
        assert_eq!("hash-2", second.external_id);
    }

    #[tokio::test]
    async fn queue_serves_the_registered_completed_items() {
        let client = FakeDownloadClient::new();
        assert!(client.queue().await.expect("empty queue").is_empty());
        client.add_completed("hash-1", "A Movie", PathBuf::from("/dl/a-movie"));
        let items = client.queue().await.expect("queue");
        assert_eq!(1, items.len());
        assert_eq!("hash-1", items[0].handle.external_id);
        assert_eq!(QueueState::Completed, items[0].state);
        // The item's own path is content_path; save_path is the shared base
        // (the parent), which the import pipeline must not scan.
        assert_eq!(PathBuf::from("/dl/a-movie"), items[0].content_path);
        assert_eq!(PathBuf::from("/dl"), items[0].save_path);
    }

    #[tokio::test]
    async fn add_completed_with_base_keeps_save_path_and_content_path_distinct() {
        let client = FakeDownloadClient::new();
        client.add_completed_with_base(
            "hash-2",
            "B Movie",
            PathBuf::from("/downloads"),
            PathBuf::from("/downloads/B Movie"),
        );
        let items = client.queue().await.expect("queue");
        assert_eq!(1, items.len());
        assert_eq!(PathBuf::from("/downloads"), items[0].save_path);
        assert_eq!(PathBuf::from("/downloads/B Movie"), items[0].content_path);
    }

    #[tokio::test]
    async fn remove_records_the_handle_and_delete_flag() {
        use cider_download::{DownloadClientId, DownloadHandle};
        let client = FakeDownloadClient::new();
        assert!(client.removed().is_empty(), "nothing removed yet");
        let handle = DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: "hash-9".to_owned(),
        };
        client.remove(&handle, true).await.expect("remove");
        let removed = client.removed();
        assert_eq!(1, removed.len());
        assert_eq!("hash-9", removed[0].0.external_id);
        assert!(removed[0].1, "the delete_files flag is recorded");
    }

    #[tokio::test]
    async fn clones_share_recorded_state() {
        let client = FakeDownloadClient::new();
        let clone = client.clone();
        clone
            .enqueue(magnet_request("magnet:?xt=urn:btih:shared"))
            .await
            .expect("enqueue on clone");
        clone.add_completed("hash-1", "X", PathBuf::from("/dl/x"));
        // The original sees the clone's writes — same Arc-backed state.
        assert_eq!(1, client.enqueued_count());
        assert_eq!(1, client.queue().await.expect("queue").len());
    }
}
