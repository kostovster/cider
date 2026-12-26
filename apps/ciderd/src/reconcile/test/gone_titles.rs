use cider_core::{EpisodeHistoryKind, FailureReason, GrabStatus, GrabTargetKind};
use cider_search::{AdapterCache, SearchService};
use cider_storage::test_util::{self, TestStorage, seed_title, storage};
use cider_storage::{BlocklistEntry, GrabRecord, GrabTarget, NewEpisodeHistory, NewGrab, Storage};
use jiff::Timestamp;

use super::super::{
    ChildHistory, FailReason, client_index, reconcile_open_grabs, retire_in_storage,
};
use super::{
    NOW, REMOVAL_GRACE_SECS, config, long_running, missing_since_grabbed, open_grab_of, seed_movie,
    seed_movie_rooted, seed_series,
};

async fn retire_stalled(
    storage: &Storage,
    grab: &GrabRecord,
) -> (Result<(), String>, GrabRecord, Vec<BlocklistEntry>) {
    let outcome = retire_in_storage(
        storage,
        grab,
        &FailReason::Stalled,
        ChildHistory::Failed,
        Timestamp::now(),
    )
    .await
    .map_err(|err| err.to_string());
    let row = storage
        .grab_history()
        .by_id(grab.id)
        .await
        .expect("grab lookup")
        .expect("grab row");
    (
        outcome,
        row,
        storage.blocklist().list().await.expect("blocklist"),
    )
}

fn retired_detached(grab: GrabRecord) -> (Result<(), String>, GrabRecord, Vec<BlocklistEntry>) {
    (
        Ok(()),
        GrabRecord {
            status: GrabStatus::Failed,
            failure_reason: Some(FailureReason::Stalled.to_string()),
            media_target: None,
            ..grab
        },
        Vec::new(),
    )
}

#[tokio::test]
async fn a_retirement_whose_movie_is_gone_completes_detached_and_blocklists_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let grab = open_grab_of(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: movie_id,
        },
        "hash-gone-movie",
    )
    .await;
    cider_test_support::delete_behind_the_repo(&storage, "movies", movie_id).await;

    assert_eq!(
        retired_detached(grab.clone()),
        retire_stalled(&storage, &grab).await,
        "the retirement of a gone movie's grab completes, fails and detaches the grab, \
             and blocklists nothing for a title that no longer exists",
    );
}

#[tokio::test]
async fn a_retirement_whose_series_is_gone_completes_detached_and_blocklists_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, _episode) = seed_series(&storage, 1).await;
    let grab = open_grab_of(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Series,
            id: series_id,
        },
        "hash-gone-series",
    )
    .await;
    cider_test_support::delete_behind_the_repo(&storage, "series", series_id).await;

    assert_eq!(
        retired_detached(grab.clone()),
        retire_stalled(&storage, &grab).await,
        "the retirement of a gone series' grab fails and detaches it and blocklists nothing",
    );
}

#[tokio::test]
async fn a_retirement_whose_album_is_gone_completes_detached_and_blocklists_nothing() {
    const GONE_ALBUM: i64 = 999;
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = GrabTarget {
        kind: GrabTargetKind::Album,
        id: GONE_ALBUM,
    };
    seed_title(&storage, album).await;
    let grab = open_grab_of(&storage, album, "hash-gone-album").await;
    cider_test_support::delete_behind_the_repo(&storage, "albums", GONE_ALBUM).await;

    assert_eq!(
        retired_detached(grab.clone()),
        retire_stalled(&storage, &grab).await,
        "the retirement of a gone album's grab fails and detaches it and blocklists nothing",
    );
}

#[tokio::test]
async fn a_stale_retirement_writes_nothing_against_the_movie_that_took_the_freed_id() {
    // The retirement acts on the grab the tick read. A movie delete landing
    // after that read retires the grab itself, and the next movie added
    // takes the freed id: the stale retirement's blocklist row and
    // Failed history would otherwise land on that newcomer.
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let stale = open_grab_of(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: movie_id,
        },
        "hash-stale",
    )
    .await;
    let _ = storage
        .movies()
        .delete(movie_id)
        .await
        .expect("delete movie");
    let newcomer = seed_movie_rooted(&storage, "/data/movies-2").await;
    assert_eq!(movie_id, newcomer, "the freed id is reused");

    let (outcome, _grab, blocklist) = retire_stalled(&storage, &stale).await;
    let history = storage
        .movie_history()
        .by_movie(newcomer)
        .await
        .expect("history");

    assert_eq!(
        (Ok(()), true, true),
        (outcome, blocklist.is_empty(), history.is_empty()),
        "the stale retirement completes and writes neither a blocklist row nor a Failed \
             row against the newcomer",
    );
}

#[tokio::test]
async fn absent_series_grab_retires_even_after_the_series_was_deleted() {
    // A series-targeted grab that vanished past the removal grace must retire
    // cleanly even when the series (and its CASCADE-deleted episodes + history)
    // has since been removed from the library — the child-failure write finds
    // no covered episodes and completes without error.
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episode_id) = seed_series(&storage, 1).await;
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-series".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            }),
            ..test_util::new_grab(
                "rid-series",
                "Series.S01.1080p",
                NOW - REMOVAL_GRACE_SECS - 1,
            )
        })
        .await
        .expect("insert grab");
    // The grab covers the episode (a Grabbed history row linked to it).
    storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: Some(grab.id),
            created_at: Timestamp::from_second(200).expect("ts"),
        })
        .await
        .expect("grabbed row");
    // Now the series is removed from the library (CASCADE deletes episodes +
    // their history) — but the grab row survives, naming no series. Behind
    // the repo, whose delete would retire the grab itself, after the tick
    // read the grab.
    cider_test_support::delete_behind_the_repo(&storage, "series", series_id).await;

    let search = SearchService::new(&storage, AdapterCache::default());
    let grabs = [grab];
    reconcile_open_grabs(
        &storage,
        &search,
        &[],
        &grabs,
        &client_index(&[]),
        &config(),
        long_running(Timestamp::now(), &missing_since_grabbed(&grabs)),
    )
    .await;

    assert!(
        storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs")
            .is_empty(),
        "the grab retires cleanly despite the deleted series",
    );
    assert!(
        !storage
            .blocklist()
            .release_ids()
            .await
            .expect("release_ids")
            .contains("rid-series"),
        "a vanished release is not blocklisted",
    );
}
