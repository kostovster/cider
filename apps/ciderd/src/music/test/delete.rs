use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;
use tokio::task::JoinHandle;

use cider_api::music_routes::port::ArtistLibrary;
use cider_api::test_util::{bearer, drop_once_gone, json_request, seed_admin_key};
use cider_api::ws::{LibraryAction, LibraryChange};
use cider_api::{EventHub, RouterDeps, ServerEvent, build_router};
use cider_core::{MbId, MediaType, ReleaseType};
use cider_import::ImportError;
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{NewAlbum, NewArtist, NewTrack, Storage};

use super::{ARTIST_MBID, collaborators_with, fake_provider, music_quality_profile, quiet_bus};
use crate::music::MusicCollaborators;

// The metadata profiles come from the migrations.
async fn seed_artist(storage: &Storage) -> i64 {
    seed_artist_rooted(storage, "/music").await
}

// Real on-disk fixtures go under the root the delete-confinement guard checks.
async fn seed_artist_rooted(storage: &Storage, root_path: &str) -> i64 {
    let placement = Placement::seed(storage, root_path, music_quality_profile()).await;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    storage
        .artists()
        .create(&NewArtist {
            added_at: at(2),
            ..test_util::new_artist("Pink Floyd", placement, metadata)
        })
        .await
        .expect("artist")
        .id
}

async fn add_album_with_file(
    storage: &Storage,
    artist_id: i64,
    title: &str,
    path: &std::path::Path,
) -> i64 {
    let album = storage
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
        .expect("album");
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id: album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: format!("{title} track"),
            duration_ms: Some(200_000),
        })
        .await
        .expect("track");
    storage
        .track_files()
        .insert(&cider_storage::test_util::track_file(
            track.id,
            path.to_string_lossy().into_owned(),
            1_000,
            None,
            None,
            at(3),
        ))
        .await
        .expect("track file");
    album.id
}

// The delete paths never read the provider; the constructor requires one.
fn delete_collaborators(storage: &Storage) -> (MusicCollaborators, tokio::task::JoinHandle<()>) {
    let (bus, disp) = quiet_bus();
    (
        collaborators_with(
            storage,
            fake_provider(),
            bus,
            cider_search::AdapterCache::default(),
        ),
        disp,
    )
}

#[tokio::test]
async fn artist_delete_from_disk_true_removes_track_files() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let file_path = lib.path().join("dogs.flac");
    std::fs::write(&file_path, b"audio").expect("write fixture");
    let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
    add_album_with_file(&storage, artist_id, "Animals", &file_path).await;

    let (collaborators, _disp) = delete_collaborators(&storage);
    collaborators
        .delete(artist_id, true)
        .await
        .expect("delete artist");

    assert!(
        !file_path.exists(),
        "delete_from_disk must remove the artist's on-disk track files",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_operators_album_and_artist_deletes_record_them_as_removed() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let seeded = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
    let profiles = storage
        .artists()
        .by_id(seeded)
        .await
        .expect("by_id")
        .expect("the seeded artist");
    let mb_id = MbId::try_from(ARTIST_MBID).expect("artist mbid");
    let artist_id = storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(mb_id.clone()),
            added_at: at(2),
            ..test_util::new_artist(
                "Camo & Krooked",
                Placement {
                    root_folder_id: profiles.root_folder_id,
                    quality_profile_id: profiles.quality_profile_id,
                },
                profiles.metadata_profile_id,
            )
        })
        .await
        .expect("artist")
        .id;
    let release_group =
        MbId::try_from("2f100bc2-c7c7-4041-a359-7bf2114edc41").expect("release group mbid");
    let album_id = storage
        .albums()
        .create(&cider_storage::NewAlbum {
            artist_id,
            mb_id: Some(release_group.clone()),
            title: "Cross the Line".to_owned(),
            release_type: cider_core::ReleaseType::Album,
            released_at: None,
            monitored: false,
        })
        .await
        .expect("album")
        .id;
    let other_group =
        MbId::try_from("7c64d89e-69c5-467a-9722-b8c6d4600dd2").expect("release group mbid");

    let (collaborators, _disp) = delete_collaborators(&storage);
    collaborators
        .delete_album(album_id, false)
        .await
        .expect("delete album");
    let album_removed = storage
        .albums()
        .is_removed(&mb_id, &release_group)
        .await
        .expect("whether the album was removed");
    collaborators
        .delete(artist_id, false)
        .await
        .expect("delete artist");

    assert_eq!(
        (true, true),
        (
            album_removed,
            storage
                .albums()
                .is_removed(&mb_id, &other_group)
                .await
                .expect("whether the album was removed"),
        ),
        "the operator's album delete records its release group, and the operator's \
             artist delete records the artist, so none of its albums is adopted automatically \
             again",
    );
    storage.close().await;
}

