#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_core::{FailureReason, GrabStatus, TrackHistoryKind};
use cider_storage::repo::{
    ActivityFilter, ActivityKind, ActivityKinds, NewTrackFile, NewTrackHistory,
};
use cider_storage::test_util::{self, TestStorage, at, grab_rows, storage};
use cider_storage::{
    AlbumEntry, AlbumMerge, AlbumTracks, BlocklistEntry, BlocklistKind, ConsecutiveFailures,
    Coverage, CoveredFile, EntryGrab, GrabRecord, NewBlocklistEntry, NewGrab, NewGrabTrack,
    OnDelete, Storage,
};

use crate::common::{
    ALBUM_MB, DAY, MATCHER, RECORDING_A, RECORDING_B, SECOND_ALBUM_MB, UTC_DAYS, album_listing,
    album_target, judged_grab, listed_album, matcher_entry, new_track, new_track_file, seed_album,
    swap_rewrite, track_deleted, two_artists,
};

mod album_holdings;
mod albums;
mod artists;
mod common;
mod deletes;
mod merges;
mod metadata_profiles;
mod rejudged;
mod track_files;
mod track_history;
mod tracklists;
mod tracks;

// A grab of album `album_id` at `status`, released as `release`, covering
// `tracks` with a file each.
async fn grab_covering(
    storage: &Storage,
    album_id: i64,
    release: &str,
    status: GrabStatus,
    tracks: &[i64],
) -> GrabRecord {
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(format!("hash-{release}")),
            media_target: Some(album_target(album_id)),
            status,
            ..test_util::new_grab(release, "Various Artists - Late Night Tales", 2_000)
        })
        .await
        .expect("the grab");
    for (index, track_id) in tracks.iter().enumerate() {
        let file = format!("{:02} Paranoid Android.flac", index + 1);
        let coverage = storage
            .grab_tracks()
            .insert(&NewGrabTrack {
                grab_id: grab.id,
                track_id: *track_id,
                file: &file,
            })
            .await
            .expect("the coverage writes");
        assert_eq!(
            Coverage::Recorded,
            coverage,
            "the track is on the grab's album"
        );
    }
    grab
}

async fn covered(storage: &Storage, grab_id: i64) -> Vec<(Option<i64>, String)> {
    storage
        .grab_tracks()
        .for_grab(grab_id)
        .await
        .expect("the coverage reads")
        .into_iter()
        .map(|row| (row.track_id, row.file))
        .collect()
}

// When each failed grab ended, newest first.
async fn failure_times(storage: &Storage) -> Vec<i64> {
    let failures = ActivityFilter {
        kinds: ActivityKinds::new(vec![ActivityKind::Failed]),
        ..ActivityFilter::default()
    };
    storage
        .activity()
        .page(failures, None, 50)
        .await
        .expect("the failures read")
        .items
        .into_iter()
        .map(|failure| failure.at)
        .collect()
}

async fn grab_state(storage: &Storage, grab_id: i64) -> (GrabStatus, Option<String>) {
    storage
        .grab_history()
        .by_id(grab_id)
        .await
        .expect("the grab reads")
        .map(|grab| (grab.status, grab.failure_reason))
        .expect("the grab is kept")
}

#[tokio::test]
async fn coverage_records_the_selected_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;

    let grab = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;

    assert_eq!(
        vec![(Some(album.paranoid), "01 Paranoid Android.flac".to_owned())],
        covered(&storage, grab.id).await,
        "the item grab covers its track with the file it selected",
    );
}

#[tokio::test]
async fn coverage_naming_a_track_of_another_album_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let artist = storage
        .albums()
        .by_id(album.id)
        .await
        .expect("the album reads")
        .expect("the album exists")
        .artist_id;
    let other = seed_album(&storage, artist, SECOND_ALBUM_MB, "Kid A").await;
    let elsewhere = storage
        .tracks()
        .create(&new_track(
            other,
            None,
            1,
            1,
            "Everything In Its Right Place",
        ))
        .await
        .expect("the other album's track");
    let grab = grab_covering(&storage, album.id, "rid-item", GrabStatus::Grabbed, &[]).await;

    let coverage = storage
        .grab_tracks()
        .insert(&NewGrabTrack {
            grab_id: grab.id,
            track_id: elsewhere.id,
            file: "01 Everything In Its Right Place.flac",
        })
        .await
        .expect("the insert runs");

    assert_eq!(
        (Coverage::OffAlbum, Vec::new()),
        (coverage, covered(&storage, grab.id).await),
        "a grab of one album never covers another album's track",
    );
}

