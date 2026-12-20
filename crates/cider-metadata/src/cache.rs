//! A bounded cache of provider records, each served until it is older than the
//! cache's time to live.

use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::num::NonZeroUsize;
use std::time::Duration;

use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::Freshness;

pub struct TtlCache<K, V> {
    ttl: Duration,
    capacity: NonZeroUsize,
    entries: Mutex<HashMap<K, Entry<V>>>,
}

impl<K, V> TtlCache<K, V>
where
    K: Eq + Hash + Clone + Send + Sync,
    V: Clone + Send,
{
    pub fn new(ttl: Duration, capacity: NonZeroUsize) -> Self {
        Self {
            ttl,
            capacity,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// `key`'s value while it is younger than the time to live and `freshness`
    /// lets the cache answer; else `fetch`'s answer, which is stored under `key`.
    pub async fn get_or_fetch<F, Fut, E>(
        &self,
        key: K,
        freshness: Freshness,
        fetch: F,
    ) -> Result<V, E>
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<V, E>> + Send,
    {
        let cached = match freshness {
            Freshness::Cached => self.get(&key).await,
            Freshness::Fresh => None,
        };
        if let Some(value) = cached {
            Ok(value)
        } else {
            let value = fetch().await?;
            self.insert(key, value.clone()).await;
            Ok(value)
        }
    }

    async fn get(&self, key: &K) -> Option<V> {
        let entries = self.entries.lock().await;
        let fresh = entries
            .get(key)
            .filter(|entry| entry.stored_at.elapsed() < self.ttl)
            .map(|entry| entry.value.clone());
        drop(entries);
        fresh
    }

    async fn insert(&self, key: K, value: V) {
        let mut entries = self.entries.lock().await;
        if !entries.contains_key(&key) && self.capacity.get() <= entries.len() {
            entries.retain(|_, entry| entry.stored_at.elapsed() < self.ttl);
            if self.capacity.get() <= entries.len() {
                let oldest = entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.stored_at)
                    .map(|(oldest, _)| oldest.clone());
                if let Some(oldest) = oldest {
                    entries.remove(&oldest);
                }
            }
        }
        entries.insert(
            key,
            Entry {
                stored_at: Instant::now(),
                value,
            },
        );
        drop(entries);
    }
}

struct Entry<V> {
    stored_at: Instant,
    value: V,
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::num::NonZeroUsize;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::TtlCache;
    use crate::Freshness;

    const TTL: Duration = Duration::from_mins(1);

    #[tokio::test(start_paused = true)]
    async fn a_value_is_served_until_it_is_as_old_as_the_ttl() {
        let cache = cache(4);
        store(&cache, 1, "one").await;
        tokio::time::advance(TTL.saturating_sub(Duration::from_millis(1))).await;
        assert_eq!(
            Some("one"),
            served(&cache, 1).await,
            "a value younger than the ttl is served"
        );
        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(
            None,
            served(&cache, 1).await,
            "a value as old as the ttl is fetched again"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_key_at_capacity_drops_the_oldest_entry() {
        let cache = cache(2);
        store(&cache, 1, "one").await;
        tokio::time::advance(Duration::from_secs(1)).await;
        store(&cache, 2, "two").await;
        tokio::time::advance(Duration::from_secs(1)).await;
        store(&cache, 3, "three").await;
        assert_eq!(
            [None, Some("two"), Some("three")],
            [
                served(&cache, 1).await,
                served(&cache, 2).await,
                served(&cache, 3).await
            ],
            "the oldest entry made room for the new key",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn expired_entries_make_room_before_a_live_one() {
        let cache = cache(3);
        store(&cache, 1, "one").await;
        store(&cache, 2, "two").await;
        tokio::time::advance(TTL).await;
        store(&cache, 3, "three").await;
        store(&cache, 4, "four").await;
        store(&cache, 5, "five").await;
        assert_eq!(
            [Some("three"), Some("four"), Some("five")],
            [
                served(&cache, 3).await,
                served(&cache, 4).await,
                served(&cache, 5).await
            ],
            "the two expired entries made room, so every live one stayed",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn replacing_a_key_at_capacity_keeps_every_other_entry() {
        let cache = cache(2);
        store(&cache, 1, "one").await;
        store(&cache, 2, "two").await;
        store(&cache, 1, "uno").await;
        assert_eq!(
            [Some("uno"), Some("two")],
            [served(&cache, 1).await, served(&cache, 2).await],
            "a replaced key evicts nothing",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_cached_read_answers_a_live_entry_without_fetching() {
        let cache = cache(4);
        store(&cache, 1, "one").await;
        assert_eq!(
            Some("one"),
            served(&cache, 1).await,
            "a live entry is served without a fetch"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_fresh_read_fetches_and_stores_its_answer() {
        let cache = cache(4);
        store(&cache, 1, "one").await;
        let fetches = AtomicUsize::new(0);
        let answer = cache
            .get_or_fetch(1, Freshness::Fresh, || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ()>("two")
            })
            .await;
        assert_eq!(
            (Ok("two"), 1, Some("two")),
            (
                answer,
                fetches.load(Ordering::SeqCst),
                served(&cache, 1).await
            ),
            "a fresh read fetches past a live entry and replaces it",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_fetch_stores_nothing() {
        let cache = cache(4);
        assert_eq!(
            (Err(()), None),
            (
                cache
                    .get_or_fetch(1, Freshness::Cached, || async { Err(()) })
                    .await,
                served(&cache, 1).await,
            ),
            "a failed fetch is answered and not stored",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_zero_ttl_serves_nothing() {
        let cache = TtlCache::new(Duration::ZERO, NonZeroUsize::MIN);
        store(&cache, 1, "one").await;
        assert_eq!(
            None,
            served(&cache, 1).await,
            "a zero ttl never serves a stored value"
        );
    }

    fn cache(capacity: usize) -> TtlCache<u32, &'static str> {
        TtlCache::new(TTL, NonZeroUsize::new(capacity).expect("nonzero capacity"))
    }

    async fn store(cache: &TtlCache<u32, &'static str>, key: u32, value: &'static str) {
        cache
            .get_or_fetch(key, Freshness::Fresh, || async move { Ok::<_, ()>(value) })
            .await
            .expect("a fresh read answers its fetch");
    }

    // `None` when the cache had to fetch, whose failing fetch stores nothing.
    async fn served(cache: &TtlCache<u32, &'static str>, key: u32) -> Option<&'static str> {
        let fetches = AtomicUsize::new(0);
        let answer = cache
            .get_or_fetch(key, Freshness::Cached, || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Err(())
            })
            .await;
        match (answer, fetches.load(Ordering::SeqCst)) {
            (Ok(value), 0) => Some(value),
            (Err(()), 1) => None,
            other => {
                panic!("a cached read either serves without fetching or fetches once: {other:?}")
            }
        }
    }
}