async fn album_present(storage: &Storage, album_id: i64) -> bool {
    storage
        .albums()
        .by_id(album_id)
        .await
        .expect("by_id")
        .is_some()
}

#[tokio::test]
async fn delete_album_with_files_removes_disk_files() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let file_path = lib.path().join("dogs.flac");
    std::fs::write(&file_path, b"audio").expect("write fixture");
    let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
    let album_id = add_album_with_file(&storage, artist_id, "Animals", &file_path).await;

    let (collaborators, _disp) = delete_collaborators(&storage);
    collaborators
        .delete_album(album_id, true)
        .await
        .expect("delete album");

    assert!(!file_path.exists(), "the on-disk track file is removed");
    assert!(
        storage
            .albums()
            .by_id(album_id)
            .await
            .expect("by_id")
            .is_none(),
        "the album row is gone",
    );
    assert!(
        storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("by_id")
            .is_some(),
        "the owning artist row is untouched (cascade is downward only)",
    );
    storage.close().await;
}

#[tokio::test]
async fn deleting_an_album_with_its_files_removes_its_emptied_folder_and_keeps_the_artist_folder() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let artist_folder = lib.path().join("Pink Floyd");
    let album_folder = artist_folder.join("Animals (1977)");
    let disc_folder = album_folder.join("CD1");
    std::fs::create_dir_all(&disc_folder).expect("disc folder");
    let file_path = disc_folder.join("01 - Dogs.flac");
    std::fs::write(&file_path, b"audio").expect("write fixture");
    let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
    let album_id = add_album_with_file(&storage, artist_id, "Animals", &file_path).await;

    let (collaborators, _disp) = delete_collaborators(&storage);
    collaborators
        .delete_album(album_id, true)
        .await
        .expect("delete album");

    assert_eq!(
        (false, true),
        (album_folder.exists(), artist_folder.is_dir()),
        "the album folder and its disc folder go; the artist folder stays, even empty",
    );
    storage.close().await;
}

#[tokio::test]
async fn deleting_an_artist_with_its_files_removes_the_artist_folder_it_emptied() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let artist_folder = lib.path().join("Pink Floyd");
    let animals = artist_folder.join("Animals (1977)").join("01 - Dogs.flac");
    let wall = artist_folder
        .join("The Wall (1979)")
        .join("01 - In the Flesh.flac");
    for path in [&animals, &wall] {
        std::fs::create_dir_all(path.parent().expect("album folder")).expect("album folder");
        std::fs::write(path, b"audio").expect("write fixture");
    }
    let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
    add_album_with_file(&storage, artist_id, "Animals", &animals).await;
    add_album_with_file(&storage, artist_id, "The Wall", &wall).await;

    let (collaborators, _disp) = delete_collaborators(&storage);
    ArtistLibrary::delete(&collaborators, artist_id, true)
        .await
        .expect("delete artist");

    assert_eq!(
        (false, true),
        (artist_folder.exists(), lib.path().is_dir()),
        "every album folder and the artist folder go; the music root stays",
    );
    storage.close().await;
}

#[tokio::test]
async fn delete_album_refuses_a_track_file_outside_every_music_root() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let outside_dir = TempDir::new().expect("outside dir");
    let outside_file = outside_dir.path().join("evil.flac");
    std::fs::write(&outside_file, b"audio").expect("write fixture");
    let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
    let album_id = add_album_with_file(&storage, artist_id, "Animals", &outside_file).await;

    let (collaborators, _disp) = delete_collaborators(&storage);
    let refused = collaborators.delete_album(album_id, true).await.is_err();

    assert_eq!(
        (true, true, true),
        (
            refused,
            outside_file.exists(),
            album_present(&storage, album_id).await
        ),
        "a track file outside every music root refuses the delete: the file and the rows stay",
    );
    storage.close().await;
}