#[tokio::test]
async fn an_item_grab_covering_a_track_of_another_album_records_neither_the_grab_nor_its_coverage()
{
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let artist = storage
        .albums()
        .by_id(album.id)
        .await
        .expect("the album reads")
        .expect("the album exists")
        .artist_id;
    let other = seed_album(&storage, artist, SECOND_ALBUM_MB, "Kid A").await;
    let elsewhere = storage
        .tracks()
        .create(&new_track(other, None, 1, 1, "Idioteque"))
        .await
        .expect("the other album's track");
    let grab = NewGrab {
        external_id: Some("hash-item".to_owned()),
        media_target: Some(album_target(album.id)),
        ..test_util::new_grab("rid-item", "Various Artists - Late Night Tales", 2_000)
    };

    let refused = storage
        .grab_tracks()
        .insert_item_grab(
            &grab,
            &[
                CoveredFile {
                    track_id: album.paranoid,
                    file: "02 Paranoid Android.flac".to_owned(),
                },
                CoveredFile {
                    track_id: elsewhere.id,
                    file: "08 Idioteque.flac".to_owned(),
                },
            ],
        )
        .await
        .expect("the off-album insert runs");
    let recorded = storage
        .grab_tracks()
        .insert_item_grab(
            &grab,
            &[CoveredFile {
                track_id: album.paranoid,
                file: "02 Paranoid Android.flac".to_owned(),
            }],
        )
        .await
        .expect("the on-album insert runs");

    let record = recorded.expect("a grab covering its own album's track is recorded");
    assert_eq!(
        (
            None,
            1,
            vec![(Some(album.paranoid), "02 Paranoid Android.flac".to_owned())]
        ),
        (
            refused,
            storage
                .grab_history()
                .list()
                .await
                .expect("the grab history reads")
                .len(),
            covered(&storage, record.id).await,
        ),
        "the refused grab left no row; the recorded one carries its coverage",
    );
}

#[tokio::test]
async fn a_track_delete_keeps_its_coverage_row_without_the_track() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let open = grab_covering(
        &storage,
        album.id,
        "rid-open",
        GrabStatus::Grabbed,
        &[album.paranoid, album.bonus],
    )
    .await;
    let imported = grab_covering(
        &storage,
        album.id,
        "rid-imported",
        GrabStatus::Imported,
        &[album.paranoid],
    )
    .await;

    storage
        .tracks()
        .delete(album.paranoid, at(5_000))
        .await
        .expect("the track is deleted");

    assert_eq!(
        (
            vec![
                (None, "01 Paranoid Android.flac".to_owned()),
                (Some(album.bonus), "02 Paranoid Android.flac".to_owned()),
            ],
            vec![(None, "01 Paranoid Android.flac".to_owned())],
            (GrabStatus::Grabbed, None),
            (GrabStatus::Imported, None),
        ),
        (
            covered(&storage, open.id).await,
            covered(&storage, imported.id).await,
            grab_state(&storage, open.id).await,
            grab_state(&storage, imported.id).await,
        ),
        "each coverage row keeps its grab and file with no track, and a grab still covering \
         another track stays open",
    );
}

