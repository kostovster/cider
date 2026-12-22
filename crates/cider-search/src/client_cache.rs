//! App-scoped cache of live adapter instances.
//!
//! The key is the stored row id; validity is a caller-supplied `hash` of the
//! config fields that define the adapter's identity. A repeated `(id, hash)` returns the cached `Arc`; a
//! changed `hash` rebuilds and replaces the entry, dropping the cache's clone of
//! the old `Arc` so its `Drop` runs once the last in-flight caller releases it.
//!
//! Nothing evicts an entry for its age or its row's delete: it is replaced when
//! the same row id is rebuilt under a new key, and a download client also goes
//! when a Test was let in. So the keyspace is bounded by the number of distinct
//! row ids **dialled since boot**, not by the number of currently-configured
//! rows. Deleting a client or indexer does not drop its entry, so a
//! delete-and-recreate cycle pins the old adapter (and its idle keep-alive
//! connections) for the process lifetime.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};

use cider_common::settings_validation::EgressPolicy;
use cider_download::DownloadClient;
use cider_events::EventBus;
use cider_indexers::Indexer;

use crate::service::SearchServiceError;

/// App-owned cache of live adapter instances keyed by stored row id, carrying the
/// config-hash that built each. Cheap to clone.
///
/// It carries the [`EgressPolicy`] every adapter it builds is guarded by, and the
/// webhook bus an indexer health flip is published on. [`Default`] holds
/// neither: it refuses private hosts and publishes nothing.
#[derive(Clone, Default)]
pub struct AdapterCache {
    inner: Arc<Inner>,
}

type CacheMap<T> = Mutex<HashMap<i64, Entry<T>>>;

#[derive(Default)]
struct Inner {
    indexers: CacheMap<Arc<dyn Indexer>>,
    download: CacheMap<Arc<dyn DownloadClient>>,
    policy: EgressPolicy,
    events: Option<Arc<EventBus>>,
}

struct Entry<T> {
    hash: u64,
    value: T,
}

impl AdapterCache {
    /// An empty cache carrying `policy` and publishing to `events` — the
    /// composition root's constructor.
    #[must_use]
    pub fn new(policy: EgressPolicy, events: Arc<EventBus>) -> Self {
        Self {
            inner: Arc::new(Inner {
                policy,
                events: Some(events),
                ..Inner::default()
            }),
        }
    }

    /// An empty cache carrying `policy` that publishes no event.
    #[must_use]
    pub fn with_policy(policy: EgressPolicy) -> Self {
        Self {
            inner: Arc::new(Inner {
                policy,
                ..Inner::default()
            }),
        }
    }

    /// The egress policy every adapter built through this cache is guarded
    /// against. The record→config translators take it from here rather than
    /// threading a second `allow_private` argument through every seam.
    ///
    /// A clone of the live handle, so a caller that holds it reads the operator's
    /// current opt-in rather than the one that was set when it took it.
    #[must_use]
    pub fn policy(&self) -> EgressPolicy {
        self.inner.policy.clone()
    }

    /// Return the cached indexer for `(id, hash)`, or build, cache, and return a
    /// fresh one. `build` runs only on a miss or a hash mismatch, and receives
    /// the very policy this lookup keyed on.
    ///
    /// # Errors
    /// Propagates whatever `build` returns on a miss.
    pub fn indexer<F>(
        &self,
        id: i64,
        hash: u64,
        build: F,
    ) -> Result<Arc<dyn Indexer>, SearchServiceError>
    where
        F: FnOnce(&EgressPolicy) -> Result<Box<dyn Indexer>, SearchServiceError>,
    {
        self.cached(&self.inner.indexers, id, hash, build)
    }

    /// Return the cached download client for `(id, hash)`, or build, cache, and
    /// return a fresh one. `build` runs only on a miss or a hash mismatch, and
    /// receives the very policy this lookup keyed on.
    ///
    /// # Errors
    /// Propagates whatever `build` returns on a miss.
    pub fn download<F>(
        &self,
        id: i64,
        hash: u64,
        build: F,
    ) -> Result<Arc<dyn DownloadClient>, SearchServiceError>
    where
        F: FnOnce(&EgressPolicy) -> Result<Box<dyn DownloadClient>, SearchServiceError>,
    {
        self.cached(&self.inner.download, id, hash, build)
    }

    /// Drop the download client held for row `id`, with its session and any
    /// refused sign-in it remembers; the next call builds it again.
    pub fn forget_download(&self, id: i64) {
        self.inner
            .download
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
    }

    fn cached<T, F>(
        &self,
        map: &CacheMap<Arc<T>>,
        id: i64,
        hash: u64,
        build: F,
    ) -> Result<Arc<T>, SearchServiceError>
    where
        T: ?Sized,
        F: FnOnce(&EgressPolicy) -> Result<Box<T>, SearchServiceError>,
    {
        let allow_private = self.inner.policy.allow_private();
        let keyed_under = EgressPolicy::new(allow_private);
        get_or_build(map, id, keyed(hash, allow_private), || {
            build(&keyed_under).map(Arc::from)
        })
    }

    pub(crate) fn events(&self) -> Option<&EventBus> {
        self.inner.events.as_deref()
    }
}

// `cached` takes **one** read of the live cell and use it twice — here, and as the frozen policy handed to the builder — so a flip landing between the two can never cache an adapter under a key that claims a different verdict than the one it was built against.
fn keyed(hash: u64, allow_private: bool) -> u64 {
    let mut hasher = DefaultHasher::new();
    hash.hash(&mut hasher);
    allow_private.hash(&mut hasher);
    hasher.finish()
}

// The lock is held across `build` deliberately: the adapter factories are synchronous (no `await`), so no lock is ever held across a suspension point, and holding it makes the check-then-insert atomic against a concurrent caller for the same id.
// allow-reason: guard intentionally held across `build` (see doc above); tightening it reopens the double-build window.
#[allow(clippy::significant_drop_tightening)]
fn get_or_build<T, F>(
    map: &CacheMap<T>,
    id: i64,
    hash: u64,
    build: F,
) -> Result<T, SearchServiceError>
where
    T: Clone,
    F: FnOnce() -> Result<T, SearchServiceError>,
{
    let mut guard = map.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(entry) = guard.get(&id)
        && entry.hash == hash
    {
        return Ok(entry.value.clone());
    }
    let value = build()?;
    guard.insert(
        id,
        Entry {
            hash,
            value: value.clone(),
        },
    );
    Ok(value)
}
