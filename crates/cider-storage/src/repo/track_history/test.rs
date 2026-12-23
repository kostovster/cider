#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_core::TrackHistoryKind;
use sqlx::Row as _;
use tempfile::TempDir;

use crate::error::StorageError;
use crate::repo::failure_backoff::{ConsecutiveFailures, StoredStreak};
use crate::storage::Storage;
use crate::test_util::{TestStorage, at, storage};

use super::{ALBUM_FAILURES, AlbumEntry, AlbumTracks, EntryGrab, NewTrackHistory};

const RELEASE: &str = "Pink Floyd - Animals";

// One monitored album with one file-less track: (storage, album id, track id).
async fn album() -> (Storage, TempDir, i64, i64) {
    let TestStorage { storage, dir } = storage().await;
    let pool = storage.pool();
    sqlx::query(
        "INSERT INTO root_folders (path, media_type, created_at) VALUES ('/music', 'music', 1);
             INSERT INTO artists (name, sort_name, metadata_profile_id, quality_profile_id,
                                  root_folder_id, added_at)
                  SELECT 'Pink Floyd', 'Pink Floyd',
                         (SELECT id FROM metadata_profiles WHERE name = 'Standard'),
                         (SELECT id FROM quality_profiles WHERE media_type = 'music'),
                         (SELECT id FROM root_folders), 1;
             INSERT INTO albums (id, artist_id, title, release_type, released_at, monitored)
                  VALUES (7, (SELECT id FROM artists), 'Animals', 'Album', 1, 1);
             INSERT INTO tracks (id, album_id, disc_number, track_number, title)
                  VALUES (70, 7, 1, 1, 'Dogs')",
    )
    .execute(pool.write())
    .await
    .expect("the album is seeded");
    (storage, dir, 7, 70)
}

async fn failed(storage: &Storage, track_id: i64, created_at: i64) {
    storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id,
            kind: TrackHistoryKind::Failed,
            release_title: Some("Pink Floyd - Animals".to_owned()),
            created_at: at(created_at),
        })
        .await
        .expect("the failure is recorded");
}

// The album seeded by `album()` plus a track holding a file (71) and an
// optional one (72), and an album grab (id 1) of `RELEASE`.
async fn album_with_a_filed_and_an_optional_track() -> (Storage, TempDir) {
    let (storage, dir, _album, _track) = album().await;
    sqlx::query(
        "INSERT INTO tracks (id, album_id, disc_number, track_number, title, edition_extra)
                  VALUES (71, 7, 1, 2, 'Pigs', NULL), (72, 7, 1, 3, 'Sheep', 'optional');
             INSERT INTO track_files (track_id, path, size_bytes, imported_at)
                  VALUES (71, '/music/Pink Floyd/Animals/02 Pigs.flac', 1, 1);
             INSERT INTO grab_history (id, release_id, title, download_client, album_id, status,
                                       grabbed_at)
                  VALUES (1, 'rid-animals', 'Pink Floyd - Animals', 1, 7, 'failed', 1)",
    )
    .execute(storage.pool().write())
    .await
    .expect("the tracks, the file and the grab are seeded");
    (storage, dir)
}

fn entry(grab: EntryGrab) -> AlbumEntry<'static> {
    AlbumEntry {
        release_title: RELEASE,
        grab,
        created_at: at(500),
    }
}

// Each track's Failed rows as (track, at).
async fn failed_rows(storage: &Storage) -> Vec<(i64, i64)> {
    sqlx::query_as(
        "SELECT track_id, created_at FROM track_history
              WHERE kind = 'failed' ORDER BY track_id, created_at",
    )
    .fetch_all(storage.pool().read())
    .await
    .expect("the failed rows read")
}