#[tokio::test]
async fn a_track_delete_retires_the_open_item_grab_it_leaves_covering_no_track() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let item = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;
    let whole = grab_covering(&storage, album.id, "rid-album", GrabStatus::Grabbed, &[]).await;

    storage
        .tracks()
        .delete(album.paranoid, at(5_000))
        .await
        .expect("the track is deleted");

    assert_eq!(
        (
            (
                GrabStatus::Failed,
                Some(FailureReason::TrackDeleted.to_string())
            ),
            (GrabStatus::Grabbed, None),
            vec![5_000],
        ),
        (
            grab_state(&storage, item.id).await,
            grab_state(&storage, whole.id).await,
            failure_times(&storage).await,
        ),
        "the item grab ends failed when its track is deleted, and the album grab stays open",
    );
}

#[tokio::test]
async fn an_edition_rewrite_dropping_an_item_grab_s_track_retires_the_grab() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let item = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;
    let whole = grab_covering(&storage, album.id, "rid-album", GrabStatus::Grabbed, &[]).await;

    let rewritten = storage
        .tracks()
        .rewrite_edition(album.id, &swap_rewrite(&album), at(5_000))
        .await
        .expect("the rewrite runs");
    let mut track_history = Vec::new();
    for track in [album.airbag, album.bonus] {
        track_history.extend(
            storage
                .track_history()
                .by_track(track)
                .await
                .expect("the history reads")
                .into_iter()
                .map(|row| row.kind),
        );
    }

    assert_eq!(
        (
            true,
            (
                GrabStatus::Failed,
                Some(FailureReason::TrackDeleted.to_string())
            ),
            (GrabStatus::Grabbed, None),
            vec![5_000],
            Vec::<BlocklistEntry>::new(),
            vec![TrackHistoryKind::Imported],
        ),
        (
            rewritten,
            grab_state(&storage, item.id).await,
            grab_state(&storage, whole.id).await,
            failure_times(&storage).await,
            storage
                .blocklist()
                .list()
                .await
                .expect("the blocklist reads"),
            track_history,
        ),
        "the rewrite that drops the item grab's only track ends that grab failed at the \
         rewrite, with no blocklist entry and no history row, and leaves the album grab open",
    );
}

#[tokio::test]
async fn an_item_grab_s_retirement_writes_no_blocklist_entry_of_any_kind() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let item = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;
    let whole = grab_covering(&storage, album.id, "rid-album", GrabStatus::Grabbed, &[]).await;
    let mut written = Vec::new();
    for kind in [
        cider_storage::BlocklistKind::Temporary,
        matcher_entry(),
        cider_storage::BlocklistKind::Permanent,
    ] {
        written.push(
            storage
                .blocklist()
                .insert_for_grab(&item, "a reason", 5_000, kind)
                .await
                .expect("the blocklist write runs"),
        );
    }
    let album_grab = storage
        .blocklist()
        .insert_for_grab(&whole, "a reason", 5_000, matcher_entry())
        .await
        .expect("the blocklist write runs");

    assert_eq!(
        (vec![false; 3], true, vec!["rid-album".to_owned()]),
        (
            written,
            album_grab,
            storage
                .blocklist()
                .list()
                .await
                .expect("the blocklist reads")
                .into_iter()
                .map(|entry| entry.release_id)
                .collect::<Vec<_>>(),
        ),
        "an item grab's release is blocklisted for no kind, while an album grab's is",
    );
}

#[derive(Debug, PartialEq, Eq)]
struct RetiredItem {
    grab: (GrabStatus, Option<String>),
    blocklist_entries: usize,
    failed_track_rows: usize,
}

fn retired_by_a_title_delete() -> RetiredItem {
    RetiredItem {
        grab: (
            GrabStatus::Failed,
            Some(grab_rows::TITLE_DELETED.to_owned()),
        ),
        blocklist_entries: 0,
        failed_track_rows: 0,
    }
}

