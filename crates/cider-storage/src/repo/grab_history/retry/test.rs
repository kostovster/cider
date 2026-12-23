use std::collections::HashSet;

use cider_core::GrabTargetKind;

use super::RetryScope;
use crate::repo::grab_history::test::sample;
use crate::repo::grab_history::{GrabRecord, NewGrab};
use crate::repo::grab_target::GrabTarget;
use crate::storage::Storage;
use crate::test_util::{TestStorage, at, seed_title, storage};

const DAY: i64 = 86_400;

const fn title(kind: GrabTargetKind, id: i64) -> GrabTarget {
    GrabTarget { kind, id }
}

async fn open_grab(storage: &Storage, target: GrabTarget, episodes: &[i64]) -> GrabRecord {
    let handle = format!(
        "handle-{}",
        storage.grab_history().list().await.unwrap().len()
    );
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(handle),
            media_target: Some(target),
            ..sample("rid-dead")
        })
        .await
        .expect("insert");
    for episode in episodes {
        sqlx::query(
            "INSERT INTO episode_history (episode_id, kind, release_title, grab_id, created_at)
                 VALUES (?1, 'grabbed', 'Dead', ?2, 1)",
        )
        .bind(episode)
        .bind(grab.id)
        .execute(storage.pool().write())
        .await
        .expect("the coverage writes");
    }
    grab
}

async fn dead_post(storage: &Storage, target: GrabTarget, episodes: &[i64], ended: i64) {
    let grab = open_grab(storage, target, episodes).await;
    storage
        .grab_history()
        .fail_asking_for_a_retry(1, grab.external_id.as_deref().unwrap(), "Aborted", ended)
        .await
        .expect("the dead post retires its grab");
}

async fn seed_two_episodes(storage: &Storage) {
    seed_title(storage, title(GrabTargetKind::Series, 6)).await;
    for statement in [
        "INSERT INTO seasons (id, series_id, number, monitored) VALUES (60, 6, 1, 1)",
        "INSERT INTO episodes (id, series_id, season_id, number, monitored)
             VALUES (601, 6, 60, 1, 1), (602, 6, 60, 2, 1)",
    ] {
        sqlx::query(statement)
            .execute(storage.pool().write())
            .await
            .expect("the episodes are seeded");
    }
}

async fn owed(storage: &Storage, scope: RetryScope, now: i64) -> HashSet<i64> {
    storage
        .grab_history()
        .retries_owed(scope, at(now))
        .await
        .expect("the owed retries read")
}

#[tokio::test]
async fn a_movie_is_owed_a_retry_until_its_next_search_and_only_by_a_grab_that_asked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = title(GrabTargetKind::Movie, 7);
    seed_title(&storage, movie).await;
    let scope = RetryScope::Movie(7);
    let stalled = open_grab(&storage, movie, &[]).await;
    storage
        .grab_history()
        .fail_by_client_handle(1, stalled.external_id.as_deref().unwrap(), "stalled", DAY)
        .await
        .expect("a stall asks for nothing");
    let after_a_stall = owed(&storage, scope, DAY + 60).await;
    dead_post(&storage, movie, &[], DAY).await;
    storage
        .movies()
        .mark_searched(7, at(DAY))
        .await
        .expect("the search that grabbed the dead post stamps its second");

    let after_the_dead_post = owed(&storage, scope, DAY + 60).await;
    let a_day_on = owed(&storage, scope, 2 * DAY).await;
    storage
        .movies()
        .mark_searched(7, at(DAY + 120))
        .await
        .expect("the next search stamps the movie");

    assert_eq!(
        [
            HashSet::new(),
            HashSet::from([7]),
            HashSet::new(),
            HashSet::new(),
        ],
        [
            after_a_stall,
            after_the_dead_post,
            a_day_on,
            owed(&storage, scope, DAY + 180).await,
        ],
    );
}

#[tokio::test]
async fn a_dead_post_its_operator_imported_by_hand_asks_for_nothing_more() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = title(GrabTargetKind::Album, 5);
    seed_title(&storage, album).await;
    let artist: i64 = sqlx::query_scalar("SELECT artist_id FROM albums WHERE id = 5")
        .fetch_one(storage.pool().read())
        .await
        .expect("the album's artist");
    dead_post(&storage, album, &[], DAY).await;
    let before = owed(&storage, RetryScope::Artist(artist), DAY + 60).await;
    let grab = storage
        .grab_history()
        .list()
        .await
        .expect("grabs")
        .remove(0);

    storage
        .grab_history()
        .mark_imported_by_hand(grab.id, DAY + 30)
        .await
        .expect("the hand import settles the grab");

    assert_eq!(
        (HashSet::from([5]), HashSet::new()),
        (
            before,
            owed(&storage, RetryScope::Artist(artist), DAY + 60).await
        ),
    );
}

#[tokio::test]
async fn only_the_episodes_a_dead_post_covered_are_owed_a_retry() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_two_episodes(&storage).await;
    dead_post(&storage, title(GrabTargetKind::Series, 6), &[602], DAY).await;

    assert_eq!(
        (HashSet::from([602]), HashSet::new()),
        (
            owed(&storage, RetryScope::Series(6), DAY + 60).await,
            owed(&storage, RetryScope::Series(7), DAY + 60).await,
        ),
    );
}

#[tokio::test]
async fn the_retries_taken_are_the_days_highest_count_over_the_titles_a_grab_covers() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_two_episodes(&storage).await;
    let series = title(GrabTargetKind::Series, 6);
    let movie = title(GrabTargetKind::Movie, 7);
    let album = title(GrabTargetKind::Album, 5);
    for target in [movie, album] {
        seed_title(&storage, target).await;
    }
    dead_post(&storage, series, &[601], 1).await;
    dead_post(&storage, series, &[601], DAY).await;
    dead_post(&storage, series, &[601, 602], DAY + 10).await;
    dead_post(&storage, movie, &[], DAY).await;
    sqlx::query("INSERT INTO tracks (id, album_id, disc_number, track_number, title) VALUES (50, 5, 1, 1, 'Song')")
        .execute(storage.pool().write())
        .await
        .expect("the track is seeded");
    let item = open_grab(&storage, album, &[]).await;
    sqlx::query("INSERT INTO grab_tracks (grab_id, track_id, file) VALUES (?1, 50, '01.flac')")
        .bind(item.id)
        .execute(storage.pool().write())
        .await
        .expect("the item grab's coverage writes");
    let untargeted = storage
        .grab_history()
        .insert(&sample("rid-untargeted"))
        .await
        .expect("insert");
    let mut taken = Vec::new();

    for grab in [
        open_grab(&storage, series, &[601, 602]).await,
        open_grab(&storage, series, &[602]).await,
        open_grab(&storage, series, &[]).await,
        open_grab(&storage, movie, &[]).await,
        open_grab(&storage, album, &[]).await,
        item,
        untargeted,
    ] {
        taken.push(
            storage
                .grab_history()
                .retries_taken(&grab, at(DAY + 60))
                .await
                .expect("the retries taken read"),
        );
    }

    assert_eq!(
        vec![Some(2), Some(1), None, Some(1), Some(0), None, None],
        taken,
        "a pack of both episodes, one episode, a pack that recorded none, the movie, \
             the album, one track of it and a grab made for no title",
    );
}
