#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::path::PathBuf;

use std::collections::HashMap;

use super::{NewRootFolder, RootFolderDeletion, RootFolderStats};
use crate::error::StorageError;
use crate::storage::Storage;
use crate::test_util::{TestStorage, at, storage};
use cider_core::MediaType;

fn sample(path: &str) -> NewRootFolder {
    NewRootFolder {
        path: path.to_owned(),
        media_type: MediaType::Movies,
        created_at: at(100),
    }
}

#[tokio::test]
async fn paths_for_lists_the_roots_of_one_media_type() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.root_folders();
    repo.create(&sample("/data/movies")).await.expect("movies");
    repo.create(&NewRootFolder {
        media_type: MediaType::Tv,
        ..sample("/data/tv")
    })
    .await
    .expect("tv");
    repo.create(&sample("/data/movies-2"))
        .await
        .expect("movies 2");

    assert_eq!(
        vec![
            PathBuf::from("/data/movies"),
            PathBuf::from("/data/movies-2"),
        ],
        repo.paths_for(MediaType::Movies).await.expect("paths"),
        "every movies root, none of the tv one",
    );
}

#[tokio::test]
async fn default_for_is_the_oldest_root_of_the_media() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.root_folders();
    repo.create(&NewRootFolder {
        media_type: MediaType::Tv,
        ..sample("/data/tv")
    })
    .await
    .expect("a tv root folder inserts");
    let newer = repo
        .create(&NewRootFolder {
            created_at: at(200),
            ..sample("/data/movies-new")
        })
        .await
        .expect("the newer movies root folder inserts");
    let older = repo
        .create(&sample("/data/movies"))
        .await
        .expect("the older movies root folder inserts");

    assert_eq!(
        (Some(older.id), None),
        (
            repo.default_for(MediaType::Movies)
                .await
                .expect("the movies default lookup reads storage"),
            repo.default_for(MediaType::Music)
                .await
                .expect("the music default lookup reads storage"),
        ),
        "the movies root created first, not the one inserted first ({}); no music root",
        newer.id,
    );
}

#[tokio::test]
async fn create_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.root_folders();
    let created = repo.create(&sample("/data/movies")).await.expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!("/data/movies", loaded.path);
    assert_eq!(MediaType::Movies, loaded.media_type);
    assert_eq!(at(100), loaded.created_at);
}

#[tokio::test]
async fn duplicate_path_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.root_folders();
    repo.create(&sample("/data/movies")).await.expect("first");
    let err = repo.create(&sample("/data/movies")).await;
    assert!(
        matches!(&err, Err(StorageError::AlreadyExists(what)) if what == "root folder /data/movies"),
        "a stored path is refused by name, got {err:?}",
    );
}

#[test]
fn normalise_path_strips_trailing_separators() {
    assert_eq!("/music", super::normalise_path("/music/"));
    assert_eq!("/music", super::normalise_path("/music"));
    assert_eq!("/music", super::normalise_path("/music//"));
    assert_eq!("/music/_new", super::normalise_path("/music/_new/"));
}

#[test]
fn normalise_path_preserves_a_bare_root() {
    assert_eq!("/", super::normalise_path("/"));
    assert_eq!("/", super::normalise_path("//"));
}

#[tokio::test]
async fn create_stores_the_normalised_path() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.root_folders();
    let created = repo.create(&sample("/data/movies/")).await.expect("create");
    assert_eq!("/data/movies", created.path);
}

#[tokio::test]
async fn a_trailing_slash_variant_collides_with_the_stored_path() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.root_folders();
    repo.create(&sample("/data/movies")).await.expect("first");
    let err = repo.create(&sample("/data/movies/")).await;
    assert!(
        err.is_err(),
        "a trailing-slash spelling names the same directory and must not store twice"
    );
}

#[tokio::test]
async fn list_orders_oldest_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.root_folders();
    let mut newer = sample("/b");
    newer.created_at = at(200);
    let newer = repo.create(&newer).await.expect("newer");
    let mut older = sample("/a");
    older.created_at = at(50);
    let older = repo.create(&older).await.expect("older");
    let listed = repo.list().await.expect("list");
    assert_eq!(vec![older.id, newer.id], vec![listed[0].id, listed[1].id]);
}

#[tokio::test]
async fn delete_unused_removes_a_root_no_title_uses() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.root_folders();
    let created = repo.create(&sample("/x")).await.expect("create");
    let outcome = repo.delete_unused(created.id).await.expect("delete");
    assert_eq!(
        (RootFolderDeletion::Deleted, None),
        (outcome, repo.by_id(created.id).await.expect("by_id")),
    );
}

async fn exec(storage: &Storage, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(storage.pool().write())
        .await
        .expect("the row is seeded")
}

fn held(titles: u64, file_bytes: u64) -> RootFolderStats {
    RootFolderStats { titles, file_bytes }
}