async fn retired_item_grab<F, Fut>(retire: F) -> RetiredItem
where
    F: FnOnce(Storage, i64, i64) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = two_artists(&storage).await.merging;
    let both = [Some(RECORDING_A), Some(RECORDING_B)];
    let kept = album_listing(&storage, artist, ALBUM_MB, "Find Your Rhythm", &both)
        .await
        .album;
    let removed = album_listing(&storage, artist, SECOND_ALBUM_MB, "Find Your Rhythm", &both).await;
    let item = grab_covering(
        &storage,
        removed.album,
        "rid-item",
        GrabStatus::Grabbed,
        &[removed.tracks[0]],
    )
    .await;
    retire(storage.clone(), kept, removed.album).await;
    let mut failed = 0;
    for track in storage
        .tracks()
        .by_album(kept)
        .await
        .expect("the tracks read")
    {
        failed += storage
            .track_history()
            .by_track(track.id)
            .await
            .expect("the history reads")
            .into_iter()
            .filter(|row| row.kind == TrackHistoryKind::Failed)
            .count();
    }
    RetiredItem {
        grab: grab_state(&storage, item.id).await,
        blocklist_entries: storage
            .blocklist()
            .list()
            .await
            .expect("the blocklist reads")
            .len(),
        failed_track_rows: failed,
    }
}

#[tokio::test]
async fn an_album_delete_retires_its_open_item_grab_with_no_blocklist_entry_or_failed_row() {
    let retired = retired_item_grab(|storage, _kept, removed| async move {
        storage
            .albums()
            .delete(removed)
            .await
            .expect("the album is deleted");
    })
    .await;

    assert_eq!(
        retired_by_a_title_delete(),
        retired,
        "a title delete retires the album's item grab as it retires any of its grabs",
    );
}

#[tokio::test]
async fn an_album_merge_retires_the_removed_album_s_item_grab_with_no_blocklist_entry_or_failed_row()
 {
    let retired = retired_item_grab(|storage, kept, removed| async move {
        let merged = storage
            .albums()
            .merge_into(AlbumMerge { kept, removed })
            .await
            .expect("the merge runs");
        assert!(merged, "the album that holds no file merges");
    })
    .await;

    assert_eq!(
        retired_by_a_title_delete(),
        retired,
        "the merge retires the removed album's item grab with no blocklist entry and no \
         Failed row",
    );
}

#[tokio::test]
async fn a_failed_item_grab_counts_its_album_among_the_titles_that_got_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let item = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;
    storage
        .grab_history()
        .fail_by_id(
            item.id,
            "the download holds no copy of the wanted track",
            // A day after the album's own import.
            10 * DAY,
        )
        .await
        .expect("the item grab fails");

    assert_eq!(
        1,
        storage
            .activity()
            .titles_without_arrival_since(10 * DAY, UTC_DAYS)
            .await
            .expect("the count reads"),
    );
}

#[tokio::test]
async fn an_album_s_judged_releases_leave_out_its_item_grabs() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    judged_grab(&storage, album.id, "rid-album", GrabStatus::Failed).await;
    grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Failed,
        &[album.paranoid],
    )
    .await;
    storage
        .grab_history()
        .stamp_matcher_version(1, "hash-rid-item", album.id, MATCHER)
        .await
        .expect("the item grab's verdict is stamped");

    let judged = storage
        .grab_history()
        .judged_releases(album.id, MATCHER)
        .await
        .expect("the judged releases read");

    assert_eq!(
        vec!["rid-album".to_owned()],
        judged
            .into_iter()
            .map(|release| release.release_id)
            .collect::<Vec<_>>(),
        "a verdict on an item grab says nothing about the album's whole search",
    );
}

#[tokio::test]
async fn an_item_grab_failure_does_not_back_the_album_off() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let item = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Failed,
        &[album.paranoid],
    )
    .await;
    let whole = grab_covering(&storage, album.id, "rid-album", GrabStatus::Failed, &[]).await;
    let failure = |grab_id| AlbumEntry {
        release_title: "Various Artists - Late Night Tales",
        grab: EntryGrab::Linked(grab_id),
        created_at: at(3_000),
    };

    let item_rows = storage
        .track_history()
        .record_album(album.id, AlbumTracks::All, &failure(item.id))
        .await
        .expect("the item grab's failure is recorded");
    let item_streak = storage
        .track_history()
        .album_failures(album.id)
        .await
        .expect("the failures read");
    let album_rows = storage
        .track_history()
        .record_album(album.id, AlbumTracks::All, &failure(whole.id))
        .await
        .expect("the album grab's failure is recorded");

    assert_eq!(
        (0, ConsecutiveFailures::none(), 3),
        (item_rows, item_streak, album_rows),
        "a failed item grab writes no failure on the album's tracks, while a failed album \
         grab writes one on each",
    );
}