#[tokio::test]
async fn delete_album_removes_no_file_while_another_lies_outside_every_music_root() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let inside = lib.path().join("dogs.flac");
    std::fs::write(&inside, b"audio").expect("write inside");
    let outside_dir = TempDir::new().expect("outside dir");
    let outside = outside_dir.path().join("sheep.flac");
    std::fs::write(&outside, b"audio").expect("write outside");
    let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
    let album_id = add_album_with_file(&storage, artist_id, "Animals", &inside).await;
    let second = storage
        .tracks()
        .create(&NewTrack {
            album_id,
            mb_id: None,
            disc_number: 1,
            track_number: 2,
            title: "Sheep".to_owned(),
            duration_ms: Some(200_000),
        })
        .await
        .expect("track");
    storage
        .track_files()
        .insert(&cider_storage::test_util::track_file(
            second.id,
            outside.to_string_lossy().into_owned(),
            1_000,
            None,
            None,
            at(3),
        ))
        .await
        .expect("track file");

    let (collaborators, _disp) = delete_collaborators(&storage);
    let refused = collaborators.delete_album(album_id, true).await.is_err();

    assert_eq!(
        (true, true, true),
        (refused, inside.exists(), outside.exists()),
        "one file outside every music root refuses the whole album delete before any file goes",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_artist_delete_refused_for_one_album_removes_no_file_of_another() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let inside = lib.path().join("dogs.flac");
    std::fs::write(&inside, b"audio").expect("write inside");
    let outside_dir = TempDir::new().expect("outside dir");
    let outside = outside_dir.path().join("wall.flac");
    std::fs::write(&outside, b"audio").expect("write outside");
    let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
    add_album_with_file(&storage, artist_id, "Animals", &inside).await;
    add_album_with_file(&storage, artist_id, "The Wall", &outside).await;

    let (collaborators, _disp) = delete_collaborators(&storage);
    let refused = ArtistLibrary::delete(&collaborators, artist_id, true)
        .await
        .is_err();

    assert_eq!(
        (true, true, true),
        (refused, inside.exists(), outside.exists()),
        "one file outside every music root refuses the whole artist delete before any file goes",
    );
    storage.close().await;
}

#[tokio::test]
async fn delete_album_refuses_a_symlinked_parent_out_of_the_root() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("library dir");
    // A directory OUTSIDE the root holding a file that must never be deleted.
    let outside = TempDir::new().expect("outside dir");
    let secret = outside.path().join("secret.flac");
    std::fs::write(&secret, b"audio").expect("write fixture");
    // A symlink INSIDE the root resolving to the outside dir: the stored path
    // is lexically under root but escapes through the symlinked parent.
    let link = lib.path().join("link");
    std::os::unix::fs::symlink(outside.path(), &link).expect("symlink");
    let escaping = link.join("secret.flac");
    let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
    let album_id = add_album_with_file(&storage, artist_id, "Animals", &escaping).await;

    let (collaborators, _disp) = delete_collaborators(&storage);
    let refused = collaborators.delete_album(album_id, true).await.is_err();

    assert_eq!(
        (true, true),
        (refused, secret.exists()),
        "a path escaping the root through a symlinked parent refuses the delete and is not deleted",
    );
    storage.close().await;
}

#[tokio::test]
async fn delete_album_is_refused_when_no_music_root_resolves() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let file_dir = TempDir::new().expect("file dir");
    let file_path = file_dir.path().join("dogs.flac");
    std::fs::write(&file_path, b"audio").expect("write fixture");
    // The one music root does not exist, so no file can be proven inside it.
    let artist_id = seed_artist_rooted(&storage, "/nonexistent-cider-root-xyz").await;
    let album_id = add_album_with_file(&storage, artist_id, "Animals", &file_path).await;

    let (collaborators, _disp) = delete_collaborators(&storage);
    let refused = collaborators.delete_album(album_id, true).await.is_err();

    assert_eq!(
        (true, true, true),
        (
            refused,
            file_path.exists(),
            album_present(&storage, album_id).await
        ),
        "with no music root that resolves the delete is refused: the file and the rows stay",
    );
    storage.close().await;
}

