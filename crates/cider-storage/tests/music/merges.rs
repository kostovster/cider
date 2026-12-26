use cider_core::MbId;
use cider_storage::test_util::{TestStorage, grab_rows, storage};
use cider_storage::{AlbumMerge, OneWorkPair};

use crate::common::{
    ALBUM_MB, ALBUM_MB_2, ALBUM_MB_3, ALBUM_MB_4, Artists, RECORDING_A, RECORDING_B,
    SECOND_ALBUM_MB, THIRD_ALBUM_MB, album_listing, album_target, mbid, new_track_file,
    two_artists,
};

const ALBUM_MB_5: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
const ALBUM_MB_6: &str = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";

#[tokio::test]
async fn one_work_pairs_are_the_albums_carrying_the_same_recordings_one_to_one() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let Artists {
        merging: artist,
        other,
    } = two_artists(&storage).await;
    let both = [Some(RECORDING_A), Some(RECORDING_B)];
    let first = album_listing(&storage, artist, ALBUM_MB, "Find Your Rhythm", &both).await;
    let second = album_listing(
        &storage,
        artist,
        SECOND_ALBUM_MB,
        "Find Your Rhythm (Remixes)",
        &[Some(RECORDING_B), Some(RECORDING_A)],
    )
    .await;
    album_listing(
        &storage,
        artist,
        THIRD_ALBUM_MB,
        "Find Your Rhythm EP",
        &both[..1],
    )
    .await;
    album_listing(
        &storage,
        artist,
        ALBUM_MB_2,
        "Find Your Rhythm (Bonus)",
        &[Some(RECORDING_A), Some(RECORDING_B), None],
    )
    .await;
    album_listing(
        &storage,
        artist,
        ALBUM_MB_3,
        "Find Your Rhythm (Twice)",
        &[Some(RECORDING_A), Some(RECORDING_A), Some(RECORDING_B)],
    )
    .await;
    album_listing(&storage, artist, ALBUM_MB_4, "Untracked", &[]).await;
    album_listing(&storage, artist, ALBUM_MB_5, "Untracked Too", &[]).await;
    album_listing(&storage, other, ALBUM_MB_6, "Find Your Rhythm", &both).await;

    assert_eq!(
        vec![OneWorkPair {
            lower: first.album,
            higher: second.album,
        }],
        storage
            .albums()
            .one_work_pairs(artist)
            .await
            .expect("the pairs read"),
        "only the two albums listing the same recordings one to one pair; a subset, a track \
         without a recording, a repeated recording, an empty album and another artist's \
         album never do",
    );
}

#[tokio::test]
async fn a_merged_album_s_open_grab_is_retired() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = two_artists(&storage).await.merging;
    let both = [Some(RECORDING_A), Some(RECORDING_B)];
    let survivor = album_listing(&storage, artist, ALBUM_MB, "Find Your Rhythm", &both)
        .await
        .album;
    let removed = album_listing(&storage, artist, SECOND_ALBUM_MB, "Find Your Rhythm", &both)
        .await
        .album;
    storage
        .albums()
        .set_monitored(survivor, false)
        .await
        .expect("the survivor is unmonitored");
    let rows = grab_rows::seed(&storage, &[album_target(removed), album_target(survivor)]).await;

    let merged = storage
        .albums()
        .merge_into(AlbumMerge {
            kept: survivor,
            removed,
        })
        .await
        .expect("the merge runs");

    assert_eq!(
        (
            true,
            grab_rows::after_delete(rows, &[album_target(removed)]),
            None,
            Some(true),
            Some(survivor),
            vec![mbid(SECOND_ALBUM_MB)],
        ),
        (
            merged.is_some(),
            grab_rows::read_back(&storage).await,
            storage.albums().by_id(removed).await.expect("by_id"),
            storage
                .albums()
                .by_id(survivor)
                .await
                .expect("by_id")
                .map(|album| album.monitored),
            storage
                .albums()
                .holding(&mbid(SECOND_ALBUM_MB))
                .await
                .expect("holding")
                .map(|album| album.id),
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the deleted groups"),
        ),
        "the merge retires and detaches the removed album's open grab, deletes it, records \
         its release group as held by the survivor and monitors the survivor",
    );
}

#[tokio::test]
async fn a_merge_is_refused_while_the_removed_album_holds_a_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let Artists {
        merging: artist,
        other,
    } = two_artists(&storage).await;
    let both = [Some(RECORDING_A), Some(RECORDING_B)];
    let survivor = album_listing(&storage, artist, ALBUM_MB, "Find Your Rhythm", &both)
        .await
        .album;
    let removed = album_listing(&storage, artist, SECOND_ALBUM_MB, "Find Your Rhythm", &both).await;
    let theirs = album_listing(&storage, other, THIRD_ALBUM_MB, "Find Your Rhythm", &both)
        .await
        .album;
    storage
        .track_files()
        .insert(&new_track_file(removed.tracks[1], "/data/music/B/02.flac"))
        .await
        .expect("the removed album holds a file");

    let refused = storage
        .albums()
        .merge_into(AlbumMerge {
            kept: survivor,
            removed: removed.album,
        })
        .await
        .expect("the merge runs");
    let elsewhere = storage
        .albums()
        .merge_into(AlbumMerge {
            kept: survivor,
            removed: theirs,
        })
        .await
        .expect("the merge runs");
    let removed = removed.album;

    assert_eq!(
        (false, false, true, Vec::<MbId>::new()),
        (
            refused.is_some(),
            elsewhere.is_some(),
            storage
                .albums()
                .by_id(removed)
                .await
                .expect("by_id")
                .is_some(),
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the deleted groups"),
        ),
        "an album still holding a file, or another artist's album, is not merged and \
         nothing is written",
    );
}