const NAME_TAKEN: &str = "another file holds the wanted track's name in its album's folder";
const FOURTEEN_DAYS: i64 = 14 * 24 * 3_600;

// An open item grab of `track` that its retirement ends failed at `ended`.
async fn failed_item_grab(
    storage: &Storage,
    album_id: i64,
    release: &str,
    track: i64,
    reason: &str,
    ended: i64,
) -> GrabRecord {
    let grab = grab_covering(storage, album_id, release, GrabStatus::Grabbed, &[track]).await;
    storage
        .grab_history()
        .fail_by_id(grab.id, reason, ended)
        .await
        .expect("the item grab is retired");
    grab
}

#[tokio::test]
async fn a_taken_name_backs_the_track_off() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    failed_item_grab(
        &storage,
        album.id,
        "rid-a",
        album.paranoid,
        NAME_TAKEN,
        3_000,
    )
    .await;
    let once = storage
        .grab_history()
        .item_failures(album.paranoid)
        .await
        .expect("the item failures read");
    failed_item_grab(
        &storage,
        album.id,
        "rid-b",
        album.paranoid,
        NAME_TAKEN,
        4_000,
    )
    .await;
    let twice = storage
        .grab_history()
        .item_failures(album.paranoid)
        .await
        .expect("the item failures read");

    assert_eq!(
        (
            Some(at(3_000 + 4 * 3_600)),
            Some(at(4_000 + 8 * 3_600)),
            ConsecutiveFailures::none(),
        ),
        (
            once.backoff_until(),
            twice.backoff_until(),
            storage
                .track_history()
                .album_failures(album.id)
                .await
                .expect("the album failures read"),
        ),
        "a grab retired for a taken name backs its track off 4 h, the second 8 h, and the \
         album not at all",
    );
}

#[tokio::test]
async fn item_failures_count_the_track_s_ended_item_grabs_since_its_last_import() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    for (release, ended) in [("rid-old", 2_500), ("rid-a", 3_000), ("rid-b", 3_000)] {
        failed_item_grab(
            &storage,
            album.id,
            release,
            album.paranoid,
            "the download holds no copy of the wanted track",
            ended,
        )
        .await;
    }
    failed_item_grab(
        &storage,
        album.id,
        "rid-other-track",
        album.bonus,
        "the download holds no copy of the wanted track",
        3_500,
    )
    .await;
    grab_covering(
        &storage,
        album.id,
        "rid-unended",
        GrabStatus::Failed,
        &[album.paranoid],
    )
    .await;
    storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id: album.paranoid,
            kind: TrackHistoryKind::Imported,
            release_title: None,
            created_at: at(2_700),
        })
        .await
        .expect("an import between the failures");

    assert_eq!(
        ConsecutiveFailures::since(1, at(3_000)),
        storage
            .grab_history()
            .item_failures(album.paranoid)
            .await
            .expect("the item failures read"),
        "two grabs ended at one time count once, a failure before the track's last import, \
         another track's and one with no end time count none",
    );
}

#[tokio::test]
async fn a_song_s_download_imported_for_another_title_is_no_failure_of_its_release() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    failed_item_grab(
        &storage,
        album.id,
        "rid-tried",
        album.paranoid,
        "the download holds no copy of the wanted track",
        3_000,
    )
    .await;
    let untried = grab_covering(
        &storage,
        album.id,
        "rid-untried",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;
    let history = storage.grab_history();
    history
        .mark_imported_by_client_handle(
            untried.download_client,
            "hash-rid-untried",
            Some(album_target(album.id + 1)),
            4_000,
        )
        .await
        .expect("the download is imported for another album");

    assert_eq!(
        (
            GrabStatus::Failed,
            ConsecutiveFailures::since(1, at(3_000)),
            vec!["rid-tried".to_owned()],
        ),
        (
            history
                .by_id(untried.id)
                .await
                .expect("the grab reads")
                .expect("the grab")
                .status,
            history
                .item_failures(album.paranoid)
                .await
                .expect("the item failures read"),
            history
                .failed_item_releases(album.paranoid, 5_000)
                .await
                .expect("the failed item releases read"),
        ),
        "nobody tried the song's copy, so its next search may take it at once",
    );
}

