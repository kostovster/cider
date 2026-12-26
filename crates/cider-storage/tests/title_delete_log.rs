// The line has to reach the production log, whose filter holds every crate but `ciderd` at WARN unless a directive raises it.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_common::log_capture::LogCapture;
use cider_core::{GrabTargetKind, MediaType};
use cider_storage::test_util::{self, Placement, TestStorage, storage};
use cider_storage::{GrabTarget, LeftDownload, LeftDownloads, NewGrab, NewMovie, Storage};

// Distinctive enough that a line carrying it names the client, not a stray number.
const CLIENT: i64 = 7_319;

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
async fn an_artist_delete_logs_the_client_and_handle_of_its_albums_retired_open_grab() {
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id) = artist_with_album(&storage).await;
    open_grab(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: album_id,
        },
        "MARK_artist_delete_handle",
    )
    .await;

    storage.artists().delete(artist_id).await.expect("delete");

    assert!(
        capture.has_line_with(&["MARK_artist_delete_handle", &CLIENT.to_string()]),
        "the delete logs the client and handle of the album torrent it left behind; log:\n{}",
        capture.text(),
    );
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

async fn artist_with_album(storage: &Storage) -> (i64, i64) {
    use cider_core::{MbId, ReleaseType};
    use cider_storage::{NewAlbum, NewArtist};

    let placement = Placement::on_seeded_profile(storage, MediaType::Music, "/data/music").await;
    let metadata_profile_id = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    let artist = storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(MbId::try_from("b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").expect("mbid")),
            ..test_util::new_artist("Pink Floyd", placement, metadata_profile_id)
        })
        .await
        .expect("artist");
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist.id,
            mb_id: Some(MbId::try_from("f22942a1-6f70-4f48-866e-238cb2308fbd").expect("mbid")),
            title: "Animals".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album");
    (artist.id, album.id)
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