#[tokio::test]
async fn delete_album_delete_files_false_leaves_files() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let file_dir = TempDir::new().expect("file dir");
    let file_path = file_dir.path().join("dogs.flac");
    std::fs::write(&file_path, b"audio").expect("write fixture");
    let artist_id = seed_artist(&storage).await;
    let album_id = add_album_with_file(&storage, artist_id, "Animals", &file_path).await;

    let (collaborators, _disp) = delete_collaborators(&storage);
    collaborators
        .delete_album(album_id, false)
        .await
        .expect("delete album");

    assert!(
        file_path.exists(),
        "delete_files=false must leave the on-disk file in place",
    );
    assert!(
        storage
            .albums()
            .by_id(album_id)
            .await
            .expect("by_id")
            .is_none(),
        "the album row is still removed",
    );
    storage.close().await;
}

#[tokio::test]
async fn delete_album_does_not_touch_artist_or_other_albums() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let file_dir = TempDir::new().expect("file dir");
    let path_a = file_dir.path().join("animals.flac");
    let path_b = file_dir.path().join("wall.flac");
    std::fs::write(&path_a, b"audio").expect("write a");
    std::fs::write(&path_b, b"audio").expect("write b");
    let artist_id = seed_artist_rooted(&storage, &file_dir.path().to_string_lossy()).await;
    let album_a = add_album_with_file(&storage, artist_id, "Animals", &path_a).await;
    let album_b = add_album_with_file(&storage, artist_id, "The Wall", &path_b).await;

    let (collaborators, _disp) = delete_collaborators(&storage);
    collaborators
        .delete_album(album_a, true)
        .await
        .expect("delete album a");

    assert!(
        storage
            .albums()
            .by_id(album_b)
            .await
            .expect("by_id")
            .is_some(),
        "the sibling album survives",
    );
    assert!(
        storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("by_id")
            .is_some(),
        "the owning artist survives",
    );
    assert!(path_b.exists(), "the sibling album's file is untouched");
    storage.close().await;
}

#[tokio::test]
async fn delete_album_unknown_is_album_not_found() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let (collaborators, _disp) = delete_collaborators(&storage);
    let err = collaborators
        .delete_album(9999, true)
        .await
        .expect_err("unknown album");
    assert!(matches!(err, ImportError::AlbumNotFound { .. }));
    storage.close().await;
}

#[derive(Debug, PartialEq, Eq)]
struct Deleted {
    waited: bool,
    files: Vec<PathBuf>,
    rows: usize,
}

struct MovedWhileWaiting {
    storage: Storage,
    collaborators: Arc<MusicCollaborators>,
    artist_id: i64,
    album_id: i64,
    old: PathBuf,
    new: PathBuf,
    _lib: TempDir,
    _db: TempDir,
    _dispatcher: JoinHandle<()>,
}

impl MovedWhileWaiting {
    async fn new() -> Self {
        let TestStorage { storage, dir: db } = storage().await;
        let lib = TempDir::new().expect("library dir");
        let old = lib.path().join("Pink Floyd/animals rip/01 - Dogs.flac");
        let new = lib.path().join("Pink Floyd/Animals (1977)/01 - Dogs.flac");
        for path in [&old, &new] {
            std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
        }
        std::fs::write(&old, b"audio").expect("write fixture");
        let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
        let album_id = add_album_with_file(&storage, artist_id, "Animals", &old).await;
        let (collaborators, dispatcher) = delete_collaborators(&storage);
        Self {
            storage,
            collaborators: Arc::new(collaborators),
            artist_id,
            album_id,
            old,
            new,
            _lib: lib,
            _db: db,
            _dispatcher: dispatcher,
        }
    }

    async fn delete<F>(&self, delete: F) -> Deleted
    where
        F: Future<Output = Result<(), ImportError>> + Send + 'static,
    {
        const TURNS_A_FREE_DELETE_NEEDS: usize = 100_000;
        let adoptions = self.collaborators.adoptions();
        let turn = adoptions.turn().await;
        let deleting = tokio::spawn(delete);
        for _ in 0..TURNS_A_FREE_DELETE_NEEDS {
            if deleting.is_finished() {
                break;
            }
            tokio::task::yield_now().await;
        }
        let waited = !deleting.is_finished();
        if waited {
            self.move_file().await;
        }
        drop(turn);
        deleting
            .await
            .expect("the delete joins")
            .expect("the delete runs");
        Deleted {
            waited,
            files: [&self.old, &self.new]
                .into_iter()
                .filter(|path| path.exists())
                .cloned()
                .collect(),
            rows: self.rows().await,
        }
    }

