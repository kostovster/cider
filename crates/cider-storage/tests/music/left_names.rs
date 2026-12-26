use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{LeftBy, LeftName, Relocation, SettledUnit, Storage};

use crate::common::{new_track, seed_two_albums, store_file};

#[tokio::test]
async fn what_an_album_left_is_kept_with_its_move_until_it_is_forgotten() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let no_text = Path::new("/old").join(OsStr::from_bytes(b"caf\xe9.jpg"));
    let left = [
        moved("/old/01.flac", "/new/01.flac"),
        copied("/old/cover.jpg", "/new/cover.jpg"),
        LeftName {
            name: no_text.clone(),
            ..moved("", "/new/cafe.jpg")
        },
    ];
    let others = [moved("/other/01.flac", "/another/01.flac")];

    leave(&storage, albums.first, &left).await;
    leave(&storage, albums.second, &others).await;

    let repo = storage.left_names();
    assert_eq!(
        vec![albums.first, albums.second],
        repo.albums().await.expect("the albums read"),
    );
    assert_eq!(left.to_vec(), of(&storage, albums.first).await);
    repo.forget(&left[..2]).await.expect("two are gone");
    assert_eq!(left[2..], of(&storage, albums.first).await);
    assert_eq!(others.to_vec(), of(&storage, albums.second).await);
    storage.close().await;
}

#[tokio::test]
async fn a_move_that_is_refused_leaves_no_name() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let track = storage
        .tracks()
        .create(&new_track(albums.first, None, 1, 1, "Airbag"))
        .await
        .expect("a track")
        .id;
    store_file(&storage, track, "/old/01.flac").await;
    let mut file = storage
        .track_files()
        .by_path("/old/01.flac")
        .await
        .expect("the row reads")
        .expect("the row");
    file.path = "/since/changed.flac".to_owned();

    let recorded = storage
        .track_files()
        .record_relocated(
            &SettledUnit {
                relocations: &[Relocation {
                    path: "/new/01.flac".to_owned(),
                    size_bytes: file.size_bytes,
                    file,
                }],
                ..unit(albums.first)
            },
            &[moved("/old/01.flac", "/new/01.flac")],
        )
        .await
        .expect("no write fails");

    assert!(!recorded, "the row is another one now");
    assert_eq!(
        Vec::<i64>::new(),
        storage.left_names().albums().await.expect("read"),
    );
    storage.close().await;
}

#[tokio::test]
async fn a_name_that_stands_again_is_to_go_no_longer_whoever_left_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    leave(
        &storage,
        albums.first,
        &[
            moved("/a/01.flac", "/b/01.flac"),
            moved("/a/cover.jpg", "/b/cover.jpg"),
            moved("/a/back.jpg", "/b/back.jpg"),
        ],
    )
    .await;

    // The song comes back, and the other album's cover takes the old name of one
    // and is a copy of what lies at the other.
    leave(&storage, albums.first, &[moved("/b/01.flac", "/a/01.flac")]).await;
    leave(
        &storage,
        albums.second,
        &[
            moved("/c/cover.jpg", "/a/cover.jpg"),
            copied("/c/back.jpg", "/a/back.jpg"),
        ],
    )
    .await;

    assert_eq!(
        (
            vec![moved("/b/01.flac", "/a/01.flac")],
            vec![
                moved("/c/cover.jpg", "/a/cover.jpg"),
                copied("/c/back.jpg", "/a/back.jpg"),
            ],
        ),
        (
            of(&storage, albums.first).await,
            of(&storage, albums.second).await,
        ),
    );
    storage.close().await;
}

#[tokio::test]
async fn a_name_still_to_go_follows_the_file_that_stands_for_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    leave(
        &storage,
        albums.first,
        &[
            moved("/a/01.flac", "/b/01 (1).flac"),
            moved("/a/cover.jpg", "/b/cover.jpg"),
        ],
    )
    .await;

    let second = [
        moved("/b/01 (1).flac", "/b/01.flac"),
        copied("/b/cover.jpg", "/c/cover.jpg"),
    ];
    leave(&storage, albums.first, &second).await;

    assert_eq!(
        vec![
            moved("/a/01.flac", "/b/01.flac"),
            copied("/a/cover.jpg", "/c/cover.jpg"),
            second[0].clone(),
            second[1].clone(),
        ],
        of(&storage, albums.first).await,
        "one step on it is still a name of the song, and only a copy of the cover",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_name_left_twice_is_to_go_for_the_file_that_left_it_last() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    leave(&storage, albums.first, &[moved("/a/01.flac", "/b/01.flac")]).await;
    let last = moved("/a/01.flac", "/c/01.flac");

    leave(&storage, albums.second, std::slice::from_ref(&last)).await;

    assert_eq!(
        (Vec::new(), vec![last]),
        (
            of(&storage, albums.first).await,
            of(&storage, albums.second).await,
        ),
    );
    storage.close().await;
}

#[tokio::test]
async fn the_names_still_to_go_go_with_their_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    leave(&storage, albums.first, &[moved("/a/01.flac", "/b/01.flac")]).await;

    let _downloads = storage
        .albums()
        .delete(albums.first)
        .await
        .expect("the album goes");

    assert_eq!(
        Vec::<i64>::new(),
        storage.left_names().albums().await.expect("read"),
    );
    storage.close().await;
}

fn unit<'unit>(album_id: i64) -> SettledUnit<'unit> {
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

async fn leave(storage: &Storage, album_id: i64, left: &[LeftName]) {
    let recorded = storage
        .track_files()
        .record_relocated(&unit(album_id), left)
        .await
        .expect("the names record");
    assert!(recorded, "a unit changing no row is never refused");
}

async fn of(storage: &Storage, album_id: i64) -> Vec<LeftName> {
    storage
        .left_names()
        .of_album(album_id)
        .await
        .expect("the names read")
}

fn moved(name: &str, stands: &str) -> LeftName {
    LeftName {
        name: name.into(),
        stands: stands.into(),
        by: LeftBy::Move,
    }
}

fn copied(name: &str, stands: &str) -> LeftName {
    LeftName {
        by: LeftBy::Copy,
        ..moved(name, stands)
    }
}
