use std::collections::HashMap;

use cider_core::TrackFile;
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{
    FileAdoption, NamedFile, NamesMark, PlannedTrack, Reassignment, Refile, RejudgedSet,
    Relocation, Replacement, SettledUnit, SourceTrack, Storage,
};

use crate::common::{TwoAlbums, new_track, new_track_file, seed_two_albums, store_file};

const OLD_MARK: NamesMark = NamesMark::new([1; 32]);
const NEW_MARK: NamesMark = NamesMark::new([2; 32]);
const NEW_SIZE: u64 = 41_000_512;

#[tokio::test]
async fn an_album_s_marks_are_those_of_its_songs_looked_at() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let airbag = song(&storage, albums.first, 1).await;
    let paranoid = song(&storage, albums.first, 2).await;
    let _unread = song(&storage, albums.first, 3).await;
    let other = song(&storage, albums.second, 1).await;

    look_at(&storage, &[&airbag, &other], OLD_MARK).await;
    look_at(&storage, &[&airbag, &paranoid], NEW_MARK).await;

    assert_eq!(
        (
            HashMap::from([(airbag.id, NEW_MARK), (paranoid.id, NEW_MARK)]),
            HashMap::from([(other.id, OLD_MARK)]),
            NEW_SIZE,
        ),
        (
            marks(&storage, albums.first).await,
            marks(&storage, albums.second).await,
            row(&storage, airbag.id).await.size_bytes,
        ),
        "each song keeps its newest mark and size, and one not looked at yet has none",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_row_that_names_another_file_by_now_takes_no_mark() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let read = song(&storage, albums.first, 1).await;
    let steady = song(&storage, albums.first, 2).await;
    let moved = storage
        .track_files()
        .relocate(&read, "/music/elsewhere.flac", 7, read.quality)
        .await
        .expect("the row moves meanwhile");

    look_at(&storage, &[&read, &steady], NEW_MARK).await;

    assert_eq!(
        (true, HashMap::from([(steady.id, NEW_MARK)]), 7),
        (
            moved,
            marks(&storage, albums.first).await,
            row(&storage, read.id).await.size_bytes,
        ),
        "the moved row keeps its size and has no mark, the other song takes its own",
    );
    storage.close().await;
}

#[tokio::test]
async fn songs_looked_at_are_recorded_all_or_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let first = song(&storage, albums.first, 1).await;
    let second = song(&storage, albums.first, 2).await;

    let refused = storage
        .track_files()
        .record_names(&[
            named(&first, NEW_MARK),
            NamedFile {
                size_bytes: u64::MAX,
                ..named(&second, NEW_MARK)
            },
        ])
        .await;

    assert!(refused.is_err(), "no column holds that size");
    assert_eq!(
        (HashMap::new(), first.size_bytes),
        (
            marks(&storage, albums.first).await,
            row(&storage, first.id).await.size_bytes,
        ),
        "the song before the refused one is left as it was",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_song_keeps_its_mark_where_only_its_path_or_its_track_changes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let TwoAlbums { first, second } = seed_two_albums(&storage).await;
    let relocated = song(&storage, first, 1).await;
    let tidied = song(&storage, first, 2).await;
    let relinked = song(&storage, first, 3).await;
    look_at(&storage, &[&relocated, &tidied, &relinked], OLD_MARK).await;
    let files = storage.track_files();

    let relocation = files
        .relocate(
            &relocated,
            "/music/new/01.flac",
            NEW_SIZE,
            relocated.quality,
        )
        .await
        .expect("the row relocates");
    let tidying = files
        .record_relocated(
            &SettledUnit {
                relocations: &[Relocation {
                    file: tidied.clone(),
                    path: "/music/new/02.flac".to_owned(),
                    size_bytes: NEW_SIZE,
                }],
                ..unit(first)
            },
            &[],
        )
        .await
        .expect("the move records");
    let filled = storage
        .tracks()
        .fill_album(
            second,
            &[PlannedTrack {
                track: new_track(second, None, 1, 9, "Lucky"),
                artist_credit: None,
                adopt: Some(FileAdoption {
                    file_id: relinked.id,
                    from_track_id: relinked.track_id,
                    folder: format!("/music/{first}"),
                    source: SourceTrack::MayEmpty,
                }),
            }],
            at(5_000),
        )
        .await
        .expect("the album fills");

    assert_eq!(
        (
            (true, true, 1),
            HashMap::from([(relocated.id, OLD_MARK), (tidied.id, OLD_MARK)]),
            HashMap::from([(relinked.id, OLD_MARK)]),
        ),
        (
            (relocation, tidying, filled.relinked),
            marks(&storage, first).await,
            marks(&storage, second).await,
        ),
    );
    storage.close().await;
}

