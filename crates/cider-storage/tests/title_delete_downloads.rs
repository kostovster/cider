// A repo cannot reach a download client, so each delete answers what its caller has to remove.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_core::{GrabTargetKind, MediaType, ReleaseType};
use cider_storage::test_util::{self, Placement, TestStorage, storage};
use cider_storage::{
    AlbumMerge, GrabTarget, LeftDownload, LeftDownloads, NewAlbum, NewGrab, NewMovie, Storage,
};

const CLIENT: i64 = 7;

#[tokio::test]
async fn a_movie_delete_answers_each_download_its_open_grabs_left_once() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = GrabTarget {
        kind: GrabTargetKind::Movie,
        id: movie(&storage).await,
    };
    for handle in ["shared", "own", "shared"] {
        open_grab(&storage, movie, handle).await;
    }

    let left = storage.movies().delete(movie.id).await.expect("delete");

    assert_eq!(left_on_the_client(&["own", "shared"]), left);
}

#[tokio::test]
async fn a_series_delete_answers_the_download_its_open_grab_left() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let placement = Placement::on_seeded_profile(&storage, MediaType::Tv, "/data/tv").await;
    let series = storage
        .series()
        .create(&test_util::new_series(81_189, "Breaking Bad", placement))
        .await
        .expect("series")
        .id;
    let title = GrabTarget {
        kind: GrabTargetKind::Series,
        id: series,
    };
    open_grab(&storage, title, "pack").await;

    let left = storage.series().delete(series).await.expect("delete");

    assert_eq!(left_on_the_client(&["pack"]), left);
}

#[tokio::test]
async fn each_way_an_album_goes_answers_the_download_its_open_grab_left() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = artist(&storage).await;
    let kept = album(&storage, artist, "Animals").await;
    let mut titles = Vec::new();
    for title in ["Meddle", "Obscured by Clouds", "The Wall"] {
        let id = album(&storage, artist, title).await;
        open_grab(&storage, album_target(id), title).await;
        titles.push(id);
    }
    let albums = storage.albums();

    let deleted = albums.delete(titles[0]).await.expect("delete");
    let by_operator = albums
        .delete_by_operator(titles[1])
        .await
        .expect("the operator's delete");
    let merged = albums
        .merge_into(AlbumMerge {
            kept,
            removed: titles[2],
        })
        .await
        .expect("the merge runs");

    assert_eq!(
        (
            left_on_the_client(&["Meddle"]),
            left_on_the_client(&["Obscured by Clouds"]),
            Some(left_on_the_client(&["The Wall"])),
        ),
        (deleted, by_operator, merged),
    );
}

#[tokio::test]
async fn an_artist_delete_answers_the_downloads_of_every_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = artist(&storage).await;
    for title in ["Animals", "Meddle"] {
        let id = album(&storage, artist, title).await;
        open_grab(&storage, album_target(id), title).await;
    }

    let left = storage
        .artists()
        .delete_by_operator(artist)
        .await
        .expect("delete");

    assert_eq!(left_on_the_client(&["Animals", "Meddle"]), left);
}

async fn movie(storage: &Storage) -> i64 {
    let placement = Placement::on_seeded_profile(storage, MediaType::Movies, "/data/movies").await;
    storage
        .movies()
        .create(&NewMovie {
            year: Some(1999),
            ..test_util::new_movie(550, "Fight Club", placement)
        })
        .await
        .expect("movie")
        .id
}

async fn artist(storage: &Storage) -> i64 {
    let placement = Placement::on_seeded_profile(storage, MediaType::Music, "/data/music").await;
    let metadata_profile = storage
        .metadata_profiles()
        .default_profile()
        .await
        .expect("the default metadata profile")
        .id;
    storage
        .artists()
        .create(&test_util::new_artist(
            "Pink Floyd",
            placement,
            metadata_profile,
        ))
        .await
        .expect("artist")
        .id
}

async fn album(storage: &Storage, artist_id: i64, title: &str) -> i64 {
    storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: None,
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album")
        .id
}

const fn album_target(id: i64) -> GrabTarget {
    GrabTarget {
        kind: GrabTargetKind::Album,
        id,
    }
}

fn left_on_the_client(handles: &[&str]) -> LeftDownloads {
    LeftDownloads(
        handles
            .iter()
            .map(|&handle| LeftDownload {
                download_client: CLIENT,
                external_id: handle.to_owned(),
            })
            .collect(),
    )
}

async fn open_grab(storage: &Storage, target: GrabTarget, handle: &str) {
    storage
        .grab_history()
        .insert(&NewGrab {
            download_client: CLIENT,
            external_id: Some(handle.to_owned()),
            media_target: Some(target),
            ..test_util::new_grab(&format!("rid-{handle}"), &format!("Release {handle}"), 2)
        })
        .await
        .expect("open grab");
}