    async fn rows(&self) -> usize {
        self.storage
            .track_files()
            .all_paths()
            .await
            .expect("the rows read")
            .len()
    }

    async fn move_file(&self) {
        std::fs::rename(&self.old, &self.new).expect("the file moves");
        let row = self
            .storage
            .track_files()
            .by_path(&path_text(&self.old))
            .await
            .expect("the row reads")
            .expect("the row");
        assert!(
            self.storage
                .track_files()
                .relocate(&row, &path_text(&self.new), row.size_bytes, row.quality)
                .await
                .expect("the row moves"),
            "the row is as it was read",
        );
    }
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[tokio::test]
async fn an_album_delete_removes_a_file_moved_while_it_waited_for_the_turn() {
    let moved = MovedWhileWaiting::new().await;
    let (collaborators, album_id) = (Arc::clone(&moved.collaborators), moved.album_id);

    let left = moved
        .delete(async move { collaborators.delete_album(album_id, true).await })
        .await;

    assert_eq!(
        Deleted {
            waited: true,
            files: Vec::new(),
            rows: 0,
        },
        left,
        "the delete waits, reads the file where it lies now and removes it with its row",
    );
}

#[tokio::test]
async fn an_artist_delete_removes_a_file_moved_while_it_waited_for_the_turn() {
    let moved = MovedWhileWaiting::new().await;
    let (collaborators, artist_id) = (Arc::clone(&moved.collaborators), moved.artist_id);

    let left = moved
        .delete(async move { ArtistLibrary::delete(&*collaborators, artist_id, true).await })
        .await;

    assert_eq!(
        Deleted {
            waited: true,
            files: Vec::new(),
            rows: 0,
        },
        left,
        "the delete waits, reads the file where it lies now and removes it with its row",
    );
}

#[tokio::test]
async fn a_delete_that_keeps_the_files_waits_for_no_turn() {
    let moved = MovedWhileWaiting::new().await;
    let (collaborators, album_id) = (Arc::clone(&moved.collaborators), moved.album_id);

    let left = moved
        .delete(async move { collaborators.delete_album(album_id, false).await })
        .await;

    assert_eq!(
        Deleted {
            waited: false,
            files: vec![moved.old.clone()],
            rows: 0,
        },
        left,
    );
}

#[tokio::test]
async fn a_title_delete_whose_request_is_dropped_once_the_files_went_deletes_the_rows() {
    let mut told = Vec::new();
    let mut expected = Vec::new();
    for artist_whole in [false, true] {
        let library = MovedWhileWaiting::new().await;
        let key = seed_admin_key(&library.storage).await;
        let hub = EventHub::new();
        let mut frames = hub.subscribe();
        let (router, _token) = build_router(RouterDeps {
            artists: Some(library.collaborators.clone()),
            events: hub,
            ..RouterDeps::for_tests(library.storage.clone())
        });
        let (uri, action) = if artist_whole {
            (
                format!("/api/artists/{}?delete_files=true", library.artist_id),
                LibraryAction::Removed,
            )
        } else {
            (
                format!("/api/albums/{}?delete_files=true", library.album_id),
                LibraryAction::Changed,
            )
        };

        let request = json_request("DELETE", &uri, &[bearer(&key)], None);
        drop_once_gone(&router, request, &library.old).await;

        let frame = tokio::time::timeout(Duration::from_secs(10), frames.recv())
            .await
            .expect("a frame is sent")
            .expect("the hub is open");
        told.push((
            frame,
            library.rows().await,
            album_present(&library.storage, library.album_id).await,
        ));
        expected.push((
            ServerEvent::LibraryUpdate(LibraryChange::new(
                MediaType::Music,
                action,
                library.artist_id,
            )),
            0,
            false,
        ));
    }

    assert_eq!(
        expected, told,
        "the rows go with their files, and open pages are told",
    );
}
