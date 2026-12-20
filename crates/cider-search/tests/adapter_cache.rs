// The field -> hash derivation that maps a stored record onto `hash` is a separate seam and is intentionally not exercised here (a `u64` is passed directly), so these tests stay valid whatever form the derivation takes.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cider_common::settings_validation::EgressPolicy;
use cider_core::ReleaseProtocol;
use cider_download::{
    DownloadClient, DownloadClientAuthKind, DownloadClientConfig, DownloadClientKind,
    build as build_download,
};
use cider_http::test_util;
use cider_indexers::{Indexer, IndexerCategory, IndexerId, NewznabConfig, NewznabIndexer};
use cider_search::{AdapterCache, SearchServiceError};
use url::Url;

const ID_A: i64 = 1;
const ID_B: i64 = 2;
const HASH_A: u64 = 0xA;
const HASH_B: u64 = 0xB;
// A download-client URL the fail-closed policy refuses and the opt-in permits.
const LOOPBACK_CLIENT: &str = "http://127.0.0.1:8080";
// The two `allow_private` verdicts, as the atomic recorder carries them.
const RESTRICTIVE: usize = 0;
const PERMISSIVE: usize = 1;

#[tokio::test]
async fn download_cache_returns_same_arc_for_same_key() {
    let cache = AdapterCache::default();
    let first = cache
        .download(ID_A, HASH_A, |_policy| Ok(build_qbit()))
        .expect("first download build");
    let second = cache
        .download(ID_A, HASH_A, |_policy| Ok(build_qbit()))
        .expect("second download build");
    assert!(
        Arc::ptr_eq(&first, &second),
        "a repeated (id, hash) must hand back the same cached download adapter"
    );
}

#[tokio::test]
async fn download_cache_invokes_build_once_for_same_key() {
    let cache = AdapterCache::default();
    let builds = Arc::new(AtomicUsize::new(0));
    cache
        .download(ID_A, HASH_A, counting_qbit(&builds))
        .expect("first download build");
    cache
        .download(ID_A, HASH_A, counting_qbit(&builds))
        .expect("second download build");
    assert_eq!(
        1,
        builds.load(Ordering::SeqCst),
        "the build closure must run once; the second call is a cache hit"
    );
}

#[tokio::test]
async fn download_cache_rebuilds_when_hash_changes() {
    let cache = AdapterCache::default();
    let before = cache
        .download(ID_A, HASH_A, |_policy| Ok(build_qbit()))
        .expect("download build hash A");
    let after = cache
        .download(ID_A, HASH_B, |_policy| Ok(build_qbit()))
        .expect("download build hash B");
    assert!(
        !Arc::ptr_eq(&before, &after),
        "a changed config hash must yield a freshly built download adapter"
    );
}

#[tokio::test]
async fn download_cache_reinvokes_build_when_hash_changes() {
    let cache = AdapterCache::default();
    let builds = Arc::new(AtomicUsize::new(0));
    cache
        .download(ID_A, HASH_A, counting_qbit(&builds))
        .expect("download build hash A");
    cache
        .download(ID_A, HASH_B, counting_qbit(&builds))
        .expect("download build hash B");
    assert_eq!(
        2,
        builds.load(Ordering::SeqCst),
        "a changed config hash must re-run the build closure"
    );
}

#[tokio::test]
async fn indexer_cache_returns_same_arc_for_same_key() {
    let cache = AdapterCache::default();
    let first = cache
        .indexer(ID_A, HASH_A, |_policy| Ok(build_newznab()))
        .expect("first indexer build");
    let second = cache
        .indexer(ID_A, HASH_A, |_policy| Ok(build_newznab()))
        .expect("second indexer build");
    assert!(
        Arc::ptr_eq(&first, &second),
        "a repeated (id, hash) must hand back the same cached indexer adapter"
    );
}

#[tokio::test]
async fn indexer_cache_invokes_build_once_for_same_key() {
    let cache = AdapterCache::default();
    let builds = Arc::new(AtomicUsize::new(0));
    cache
        .indexer(ID_A, HASH_A, counting_newznab(&builds))
        .expect("first indexer build");
    cache
        .indexer(ID_A, HASH_A, counting_newznab(&builds))
        .expect("second indexer build");
    assert_eq!(
        1,
        builds.load(Ordering::SeqCst),
        "the build closure must run once; the second call is a cache hit"
    );
}

#[tokio::test]
async fn indexer_cache_keys_on_id_so_distinct_ids_get_distinct_arcs() {
    let cache = AdapterCache::default();
    let one = cache
        .indexer(ID_A, HASH_A, |_policy| Ok(build_newznab()))
        .expect("indexer id A");
    let two = cache
        .indexer(ID_B, HASH_A, |_policy| Ok(build_newznab()))
        .expect("indexer id B");
    assert!(
        !Arc::ptr_eq(&one, &two),
        "two configured indexers must not share one cached adapter"
    );
}

#[tokio::test]
async fn indexer_cache_releases_old_arc_on_invalidation() {
    let cache = AdapterCache::default();
    let stale = cache
        .indexer(ID_A, HASH_A, |_policy| Ok(build_newznab()))
        .expect("indexer hash A");
    cache
        .indexer(ID_A, HASH_B, |_policy| Ok(build_newznab()))
        .expect("indexer hash B");
    assert_eq!(
        1,
        Arc::strong_count(&stale),
        "on a hash change the cache must drop its clone of the old adapter so its \
         Drop (which aborts the newznab refill task) can run once the last caller \
         releases it"
    );
}