#[tokio::test]
async fn an_open_album_grab_and_an_open_item_grab_are_told_apart() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let read = |storage: Storage, track| async move {
        let history = storage.grab_history();
        (
            history
                .has_open_album_grab(album.id)
                .await
                .expect("the album grab reads"),
            history
                .has_open_item_grab(track)
                .await
                .expect("the item grab reads"),
        )
    };
    let before = read(storage.clone(), album.paranoid).await;
    grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;
    let item_open = (
        read(storage.clone(), album.paranoid).await,
        read(storage.clone(), album.bonus).await,
    );
    grab_covering(&storage, album.id, "rid-album", GrabStatus::Grabbed, &[]).await;
    let album_open = read(storage.clone(), album.bonus).await;

    assert_eq!(
        (
            (false, false),
            ((false, true), (false, false)),
            (true, false)
        ),
        (before, item_open, album_open),
        "an item grab holds only its track, an album grab the album",
    );
}

#[tokio::test]
async fn a_track_s_judged_and_recently_failed_item_releases_are_its_own() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let judged = failed_item_grab(
        &storage,
        album.id,
        "rid-judged",
        album.paranoid,
        "the download holds no copy of the wanted track",
        1_000,
    )
    .await;
    storage
        .grab_history()
        .stamp_matcher_version_of(judged.id, MATCHER)
        .await
        .expect("the verdict is stamped");
    failed_item_grab(
        &storage,
        album.id,
        "rid-recent",
        album.paranoid,
        "download stalled",
        5_000,
    )
    .await;
    failed_item_grab(
        &storage,
        album.id,
        "rid-other-track",
        album.bonus,
        "download stalled",
        5_000,
    )
    .await;
    let album_grab = grab_covering(&storage, album.id, "rid-album", GrabStatus::Failed, &[]).await;
    storage
        .grab_history()
        .stamp_matcher_version_of(album_grab.id, MATCHER)
        .await
        .expect("the album verdict is stamped");
    let history = storage.grab_history();

    assert_eq!(
        (vec!["rid-judged".to_owned()], vec!["rid-recent".to_owned()]),
        (
            history
                .judged_item_releases(album.paranoid, MATCHER)
                .await
                .expect("the judged item releases read"),
            history
                .failed_item_releases(album.paranoid, FOURTEEN_DAYS + 2_000)
                .await
                .expect("the failed item releases read"),
        ),
        "the track's judged release and its release failed in the last 14 days, never \
         another track's or the album's",
    );
}

#[tokio::test]
async fn an_item_copy_refused_twice_is_judged_for_its_track_and_never_blocklisted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let refusal = |refused_at| cider_storage::NewGrabRefusal {
        release_id: "rid-copy".to_owned(),
        title: "Various Artists - Late Night Tales".to_owned(),
        target: Some(album_target(album.id)),
        indexer: None,
        reason: "the peer no longer lists the file".to_owned(),
        refused_at,
    };
    let refusals = storage.grab_refusals();
    let item = [
        refusals
            .record_for_track(&refusal(1_000), album.paranoid)
            .await
            .expect("the first item refusal"),
        refusals
            .record_for_track(&refusal(1_100), album.paranoid)
            .await
            .expect("the second item refusal"),
    ];
    let album_refusal = refusals
        .record(&refusal(1_200))
        .await
        .expect("the album refusal");

    assert_eq!(
        (
            [cider_storage::Refusal::Recorded; 2],
            cider_storage::Refusal::Recorded,
            vec!["rid-copy".to_owned()],
            Vec::<String>::new(),
            0,
        ),
        (
            item,
            album_refusal,
            refusals
                .barred_for_track(album.paranoid, 2_000)
                .await
                .expect("the track's refusals read"),
            refusals
                .barred_for_track(album.bonus, 2_000)
                .await
                .expect("another track's refusals read"),
            storage
                .blocklist()
                .list()
                .await
                .expect("the blocklist reads")
                .len(),
        ),
        "two refusals for the track judge the copy for it alone, and neither blocklists it \
         nor counts toward the album's",
    );
}