async fn seed_series(storage: &Storage) {
    exec(
        storage,
        "INSERT INTO series (tvdb_id, title, status, quality_profile_id, root_folder_id,
                                 added_at)
             VALUES (81189, 'Breaking Bad', 'ended', 1, 2, 1) RETURNING id",
    )
    .await;
    exec(
        storage,
        "INSERT INTO seasons (series_id, number, monitored) VALUES (1, 1, 1) RETURNING id",
    )
    .await;
    exec(
        storage,
        "INSERT INTO episodes (series_id, season_id, number, monitored)
             VALUES (1, 1, 1, 1), (1, 1, 2, 1) RETURNING id",
    )
    .await;
    exec(
        storage,
        "INSERT INTO episode_files (path, size_bytes, imported_at)
             VALUES ('/tv/s01e01-e02.mkv', 300, 1) RETURNING id",
    )
    .await;
    exec(
        storage,
        "INSERT INTO episode_file_episodes (episode_file_id, episode_id)
             VALUES (1, 1), (1, 2) RETURNING episode_file_id",
    )
    .await;
}

async fn seed_artist(storage: &Storage) {
    exec(
        storage,
        "INSERT INTO artists (name, sort_name, metadata_profile_id, quality_profile_id,
                                  root_folder_id, added_at)
             VALUES ('Radiohead', 'Radiohead', 1, 3, 3, 1) RETURNING id",
    )
    .await;
    exec(
        storage,
        "INSERT INTO albums (artist_id, title, release_type, monitored)
             VALUES (1, 'OK Computer', 'Album', 1) RETURNING id",
    )
    .await;
    exec(
        storage,
        "INSERT INTO tracks (album_id, disc_number, track_number, title)
             VALUES (1, 1, 1, 'Airbag'), (1, 1, 2, 'Paranoid Android') RETURNING id",
    )
    .await;
    exec(
        storage,
        "INSERT INTO track_files (track_id, path, size_bytes, quality, parsed, imported_at)
             VALUES (1, '/music/1.flac', 200, '\"Flac\"', '{}', 1),
                    (2, '/music/2.flac', 100, '\"Flac\"', '{}', 1) RETURNING id",
    )
    .await;
}

#[tokio::test]
async fn stats_count_each_roots_titles_and_the_bytes_of_their_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.root_folders();
    let movies = repo.create(&sample("/movies")).await.expect("create").id;
    let tv = repo
        .create(&NewRootFolder {
            media_type: MediaType::Tv,
            ..sample("/tv")
        })
        .await
        .expect("create")
        .id;
    let music = repo
        .create(&NewRootFolder {
            media_type: MediaType::Music,
            ..sample("/music")
        })
        .await
        .expect("create")
        .id;
    let empty = repo.create(&sample("/empty")).await.expect("create").id;
    let movie = exec(
        &storage,
        "INSERT INTO movies (tmdb_id, title, genres, monitored, root_folder_id,
                                 quality_profile_id, added_at)
             VALUES (550, 'Fight Club', '[]', 1, 1, 1, 1) RETURNING id",
    )
    .await;
    exec(
        &storage,
        "INSERT INTO movies (tmdb_id, title, genres, monitored, root_folder_id,
                                 quality_profile_id, added_at)
             VALUES (551, 'Heat', '[]', 1, 1, 1, 1) RETURNING id",
    )
    .await;
    for size in [1_000, 500] {
        sqlx::query(
            "INSERT INTO movie_files (movie_id, path, size_bytes, quality, added_at)
                 VALUES (?1, ?2, ?3, 'WebDl1080p', 1)",
        )
        .bind(movie)
        .bind(format!("/movies/{size}.mkv"))
        .bind(size)
        .execute(storage.pool().write())
        .await
        .expect("movie file");
    }
    seed_series(&storage).await;
    seed_artist(&storage).await;

    assert_eq!(
        HashMap::from([
            (movies, held(2, 1_500)),
            (tv, held(1, 300)),
            (music, held(1, 300)),
            (empty, RootFolderStats::default()),
        ]),
        repo.stats().await.expect("stats"),
        "each root counts its movies, series and artists and the bytes of their files, \
             a file two episodes share once",
    );
}

#[tokio::test]
async fn accepting_copies_keeps_the_first_acceptance() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.root_folders();
    let id = repo.create(&sample("/music")).await.expect("create").id;

    let first = repo.accept_copies(id, at(50)).await.expect("accept");
    let second = repo.accept_copies(id, at(90)).await.expect("accept again");
    let unknown = repo
        .accept_copies(id + 1, at(90))
        .await
        .expect("accept unknown");

    assert_eq!(
        (Some(Some(at(50))), Some(Some(at(50))), None, Some(at(50))),
        (
            first.map(|folder| folder.copies_accepted_at),
            second.map(|folder| folder.copies_accepted_at),
            unknown,
            repo.by_id(id)
                .await
                .expect("by id")
                .and_then(|folder| folder.copies_accepted_at),
        ),
        "the first acceptance's time stays, and an unknown root folder is none",
    );
}