fn counting_newznab(
    builds: &Arc<AtomicUsize>,
) -> impl FnOnce(&EgressPolicy) -> Result<Box<dyn Indexer>, SearchServiceError> {
    let builds = Arc::clone(builds);
    move |_policy| {
        builds.fetch_add(1, Ordering::SeqCst);
        Ok(build_newznab())
    }
}

fn counting_qbit(
    builds: &Arc<AtomicUsize>,
) -> impl FnOnce(&EgressPolicy) -> Result<Box<dyn DownloadClient>, SearchServiceError> {
    let builds = Arc::clone(builds);
    move |_policy| {
        builds.fetch_add(1, Ordering::SeqCst);
        Ok(build_qbit())
    }
}

fn build_newznab() -> Box<dyn Indexer> {
    let mut categories = BTreeSet::new();
    categories.insert(IndexerCategory::MoviesBluray);
    let config = NewznabConfig {
        id: IndexerId::new(1),
        name: "idx".to_owned(),
        base_url: Url::parse("http://127.0.0.1:1/api").expect("base url"),
        api_key: Some("k".to_owned()),
        protocol: ReleaseProtocol::Torrent,
        categories,
        timeout: None,
        egress: test_util::open_egress(),
    };
    Box::new(NewznabIndexer::create(config).expect("newznab adapter builds"))
}

fn build_qbit() -> Box<dyn DownloadClient> {
    build_download(
        DownloadClientKind::Qbittorrent,
        DownloadClientConfig::for_test(
            "qbit",
            Url::parse("http://127.0.0.1:1").expect("url"),
            DownloadClientAuthKind::Subnet,
        ),
    )
    .expect("qbit adapter builds")
}

#[tokio::test]
async fn the_default_cache_carries_a_fail_closed_egress_policy() {
    // The policy the cache carries is what the record→config translators guard
    // every dial against, so the default must refuse private hosts: a seam
    // constructed without the operator's opt-in cannot silently dial the LAN.
    assert!(
        !AdapterCache::default().policy().allow_private(),
        "an unconfigured cache must not carry a permissive policy"
    );
    assert!(
        AdapterCache::default()
            .policy()
            .block_reason(LOOPBACK_CLIENT, "download-client url")
            .is_some(),
        "the default policy must refuse a loopback download-client url"
    );
}

#[tokio::test]
async fn with_policy_carries_the_operators_opt_in_to_every_seam() {
    let policy = EgressPolicy::new(true);
    let cache = AdapterCache::with_policy(policy.clone());
    let cloned = cache.clone();
    assert!(cache.policy().allow_private());
    assert_eq!(
        None,
        cache
            .policy()
            .block_reason(LOOPBACK_CLIENT, "download-client url"),
        "the opt-in permits the loopback client nearly every install runs"
    );

    // The composition root hands out clones of one cell, not copies of a value:
    // a flip after the clone must reach the clone too, or a seam wired early
    // would keep dialling under the opt-in the operator just withdrew.
    policy.set_allow_private(false);

    assert!(
        !cloned.policy().allow_private(),
        "a clone taken before the flip must still observe it"
    );
    assert!(
        !cache.policy().allow_private(),
        "and so must the cache the clone came from"
    );
    assert!(
        cloned
            .policy()
            .block_reason(LOOPBACK_CLIENT, "download-client url")
            .is_some(),
        "the withdrawn opt-in re-closes the loopback dial through every clone"
    );
}

#[tokio::test]
async fn a_policy_flip_is_observed_by_the_cache_and_rebuilds_the_adapter_it_authorized() {
    // The policy is a live cell: flipping it must not leave an adapter
    // built under the old opt-in in service. The policy folds into every key, so
    // the stale entry simply stops matching and the next lookup rebuilds — no
    // sweep, no restart.
    let policy = EgressPolicy::new(false);
    let cache = AdapterCache::with_policy(policy.clone());
    let before = cache
        .download(ID_A, HASH_A, |_policy| Ok(build_qbit()))
        .expect("build under the closed policy");

    policy.set_allow_private(true);

    assert!(
        cache.policy().allow_private(),
        "the cache holds the one cell the operator's PUT stored into",
    );
    let after = cache
        .download(ID_A, HASH_A, |_policy| Ok(build_qbit()))
        .expect("rebuild under the opened policy");
    assert!(
        !Arc::ptr_eq(&before, &after),
        "an unchanged (id, hash) under a flipped policy must rebuild, not reuse the entry the \
         old policy authorized",
    );
}

#[tokio::test]
async fn a_lookup_builds_under_the_same_verdict_it_keyed_on() {
    // The builder runs after the key is computed, so a flip landing in between is
    // the TOCTOU window: an implementation that re-read the live cell inside the
    // builder would cache a PERMISSIVE adapter under the RESTRICTIVE key, and
    // hand it back the moment the operator flipped the opt-in off again. Flipping
    // from inside the builder makes that window deterministic — the snapshot
    // closes it, because one read feeds both the key and the builder.
    let policy = EgressPolicy::new(false);
    let cache = AdapterCache::with_policy(policy.clone());
    let observed = Arc::new(AtomicUsize::new(PERMISSIVE));

    let recorder = Arc::clone(&observed);
    cache
        .download(ID_A, HASH_A, move |keyed_under| {
            policy.set_allow_private(true);
            recorder.store(usize::from(keyed_under.allow_private()), Ordering::SeqCst);
            Ok(build_qbit())
        })
        .expect("build under the closed policy");

    assert_eq!(
        RESTRICTIVE,
        observed.load(Ordering::SeqCst),
        "the builder must be handed the verdict its key was computed from, never a re-read",
    );
}