#[tokio::test]
async fn a_rejected_copy_of_an_item_grab_is_barred_for_its_track_alone_and_for_good() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let item = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Imported,
        &[album.paranoid],
    )
    .await;
    let whole = grab_covering(&storage, album.id, "rid-album", GrabStatus::Imported, &[]).await;
    let files = storage.track_files();
    for (grab, path) in [(&item, "/item.flac"), (&whole, "/album.flac")] {
        let file = files
            .insert(&NewTrackFile {
                grab_id: Some(grab.id),
                ..new_track_file(album.paranoid, path)
            })
            .await
            .expect("the landed file");
        let rejection = storage
            .blocklist()
            .rejection_of(grab, Some(album.paranoid), at(4_000))
            .await
            .expect("what the rejection bars");
        files
            .delete_recorded(
                file.id,
                &file.path,
                file.grab_id,
                &track_deleted(album.paranoid),
                Some(OnDelete::Reject(&rejection)),
            )
            .await
            .expect("the delete");
    }
    let a_month_later = 4_000 + 30 * 86_400;
    let refusals = storage.grab_refusals();
    refusals
        .record_for_track(
            &cider_storage::NewGrabRefusal {
                release_id: "rid-other".to_owned(),
                title: "Various Artists - Late Night Tales".to_owned(),
                target: Some(album_target(album.id)),
                indexer: None,
                reason: "the peer no longer lists the file".to_owned(),
                refused_at: a_month_later,
            },
            album.paranoid,
        )
        .await
        .expect("a later refusal, which forgets the old ones");

    assert_eq!(
        (
            vec!["rid-item".to_owned()],
            Vec::<String>::new(),
            vec!["rid-album".to_owned()],
        ),
        (
            refusals
                .barred_for_track(album.paranoid, a_month_later)
                .await
                .expect("the track's barred copies"),
            refusals
                .barred_for_track(album.bonus, a_month_later)
                .await
                .expect("another track's barred copies"),
            storage
                .blocklist()
                .list()
                .await
                .expect("the blocklist")
                .into_iter()
                .map(|entry| entry.release_id)
                .collect(),
        ),
        "the item grab's release stays barred for its one track; the album grab's is blocklisted",
    );
}

#[tokio::test]
async fn a_matcher_entry_bars_no_other_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let blocklist = storage.blocklist();
    for (release, kind) in [
        ("rid-matcher", BlocklistKind::Matcher { version: MATCHER }),
        ("rid-temporary", BlocklistKind::Temporary),
    ] {
        let grab = grab_covering(&storage, album.id, release, GrabStatus::Failed, &[]).await;
        assert!(
            blocklist
                .insert_for_grab(&grab, "matched nothing", 1_000, kind)
                .await
                .expect("the entry writes"),
            "the entry is written",
        );
    }
    blocklist
        .insert(&NewBlocklistEntry {
            release_id: "rid-permanent".to_owned(),
            title: None,
            target: None,
            reason: "deleted by the operator".to_owned(),
            indexer: None,
            blocklisted_at: 1_000,
        })
        .await
        .expect("the permanent entry");

    let snapshot = blocklist.release_ids().await.expect("the blocklist read");
    let ids = ["rid-matcher", "rid-temporary", "rid-permanent"];

    assert_eq!(
        ([true, true, true], [false, true, true]),
        (
            ids.map(|id| snapshot.contains(id)),
            ids.map(|id| snapshot.bars_any_title(id)),
        ),
        "every entry is in the snapshot; a matcher entry bars no other title, temporary and \
         permanent ones do",
    );
}