#[tokio::test]
async fn an_entry_on_every_track_lands_on_each_track_whatever_it_holds() {
    let (storage, _dir) = album_with_a_filed_and_an_optional_track().await;

    let written = storage
        .track_history()
        .record_album(7, AlbumTracks::All, &entry(EntryGrab::Unlinked))
        .await
        .expect("the entry is recorded");

    assert_eq!(
        (3, vec![(70, 500), (71, 500), (72, 500)]),
        (written, failed_rows(&storage).await),
        "every track of the album, filed or optional, gets the failure",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_entry_on_the_wanted_tracks_without_a_file_skips_filed_and_optional_tracks() {
    let (storage, _dir) = album_with_a_filed_and_an_optional_track().await;

    let written = storage
        .track_history()
        .record_album(
            7,
            AlbumTracks::WantedWithoutFile,
            &entry(EntryGrab::Unlinked),
        )
        .await
        .expect("the entry is recorded");

    assert_eq!(
        (1, vec![(70, 500)]),
        (written, failed_rows(&storage).await),
        "only the wanted track without a file gets the failure",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_entry_for_a_grab_that_no_longer_names_the_album_writes_nothing() {
    let (storage, _dir) = album_with_a_filed_and_an_optional_track().await;
    sqlx::query("UPDATE grab_history SET album_id = NULL WHERE id = 1")
        .execute(storage.pool().write())
        .await
        .expect("the grab is detached");
    let repo = storage.track_history();

    let written = [
        repo.record_album(7, AlbumTracks::All, &entry(EntryGrab::Linked(1)))
            .await
            .expect("the linked entry is judged"),
        repo.record_album(7, AlbumTracks::All, &entry(EntryGrab::LinkedOnce(1)))
            .await
            .expect("the once-per-release entry is judged"),
    ];

    assert_eq!(
        ([0, 0], Vec::new()),
        (written, failed_rows(&storage).await),
        "a grab a delete detached since it was read writes no row on the album now",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_linked_entry_lands_again_while_a_once_per_release_entry_does_not() {
    let (storage, _dir) = album_with_a_filed_and_an_optional_track().await;
    let repo = storage.track_history();
    let record = |grab| {
        let repo = &repo;
        async move {
            repo.record_album(7, AlbumTracks::WantedWithoutFile, &entry(grab))
                .await
                .expect("the entry is recorded")
        }
    };

    let written = [
        record(EntryGrab::LinkedOnce(1)).await,
        record(EntryGrab::LinkedOnce(1)).await,
        record(EntryGrab::Linked(1)).await,
    ];

    assert_eq!(
        ([1, 0, 1], vec![(70, 500), (70, 500)]),
        (written, failed_rows(&storage).await),
        "a once-per-release entry skips a track whose newest row is that failure; a \
             linked entry writes it again",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_once_per_release_entry_lands_after_a_newer_row_of_another_release() {
    let (storage, _dir) = album_with_a_filed_and_an_optional_track().await;
    let repo = storage.track_history();
    repo.record_album(
        7,
        AlbumTracks::WantedWithoutFile,
        &entry(EntryGrab::LinkedOnce(1)),
    )
    .await
    .expect("the first failure is recorded");
    failed(&storage, 70, 600).await;
    sqlx::query(
        "UPDATE track_history SET release_title = 'Pink Floyd - Meddle' WHERE created_at = 600",
    )
    .execute(storage.pool().write())
    .await
    .expect("the newer failure names another release");

    let written = repo
        .record_album(
            7,
            AlbumTracks::WantedWithoutFile,
            &AlbumEntry {
                created_at: at(700),
                ..entry(EntryGrab::LinkedOnce(1))
            },
        )
        .await
        .expect("the entry is recorded");

    assert_eq!(
        (1, vec![(70, 500), (70, 600), (70, 700)]),
        (written, failed_rows(&storage).await),
        "only the newest row decides, so a failure of this release after another \
             release's lands",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_conflict_lands_once_until_a_newer_row_of_another_note_or_release() {
    let (storage, _dir, _album, track) = album().await;
    let repo = storage.track_history();
    let mut written = Vec::new();
    for (destination, secs) in [
        ("/music/Pink Floyd/Animals/01 Dogs.flac", 100),
        ("/music/Pink Floyd/Animals/01 Dogs.flac", 200),
        ("/music/Pink Floyd/Animals/01 Dogs (1).flac", 300),
        ("/music/Pink Floyd/Animals/01 Dogs.flac", 400),
    ] {
        written.push(
            repo.record_conflict_once(track, destination, at(secs))
                .await
                .expect("the conflict is judged"),
        );
    }
    failed(&storage, track, 500).await;
    written.push(
        repo.record_conflict_once(track, "/music/Pink Floyd/Animals/01 Dogs.flac", at(600))
            .await
            .expect("the conflict is judged"),
    );

    assert_eq!(
        (
            vec![true, false, true, true, true],
            vec![(70, 100), (70, 300), (70, 400), (70, 500), (70, 600)],
        ),
        (written, failed_rows(&storage).await),
        "a conflict the newest row already is writes nothing; another file's conflict or a \
             release's failure in between lets it land again",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_failure_count_past_u32_is_a_decode_error() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let decoded =
        sqlx::query_as::<_, StoredStreak>("SELECT 4294967296 AS streak, 100 AS streak_last")
            .fetch_one(storage.pool().read())
            .await
            .map_err(StorageError::from);

    assert!(
        matches!(
            decoded,
            Err(StorageError::Query {
                source: sqlx::Error::ColumnDecode { .. }
            })
        ),
        "the count past u32 decoded as {decoded:?}",
    );
}

#[tokio::test]
async fn an_albums_failures_count_each_failure_time_once() {
    let (storage, _dir, album, track) = album().await;
    for batch in 1..=5 {
        failed(&storage, track, batch * 100).await;
    }
    storage
        .track_history()
        .record_album(
            album,
            AlbumTracks::All,
            &AlbumEntry {
                created_at: at(600),
                ..entry(EntryGrab::Unlinked)
            },
        )
        .await
        .expect("the album's failure is recorded");
    assert_eq!(
        ConsecutiveFailures::since(6, at(600)),
        storage
            .track_history()
            .album_failures(album)
            .await
            .expect("read"),
        "five track failures and one album entry back the album off by six",
    );
    storage.close().await;
}

#[tokio::test]
async fn only_the_failures_after_the_albums_last_import_count() {
    let (storage, _dir, album, track) = album().await;
    for batch in 1..=6 {
        failed(&storage, track, batch * 100).await;
    }
    storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id: track,
            kind: TrackHistoryKind::Imported,
            release_title: None,
            created_at: at(650),
        })
        .await
        .expect("the import is recorded");
    failed(&storage, track, 700).await;

    assert_eq!(
        [
            ConsecutiveFailures::since(1, at(700)),
            ConsecutiveFailures::none()
        ],
        [
            storage
                .track_history()
                .album_failures(album)
                .await
                .expect("read"),
            storage
                .track_history()
                .album_failures(album + 1)
                .await
                .expect("read an unknown album"),
        ],
        "the failure after the import counts, the six before it do not, and an unknown \
             album reads as no failure",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_tracks_upgrade_leaves_the_albums_failure_streak_running() {
    let (storage, _dir, album, track) = album().await;
    let record = |kind, created_at| {
        let storage = &storage;
        async move {
            storage
                .track_history()
                .insert(&NewTrackHistory {
                    track_id: track,
                    kind,
                    release_title: None,
                    created_at: at(created_at),
                })
                .await
                .expect("the row is recorded");
        }
    };
    failed(&storage, track, 100).await;
    record(TrackHistoryKind::Imported, 200).await;
    failed(&storage, track, 300).await;
    record(TrackHistoryKind::Upgraded, 400).await;
    failed(&storage, track, 500).await;

    assert_eq!(
        ConsecutiveFailures::since(2, at(500)),
        storage
            .track_history()
            .album_failures(album)
            .await
            .expect("read"),
        "an upgrade after the last import ends no streak: both failures since the import count",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_album_failure_reads_search_track_history_once_for_the_floor_and_once_for_failures() {
    let (storage, _dir, album, _track) = album().await;

    let explain: &'static str =
        Box::leak(format!("EXPLAIN QUERY PLAN {ALBUM_FAILURES}").into_boxed_str());
    let plan = sqlx::query(explain)
        .bind(album)
        .bind(TrackHistoryKind::Failed.as_str())
        .bind(TrackHistoryKind::Imported.as_str())
        .fetch_all(storage.pool().read())
        .await
        .expect("the plan is read");

    assert_eq!(
        2,
        plan.iter()
            .filter(|step| step.get::<String, _>("detail").starts_with("SEARCH th "))
            .count(),
        "the read searches track_history once for the album's last import and once for \
             its failures, never again for every failure row",
    );
    storage.close().await;
}
