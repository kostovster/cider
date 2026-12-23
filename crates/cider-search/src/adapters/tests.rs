use cider_core::IndexerTimeout;
use cider_storage::IndexerUpdate;
use cider_storage::test_util::{TestStorage, storage};

use crate::album_match::ExpectedAlbum;
use crate::fixtures::{
    SLSKD_WINDOW_SEARCHES, dialling_cache, initiated_searches, profile, seed_soulseek_indexer_with,
    settled_slskd_mock, some_album, someone,
};
use crate::orchestrator::SearchTarget;
use crate::service::SearchService;

// An edited per-request timeout has to reach the next search, so the edit
// must rebuild the cached adapter. A rebuilt Soulseek adapter starts a fresh
// search window, which makes the rebuild observable: after one window's
// searches, the edit alone lets the next search start.
#[tokio::test]
async fn editing_an_indexer_timeout_rebuilds_its_cached_adapter() {
    let started = searches_started_after_editing_the_indexer(IndexerUpdate {
        timeout_secs: Some(IndexerTimeout::new(20).expect("a timeout in range")),
        ..IndexerUpdate::default()
    })
    .await;
    assert_eq!(
        SLSKD_WINDOW_SEARCHES + 1,
        started,
        "the edited timeout rebuilt the adapter, whose fresh window lets the search start",
    );
}

// The adapter reports its row's name and falls back to it as its rate-limit
// key, so a rename must rebuild the cached adapter too.
#[tokio::test]
async fn renaming_an_indexer_rebuilds_its_cached_adapter() {
    let started = searches_started_after_editing_the_indexer(IndexerUpdate {
        name: Some("slskd-renamed".to_owned()),
        ..IndexerUpdate::default()
    })
    .await;
    assert_eq!(
        SLSKD_WINDOW_SEARCHES + 1,
        started,
        "the rename rebuilt the adapter, whose fresh window lets the search start",
    );
}

// Return how many searches the mocked slskd was asked to start in all: one window's worth when the edit kept the cached adapter, one more when it rebuilt it.
async fn searches_started_after_editing_the_indexer(edit: IndexerUpdate) -> usize {
    use std::time::Duration;
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = settled_slskd_mock().await;
    let indexer_id = seed_soulseek_indexer_with(&storage, &server, Vec::new()).await;
    let cache = dialling_cache();
    let expected = ExpectedAlbum {
        track_titles: vec!["Track 1".to_owned()],
    };
    let target = SearchTarget::for_library(["Some Album".to_owned()]);
    for _ in 0..SLSKD_WINDOW_SEARCHES {
        SearchService::new(&storage, cache.clone())
            .search_soulseek_albums(
                &some_album(),
                &expected,
                &someone(),
                &profile(),
                &target,
                None,
            )
            .await
            .expect("soulseek leg");
    }

    storage
        .indexers()
        .update(indexer_id, &edit, 1_000)
        .await
        .expect("edit the indexer");
    SearchService::new(&storage, cache.clone())
        .search_soulseek_albums(
            &some_album(),
            &expected,
            &someone(),
            &profile(),
            &target,
            Some(Duration::from_millis(500)),
        )
        .await
        .expect("soulseek leg");

    let started = initiated_searches(&server).await;
    storage.close().await;
    started
}