#[tokio::test]
async fn a_row_that_takes_another_file_loses_its_mark() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let TwoAlbums { first, second } = seed_two_albums(&storage).await;
    let replaced = song(&storage, first, 1).await;
    let rejudged = song(&storage, first, 2).await;
    let merged = song(&storage, second, 1).await;
    look_at(&storage, &[&replaced, &rejudged, &merged], OLD_MARK).await;
    let free = track(&storage, first, 3).await;
    let kept = track(&storage, first, 4).await;
    let files = storage.track_files();

    let settled = files
        .record_settled(&SettledUnit {
            replacements: &[Replacement {
                by: new_track_file(replaced.track_id, "/music/new/01.flac"),
                replaced: replaced.clone(),
            }],
            reassignments: &[Reassignment {
                track_id: kept,
                path: "/music/new/04.flac".to_owned(),
                size_bytes: NEW_SIZE,
                file: merged.clone(),
            }],
            ..unit(first)
        })
        .await
        .expect("the unit settles");
    let judged = files
        .record_rejudged(&RejudgedSet {
            refiles: &[Refile {
                track_id: free,
                path: "/music/new/03.flac".to_owned(),
                size_bytes: NEW_SIZE,
                file: rejudged.clone(),
            }],
            replacements: &[],
            removals: &[],
            tracks: &[],
            settled: &[],
            at: at(5_000),
        })
        .await
        .expect("the set records");

    assert_eq!(
        (true, true, 3, HashMap::new()),
        (
            settled,
            judged,
            files.by_album(first).await.expect("the files read").len(),
            marks(&storage, first).await,
        ),
        "a better copy, a merged album's file and one judged to be another track are to be \
         looked at anew",
    );
    storage.close().await;
}

async fn track(storage: &Storage, album_id: i64, number: u16) -> i64 {
    storage
        .tracks()
        .create(&new_track(
            album_id,
            None,
            1,
            number,
            &format!("Song {number}"),
        ))
        .await
        .expect("a track")
        .id
}

async fn song(storage: &Storage, album_id: i64, number: u16) -> TrackFile {
    let track_id = track(storage, album_id, number).await;
    let id = store_file(
        storage,
        track_id,
        &format!("/music/{album_id}/0{number}.flac"),
    )
    .await;
    row(storage, id).await
}

async fn row(storage: &Storage, file_id: i64) -> TrackFile {
    storage
        .track_files()
        .by_id(file_id)
        .await
        .expect("the row reads")
        .expect("the row")
}

fn named(file: &TrackFile, mark: NamesMark) -> NamedFile {
    NamedFile {
        file_id: file.id,
        path: file.path.clone(),
        size_bytes: NEW_SIZE,
        mark: Some(mark),
    }
}

async fn look_at(storage: &Storage, files: &[&TrackFile], mark: NamesMark) {
    let named: Vec<NamedFile> = files.iter().map(|file| named(file, mark)).collect();
    storage
        .track_files()
        .record_names(&named)
        .await
        .expect("the names record");
}

async fn marks(storage: &Storage, album_id: i64) -> HashMap<i64, NamesMark> {
    storage
        .track_files()
        .names_marks(album_id)
        .await
        .expect("the marks read")
}

fn unit(album_id: i64) -> SettledUnit<'static> {
    SettledUnit {
        album_id,
        landed: &[],
        replacements: &[],
        relocations: &[],
        reassignments: &[],
        removals: &[],
        settled: &[],
        monitors_album: false,
        at: at(9_000),
    }
}
